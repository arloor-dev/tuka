package usermemory

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"iter"
	"os"
	"path/filepath"
	"reflect"
	"runtime"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/memory"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

const coffeeNote = "---\nname: 咖啡偏好\nsummary: 喜欢不加糖的咖啡\ncategory: preference\nscope: global\n---\n\n用户喝咖啡不加糖。\n"

func plainText(content *genai.Content) string {
	if content == nil {
		return ""
	}
	var text strings.Builder
	for _, p := range content.Parts {
		if p != nil && !p.Thought && len(p.ThoughtSignature) == 0 && p.FunctionCall == nil && p.FunctionResponse == nil {
			text.WriteString(p.Text)
		}
	}
	return text.String()
}

func newFixture(t *testing.T) (*Service, *tukaruntime.Services) {
	t.Helper()
	dir := t.TempDir()
	services, err := tukaruntime.NewPersistentServices(context.Background(), filepath.Join(dir, "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = services.Close() })
	s, err := New(Config{Directory: filepath.Join(dir, "memory"), AppName: "tuka", AgentName: "assistant", Sessions: services.Sessions})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = s.Close() })
	return s, &services
}

func TestFilesPersistenceIsolationAndRecovery(t *testing.T) {
	ctx := context.Background()
	s, _ := newFixture(t)
	n, err := s.Write(ctx, "alice", "notes/coffee.md", coffeeNote, "", nil)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := New(s.cfg); err == nil {
		t.Fatal("second process obtained directory ownership")
	}
	if _, err := s.Write(ctx, "alice", n.Path, coffeeNote, "wrong", nil); !errors.Is(err, ErrConflict) {
		t.Fatalf("stale write: %v", err)
	}
	if _, err := s.Read(ctx, "bob", n.Path, 0, 0); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("cross-user read: %v", err)
	}
	for _, p := range []string{"../notes/coffee.md", "/etc/passwd", "notes/../MEMORY.md", ".state/state.json", "notes/a/b.md", "notes\\a.md", "notes/.hidden.md"} {
		if _, err := s.Read(ctx, "alice", p, 0, 0); !errors.Is(err, ErrPath) {
			t.Errorf("read %q: %v", p, err)
		}
		if _, err := s.Write(ctx, "alice", p, coffeeNote, "", nil); !errors.Is(err, ErrPath) {
			t.Errorf("write %q: %v", p, err)
		}
	}
	if _, err := s.Write(ctx, "alice", "MEMORY.md", coffeeNote, "", nil); !errors.Is(err, ErrPath) {
		t.Fatal(err)
	}
	if _, err := s.List(ctx, "feishu:private:x"); !errors.Is(err, ErrIdentity) {
		t.Fatal(err)
	}
	if _, err := s.Write(ctx, "alice", "notes/large.md", coffeeNote+strings.Repeat("a", MaxFileBytes), "", nil); !errors.Is(err, ErrLimit) {
		t.Fatal(err)
	}
	if _, err := s.Write(ctx, "alice", "notes/project.md", strings.Replace(coffeeNote, "category: preference", "category: project", 1), "", nil); !errors.Is(err, ErrInvalid) {
		t.Fatal(err)
	}
	matches, err := s.Search(ctx, "alice", "请给我推荐咖啡")
	if err != nil || len(matches) != 1 || matches[0].Revision != n.Revision {
		t.Fatalf("Chinese recall: %+v %v", matches, err)
	}
	result, err := s.SearchMemory(ctx, &memory.SearchRequest{AppName: "tuka", UserID: "alice", Query: "咖啡"})
	if err != nil || len(result.Memories) != 1 || result.Memories[0].ID != n.Path || result.Memories[0].CustomMetadata["revision"] != n.Revision {
		t.Fatalf("ADK recall: %+v %v", result, err)
	}
	snapshot, err := s.Snapshot(ctx, "alice")
	if err != nil || !strings.Contains(snapshot, "不加糖") || len(snapshot) > SnapshotBytes {
		t.Fatalf("snapshot: %s %v", snapshot, err)
	}
	// Simulate process death after journaling, before changing the note/index.
	u, _ := s.user("alice")
	updated := n
	updated.Body = "改喝茶。"
	updated.Revision = "recovered-revision"
	content := updated.markdown()
	const legacy = ".state/state.json"
	if err := u.root.WriteFile(legacy, []byte("ignored"), 0o600); err != nil {
		t.Fatal(err)
	}
	data, err := json.Marshal(map[string]any{"state": map[string]any{"userId": "alice"}, "files": map[string]*string{n.Path: &content}})
	if err != nil {
		t.Fatal(err)
	}
	if err := atomicWrite(u.root, ".state/transaction.json", data); err != nil {
		t.Fatal(err)
	}
	cfg := s.cfg
	if err := s.Close(); err != nil {
		t.Fatal(err)
	}
	s, err = New(cfg)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = s.Close() }()
	file, err := s.Read(ctx, "alice", n.Path, 0, 0)
	if err != nil || file.Revision != updated.Revision || !strings.Contains(file.Content, "改喝茶") {
		t.Fatalf("recover: %+v %v", file, err)
	}
	index, err := s.Read(ctx, "alice", "MEMORY.md", 0, 0)
	if err != nil || !strings.Contains(index.Content, updated.Revision) {
		t.Fatalf("recovered index: %+v %v", index, err)
	}
	if err := s.Delete(ctx, "alice", n.Path, n.Revision); !errors.Is(err, ErrConflict) {
		t.Fatalf("stale delete: %v", err)
	}
	if err := s.Delete(ctx, "alice", n.Path, file.Revision); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Read(ctx, "alice", n.Path, 0, 0); !errors.Is(err, os.ErrNotExist) {
		t.Fatal(err)
	}
	u, err = s.user("alice")
	if err != nil {
		t.Fatal(err)
	}
	if got, err := u.root.ReadFile(legacy); err != nil || string(got) != "ignored" {
		t.Fatalf("legacy state changed: %s %v", got, err)
	}
	if _, err := u.root.Stat(".state/transaction.json"); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("journal still present: %v", err)
	}
}

