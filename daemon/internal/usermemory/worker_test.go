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
	"sync/atomic"
	"testing"
	"testing/synctest"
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
	u.mu.Lock()
	u.state.Jobs[invocationID] = job{SessionID: sessionID, InvocationID: invocationID, CreatedAt: e.Timestamp, Ready: true}
	u.state.LastActivity = e.Timestamp
	u.state.SessionLastActivity[sessionID] = e.Timestamp
	u.mu.Unlock()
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

func TestExtractionDropsPermanentFailuresImmediately(t *testing.T) {
	for _, tc := range []struct {
		name   string
		code   contracts.ErrorCode
		reason string
	}{
		{"rate limited", contracts.ErrRateLimited, "rate_limited"},
		{"auth required", contracts.ErrAuthRequired, "model_error"},
		{"permission denied", contracts.ErrPermissionDenied, "model_error"},
		{"invalid argument", contracts.ErrInvalidArgument, "model_error"},
		{"unsupported capability", contracts.ErrUnsupportedCapability, "model_error"},
		{"budget exceeded", contracts.ErrBudgetExceeded, "model_error"},
		{"provider output limit", contracts.ErrOutputLimit, "output_too_large"},
		{"oversized output", "", "output_too_large"},
		{"too many changes", "", "too_many_changes"},
		{"file quota", "", "file_quota"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			calls := 0
			m := scriptedMemoryModel(func(req *model.LLMRequest) (string, error) {
				calls++
				prompt := promptFromRequest(t, req)
				if len(prompt.Events) != 2 {
					t.Fatalf("model call %d got %d events, want the full batch of 2", calls, len(prompt.Events))
				}
				if tc.code != "" {
					return "", contracts.E(tc.code, "provider rejected extraction", nil)
				}
				switch tc.reason {
				case "output_too_large":
					return strings.Repeat("x", (1<<20)+1), nil
				case "too_many_changes":
					return proposalJSON(t, make([]proposal, 21)...), nil
				default:
					return proposalJSON(t, proposal{
						Path: "notes/coffee.md", Content: coffeeNote, Sources: []Source{prompt.Events[0].Source},
					}), nil
				}
			})
			s, _ := newFixture(t, m)
			u, _ := queueEvidence(t, s, "coffee", "first", "我喝咖啡不加糖")
			queueEvidence(t, s, "travel", "second", "项目在东京设有基地")
			if tc.reason == "file_quota" {
				for i := range MaxFiles {
					path := fmt.Sprintf("notes/filler-%03d.md", i)
					if err := u.root.WriteFile(path, []byte(tokyoNote), 0o600); err != nil {
						t.Fatal(err)
					}
				}
			}
			ctx := t.Context()
			if advanced := s.processDue(ctx, u, 0); !advanced || calls != 1 || len(u.state.Jobs) != 0 || len(u.state.FailedJobs) != 2 {
				t.Fatalf("advanced=%t calls=%d queued=%+v failed=%+v", advanced, calls, u.state.Jobs, u.state.FailedJobs)
			}
			for _, failed := range u.state.FailedJobs {
				if failed.Attempts != 1 || failed.Reason != tc.reason || !u.state.Completed[failed.InvocationID] || u.state.CompletedAt[failed.InvocationID].IsZero() {
					t.Fatalf("unexpected dead letter: %+v, want one completed attempt with reason %q", failed, tc.reason)
				}
			}
			if !u.state.Completed["first"] || !u.state.Completed["second"] {
				t.Fatalf("batch was not fully acknowledged: %+v", u.state.Completed)
			}
			if advanced := s.processDue(ctx, u, 0); advanced || calls != 1 {
				t.Fatalf("dropped batch ran again: advanced=%t calls=%d", advanced, calls)
			}
			if _, err := s.Read(ctx, "alice", "notes/coffee.md", 0, 0); !errors.Is(err, os.ErrNotExist) {
				t.Fatalf("failed batch wrote a note: %v", err)
			}
		})
	}
}

