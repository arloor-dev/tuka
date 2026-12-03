package usermemory

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"reflect"
	"strings"
	"testing"
	"time"
	"unicode/utf8"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/genai"
)

func TestCatalogDiscoveryAndPaginationThroughRunner(t *testing.T) {
	ctx := context.Background()
	s, _ := newFixture(t, &extractionModel{})
	for i, name := range []string{"notes/a-testing.md", "notes/b-storage.md"} {
		content := fmt.Sprintf("---\nname: 项目约定%d\nsummary: Tuke 的测试与存储约定\ncategory: project\nscope: tuke\n---\nDETAIL_CANARY_%d", i, i)
		if _, err := s.Write(ctx, "alice", name, content, "", nil); err != nil {
			t.Fatal(err)
		}
	}
	chat := &chatModel{args: map[string]any{"limit": 1}}
	r := memoryRunner(t, s, chat)
	var snapshots []string
	var paths []string
	for i, message := range []string{"如何验证修改是否正确", "明天会下雨吗"} {
		var page CatalogPage
		gotPage := false
		for event, err := range r.Run(ctx, "alice", fmt.Sprint(i), genai.NewContentFromText(message, genai.RoleUser), agent.RunConfig{StreamingMode: agent.StreamingModeSSE}) {
			if err != nil {
				t.Fatal(err)
			}
			if event.Content == nil {
				continue
			}
			for _, part := range event.Content.Parts {
				if response := part.FunctionResponse; response != nil && response.Name == "memory_list" {
					if response.Response["error"] != nil {
						t.Fatalf("catalog tool failed: %v", response.Response)
					}
					data, _ := json.Marshal(response.Response)
					if err := json.Unmarshal(data, &page); err != nil {
						t.Fatal(err)
					}
					gotPage = true
				}
			}
		}
		if !gotPage || page.Total != 2 || len(page.Notes) != 1 || (page.NextCursor == "") != (i == 1) {
			t.Fatalf("unexpected tool page: %+v", page)
		}
		paths = append(paths, page.Notes[0].Path)
		chat.args["cursor"] = page.NextCursor
		first, second := chat.requests[2*i], chat.requests[2*i+1]
		if !reflect.DeepEqual(first.Config.SystemInstruction, second.Config.SystemInstruction) || !reflect.DeepEqual(first.Config.Tools, second.Config.Tools) {
			t.Fatal("catalog tool changed prompt or schema within invocation")
		}
		var pair []string
		for _, request := range chat.requests[2*i : 2*i+2] {
			for _, content := range request.Contents {
				if text := plainText(content); strings.Contains(text, "Tuke memory snapshot version=") {
					pair = append(pair, text)
				}
			}
		}
		if len(pair) != 2 || pair[0] != pair[1] {
			t.Fatalf("snapshot not reused through tool loop: %d", len(pair))
		}
		if !strings.Contains(pair[0], "notes/a-testing.md") || !strings.Contains(pair[0], "[project; tuke]") || strings.Contains(pair[0], "DETAIL_CANARY") {
			t.Fatalf("catalog missing or project body eagerly loaded: %s", pair[0])
		}
		snapshots = append(snapshots, pair[0])
	}
	if !reflect.DeepEqual(paths, []string{"notes/a-testing.md", "notes/b-storage.md"}) || snapshots[0] != snapshots[1] {
		t.Fatal("pagination skipped a topic or user wording changed automatic discovery")
	}
	file, err := s.Read(ctx, "alice", paths[0], 0, 0)
	if err != nil || !strings.Contains(file.Content, "DETAIL_CANARY_0") {
		t.Fatalf("topic detail not available on demand: %+v %v", file, err)
	}
}