func TestRecoverFileOnlyJournalAfterPartialDelete(t *testing.T) {
	s, _ := newFixture(t)
	n, err := s.Write(t.Context(), "alice", "notes/coffee.md", coffeeNote, "", nil)
	if err != nil {
		t.Fatal(err)
	}
	u, err := s.user("alice")
	if err != nil {
		t.Fatal(err)
	}
	if err := atomicWrite(u.root, ".state/transaction.json", []byte(`{"files":{"notes/coffee.md":null}}`)); err != nil {
		t.Fatal(err)
	}
	// The note was removed before the crash, but the index is still stale.
	if err := u.root.Remove(n.Path); err != nil {
		t.Fatal(err)
	}
	index, err := s.Read(t.Context(), "alice", "MEMORY.md", 0, 0)
	if err != nil || strings.Contains(index.Content, n.Path) {
		t.Fatalf("stale index after redo: %+v %v", index, err)
	}
	if _, err := u.root.Stat(".state/state.json"); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("unexpected state file: %v", err)
	}
}

func TestAddSessionToMemoryOnlyChecksIdentity(t *testing.T) {
	s, services := newFixture(t)
	for _, tc := range []struct {
		app, user string
		want      error
	}{
		{"tuka", "alice", nil},
		{"other", "alice", ErrIdentity},
		{"tuka", "feishu:private:someone", ErrIdentity},
	} {
		created, err := services.Sessions.Create(t.Context(), &session.CreateRequest{AppName: tc.app, UserID: tc.user, SessionID: "chat"})
		if err != nil {
			t.Fatal(err)
		}
		if err := s.AddSessionToMemory(t.Context(), created.Session); !errors.Is(err, tc.want) {
			t.Fatalf("%s/%s: %v", tc.app, tc.user, err)
		}
	}
	if len(s.users) != 0 {
		t.Fatal("adding a session opened a memory store")
	}
}

