package usermemory

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"iter"
	"log/slog"
	"os"
	"reflect"
	"strings"
	"testing"
	"time"
	"unicode/utf8"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

type scriptedMemoryModel func(*model.LLMRequest) (string, error)

func (scriptedMemoryModel) Name() string { return "scripted-memory" }

func (m scriptedMemoryModel) GenerateContent(_ context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		output, err := m(req)
		if err != nil {
			yield(nil, err)
			return
		}
		yield(&model.LLMResponse{Content: genai.NewContentFromText(output, genai.RoleModel)}, nil)
	}
}

func promptFromRequest(t *testing.T, req *model.LLMRequest) extractionPrompt {
	t.Helper()
	var prompt extractionPrompt
	if len(req.Contents) != 1 || req.Config.ResponseMIMEType != "application/json" {
		t.Fatalf("unexpected prompt shape: %d contents, %s", len(req.Contents), req.Config.ResponseMIMEType)
	}
	if err := json.Unmarshal([]byte(plainText(req.Contents[0])), &prompt); err != nil {
		t.Fatal(err)
	}
	return prompt
}

func queueEvidence(t *testing.T, s *Service, sessionID, invocationID, text string) (*userStore, Source) {
	t.Helper()
	created, err := s.cfg.Sessions.Create(t.Context(), &session.CreateRequest{
		AppName: s.cfg.AppName, UserID: "alice", SessionID: sessionID,
	})
	if err != nil {
		t.Fatal(err)
	}
	e := session.NewEvent(t.Context(), invocationID)
	e.Author = "user"
	e.Content = genai.NewContentFromText(text, genai.RoleUser)
	if err := s.cfg.Sessions.AppendEvent(t.Context(), created.Session, e); err != nil {
		t.Fatal(err)
	}
	u, err := s.user("alice")
	if err != nil {
		t.Fatal(err)
	}
	u.state.Jobs[invocationID] = job{SessionID: sessionID, InvocationID: invocationID, CreatedAt: e.Timestamp, Ready: true}
	u.state.LastActivity = e.Timestamp
	return u, Source{SessionID: sessionID, EventID: e.ID}
}

func proposalJSON(t *testing.T, changes ...proposal) string {
	t.Helper()
	if changes == nil {
		changes = []proposal{}
	}
	data, err := json.Marshal(map[string]any{"changes": changes})
	if err != nil {
		t.Fatal(err)
	}
	return string(data)
}

func TestMissingSessionAndOversizeEvidence(t *testing.T) {
	calls := 0
	m := scriptedMemoryModel(func(req *model.LLMRequest) (string, error) {
		calls++
		raw := plainText(req.Contents[0])
		prompt := promptFromRequest(t, req)
		if len(raw) > maxPromptBytes || !utf8.ValidString(raw) || len(prompt.Events) != 1 {
			t.Fatalf("invalid prompt: size=%d events=%d", len(raw), len(prompt.Events))
		}
		event := prompt.Events[0]
		if !strings.HasPrefix(event.Text, "用户开头") || !strings.HasSuffix(event.Text, "用户末尾") {
			t.Fatal("truncation lost user evidence")
		}
		return proposalJSON(t, proposal{Path: "notes/coffee.md", Content: coffeeNote, Sources: []Source{event.Source}}), nil
	})
	s, _ := newFixture(t, m)
	u, _ := queueEvidence(t, s, "real", "large", "用户开头"+strings.Repeat("中<\\\"\n", 100_000)+"用户末尾")
	created := u.state.Jobs["large"].CreatedAt
	u.state.Jobs["gone"] = job{InvocationID: "gone", SessionID: "gone", CreatedAt: created.Add(-time.Second), Ready: true}
	s.process(t.Context(), u)
	if !u.state.Completed["gone"] {
		t.Fatal("missing session was not acknowledged")
	}
	s.process(t.Context(), u)
	if calls != 1 || len(u.state.Jobs) != 0 || len(u.state.FailedJobs) != 0 {
		t.Fatalf("calls=%d queued=%d failed=%d", calls, len(u.state.Jobs), len(u.state.FailedJobs))
	}
}

