package api

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"iter"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/hitl"
	rt "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/tools"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

func TestQuestionRecoveryIncompleteBatchAndHistoryMutations(t *testing.T) {
	ctx := t.Context()
	sv, err := rt.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "lifecycle.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer sv.Close()
	b := hitl.NewBroker()
	b.Store = hitl.NewStore(sv.DB(), sv.ReadDB(), "app", sv.Sessions)
	s, err := NewServer(Config{AppName: "app", Sessions: sv.Sessions, Questions: b, InternalAPIKey: testInternalAPIKey})
	if err != nil {
		t.Fatal(err)
	}
	created, err := sv.Sessions.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "owner", SessionID: "s"})
	if err != nil {
		t.Fatal(err)
	}
	sess := created.Session
	e := session.NewEvent(ctx, "turn")
	e.Author = "user"
	e.Content = genai.NewContentFromText("work", genai.RoleUser)
	if err = sv.Sessions.AppendEvent(ctx, sess, e); err != nil {
		t.Fatal(err)
	}
	ask := session.NewEvent(ctx, "turn")
	ask.Author = "agent"
	ask.Content = &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{ID: "q", Name: "ask_user"}}, {FunctionCall: &genai.FunctionCall{ID: "op", Name: "outbound_job"}}}}
	if err = sv.Sessions.AppendEvent(ctx, sess, ask); err != nil {
		t.Fatal(err)
	}
	origin := hitl.Origin{Channel: "feishu", Account: "a", Peer: "sender", Chat: "chat", Thread: "thread"}
	q := hitl.PendingQuestion{UserID: "owner", SessionID: "s", CallID: "q", InvocationID: "turn", Questions: []hitl.QuestionItem{{ID: "q1", Question: "Which?"}}}
	r, err := b.Store.Create(ctx, q, origin, ask.ID, true)
	if err != nil {
		t.Fatal(err)
	}
	if _, err = b.Store.Create(ctx, q, origin, ask.ID, true); !errors.Is(err, hitl.ErrAlreadyPending) {
		t.Fatal("two open questions", err)
	}
	if _, err = b.Store.Lookup(ctx, "other", "s", r.RequestID); !errors.Is(err, sql.ErrNoRows) {
		t.Fatal("cross-owner question visible")
	}
	wrong := origin
	wrong.Thread = "other"
	if _, _, err = b.AnswerMessage(ctx, "owner", "s", "choice", "feishu:a", "msg", wrong); !errors.Is(err, hitl.ErrInvalidAnswer) {
		t.Fatal("cross-thread answer accepted")
	}
	if _, _, err = b.AnswerMessage(ctx, "owner", "s", "跳过", "feishu:a", "msg", origin); err != nil {
		t.Fatal(err)
	}
	r, err = b.Store.Lookup(ctx, "owner", "s", r.RequestID)
	if err != nil || r.Resolution.Status != hitl.StatusDismissed {
		t.Fatal("lost dismissal", err)
	}
	if ok, e := b.Store.SeenMessage(ctx, "feishu:a", "msg"); !ok || e != nil {
		t.Fatal("missing transport receipt")
	}
	if _, err = s.continueQuestion(ctx, r); err != nil {
		t.Fatal(err)
	}
	r, err = b.Store.Lookup(ctx, "owner", "s", r.RequestID)
	if err != nil || r.Phase != hitl.NeedsReview || !strings.Contains(r.Reason, "outbound_job") {
		t.Fatal("incomplete batch not flagged", r.Phase, r.Reason, err)
	}
	if _, err = rt.ForkSession(ctx, sv.Sessions, "app", "owner", "s", "child", "side", "fixture"); err != nil {
		t.Fatal(err)
	}
	if rows, e := b.Store.Records(ctx, "owner", "child"); e != nil || len(rows) != 0 {
		t.Fatal("fork inherited parent question")
	}
	manual := session.NewEvent(ctx, "new")
	manual.Author = "user"
	manual.Content = genai.NewContentFromText("verified, continue", genai.RoleUser)
	if err = sv.Sessions.AppendEvent(ctx, sess, manual); err != nil {
		t.Fatal(err)
	}
	r, err = b.Store.Lookup(ctx, "owner", "s", r.RequestID)
	if r.Phase != hitl.Closed || err != nil {
		t.Fatal("stale review banner", r.Phase, err)
	}
	rollback := sv.Sessions.(interface {
		Rollback(context.Context, string, string, string, string, string) error
	})
	if err = rollback.Rollback(ctx, "app", "owner", "s", e.ID, "fixture"); err != nil {
		t.Fatal(err)
	}
	if _, err = b.Store.Lookup(ctx, "owner", "s", r.RequestID); !errors.Is(err, sql.ErrNoRows) {
		t.Fatal("rolled back receipt survived", err)
	}
	if seen, e := b.Store.SeenMessage(ctx, "feishu:a", "msg"); seen || e != nil {
		t.Fatal("orphan message receipt")
	}
}

type failAfterAnswerModel struct {
	err error
}

func (*failAfterAnswerModel) Name() string                     { return "fail-after-answer" }
func (*failAfterAnswerModel) Capabilities() model.Capabilities { return model.Capabilities{} }
func (m *failAfterAnswerModel) GenerateContent(_ context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		for _, c := range req.Contents {
			for _, p := range c.Parts {
				if fr := p.FunctionResponse; fr != nil && fr.Name == "ask_user" && fr.Response["status"] == hitl.StatusAnswered {
					yield(nil, m.err)
					return
				}
			}
		}
		yield(&model.LLMResponse{
			Content: &genai.Content{
				Role: genai.RoleModel,
				Parts: []*genai.Part{{
					FunctionCall: &genai.FunctionCall{
						ID:   "call-ask-1",
						Name: "ask_user",
						Args: map[string]any{
							"questions": []any{map[string]any{"id": "q1", "question": "Which option?"}},
						},
					},
				}},
			},
			TurnComplete: true,
		}, nil)
	}
}