func TestSymlinksAndConcurrentRevisions(t *testing.T) {
	s, _ := newFixture(t)
	ctx := context.Background()
	n, err := s.Write(ctx, "alice", "notes/coffee.md", coffeeNote, "", nil)
	if err != nil {
		t.Fatal(err)
	}
	u, _ := s.user("alice")
	if err := u.root.Symlink("coffee.md", "notes/link.md"); err != nil {
		if runtime.GOOS == "windows" {
			t.Logf("skipping symlink sub-check on Windows without symlink privilege: %v", err)
		} else {
			t.Fatal(err)
		}
	} else {
		if _, err := s.Read(ctx, "alice", "notes/link.md", 0, 0); !errors.Is(err, ErrPath) {
			t.Fatalf("symlink read: %v", err)
		}
		if _, err := s.Write(ctx, "alice", "notes/link.md", coffeeNote, "", nil); !errors.Is(err, ErrPath) {
			t.Fatal(err)
		}
		if err := u.root.Remove("notes/link.md"); err != nil {
			t.Fatal(err)
		}
	}
	var wg sync.WaitGroup
	errorsCh := make(chan error, 20)
	for range 20 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			_, err := s.Write(ctx, "alice", n.Path, coffeeNote, n.Revision, nil)
			errorsCh <- err
		}()
	}
	wg.Wait()
	close(errorsCh)
	success, conflicts := 0, 0
	for err := range errorsCh {
		if err == nil {
			success++
		} else if errors.Is(err, ErrConflict) {
			conflicts++
		} else {
			t.Fatal(err)
		}
	}
	if success != 1 || conflicts != 19 {
		t.Fatalf("success=%d conflicts=%d", success, conflicts)
	}
}

type chatModel struct {
	requests []*model.LLMRequest
	call     string
	args     map[string]any
}

func (*chatModel) Capabilities() model.Capabilities { return model.Capabilities{} }

func (*chatModel) Name() string { return "chat-fixture" }
func (m *chatModel) GenerateContent(_ context.Context, r *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	m.requests = append(m.requests, r)
	return func(yield func(*model.LLMResponse, error) bool) {
		if len(m.requests)%2 == 1 {
			name := m.call
			if name == "" {
				name = "memory_list"
			}
			args := m.args
			if args == nil {
				args = map[string]any{}
			}
			yield(&model.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{ID: fmt.Sprintf("call-%d", len(m.requests)), Name: name, Args: args}}}}}, nil)
		} else {
			yield(&model.LLMResponse{Content: genai.NewContentFromText("好的", genai.RoleModel), TurnComplete: true}, nil)
		}
	}
}

func memoryRunner(t *testing.T, s *Service, chat *chatModel) *runner.Runner {
	t.Helper()
	tools, err := s.Tools()
	if err != nil {
		t.Fatal(err)
	}
	a, err := llmagent.New(llmagent.Config{Name: "assistant", Model: chat, Instruction: "Stable system." + Instruction, Tools: tools})
	if err != nil {
		t.Fatal(err)
	}
	p, err := s.Plugin()
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{AppName: "tuka", Agent: a, SessionService: s.cfg.Sessions, MemoryService: s, AutoCreateSession: true, PluginConfig: runner.PluginConfig{Plugins: []*plugin.Plugin{p}}})
	if err != nil {
		t.Fatal(err)
	}
	return r
}