func TestExtractionDeadLettersPoisonWithoutDroppingItsNeighbor(t *testing.T) {
	var logs bytes.Buffer
	m := scriptedMemoryModel(func(req *model.LLMRequest) (string, error) {
		for _, e := range promptFromRequest(t, req).Events {
			if e.SessionID == "poison" {
				return "", errors.New("PRIVATE_MARKER from provider")
			}
		}
		return proposalJSON(t), nil
	})
	s, _ := newFixture(t, m)
	s.cfg.Logger = slog.New(slog.NewTextHandler(&logs, nil))
	u, _ := queueEvidence(t, s, "poison", "old", "反复失败的证据")
	queueEvidence(t, s, "healthy", "new", "仍应处理的证据")
	for attempt := 1; attempt <= maxExtractionAttempts; attempt++ {
		s.process(t.Context(), u)
		for id, j := range u.state.Jobs {
			j.NextAttempt = time.Time{}
			u.state.Jobs[id] = j
		}
	}
	if !u.state.Completed["old"] || u.state.Completed["new"] || !u.state.Jobs["new"].Ready || len(u.state.FailedJobs) != 1 {
		t.Fatalf("unexpected terminal state: %+v %+v", u.state.Jobs, u.state.FailedJobs)
	}
	dropped := u.state.FailedJobs[0]
	if dropped.Attempts != maxExtractionAttempts || dropped.Reason != "model_error" || u.state.CompletedAt["old"].IsZero() {
		t.Fatalf("bad dead letter: %+v", dropped)
	}
	if strings.Contains(logs.String(), "PRIVATE_MARKER") || !strings.Contains(logs.String(), "status=dropped reason=model_error") {
		t.Fatalf("unexpected logs: %s", &logs)
	}
	s.process(t.Context(), u)
	if !u.state.Completed["new"] || len(u.state.Jobs) != 0 {
		t.Fatal("healthy job stayed blocked")
	}
}

const tokyoNote = "---\nname: 东京基地\nsummary: 项目在东京设有基地\ncategory: project\nscope: travel\n---\n\n项目在东京设有基地。\n"

func TestManualWriteLeavesUnrelatedEvidenceFromOtherSessions(t *testing.T) {
	var coffee, tokyo Source
	m := scriptedMemoryModel(func(req *model.LLMRequest) (string, error) {
		input := promptFromRequest(t, req)
		if len(input.Events) != 2 || len(input.Existing) != 1 {
			t.Fatalf("missing evidence or current note: %d %d", len(input.Events), len(input.Existing))
		}
		return proposalJSON(t,
			proposal{Path: "notes/coffee.md", Content: coffeeNote, Expected: input.Existing[0].Revision, Sources: []Source{coffee}},
			proposal{Path: "notes/tokyo.md", Content: tokyoNote, Sources: []Source{tokyo}},
		), nil
	})
	s, _ := newFixture(t, m)
	u, coffee := queueEvidence(t, s, "coffee", "coffee", "我喝咖啡不加糖")
	_, tokyo = queueEvidence(t, s, "travel", "travel", "项目在东京设有基地")
	ctx := t.Context()
	corrected, err := s.Write(ctx, "alice", "notes/coffee.md", strings.ReplaceAll(coffeeNote, "不加糖", "加糖"), "", nil)
	if err != nil {
		t.Fatal(err)
	}
	s.process(ctx, u)
	notes, err := s.List(ctx, "alice")
	if err != nil || len(notes) != 2 || notes[0].Revision != corrected.Revision || notes[1].Path != "notes/tokyo.md" || len(u.state.Jobs) != 0 {
		t.Fatalf("manual write interfered with other evidence: %+v %v", notes, err)
	}
}