func TestCatalogBudgetCompletenessAndVersionChanges(t *testing.T) {
	ctx := context.Background()
	s, _ := newFixture(t, &extractionModel{})
	u, err := s.user("alice")
	if err != nil {
		t.Fatal(err)
	}
	base := time.Date(2026, 1, 1, 0, 0, 0, 0, time.UTC)
	for i := range MaxFiles {
		n, err := parseNote(fmt.Sprintf("notes/topic-%03d.md", i), coffeeNote)
		if err != nil {
			t.Fatal(err)
		}
		n.Revision = fmt.Sprint(i)
		n.UpdatedAt = base.Add(time.Duration(i) * time.Minute)
		n.Summary = strings.Repeat("长期偏好<&>。", 35)
		n.Body = strings.Repeat("必须保留的偏好细节。", 150)
		n.Sources = []Source{{SessionID: "SOURCE_CANARY", EventID: "source-event"}}
		if err := u.root.WriteFile(n.Path, []byte(n.markdown()), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	snapshot, err := s.Snapshot(ctx, "alice")
	if err != nil || len(snapshot) > SnapshotBytes || !utf8.ValidString(snapshot) || !strings.Contains(snapshot, "Body preview truncated") {
		t.Fatalf("snapshot budget/preview: %d %v", len(snapshot), err)
	}
	if strings.Contains(snapshot, "SOURCE_CANARY") || strings.Contains(snapshot, `"revision"`) || strings.Contains(snapshot, "not listed") {
		t.Fatalf("snapshot leaked provenance/revisions or dropped topics: %s", snapshot)
	}
	older := strings.Index(snapshot, "\nOlder topics, path only")
	if older < 0 {
		t.Fatal("budget overflow did not degrade to path-only topics")
	}
	for i := range MaxFiles {
		path := fmt.Sprintf("notes/topic-%03d.md", i)
		if !strings.Contains(snapshot, "- "+path) {
			t.Fatalf("%s missing from snapshot", path)
		}
	}
	topics := strings.Index(snapshot, "\nTopics (")
	first := snapshot[topics+1:]
	first = first[strings.Index(first, "\n")+1:]
	first = first[:strings.Index(first, "\n")]
	if topics < 0 || !strings.HasPrefix(first, "- notes/topic-19") || !strings.HasSuffix(first, "… [preference]") || strings.Index(snapshot, "- notes/topic-000.md\n") < older {
		t.Fatal("budget did not favour recently updated topics with clipped summaries")
	}
	page, err := s.Catalog(ctx, "alice", "", maxCatalogLimit)
	if err != nil || page.NextCursor == "" || page.Total != MaxFiles {
		t.Fatalf("catalog first page: %+v %v", page, err)
	}
	firstCursor, revision := page.NextCursor, page.Revision
	seen := 0
	for {
		data, _ := json.Marshal(page)
		if len(data) > CatalogBytes || strings.Contains(string(data), "SOURCE_CANARY") || page.Total != MaxFiles || page.Revision != revision {
			t.Fatalf("invalid bounded catalog response: %d bytes", len(data))
		}
		for _, entry := range page.Notes {
			if entry.Path != fmt.Sprintf("notes/topic-%03d.md", seen) || !entry.SummaryTruncated || !utf8.ValidString(entry.Summary) {
				t.Fatalf("missing/repeated topic or unmarked summary truncation: %+v", entry)
			}
			seen++
		}
		if page.NextCursor == "" {
			break
		}
		page, err = s.Catalog(ctx, "alice", page.NextCursor, maxCatalogLimit)
		if err != nil || len(page.Notes) == 0 || seen > MaxFiles {
			t.Fatalf("cursor did not advance: %+v %v", page, err)
		}
	}
	if seen != MaxFiles {
		t.Fatalf("only discovered %d/%d topics", seen, MaxFiles)
	}
	if _, err := s.Write(ctx, "alice", "notes/topic-199.md", coffeeNote, "199", nil); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Catalog(ctx, "alice", firstCursor, 0); !errors.Is(err, ErrConflict) {
		t.Fatalf("stale catalog accepted after correction: %v", err)
	}
	page, err = s.Catalog(ctx, "alice", "", 0)
	if err != nil || page.Revision == revision {
		t.Fatalf("catalog restart did not see correction: %+v %v", page, err)
	}
	if err := s.Delete(ctx, "alice", "notes/topic-000.md", "0"); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Catalog(ctx, "alice", page.NextCursor, 0); !errors.Is(err, ErrConflict) {
		t.Fatalf("stale catalog accepted after deletion: %v", err)
	}
}

func TestCatalogValidationAndIdentity(t *testing.T) {
	ctx := context.Background()
	s, _ := newFixture(t, &extractionModel{})
	for _, name := range []string{"notes/a.md", "notes/b.md"} {
		if _, err := s.Write(ctx, "alice", name, coffeeNote, "", nil); err != nil {
			t.Fatal(err)
		}
	}
	first, err := s.Catalog(ctx, "alice", "", 1)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := s.Catalog(ctx, "bob", first.NextCursor, 1); !errors.Is(err, ErrConflict) {
		t.Fatalf("another user's cursor was accepted: %v", err)
	}
	if _, err := s.Catalog(ctx, "feishu:private:x", "", 0); !errors.Is(err, ErrIdentity) {
		t.Fatalf("unbound identity accepted: %v", err)
	}
	for _, tc := range []listInput{{Cursor: "bad!"}, {Cursor: strings.Repeat("a", 257)}, {Limit: -1}, {Limit: maxCatalogLimit + 1}} {
		if _, err := s.Catalog(ctx, "alice", tc.Cursor, tc.Limit); !errors.Is(err, ErrInvalid) {
			t.Fatalf("invalid catalog input %+v: %v", tc, err)
		}
	}
	for _, offset := range []int{-1, MaxFiles + 1} {
		data, _ := json.Marshal(catalogCursor{Revision: first.Revision, Offset: offset})
		if _, err := s.Catalog(ctx, "alice", base64.RawURLEncoding.EncodeToString(data), 1); !errors.Is(err, ErrInvalid) {
			t.Fatalf("invalid offset accepted: %v", err)
		}
	}
	empty, err := s.Catalog(ctx, "bob", "", 0)
	if err != nil || empty.Total != 0 || len(empty.Notes) != 0 || empty.NextCursor != "" {
		t.Fatalf("empty user catalog: %+v %v", empty, err)
	}
}