func TestExtractionRetriesTransientFailureOnce(t *testing.T) {
	for _, tc := range []struct {
		name      string
		firstErr  error
		firstText string
		dropped   string
	}{
		{name: "unavailable twice", firstErr: contracts.E(contracts.ErrUnavailable, "provider busy", nil), dropped: "model_error"},
		{name: "timeout twice", firstErr: context.DeadlineExceeded, dropped: "timeout"},
		{name: "valid response after JSON parse error", firstText: "invalid JSON"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			synctest.Test(t, func(t *testing.T) {
				calls := 0
				m := scriptedMemoryModel(func(req *model.LLMRequest) (string, error) {
					calls++
					if calls == 1 || tc.dropped != "" {
						return tc.firstText, tc.firstErr
					}
					return proposalJSON(t, proposal{
						Path: "notes/coffee.md", Content: coffeeNote, Sources: []Source{promptFromRequest(t, req).Events[0].Source},
					}), nil
				})
				s, _ := newFixture(t, m)
				u, source := queueEvidence(t, s, "coffee", "turn", "我喝咖啡不加糖")
				ctx := t.Context()
				if advanced := s.processDue(ctx, u, 0); advanced || calls != 1 || len(u.state.FailedJobs) != 0 || u.state.Completed["turn"] {
					t.Fatalf("first failure: advanced=%t calls=%d completed=%v failed=%+v", advanced, calls, u.state.Completed, u.state.FailedJobs)
				}
				j := u.state.Jobs["turn"]
				if j.Attempts != 1 || !j.NextAttempt.After(time.Now()) {
					t.Fatalf("first failure did not schedule a retry: %+v", j)
				}
				if advanced := s.processDue(ctx, u, 0); advanced || calls != 1 {
					t.Fatalf("retried before NextAttempt: advanced=%t calls=%d", advanced, calls)
				}
				time.Sleep(time.Until(j.NextAttempt))
				if advanced := s.processDue(ctx, u, 0); !advanced || calls != 2 || len(u.state.Jobs) != 0 || !u.state.Completed["turn"] {
					t.Fatalf("retry: advanced=%t calls=%d queued=%+v completed=%v", advanced, calls, u.state.Jobs, u.state.Completed)
				}
				notes, err := s.List(ctx, "alice")
				if err != nil {
					t.Fatal(err)
				}
				failed := u.state.FailedJobs
				if tc.dropped != "" {
					if len(failed) != 1 || failed[0].InvocationID != "turn" || failed[0].Attempts != 2 || failed[0].Reason != tc.dropped || len(notes) != 0 {
						t.Fatalf("second failure: failed=%+v notes=%+v", failed, notes)
					}
				} else if len(failed) != 0 || len(notes) != 1 || notes[0].Path != "notes/coffee.md" || !reflect.DeepEqual(notes[0].Sources, []Source{source}) {
					t.Fatalf("successful retry: failed=%+v notes=%+v", failed, notes)
				}
				time.Sleep(time.Hour)
				if advanced := s.processDue(ctx, u, 0); advanced || calls != 2 {
					t.Fatalf("ran a third attempt: advanced=%t calls=%d", advanced, calls)
				}
			})
		})
	}
}