func TestMemoryWriteToolLeavesUnrelatedEvidenceFromSameTurn(t *testing.T) {
	m := scriptedMemoryModel(func(req *model.LLMRequest) (string, error) {
		input := promptFromRequest(t, req)
		for _, e := range input.Events {
			if e.Role == "user" && strings.Contains(e.Text, "东京") {
				sources := []Source{e.Source}
				return proposalJSON(t,
					proposal{Path: "notes/coffee.md", Content: coffeeNote, Expected: input.Existing[0].Revision, Sources: sources},
					proposal{Path: "notes/tokyo.md", Content: tokyoNote, Sources: sources},
				), nil
			}
		}
		t.Fatal("turn lost the original user event")
		return "", nil
	})
	s, _ := newFixture(t, m)
	ctx := t.Context()
	r := memoryRunner(t, s, &chatModel{call: "memory_write", args: map[string]any{
		"path": "notes/coffee.md", "content": coffeeNote, "expected_revision": "",
	}})
	for _, err := range r.Run(ctx, "alice", "chat", genai.NewContentFromText("记住我喝咖啡不加糖，另外项目在东京设有基地", genai.RoleUser), agent.RunConfig{}) {
		if err != nil {
			t.Fatal(err)
		}
	}
	manual, err := s.Read(ctx, "alice", "notes/coffee.md", 0, 0)
	if err != nil {
		t.Fatal(err)
	}
	u, _ := s.user("alice")
	s.process(ctx, u)
	notes, err := s.List(ctx, "alice")
	if err != nil || len(notes) != 2 || notes[0].Revision != manual.Revision || notes[1].Path != "notes/tokyo.md" || len(u.state.Jobs) != 0 {
		t.Fatalf("same-turn extraction: %+v %v", notes, err)
	}
}

func TestForgottenTopicAliasAndForgedSource(t *testing.T) {
	s, _ := newFixture(t, &extractionModel{})
	u, old := queueEvidence(t, s, "s", "turn", "我喝咖啡不加糖")
	ctx := t.Context()
	n, err := s.Write(ctx, "alice", "notes/coffee.md", coffeeNote, "", nil)
	if err != nil {
		t.Fatal(err)
	}
	if err := s.Delete(ctx, "alice", n.Path, n.Revision); err != nil {
		t.Fatal(err)
	}
	c := proposal{Path: "notes/renamed.md", Content: coffeeNote, Sources: []Source{old}}
	sources := map[Source]time.Time{old: n.UpdatedAt.Add(-time.Second)}
	if kept, _ := filterStaleProposals([]proposal{c}, sources, u.state); len(kept) != 0 {
		t.Fatal("old evidence resurrected a forgotten topic under a new name")
	}
	c.Sources = append(c.Sources, Source{SessionID: "s", EventID: "invented"})
	kept, _ := filterStaleProposals([]proposal{c}, sources, u.state)
	if _, err := validateProposals(nil, kept, sources, u.state); len(kept) != 1 || !errors.Is(err, ErrConflict) {
		t.Fatal("a stale citation masked a forged citation")
	}
}