func TestMemoryMutationToolsThroughRunner(t *testing.T) {
	for _, streaming := range []agent.StreamingMode{agent.StreamingModeNone, agent.StreamingModeSSE} {
		t.Run(string(streaming), func(t *testing.T) {
			ctx := context.Background()
			s, _ := newFixture(t)
			chat := &chatModel{call: "memory_write", args: map[string]any{"path": "notes/coffee.md", "content": coffeeNote, "expected_revision": ""}}
			r := memoryRunner(t, s, chat)
			for event, err := range r.Run(ctx, "alice", "write", genai.NewContentFromText("记住我的咖啡偏好", genai.RoleUser), agent.RunConfig{StreamingMode: streaming}) {
				if err != nil {
					t.Fatal(err)
				}
				if event.Content != nil {
					for _, p := range event.Content.Parts {
						if p.FunctionResponse != nil && p.FunctionResponse.Response["error"] != nil {
							t.Fatalf("write tool failed: %v", p.FunctionResponse.Response["error"])
						}
					}
				}
			}
			notes, err := s.List(ctx, "alice")
			if err != nil || len(notes) != 1 {
				t.Fatalf("write tool did not persist note: %+v %v", notes, err)
			}
			if len(notes[0].Sources) != 1 || notes[0].Sources[0].SessionID != "write" || notes[0].Sources[0].EventID == "" {
				t.Fatalf("missing persisted source: %+v", notes[0].Sources)
			}
			if err := s.DeleteSession(ctx, "alice", "write"); err != nil {
				t.Fatal(err)
			}
			if _, err := s.cfg.Sessions.Get(ctx, &session.GetRequest{AppName: "tuka", UserID: "alice", SessionID: "write"}); err == nil {
				t.Fatal("source session still exists")
			}
			if _, err := s.Read(ctx, "alice", notes[0].Path, 0, 0); err != nil {
				t.Fatalf("deleting source session affected note: %v", err)
			}
			chat.call = "memory_delete"
			chat.args = map[string]any{"path": "notes/coffee.md", "expected_revision": notes[0].Revision}
			for event, err := range r.Run(ctx, "alice", "delete", genai.NewContentFromText("忘记我的咖啡偏好", genai.RoleUser), agent.RunConfig{StreamingMode: streaming}) {
				if err != nil {
					t.Fatal(err)
				}
				if event.Content != nil {
					for _, p := range event.Content.Parts {
						if p.FunctionResponse != nil && p.FunctionResponse.Response["error"] != nil {
							t.Fatalf("delete tool failed: %v", p.FunctionResponse.Response["error"])
						}
					}
				}
			}
			notes, err = s.List(ctx, "alice")
			if err != nil || len(notes) != 0 {
				t.Fatalf("delete tool did not remove note: %+v %v", notes, err)
			}
		})
	}
}

func TestRunnerSnapshotCaching(t *testing.T) {
	ctx := context.Background()
	s, services := newFixture(t)
	if _, err := s.Write(ctx, "alice", "notes/coffee.md", coffeeNote, "", nil); err != nil {
		t.Fatal(err)
	}
	chat := &chatModel{}
	r := memoryRunner(t, s, chat)
	for _, sessionID := range []string{"web", "feishu-bound"} {
		for _, err := range r.Run(ctx, "alice", sessionID, genai.NewContentFromText("今天怎么安排", genai.RoleUser), agent.RunConfig{}) {
			if err != nil {
				t.Fatal(err)
			}
		}
		response, err := services.Sessions.Get(ctx, &session.GetRequest{AppName: "tuka", UserID: "alice", SessionID: sessionID})
		if err != nil {
			t.Fatal(err)
		}
		count := 0
		var userTime time.Time
		for e := range response.Session.Events().All() {
			if IsSnapshot(e) {
				count++
				if e.Author != "assistant" || !strings.Contains(plainText(e.Content), "不加糖") {
					t.Fatalf("snapshot event %+v", e)
				}
			}
			if e.Author == "user" {
				userTime = e.Timestamp
			}
		}
		if count != 1 {
			t.Fatalf("snapshots=%d", count)
		}
		// A later metadata snapshot must preserve the last real event activity.
		before, _ := response.Session.State().Get(sessioncatalog.ActivityTimeStateKey)
		e := session.NewEvent(ctx, "metadata-memory-test")
		e.Author = "assistant"
		e.Timestamp = userTime.Add(time.Hour)
		e.Content = genai.NewContentFromText("hidden", genai.RoleUser)
		if err := services.Sessions.AppendEvent(ctx, response.Session, e); err != nil {
			t.Fatal(err)
		}
		after, _ := response.Session.State().Get(sessioncatalog.ActivityTimeStateKey)
		if !reflect.DeepEqual(before, after) {
			t.Fatalf("snapshot advanced activity: %v -> %v", before, after)
		}
	}
	for i := 0; i < len(chat.requests); i += 2 {
		first, second := chat.requests[i], chat.requests[i+1]
		if !reflect.DeepEqual(first.Config.SystemInstruction, second.Config.SystemInstruction) || !reflect.DeepEqual(first.Config.Tools, second.Config.Tools) {
			t.Fatal("unstable system or tools within invocation")
		}
		if strings.Contains(plainText(first.Config.SystemInstruction), "不加糖") {
			t.Fatal("dynamic memory entered system prefix")
		}
		var a, b []string
		for _, c := range first.Contents {
			if strings.Contains(plainText(c), "Tuka memory snapshot") {
				a = append(a, plainText(c))
			}
		}
		for _, c := range second.Contents {
			if strings.Contains(plainText(c), "Tuka memory snapshot") {
				b = append(b, plainText(c))
			}
		}
		if len(a) != 1 || !reflect.DeepEqual(a, b) {
			t.Fatalf("snapshot changed in tool loop: %v %v", a, b)
		}
	}
}