func TestQuestionResumePropagatesRunErrorAfterDelivery(t *testing.T) {
	ctx := t.Context()
	sv, err := rt.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "resume-error.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer sv.Close()

	b := hitl.NewBroker()
	b.Store = hitl.NewStore(sv.DB(), sv.ReadDB(), "fixture", sv.Sessions)
	askTool, err := tools.NewAskUserTool(b)
	if err != nil {
		t.Fatal(err)
	}
	wantMsg := "已达到 ChatGPT 订阅共享用量上限，请前往 ChatGPT 设置（chatgpt.com/settings/usage）查看或调整每周限额"
	llm := &failAfterAnswerModel{
		err: &contracts.Error{
			Code:      contracts.ErrRateLimited,
			Message:   wantMsg,
			Retryable: false,
			Details:   map[string]any{contracts.ErrorDetailUserMessage: wantMsg},
		},
	}
	ag, err := agentapp.New(agentapp.Config{Model: llm, Tools: []tool.Tool{askTool}})
	if err != nil {
		t.Fatal(err)
	}
	rr, err := runner.New(runner.Config{AppName: "fixture", Agent: ag, SessionService: sv.Sessions, AutoCreateSession: true})
	if err != nil {
		t.Fatal(err)
	}
	hub := NewEventHub()
	subID, sub := hub.subscribeWithScope(ScopeLocalAdmin, "local")
	defer hub.unsubscribe(subID)

	srv, err := NewServer(Config{
		AppName:        "fixture",
		Sessions:       sv.Sessions,
		Runner:         rr,
		InternalAPIKey: testInternalAPIKey,
		Questions:      b,
		Events:         hub,
		WorkspaceDir:   t.TempDir(),
	})
	if err != nil {
		t.Fatal(err)
	}
	serve := func(method, url, body string) *httptest.ResponseRecorder {
		req := httptest.NewRequest(method, url, strings.NewReader(body))
		setTestIdentity(req, "local")
		out := httptest.NewRecorder()
		srv.ServeHTTP(out, req)
		return out
	}

	out := serve(http.MethodPost, "/api/chat/run_sse", `{"message":"start"}`)
	if !strings.Contains(out.Body.String(), `"status":"waiting_for_user"`) {
		t.Fatalf("first run = %s", out.Body.String())
	}
	qs := b.PendingForUser("local")
	if len(qs) != 1 {
		t.Fatalf("expected 1 pending question, got %d", len(qs))
	}
	sid, reqID := qs[0].SessionID, qs[0].RequestID
	out = serve(http.MethodPost, "/api/chat/sessions/"+sid+"/questions/"+reqID+"/answer", `{"answers":[{"questionId":"q1","customText":"go"}]}`)
	if out.Code != http.StatusOK {
		t.Fatalf("answer status=%d body=%s", out.Code, out.Body.String())
	}
	rec, err := b.Store.Lookup(ctx, "local", sid, reqID)
	if err != nil {
		t.Fatal(err)
	}
	if again, err := srv.continueQuestion(ctx, rec); err != nil || again {
		t.Fatalf("continueQuestion again=%v err=%v", again, err)
	}
	rec, err = b.Store.Lookup(ctx, "local", sid, reqID)
	if err != nil {
		t.Fatal(err)
	}
	if rec.Phase != hitl.Closed {
		t.Fatalf("phase = %q, want %q (reason=%q)", rec.Phase, hitl.Closed, rec.Reason)
	}

	out = serve(http.MethodGet, "/api/chat/sessions/"+sid, "")
	if out.Code != http.StatusOK {
		t.Fatalf("session detail status=%d body=%s", out.Code, out.Body.String())
	}
	var detail struct {
		Running      bool       `json:"running"`
		LastRunError *ErrorView `json:"lastRunError"`
	}
	if err := json.Unmarshal(out.Body.Bytes(), &detail); err != nil {
		t.Fatalf("unmarshal detail: %v", err)
	}
	if detail.Running {
		t.Fatal("expected session running=false after error")
	}
	if detail.LastRunError == nil || detail.LastRunError.Code != "rate_limited" || detail.LastRunError.Retryable || detail.LastRunError.Message != wantMsg {
		t.Fatalf("lastRunError = %#v, want code=rate_limited retryable=false msg=%q", detail.LastRunError, wantMsg)
	}

	var sawFinishedError bool
	for {
		select {
		case evt := <-sub:
			if evt.Type == "run_finished" && evt.Payload["status"] == "error" {
				if errView, ok := evt.Payload["error"].(*ErrorView); ok && errView.Code == "rate_limited" && errView.Message == wantMsg {
					sawFinishedError = true
				}
			}
		default:
			if !sawFinishedError {
				t.Fatal("expected run_finished event with status=error and real error view")
			}
			goto doneEvents
		}
	}
doneEvents:
	msg := reviewMessage(hitl.Record{Resolution: hitl.Resolution{Status: hitl.StatusAnswered}, Reason: "resume_failed"})
	if !strings.Contains(msg, "恢复执行时发生错误") {
		t.Fatalf("reviewMessage(resume_failed) = %q", msg)
	}
}
