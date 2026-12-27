package api

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"sync/atomic"
	"testing"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
	rt "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/adk/v2/tuka/compactionbridge/continuation"
)

func TestResponsesEmptyContinuation(t *testing.T) {
	for _, tc := range []struct {
		name  string
		side  bool
		empty int
	}{
		{"main", false, 1},
		{"side", true, 2},
		{"main-exhausted", false, 3},
		{"side-exhausted", true, 3},
	} {
		t.Run(tc.name, func(t *testing.T) {
			ctx := t.Context()
			var calls, tools atomic.Int32
			inputs := make(chan json.RawMessage, 4)
			gateway := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				n := int(calls.Add(1))
				var req struct{ Input json.RawMessage }
				if n > cap(inputs) || json.NewDecoder(r.Body).Decode(&req) != nil {
					t.Errorf("unexpected model request %d", n)
					http.Error(w, "unexpected request", 400)
					return
				}
				inputs <- req.Input
				output := `[{"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"最终结果"}]}]`
				switch {
				case n == 1:
					output = `[{"id":"m","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"正在验证"}]},{"type":"function_call","id":"f","call_id":"c","name":"check","arguments":"{}","status":"completed"}]`
				case n == 2:
					output = `[]`
				case n <= tc.empty+1:
					output = `[{"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":""}]}]`
				}
				w.Header().Set("Content-Type", "text/event-stream")
				fmt.Fprintf(w, `data: {"type":"response.completed","response":{"id":"r%d","status":"completed","output":%s,"usage":{"input_tokens":50068,"output_tokens":7,"total_tokens":50075}}}`+"\n\n", n, output)
			}))
			defer gateway.Close()
			profile := openairesponses.ThirdPartyResponsesProfile("responses-0123456789abcdef0123456789abcdef")
			backend, err := openairesponses.New(openairesponses.Config{
				Profile: &profile, BaseURL: gateway.URL, Model: "test", HTTPClient: gateway.Client(),
				APIKey: func(context.Context) (string, error) { return "fixture", nil },
			})
			if err != nil {
				t.Fatal(err)
			}
			check, err := functiontool.New(functiontool.Config{Name: "check", Description: "check"}, func(agent.Context, struct{}) (map[string]any, error) {
				tools.Add(1)
				return map[string]any{"exit_code": 1, "timed_out": false}, nil
			})
			if err != nil {
				t.Fatal(err)
			}
			b := &adkbridge.Bridge{Role: "main", Backend: backend, DefaultModel: "test", Thinking: tukamodel.ThinkingRequest{PreserveItems: true}}
			root, err := agentapp.New(agentapp.Config{Model: b, ModelContinuation: true, Tools: []tool.Tool{check}})
			if err != nil {
				t.Fatal(err)
			}
			db, err := rt.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "chat.db"))
			if err != nil {
				t.Fatal(err)
			}
			defer db.Close()
			c := sessionrun.New(db.DB(), db.ReadDB(), "")
			s := serverWithAgent(t, root, db.Sessions, func(cfg *Config) { cfg.SessionRuns = c; cfg.EnableSessionRuns = true })
			in := RunInput{Message: "验证"}
			if tc.side {
				if _, err := db.Sessions.Create(ctx, &session.CreateRequest{AppName: "tuka", UserID: "owner", SessionID: "parent"}); err != nil {
					t.Fatal(err)
				}
				fork, err := rt.ForkSession(ctx, db.Sessions, "tuka", "owner", "parent", "child", "", s.defaultModel())
				if err != nil {
					t.Fatal(err)
				}
				in.SessionID = fork.SessionID
			}
			key := fixtureSubmission(t, s, "owner", "turn", in)
			attempt := fixtureExecute(t, s, key)
			st, err := c.Stream(ctx, key, attempt.ID)
			want, finals := "completed", 1
			if tc.empty == 3 {
				want, finals = "error", 0
			}
			if err != nil || st.Outcome != want || int(calls.Load()) != 1+tc.empty+finals || tools.Load() != 1 {
				t.Fatalf("outcome=%s calls=%d tools=%d err=%v", st.Outcome, calls.Load(), tools.Load(), err)
			}
			<-inputs // initial user request
			afterTool := <-inputs
			if bytes.Count(afterTool, []byte("function_call_output")) != 1 || !bytes.Contains(afterTool, []byte("exit_code")) {
				t.Fatal("missing or duplicated tool result")
			}
			for len(inputs) > 0 {
				if !bytes.Equal(afterTool, <-inputs) {
					t.Fatal("empty response changed the retry input")
				}
			}
			saved, err := db.Sessions.Get(ctx, &session.GetRequest{AppName: key.App, UserID: key.User, SessionID: key.Session})
			if err != nil {
				t.Fatal(err)
			}
			var users, pending, answers int
			for e := range saved.Session.Events().All() {
				switch {
				case e.Author == "user":
					users++
				case continuation.Pending(e):
					pending++
					if e.UsageMetadata == nil || e.UsageMetadata.CandidatesTokenCount != 7 || continuation.IsFinalResponse(e) {
						t.Fatal("lost usage or premature final answer")
					}
				case e.Content != nil && continuation.IsFinalResponse(e) && finalAnswerText(e.Content) == "最终结果":
					answers++
				}
			}
			if users != 1 || pending != tc.empty || answers != finals {
				t.Fatalf("users=%d pending=%d answers=%d", users, pending, answers)
			}
		})
	}
}