func TestMemoryToolPermissions(t *testing.T) {
	ctx := t.Context()
	s, services := newFixture(t)
	note, err := s.Write(ctx, "alice", "notes/coffee.md", coffeeNote, "", nil)
	if err != nil {
		t.Fatal(err)
	}
	const unbound = "feishu:private:someone"
	for _, tc := range []struct {
		user, tool string
		args       map[string]any
		want       error
	}{
		{unbound, "memory_list", nil, ErrIdentity},
		{"alice", "memory_write", map[string]any{"path": "notes/scheduled.md", "content": coffeeNote, "expected_revision": ""}, ErrReadOnly},
		{"alice", "memory_delete", map[string]any{"path": note.Path, "expected_revision": note.Revision}, ErrReadOnly},
	} {
		t.Run(tc.tool, func(t *testing.T) {
			req := &session.CreateRequest{AppName: "tuka", UserID: tc.user, SessionID: tc.tool}
			if tc.want == ErrReadOnly {
				req.State = map[string]any{"source": "schedule"}
			}
			created, err := services.Sessions.Create(ctx, req)
			if err != nil {
				t.Fatal(err)
			}
			chat := &chatModel{call: tc.tool, args: tc.args}
			r := memoryRunner(t, s, chat)
			var toolError string
			for event, err := range r.Run(ctx, tc.user, tc.tool, genai.NewContentFromText("hello", genai.RoleUser), agent.RunConfig{}) {
				if err != nil {
					t.Fatal(err)
				}
				if event.Content == nil {
					continue
				}
				for _, part := range event.Content.Parts {
					if resp := part.FunctionResponse; resp != nil && resp.Name == tc.tool {
						toolError, _ = resp.Response["error"].(string)
					}
				}
			}
			if !strings.Contains(toolError, tc.want.Error()) {
				t.Fatalf("tool error = %q, want %v", toolError, tc.want)
			}
			hasSnapshot := slices.ContainsFunc(chat.requests[0].Contents, func(c *genai.Content) bool {
				return strings.Contains(plainText(c), "Tuka memory snapshot")
			})
			if hasSnapshot != scheduled(created.Session) {
				t.Fatalf("user=%s snapshot=%t", tc.user, hasSnapshot)
			}
		})
	}
	if _, ok := s.users[unbound]; ok {
		t.Fatal("unbound identity created memory")
	}
	notes, err := s.List(ctx, "alice")
	if err != nil || len(notes) != 1 || notes[0].Revision != note.Revision {
		t.Fatalf("scheduled tools changed notes: %+v %v", notes, err)
	}
}