func TestExtractionMergesAtFileQuotaAfterSupplementalRead(t *testing.T) {
	for _, mode := range []string{"merge", "second-hop-miss", "revision-conflict"} {
		t.Run(mode, func(t *testing.T) {
			count := 0
			const first = "notes/dup-0.md"
			const second = "notes/dup-1.md"
			const third = "notes/dup-2.md"
			const target = "notes/consolidated.md"
			m := scriptedMemoryModel(func(req *model.LLMRequest) (string, error) {
				input := promptFromRequest(t, req)
				count++
				var seen []string
				for _, f := range input.Existing {
					if strings.HasPrefix(f.Path, "notes/dup-") {
						seen = append(seen, f.Path)
					}
				}
				if count == 1 && len(seen) != 0 || count == 2 && !reflect.DeepEqual(seen, []string{first, second}) {
					t.Fatalf("unexpected full files on hop %d: %v", count, seen)
				}
				body := strings.Replace(tokyoNote, "项目在东京设有基地。", "保留原文甲和原文乙。项目在东京设有基地。", 1)
				from := []mergeSource{{Path: first, Expected: "rev-0"}, {Path: second, Expected: "rev-1"}}
				if mode == "second-hop-miss" && count == 2 {
					from = append(from, mergeSource{Path: third, Expected: "rev-2"})
				}
				if mode == "revision-conflict" && count == 2 {
					from[0].Expected = "obsolete"
				}
				return proposalJSON(t, proposal{
					Path: target, Content: body, MergeFrom: from, Sources: []Source{input.Events[0].Source},
				}), nil
			})
			s, _ := newFixture(t, m)
			var logs bytes.Buffer
			s.cfg.Logger = slog.New(slog.NewTextHandler(&logs, nil))
			u, _ := queueEvidence(t, s, "travel", "turn", "确认项目长期迁移方案")
			for i := range MaxFiles {
				path := fmt.Sprintf("notes/filler-%03d.md", i)
				n, err := parseNote(path, coffeeNote)
				if err != nil {
					t.Fatal(err)
				}
				n.UpdatedAt = time.Now().UTC()
				n.Body = strings.Repeat("存量", 4100)
				if i < 3 {
					n.Path = fmt.Sprintf("notes/dup-%d.md", i)
					n.Revision = fmt.Sprintf("rev-%d", i)
					n.Category = "fact"
					n.Body = []string{"原文甲", "原文乙", "原文丙"}[i] + strings.Repeat("详情", 3500)
				}
				if err := u.root.WriteFile(n.Path, []byte(n.markdown()), 0o600); err != nil {
					t.Fatal(err)
				}
			}
			ctx := t.Context()
			s.process(ctx, u)
			notes, err := s.List(ctx, "alice")
			if err != nil || count != 2 {
				t.Fatalf("calls=%d notes=%d err=%v", count, len(notes), err)
			}
			if mode != "merge" {
				reason := "missing_full_text"
				if mode == "revision-conflict" {
					reason = "revision_conflict"
				}
				if len(notes) != MaxFiles || u.state.Jobs["turn"].Attempts != 1 || !strings.Contains(logs.String(), "reason="+reason) {
					t.Fatalf("failed merge mutated notes or lost retry: notes=%d logs=%s", len(notes), &logs)
				}
				return
			}
			merged, err := s.Read(ctx, "alice", target, 0, 0)
			if err != nil || !strings.Contains(merged.Content, "原文甲和原文乙") || len(notes) != MaxFiles-1 ||
				len(u.state.Jobs) != 0 || len(u.state.Deleted) != 0 || len(u.state.RecentDeleted) != 0 {
				t.Fatalf("merge commit incomplete: notes=%d err=%v", len(notes), err)
			}
			for _, path := range []string{first, second} {
				if _, err := s.Read(ctx, "alice", path, 0, 0); !errors.Is(err, os.ErrNotExist) {
					t.Fatalf("merged file %s still present: %v", path, err)
				}
			}
		})
	}
}

