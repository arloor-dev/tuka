package api

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/contracts"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/model/contextusage"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
	rt "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"google.golang.org/adk/v2/tuka/compactionbridge/continuation"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

func TestDoubaoSearchContinuation(t *testing.T) {
	// 超过历史来源的 16 KiB 限制，且同一网址有不同摘要，不能截断、去重丢失或写入历史。
	var refs []map[string]string
	for i := range 8 {
		refs = append(refs, map[string]string{
			"type": "url_citation", "url": fmt.Sprintf("https://example.org/%d", i%7),
			"title": "来源", "summary": strings.Repeat("长摘要", 900) + fmt.Sprintf("末尾%d\n<&>", i),
		})
	}
	annotations, _ := json.Marshal(refs)
	for _, tc := range []struct {
		name     string
		stream   bool
		failures int
		tool     bool
	}{
		{"normal", true, 0, false},
		{"http-success", true, 1, false},
		{"queued-success", true, 2, false},
		{"queued-search-then-empty", true, 2, false},
		{"queued-error", true, 3, false},
		{"http-error", true, 3, false},
		{"stream", true, 1, false},
		{"no-progress", true, 1, false},
		{"budget", false, 1, false},
		{"limit", true, 1, false},
		{"cancel", true, 1, false},
		{"tool", false, 1, true},
		{"twice", true, 2, false},
		{"exhausted", false, 3, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			type wire struct {
				Input  []json.RawMessage `json:"input"`
				Tools  json.RawMessage   `json:"tools"`
				Key    string            `json:"prompt_cache_key"`
				Choice string            `json:"tool_choice"`
			}
			var calls atomic.Int32
			requests := make(chan wire, 5)
			srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				n := int(calls.Add(1))
				var in wire
				if err := json.NewDecoder(r.Body).Decode(&in); err != nil || n > 5 {
					t.Errorf("unexpected request %d: %v", n, err)
					http.Error(w, "invalid request", 400)
					return
				}
				requests <- in
				w.Header().Set("Content-Type", "text/event-stream")
				output := `[{"id":"answer","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"正文","annotations":[{"type":"url_citation","url":"https://example.org/0","start_index":0,"end_index":2}]}]}]`
				if tc.name == "queued-search-then-empty" && n == 2 {
					output = `[]`
				} else if n <= tc.failures {
					if tc.name != "no-progress" {
						fmt.Fprintf(w, "data: {\"type\":\"response.web_search_call.completed\",\"output_index\":1,\"item_id\":\"ws%d\"}\n\n", n)
					}
					output = fmt.Sprintf(`[
						{"type":"message","role":"assistant","id":"m%d","status":"completed","content":[{"type":"output_text","text":"进度"}]},
						{"type":"web_search_call","id":"ws%d","status":"completed","action":{"type":"search","query":"模型"}},
						{"type":"message","role":"assistant","id":"end%d","status":"completed","content":[{"type":"output_text","text":"","annotations":%s}]}
					]`, n, n, n, annotations)
					if tc.name == "no-progress" {
						output = output[strings.Index(output, `{"type":"web_search_call"`):]
						output = "[" + output
					}
				} else if tc.tool && n == tc.failures+1 {
					output = `[{"type":"function_call","id":"fn","call_id":"call1","status":"completed","name":"web_fetch","arguments":"{}"}]`
				}
				fmt.Fprintf(w, "data: "+`{"type":"response.completed","response":{"id":"resp%d","status":"completed","error":null,"incomplete_details":null,"output":%s,"usage":{"input_tokens":100,"output_tokens":7,"total_tokens":107,"input_tokens_details":{"cached_tokens":80}}}}`+"\n\n", n, strings.ReplaceAll(output, "\n", ""))
			}))
			defer srv.Close()
			var logs bytes.Buffer
			logger := slog.New(slog.NewTextHandler(&logs, nil))
			profile := openairesponses.ThirdPartyResponsesProfile("responses-0123456789abcdef0123456789abcdef")
			backend, err := openairesponses.New(openairesponses.Config{
				Logger: logger, Profile: &profile, BaseURL: srv.URL, CatalogURL: srv.URL + "/catalog", Model: "test",
				APIKey: func(context.Context) (string, error) { return "fixture", nil }, HTTPClient: srv.Client(),
			})
			if err != nil {
				t.Fatal(err)
			}
			var tools tukamodel.CatalogTools
			if err := json.Unmarshal([]byte(`[{"type":"web_search","sources":["doubao"]}]`), &tools); err != nil {
				t.Fatal(err)
			}
			b := &adkbridge.Bridge{
				Logger: logger, ContextEstimator: &contextusage.Estimator{},
				OnCacheAnomaly: func(a adkbridge.PromptCacheAnomaly) { t.Errorf("cache anomaly: %v", a.Code) },
				Role:           "main", Backend: backend, DefaultModel: "test", HostedTools: tools,
				Thinking: tukamodel.ThinkingRequest{PreserveItems: true},
			}
			ctx, cancel := context.WithCancel(t.Context())
			defer cancel()
			if tc.name == "budget" {
				ctx = b.WithTurnBudget(ctx, adkbridge.TurnBudget{Limits: tukamodel.TokenLimits{Input: 4096}})
			}
			var toolCalls, afterAgent int
			fetch, err := functiontool.New(functiontool.Config{Name: "web_fetch", Description: "test fetch"}, func(agent.Context, struct{}) (map[string]any, error) {
				toolCalls++
				return map[string]any{"ok": true}, nil
			})
			if err != nil {
				t.Fatal(err)
			}
			root, err := agentapp.New(agentapp.Config{
				Model: b, ModelContinuation: true, Instruction: "stable system", Tools: []tool.Tool{fetch},
				AfterAgentCallbacks: []agent.AfterAgentCallback{func(agent.Context) (*genai.Content, error) { afterAgent++; return nil, nil }},
			})
			if err != nil {
				t.Fatal(err)
			}
			var sessions session.Service = session.InMemoryService()
			if strings.HasPrefix(tc.name, "queued-") {
				ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
				defer cancel()
				db, e := rt.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "v1.db"))
				if e != nil {
					t.Fatal(e)
				}
				defer db.Close()
				c := sessionrun.New(db.DB(), db.ReadDB(), "")
				s := serverWithAgent(t, root, db.Sessions, func(cfg *Config) { cfg.SessionRuns = c; cfg.EnableSessionRuns = true })
				key := fixtureSubmission(t, s, "owner", "turn", RunInput{Message: "搜索"})
				a := fixtureExecute(t, s, key)
				st, e := c.Stream(ctx, key, a.ID)
				want := "completed"
				if tc.failures == 3 {
					want = "error"
				}
				if e != nil || st.Outcome != want || st.Event == "" || calls.Load() != 3 {
					t.Fatal(e, st, calls.Load())
				}
				if tc.name == "queued-search-then-empty" {
					<-requests
					search, retry := <-requests, <-requests
					if !reflect.DeepEqual(search.Input, retry.Input) {
						t.Fatal("empty retry lost transient search material")
					}
				}
				var count int
				if e = db.DB().QueryRow(`SELECT count(*) FROM tuka_run_attempts`).Scan(&count); e != nil || count != 1 {
					t.Fatal(e, count)
				}
				return
			}
			if strings.HasPrefix(tc.name, "http-") {
				server := serverWithAgent(t, root, sessions)
				req := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(`{"message":"搜索"}`))
				setTestIdentity(req, "test-user")
				rec := httptest.NewRecorder()
				server.ServeHTTP(rec, req)
				events := parseSSE(t, rec.Body.Bytes())
				var terminals []string
				for _, e := range events {
					if e.Name == "error" || e.Name == "done" {
						terminals = append(terminals, e.Name)
					}
				}
				want := "done"
				if tc.failures == 3 {
					want = "error"
				}
				if len(terminals) != 1 || terminals[0] != want || len(events) == 0 || events[len(events)-1].Name != want || int(calls.Load()) != min(tc.failures+1, 3) {
					t.Fatalf("terminals=%v calls=%d status=%d", terminals, calls.Load(), rec.Code)
				}
				body := rec.Body.String()
				if strings.Contains(body, "长摘要") || !strings.Contains(body, "进度") || !strings.Contains(body, "web_search") || strings.Contains(body, "正文") != (want == "done") {
					t.Fatal("invalid client stream")
				}
				return
			}
			path := filepath.Join(t.TempDir(), "chat.db")
			var db rt.Services
			if tc.name == "exhausted" || tc.tool {
				db, err = rt.NewPersistentServices(ctx, path)
				if err != nil {
					t.Fatal(err)
				}
				defer func() { db.Close() }()
				sessions = db.Sessions
			}
			cfg := runner.Config{Agent: root, AppName: "test", SessionService: sessions, AutoCreateSession: true}
			r, err := runner.New(cfg)
			if err != nil {
				t.Fatal(err)
			}
			run := agent.RunConfig{MaxLLMCalls: 5}
			if tc.stream {
				run.StreamingMode = agent.StreamingModeSSE
			}
			if tc.name == "limit" {
				run.MaxLLMCalls = 1
			}
			var yieldedUsers, users, pending, finals, steps int
			var inv string
			var runErr error
			proj := newProjector()
			check := func(e *session.Event) {
				raw, err := json.Marshal(e)
				if err != nil {
					t.Fatal(err)
				}
				view, err := json.Marshal(proj.project(e))
				if err != nil {
					t.Fatal(err)
				}
				if bytes.Contains(raw, []byte("长摘要")) || bytes.Contains(view, []byte("长摘要")) || bytes.Contains(view, []byte("model_continuation")) {
					t.Fatal("leaked transient data")
				}
				if e.Content != nil {
					for _, p := range e.Content.Parts {
						if bytes.Contains(p.ThoughtSignature, []byte("长摘要")) {
							t.Fatal("summary in signature")
						}
					}
				}
			}
			for e, err := range r.Run(ctx, "user", "session", genai.NewContentFromText("搜索", genai.RoleUser), run, runner.WithYieldUserMessage()) {
				if err != nil {
					runErr = err
					break
				}
				check(e)
				if inv == "" {
					inv = e.InvocationID
				}
				if e.InvocationID != inv || inv == "" {
					t.Fatal("changed invocation")
				}
				if e.Author == "user" {
					yieldedUsers++
					continue
				}
				if e.Partial {
					continue
				}
				if e.UsageMetadata != nil {
					steps++
					if e.UsageMetadata.TotalTokenCount != 107 || e.UsageMetadata.CachedContentTokenCount != 80 || e.CustomMetadata[contracts.ResponseIDMetadataKey] != fmt.Sprintf("resp%d", steps) {
						t.Fatal("merged or missing model step")
					}
				}
				if continuation.Pending(e) {
					pending++
					if continuation.IsFinalResponse(e) || len(adkbridge.StoredSearchSources(e.Content)) != 7 {
						t.Fatal("premature answer or missing sources")
					}
					if tc.name == "cancel" {
						cancel()
					}
				} else if continuation.IsFinalResponse(e) {
					finals++
					if finalAnswerText(e.Content) != "正文" {
						t.Fatal("wrong final answer")
					}
				}
			}
			history, err := sessions.Get(t.Context(), &session.GetRequest{AppName: "test", UserID: "user", SessionID: "session"})
			if err != nil {
				t.Fatal(err)
			}
			for e := range history.Session.Events().All() {
				if e.Author == "user" {
					users++
					if e.InvocationID != inv {
						t.Fatal("user invocation changed")
					}
				}
			}
			count := int(calls.Load())
			if yieldedUsers != 1 || users != 1 || count != steps || pending != tc.failures || strings.Contains(logs.String(), "长摘要") {
				t.Fatalf("users=%d calls=%d steps=%d pending=%d err=%v", users, count, steps, pending, runErr)
			}
			switch tc.name {
			case "limit", "budget", "cancel":
				if count != 1 || finals != 0 || !(errors.Is(runErr, agent.ErrLLMCallsLimitExceeded) && tc.name == "limit" || errors.Is(runErr, context.Canceled) && tc.name == "cancel" || contracts.CodeOf(runErr) == contracts.ErrBudgetExceeded && tc.name == "budget") {
					t.Fatalf("unexpected stop %v", runErr)
				}
				return
			case "exhausted":
				if count != 3 || finals != 0 || contracts.CodeOf(runErr) != contracts.ErrProviderProtocol {
					t.Fatalf("unbounded search or false success: %v", runErr)
				}
			default:
				if runErr != nil || finals != 1 || afterAgent != 1 || count != tc.failures+1+toolCalls || (tc.tool && toolCalls != 1) || (!tc.tool && toolCalls != 0) {
					t.Fatalf("calls=%d tools=%d finals=%d after=%d err=%v", count, toolCalls, finals, afterAgent, runErr)
				}
			}
			if db.DB() != nil {
				if err := db.Close(); err != nil {
					t.Fatal(err)
				}
				raw, err := os.ReadFile(path)
				if err != nil || bytes.Contains(raw, []byte("长摘要")) {
					t.Fatal("invalid database or leaked summary")
				}
				db, err = rt.NewPersistentServices(ctx, path)
				if err != nil {
					t.Fatal(err)
				}
				cfg.SessionService = db.Sessions
				saved, err := db.Sessions.Get(ctx, &session.GetRequest{AppName: "test", UserID: "user", SessionID: "session"})
				if err != nil {
					t.Fatal(err)
				}
				n := 0
				for e := range saved.Session.Events().All() {
					check(e)
					if continuation.Pending(e) {
						n++
					}
				}
				if n != pending {
					t.Fatal("lost continuation marker on reload")
				}
				r, err = runner.New(cfg)
				if err != nil {
					t.Fatal(err)
				}
			}
			for _, err := range r.Run(ctx, "user", "session", genai.NewContentFromText("下一问", genai.RoleUser), run) {
				if err != nil {
					t.Fatal(err)
				}
			}
			if int(calls.Load()) != count+1 {
				t.Fatal("unexpected retry after follow-up")
			}
			first := <-requests
			if first.Key == "" || len(first.Input) < 2 || !bytes.Contains(first.Tools, []byte("web_fetch")) || !bytes.Contains(first.Tools, []byte("doubao")) {
				t.Fatal("bad baseline request")
			}
			for i := 1; i <= count; i++ {
				next := <-requests
				if next.Key != first.Key || next.Choice != "" || !bytes.Equal(next.Tools, first.Tools) || len(next.Input) < len(first.Input) || !reflect.DeepEqual(next.Input[:len(first.Input)], first.Input) {
					t.Fatalf("unstable request prefix %d", i)
				}
				data, _ := json.Marshal(next.Input)
				if i > tc.failures || i == count {
					if bytes.Contains(data, []byte("长摘要")) || bytes.Contains(data, []byte(compactionbridge.ContinuationPrompt)) {
						t.Fatal("temporary context persisted")
					}
					if bytes.Count(data, []byte("web_search_call")) != tc.failures {
						t.Fatal("lost search history")
					}
					continue
				}
				if bytes.Count(data, []byte(compactionbridge.ContinuationPrompt)) != 1 || bytes.Count(data, []byte("末尾")) != len(refs) || bytes.Count(data, []byte("web_search_call")) != i {
					t.Fatalf("incorrect replay at %d: sources=%d, search=%d", i, bytes.Count(data, []byte("末尾")), bytes.Count(data, []byte("web_search_call")))
				}
				var msg struct{ Content []struct{ Text string } }
				if json.Unmarshal(next.Input[len(next.Input)-2], &msg) != nil || len(msg.Content) != 1 {
					t.Fatal("missing sources")
				}
				_, raw, ok := strings.Cut(msg.Content[0].Text, "verify details): ")
				var got []struct{ URL, Summary string }
				if !ok || json.Unmarshal([]byte(raw), &got) != nil || len(got) != len(refs) {
					t.Fatal("invalid source note")
				}
				for j, ref := range refs {
					if got[j].URL != ref["url"] || got[j].Summary != ref["summary"] {
						t.Fatalf("truncated source %d", j)
					}
				}
			}
		})
	}
}