func TestSnapshotOncePerSessionAndAfterCompaction(t *testing.T) {
	ctx := context.Background()
	s, services := newFixture(t)
	if _, err := s.Write(ctx, "alice", "notes/coffee.md", coffeeNote, "", nil); err != nil {
		t.Fatal(err)
	}
	chat := &chatModel{}
	r := memoryRunner(t, s, chat)
	turn := func(message string) []string {
		t.Helper()
		for _, err := range r.Run(ctx, "alice", "chat", genai.NewContentFromText(message, genai.RoleUser), agent.RunConfig{}) {
			if err != nil {
				t.Fatal(err)
			}
		}
		response, err := services.Sessions.Get(ctx, &session.GetRequest{AppName: "tuka", UserID: "alice", SessionID: "chat"})
		if err != nil {
			t.Fatal(err)
		}
		var snapshots []string
		for e := range response.Session.Events().All() {
			if IsSnapshot(e) {
				snapshots = append(snapshots, plainText(e.Content))
			}
		}
		return snapshots
	}
	if got := turn("第一轮"); len(got) != 1 || !strings.Contains(got[0], "不加糖") {
		t.Fatalf("first turn snapshots: %q", got)
	}
	tea := strings.NewReplacer("咖啡偏好", "茶偏好", "咖啡", "茶").Replace(coffeeNote)
	if _, err := s.Write(ctx, "alice", "notes/tea.md", tea, "", nil); err != nil {
		t.Fatal(err)
	}
	if got := turn("第二轮"); len(got) != 1 || strings.Contains(got[0], "notes/tea.md") {
		t.Fatalf("memory change re-injected a snapshot: %q", got)
	}
	first := chat.requests[0].Config
	last := chat.requests[len(chat.requests)-1]
	injected := 0
	for _, c := range last.Contents {
		if strings.Contains(plainText(c), "Tuka memory snapshot") {
			injected++
		}
	}
	if injected != 1 {
		t.Fatalf("second turn request carries %d snapshots", injected)
	}

	response, err := services.Sessions.Get(ctx, &session.GetRequest{AppName: "tuka", UserID: "alice", SessionID: "chat"})
	if err != nil {
		t.Fatal(err)
	}
	var start, end time.Time
	for e := range response.Session.Events().All() {
		if start.IsZero() {
			start = e.Timestamp
		}
		end = e.Timestamp
	}
	compacted := session.NewEvent(ctx, "compaction")
	compacted.Author = "user"
	compacted.Actions.Compaction = &session.EventCompaction{StartTimestamp: start, EndTimestamp: end, CompactedContent: genai.NewContentFromText("summary", genai.RoleModel)}
	if err := services.Sessions.AppendEvent(ctx, response.Session, compacted); err != nil {
		t.Fatal(err)
	}
	if got := turn("第三轮"); len(got) != 2 || !strings.Contains(got[1], "notes/tea.md") {
		t.Fatalf("compaction did not reload memory: %q", got)
	}
	for i, req := range chat.requests {
		if !reflect.DeepEqual(first.SystemInstruction, req.Config.SystemInstruction) || !reflect.DeepEqual(first.Tools, req.Config.Tools) {
			t.Fatalf("system or tools changed across turns at request %d", i)
		}
	}
}