func TestTrivialLearningDefersThenJoinsOrSkips(t *testing.T) {
	for _, withFollowup := range []bool{true, false} {
		t.Run(fmt.Sprint(withFollowup), func(t *testing.T) {
			m := &extractionModel{}
			s, _ := newFixture(t, m)
			u, _ := queueEvidence(t, s, "small", "small", "！ Okay。 ")
			s.process(t.Context(), u)
			if len(m.requests) != 0 || u.trivialDeferredUntil.IsZero() || u.state.Jobs["small"].Attempts != 0 || len(u.state.Jobs) != 1 {
				t.Fatal("trivial turn must defer without a model call or a retry")
			}
			if withFollowup {
				queueEvidence(t, s, "real", "real", "我喝咖啡不加糖")
			} else {
				j := u.state.Jobs["small"]
				j.CreatedAt = time.Now().Add(-11 * time.Minute)
				u.state.Jobs["small"] = j
			}
			s.process(t.Context(), u)
			if !u.state.Completed["small"] || len(u.state.Jobs) != 0 {
				t.Fatal("trivial turn was not acknowledged")
			}
			if withFollowup {
				if len(m.requests) != 1 || len(promptFromRequest(t, m.requests[0]).Events) != 2 {
					t.Fatal("model did not receive both turns")
				}
			} else if len(m.requests) != 0 {
				t.Fatal("isolated trivial turn called the model")
			}
		})
	}
}

func TestMemoryIdleDelayHotUpdateWakesWorker(t *testing.T) {
	m := &extractionModel{entered: make(chan struct{}, 1), release: make(chan struct{})}
	s, _ := newFixture(t, m)
	defer close(m.release)
	u, _ := queueEvidence(t, s, "experiment", "turn", "我喝咖啡不加糖")
	u.state.LastActivity = time.Now().Add(-30 * time.Second)
	s.Start(t.Context())
	select {
	case <-m.entered:
		t.Fatal("the default idle delay was bypassed")
	case <-time.After(50 * time.Millisecond):
	}
	s.ApplyIdleAfter(15 * time.Second)
	select {
	case <-m.entered:
	case <-time.After(time.Second):
		t.Fatal("config update did not wake the worker")
	}
}

func TestExtractionJSONPayloadAndReasons(t *testing.T) {
	object := `{"changes":[{"content":"literal } and escaped \" and backslash \\","sources":[{}]}]}`
	for _, raw := range []string{
		object, " ```json\r\n" + object + "\r\n``` ", "intro\r\n```JSON\r\n" + object + "\r\n```\nextra",
		"```\n" + object + "\n```", "Answer {as requested}: " + object + ` {"changes":[]}`,
		"Note: stray {brace in prose\n```json\n" + object + "\n```",
		"Unclosed {brace and \"quote in prose: " + object,
	} {
		if got := extractJSONPayload(raw); got != object {
			t.Fatalf("payload=%q", got)
		}
	}
	secret := errors.New("private marker")
	for _, reason := range []string{
		"session_not_found", "session_read_failed", "prompt_too_large", "output_too_large", "too_many_changes",
		"json_parse", "invalid_schema", "invalid_note", "invalid_path", "missing_full_text", "revision_conflict",
		"concurrent_activity", "stale_source", "file_quota", "model_error", "commit_failed",
	} {
		err := &extractionError{reason, secret}
		if got := classifyExtractionReason(err); got != reason || err.Error() != reason || !errors.Is(err, secret) {
			t.Fatalf("classification=%q for %s", got, reason)
		}
	}
	for _, sample := range []struct {
		err  error
		want string
	}{
		{nil, ""}, {secret, "unknown"}, {&trivialInput{}, "trivial_input"},
		{&extractionError{"session_read_failed", context.DeadlineExceeded}, "timeout"},
		{&extractionError{"model_error", context.Canceled}, "canceled"},
		{contracts.E(contracts.ErrTimeout, "private marker", nil), "timeout"},
	} {
		if got := classifyExtractionReason(sample.err); got != sample.want {
			t.Fatalf("classification=%q want=%q", got, sample.want)
		}
	}
	if a, b := memoryPromptCacheKey("app", "private-alice", "model"), memoryPromptCacheKey("app", "private-bob", "model"); a == b ||
		a != memoryPromptCacheKey("app", "private-alice", "model") || len(a) != len("tuke-memory-v1:")+32 || strings.Contains(a, "private") {
		t.Fatalf("unexpected prompt cache key: %q", a)
	}
}