func TestExtractionHalvesOversizedPromptBeforeModelCall(t *testing.T) {
	largeText := strings.Repeat("x", maxPromptBytes*3/4)
	var sources []Source
	m := scriptedMemoryModel(func(req *model.LLMRequest) (string, error) {
		prompt := promptFromRequest(t, req)
		if len(prompt.Events) != 1 || prompt.Events[0].Text != largeText || len(plainText(req.Contents[0])) > maxPromptBytes {
			t.Fatalf("model received an oversized or truncated batch: events=%d prompt bytes=%d", len(prompt.Events), len(plainText(req.Contents[0])))
		}
		sources = append(sources, prompt.Events[0].Source)
		return proposalJSON(t), nil
	})
	s, _ := newFixture(t, m)
	u, first := queueEvidence(t, s, "coffee", "first", largeText)
	_, second := queueEvidence(t, s, "travel", "second", largeText)
	ctx := t.Context()
	if advanced := s.processDue(ctx, u, 0); !advanced || !reflect.DeepEqual(sources, []Source{first}) || !u.state.Completed["first"] {
		t.Fatalf("first half: advanced=%t model sources=%+v completed=%+v", advanced, sources, u.state.Completed)
	}
	if j := u.state.Jobs["second"]; len(u.state.Jobs) != 1 || !j.Ready || j.Attempts != 0 || !j.NextAttempt.IsZero() {
		t.Fatalf("remaining job spent an attempt: %+v", u.state.Jobs)
	}
	if advanced := s.processDue(ctx, u, 0); !advanced || !reflect.DeepEqual(sources, []Source{first, second}) || !u.state.Completed["second"] || len(u.state.Jobs) != 0 || len(u.state.FailedJobs) != 0 {
		t.Fatalf("second half: advanced=%t model sources=%+v queued=%+v failed=%+v", advanced, sources, u.state.Jobs, u.state.FailedJobs)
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
	s, svc := newFixture(t, m)
	counted := &countingSessions{Service: s.cfg.Sessions}
	s.cfg.Sessions = counted
	s.cfg.SessionLookup = svc.Catalog
	ctx := t.Context()
	r := memoryRunner(t, s, &chatModel{call: "memory_write", args: map[string]any{
		"path": "notes/coffee.md", "content": coffeeNote, "expected_revision": "",
	}})
	for _, err := range r.Run(ctx, "alice", "chat", genai.NewContentFromText("记住我喝咖啡不加糖，另外项目在东京设有基地", genai.RoleUser), agent.RunConfig{}) {
		if err != nil {
			t.Fatal(err)
		}
	}
	if got := counted.reads.Load(); got != 1 {
		t.Fatalf("expected only Runner Get, got %d", got)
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

func TestWorkerExtractsIdleSessionWithUnrelatedActivity(t *testing.T) {
	for _, activity := range []string{"active", "recent"} {
		t.Run(activity, func(t *testing.T) {
			synctest.Test(t, func(t *testing.T) {
				m := &extractionModel{}
				s, _ := newFixture(t, m)
				defer func() { _ = s.Close() }()
				u, _ := queueEvidence(t, s, "busy", "busy-turn", "另一个会话的证据")
				_, source := queueEvidence(t, s, "idle", "idle-turn", "我喝咖啡不加糖")
				u.state.SessionLastActivity["idle"] = time.Now().Add(-2 * time.Minute)
				if activity == "active" {
					u.state.SessionLastActivity["busy"] = time.Now().Add(-2 * time.Minute)
					u.active["running"] = "busy"
				}
				s.Start(t.Context())
				synctest.Wait()
				if len(m.requests) != 1 || !u.state.Completed["idle-turn"] || len(u.state.Jobs) != 1 || !u.state.Jobs["busy-turn"].Ready {
					t.Fatalf("idle turn did not complete on its own: calls=%d jobs=%+v", len(m.requests), u.state.Jobs)
				}
				if events := promptFromRequest(t, m.requests[0]).Events; len(events) != 1 || events[0].Source != source {
					t.Fatalf("unexpected evidence: %+v", events)
				}
			})
		})
	}
}

func TestExtractionCommitChecksBatchActivityAndGeneration(t *testing.T) {
	for _, action := range []string{"other turn", "same turn", "same session active", "other session write"} {
		t.Run(action, func(t *testing.T) {
			m := &extractionModel{entered: make(chan struct{}, 1), release: make(chan struct{})}
			s, _ := newFixture(t, m)
			var logs bytes.Buffer
			s.cfg.Logger = slog.New(slog.NewTextHandler(&logs, nil))
			u, source := queueEvidence(t, s, "first", "extracting", "我喝咖啡不加糖")
			u.state.SessionLastActivity["first"] = time.Now().Add(-2 * time.Minute)
			ctx, cancel := context.WithCancel(t.Context())
			done := make(chan struct{})
			var advanced bool
			go func() {
				defer close(done)
				advanced = s.processDue(ctx, u, s.IdleAfter())
			}()
			defer func() {
				cancel()
				<-done
			}()
			select {
			case <-m.entered:
			case <-time.After(5 * time.Second):
				t.Fatal("extraction did not reach the model")
			}
			sid := "other"
			if action == "same turn" {
				sid = "first"
			}
			if action == "same session active" {
				u.mu.Lock()
				u.active["running"] = "first"
				u.mu.Unlock()
			} else {
				chat := &chatModel{}
				if action == "other session write" {
					chat.call = "memory_write"
					chat.args = map[string]any{"path": "notes/tokyo.md", "content": tokyoNote, "expected_revision": ""}
				}
				r := memoryRunner(t, s, chat)
				for _, err := range r.Run(ctx, "alice", sid, genai.NewContentFromText("项目在东京设有基地", genai.RoleUser), agent.RunConfig{}) {
					if err != nil {
						t.Fatal(err)
					}
				}
			}
			u.mu.Lock()
			before := u.cloneState()
			u.mu.Unlock()
			close(m.release)
			<-done
			if action == "other turn" {
				if !advanced || !u.state.Completed["extracting"] || len(u.state.Jobs) != 1 || before.SessionLastActivity[sid].IsZero() ||
					!u.state.SessionLastActivity[sid].Equal(before.SessionLastActivity[sid]) || !u.state.LastActivity.Equal(before.LastActivity) {
					t.Fatalf("unrelated activity interfered with commit: %+v\n%s", u.state, &logs)
				}
				for id, j := range u.state.Jobs {
					if j.SessionID != sid || !j.Ready || j != before.Jobs[id] {
						t.Fatalf("unrelated queued job changed: %+v", j)
					}
				}
				notes, err := s.List(ctx, "alice")
				if err != nil || len(notes) != 1 || !reflect.DeepEqual(notes[0].Sources, []Source{source}) {
					t.Fatalf("expected a note from the first session: %+v %v", notes, err)
				}
				return
			}
			if advanced || u.state.Jobs["extracting"] != before.Jobs["extracting"] || !strings.Contains(logs.String(), "status=conflict reason=concurrent_activity") {
				t.Fatalf("expected an unchanged queue and a concurrency conflict: %+v\n%s", u.state.Jobs, &logs)
			}
			if _, err := s.Read(ctx, "alice", "notes/coffee.md", 0, 0); !errors.Is(err, os.ErrNotExist) {
				t.Fatalf("extraction wrote a note despite the conflict: %v", err)
			}
		})
	}
}

func TestWorkerWakesAfterCompletingBatchWithConcurrentEnqueue(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		m := &extractionModel{entered: make(chan struct{}, 2), release: make(chan struct{})}
		s, _ := newFixture(t, m)
		defer func() { _ = s.Close() }()
		u, _ := queueEvidence(t, s, "first", "first-turn", "我喝咖啡不加糖")
		queueEvidence(t, s, "following", "following-turn", "我喝茶不加糖")
		for _, id := range []string{"first", "following"} {
			u.state.SessionLastActivity[id] = time.Now().Add(-2 * time.Minute)
		}
		// A final-attempt job runs alone, leaving another idle job for the next batch.
		first := u.state.Jobs["first-turn"]
		first.CreatedAt = first.CreatedAt.Add(-time.Minute)
		first.Attempts = maxExtractionAttempts - 1
		u.state.Jobs[first.InvocationID] = first
		s.Start(t.Context())
		synctest.Wait()
		if len(m.requests) != 1 {
			t.Fatal("first extraction did not reach the model")
		}
		queueEvidence(t, s, "recent", "recent-turn", "刚结束的会话")
		s.notify()
		synctest.Wait()
		close(m.release)
		synctest.Wait()
		if len(m.requests) != 2 || !u.state.Completed["following-turn"] || len(u.state.Jobs) != 1 || !u.state.Jobs["recent-turn"].Ready {
			t.Fatalf("next idle batch did not run before the next poll: calls=%d jobs=%+v", len(m.requests), u.state.Jobs)
		}
	})
}

type countingSessions struct {
	session.Service
	reads atomic.Int64
}

func (s *countingSessions) Get(ctx context.Context, req *session.GetRequest) (*session.GetResponse, error) {
	s.reads.Add(1)
	return s.Service.Get(ctx, req)
}

func TestWorkerTrivialDeferralWaitsForEligibleSession(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		m := &extractionModel{}
		s, _ := newFixture(t, m)
		defer func() { _ = s.Close() }()
		u, _ := queueEvidence(t, s, "small", "small-turn", "好的")
		queueEvidence(t, s, "empty", "empty-turn", "   ")
		queueEvidence(t, s, "busy", "busy-turn", "我喝咖啡不加糖")
		for _, id := range []string{"small", "empty", "busy"} {
			u.state.SessionLastActivity[id] = time.Now().Add(-2 * time.Minute)
		}
		u.active["running"] = "busy"
		sessions := &countingSessions{Service: s.cfg.Sessions}
		s.cfg.Sessions = sessions
		s.Start(t.Context())
		synctest.Wait()
		if reads := sessions.reads.Load(); reads != 2 || len(u.trivialBatchIDs) != 2 || u.trivialDeferredUntil.IsZero() {
			t.Fatalf("expected a single evaluation of the deferred batch, got %d reads, batch=%v", reads, u.trivialBatchIDs)
		}
		time.Sleep(15 * time.Second)
		synctest.Wait()
		if reads := sessions.reads.Load(); reads != 2 || len(m.requests) != 0 {
			t.Fatalf("deferred batch was reevaluated during unrelated activity: %d reads, %d model calls", reads, len(m.requests))
		}
		u.mu.Lock()
		delete(u.active, "running")
		u.state.LastActivity = time.Now().UTC()
		u.state.SessionLastActivity["busy"] = u.state.LastActivity
		u.mu.Unlock()
		s.notify()
		synctest.Wait()
		if reads := sessions.reads.Load(); reads != 2 {
			t.Fatalf("recent activity in another session reevaluated the deferred batch: %d reads", reads)
		}
		time.Sleep(s.IdleAfter() + time.Second)
		synctest.Wait()
		if len(m.requests) != 1 || len(u.state.Jobs) != 0 || len(u.trivialBatchIDs) != 0 || !u.trivialDeferredUntil.IsZero() {
			t.Fatalf("eligible turns did not join the same batch: calls=%d jobs=%+v", len(m.requests), u.state.Jobs)
		}
		if events := promptFromRequest(t, m.requests[0]).Events; len(events) != 2 || events[0].SessionID == events[1].SessionID {
			t.Fatalf("unexpected batched evidence: %+v", events)
		}
	})
}

func TestMemoryIdleDelayHotUpdateWakesWorker(t *testing.T) {
	m := &extractionModel{entered: make(chan struct{}, 1), release: make(chan struct{})}
	s, _ := newFixture(t, m)
	defer close(m.release)
	u, _ := queueEvidence(t, s, "experiment", "turn", "我喝咖啡不加糖")
	u.state.SessionLastActivity["experiment"] = time.Now().Add(-30 * time.Second)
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
		{contracts.E(contracts.ErrRateLimited, "private marker", nil), "rate_limited"},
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