func TestFileQuotaSnapshotBudgetAndScopedTopics(t *testing.T) {
	s, _ := newFixture(t)
	ctx := context.Background()
	u, _ := s.user("alice")
	// Populate a full library without reindexing after each write. Note writes are
	// fixture setup; quota enforcement is exercised through the public service.
	for i := range MaxFiles {
		n, err := parseNote(fmt.Sprintf("notes/topic-%03d.md", i), coffeeNote)
		if err != nil {
			t.Fatal(err)
		}
		n.Revision = fmt.Sprint(i)
		n.Body = strings.Repeat("长期核心偏好。", 150)
		if err := u.root.WriteFile(n.Path, []byte(n.markdown()), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := s.Write(ctx, "alice", "notes/extra.md", coffeeNote, "", nil); !errors.Is(err, ErrLimit) {
		t.Fatalf("quota: %v", err)
	}
	snapshot, err := s.Snapshot(ctx, "alice")
	if err != nil || len(snapshot) > SnapshotBytes {
		t.Fatalf("snapshot budget: %d %v", len(snapshot), err)
	}
	matches, err := s.Search(ctx, "alice", "咖啡")
	if err != nil || len(matches) > 10 {
		t.Fatalf("search limit: %d %v", len(matches), err)
	}
	data, _ := json.Marshal(matches)
	if len(data) > SearchBytes {
		t.Fatalf("search bytes: %d", len(data))
	}
	project := strings.ReplaceAll(strings.ReplaceAll(coffeeNote, "category: preference", "category: project"), "scope: global", "scope: tuka")
	project = strings.ReplaceAll(project, "咖啡", "项目数据库")
	if _, err := s.Write(ctx, "bob", "notes/project.md", project, "", nil); err != nil {
		t.Fatal(err)
	}
	snapshot, err = s.Snapshot(ctx, "bob")
	if err != nil || strings.Contains(snapshot, "Core preferences") || strings.Contains(snapshot, "用户喝项目数据库不加糖。") {
		t.Fatalf("project promoted to global: %s %v", snapshot, err)
	}
	if !strings.Contains(snapshot, "[project; tuka]") || !strings.Contains(snapshot, "项目数据库") {
		t.Fatalf("project scope missing: %s %v", snapshot, err)
	}
	unicodeNote := strings.Replace(coffeeNote, "用户喝咖啡不加糖。", strings.Repeat("Ⱥ", 1000)+"尾部证据", 1)
	if _, err := s.Write(ctx, "charlie", "notes/unicode.md", unicodeNote, "", nil); err != nil {
		t.Fatal(err)
	}
	matches, err = s.Search(ctx, "charlie", "尾部证据")
	if err != nil || len(matches) != 1 || !strings.Contains(matches[0].Snippet, "尾部证据") {
		t.Fatalf("Unicode search snippet: %+v %v", matches, err)
	}
}

func TestStartupAndNotesIgnoreOSMetadataFiles(t *testing.T) {
	s, _ := newFixture(t)
	ctx := context.Background()
	if _, err := s.Write(ctx, "alice", "notes/coffee.md", coffeeNote, "", nil); err != nil {
		t.Fatal(err)
	}
	appDir := hash(s.cfg.AppName)
	for _, rel := range []string{
		appDir + "/.DS_Store",
		appDir + "/._metadata",
		appDir + "/Thumbs.db",
	} {
		if err := s.root.WriteFile(rel, []byte("meta"), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	u, err := s.user("alice")
	if err != nil {
		t.Fatal(err)
	}
	for _, rel := range []string{
		"notes/.DS_Store",
		"notes/._coffee.md",
		"notes/desktop.ini",
	} {
		if err := u.root.WriteFile(rel, []byte("meta"), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	if err := s.Close(); err != nil {
		t.Fatal(err)
	}

	reopened, err := New(s.cfg)
	if err != nil {
		t.Fatalf("startup failed with OS metadata files present: %v", err)
	}
	defer func() { _ = reopened.Close() }()

	notes, err := reopened.List(ctx, "alice")
	if err != nil {
		t.Fatalf("List failed with OS metadata files present: %v", err)
	}
	if len(notes) != 1 || notes[0].Path != "notes/coffee.md" {
		t.Fatalf("expected 1 note (notes/coffee.md), got %+v", notes)
	}
}

func TestDirectoryLockWaitRetriesUntilReleasedAndRespectsTimeoutAndCancel(t *testing.T) {
	first, _ := newFixture(t)
	defer func() { _ = first.Close() }()

	// 1. Default zero LockWaitTimeout fails fast.
	if _, err := New(first.cfg); err == nil || !strings.Contains(err.Error(), "memory directory already owned") {
		t.Fatalf("expected immediate lock conflict, got %v", err)
	}

	// 2. Bounded timeout returns lock conflict if holder never releases.
	shortCfg := first.cfg
	shortCfg.LockWaitTimeout = 80 * time.Millisecond
	start := time.Now()
	if _, err := NewWithContext(context.Background(), shortCfg); err == nil || !strings.Contains(err.Error(), "memory directory already owned") {
		t.Fatalf("expected lock timeout conflict, got %v", err)
	}
	if elapsed := time.Since(start); elapsed < 60*time.Millisecond {
		t.Fatalf("expected bounded retry wait, returned too early in %v", elapsed)
	}

	// 3. Context cancellation aborts waiting promptly.
	waitCfg := first.cfg
	waitCfg.LockWaitTimeout = 2 * time.Second
	cancelCtx, cancel := context.WithCancel(context.Background())
	go func() {
		time.Sleep(60 * time.Millisecond)
		cancel()
	}()
	start = time.Now()
	if _, err := NewWithContext(cancelCtx, waitCfg); !errors.Is(err, context.Canceled) {
		t.Fatalf("expected context.Canceled, got %v", err)
	}
	if elapsed := time.Since(start); elapsed > 500*time.Millisecond {
		t.Fatalf("context cancel took too long: %v", elapsed)
	}

	// 4. Succeeds once the previous owner closes and releases the lock within LockWaitTimeout.
	go func() {
		time.Sleep(120 * time.Millisecond)
		_ = first.Close()
	}()
	second, err := NewWithContext(context.Background(), waitCfg)
	if err != nil {
		t.Fatalf("expected takeover after lock release, got %v", err)
	}
	defer func() { _ = second.Close() }()
}
