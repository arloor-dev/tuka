package api

import (
	"bytes"
	"context"
	"encoding/json"
	"iter"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/tools"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/genai"
)

type askUserTestModel struct {
	step atomic.Int32
}

func (m *askUserTestModel) Name() string { return "ask-user-test-model" }

func (m *askUserTestModel) GenerateContent(_ context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		n := m.step.Add(1)
		if n == 1 {
			yield(&model.LLMResponse{
				Content: &genai.Content{
					Role: genai.RoleModel,
					Parts: []*genai.Part{
						{
							FunctionCall: &genai.FunctionCall{
								ID:   "call-ask-1",
								Name: tools.AskUserToolName,
								Args: map[string]any{
									"questions": []any{
										map[string]any{
											"id":       "q_db",
											"header":   "Storage",
											"question": "Which storage backend should we use?",
											"options": []any{
												map[string]any{"label": "SQLite (Recommended)", "description": "Zero config"},
												map[string]any{"label": "Postgres", "description": "External server"},
											},
										},
									},
								},
							},
						},
					},
				},
				TurnComplete: true,
			}, nil)
			return
		}

		// Second turn: inspect tool response and echo user's choice.
		var chosen string
		for _, c := range req.Contents {
			if c == nil {
				continue
			}
			for _, p := range c.Parts {
				if p != nil && p.FunctionResponse != nil && p.FunctionResponse.Name == tools.AskUserToolName {
					raw, _ := json.Marshal(p.FunctionResponse.Response)
					chosen = string(raw)
				}
			}
		}
		yield(&model.LLMResponse{
			Content: &genai.Content{
				Role: genai.RoleModel,
				Parts: []*genai.Part{
					{Text: "Got your answer: " + chosen},
				},
			},
			TurnComplete: true,
		}, nil)
	}
}

func TestAskUserEndToEndOverAPI(t *testing.T) {
	broker := hitl.NewBroker()
	askTool, err := tools.NewAskUserTool(broker)
	if err != nil {
		t.Fatalf("NewAskUserTool: %v", err)
	}
	testModel := &askUserTestModel{}
	ag, err := agentapp.New(agentapp.Config{
		Model: testModel,
		Tools: []adktool.Tool{askTool},
	})
	if err != nil {
		t.Fatalf("agentapp.New: %v", err)
	}
	sessions := session.InMemoryService()
	r, err := runner.New(runner.Config{
		AppName:           "tuke",
		Agent:             ag,
		SessionService:    sessions,
		AutoCreateSession: true,
	})
	if err != nil {
		t.Fatalf("runner.New: %v", err)
	}
	srv, err := NewServer(Config{
		AppName:        "tuke",
		Runner:         r,
		Sessions:       sessions,
		InternalAPIKey: testInternalAPIKey,
		Questions:      broker,
	})
	if err != nil {
		t.Fatalf("NewServer: %v", err)
	}

	requestedC := make(chan hitl.PendingQuestion, 1)
	broker.AddHooks(hitl.Hooks{
		OnRequested: func(q hitl.PendingQuestion) {
			requestedC <- q
		},
	})

	httpSrv := httptest.NewServer(srv)
	defer httpSrv.Close()

	// Start SSE run in background.
	type sseOutcome struct {
		status int
		body   string
		err    error
	}
	sseDone := make(chan sseOutcome, 1)
	go func() {
		req, err := http.NewRequest(http.MethodPost, httpSrv.URL+"/api/chat/run_sse", bytes.NewBufferString(`{"message":"set up storage"}`))
		if err != nil {
			sseDone <- sseOutcome{err: err}
			return
		}
		setTestIdentity(req, "local")
		req.Header.Set("Content-Type", "application/json")
		resp, err := httpSrv.Client().Do(req)
		if err != nil {
			sseDone <- sseOutcome{err: err}
			return
		}
		defer resp.Body.Close()
		var buf bytes.Buffer
		_, _ = buf.ReadFrom(resp.Body)
		sseDone <- sseOutcome{status: resp.StatusCode, body: buf.String()}
	}()

	var pending hitl.PendingQuestion
	select {
	case pending = <-requestedC:
	case <-time.After(5 * time.Second):
		t.Fatal("timed out waiting for ask_user pending question")
	}

	// Verify GET /api/chat/questions exposes the pending question.
	listReq, _ := http.NewRequest(http.MethodGet, httpSrv.URL+"/api/chat/questions", nil)
	setTestIdentity(listReq, "local")
	listResp, err := httpSrv.Client().Do(listReq)
	if err != nil {
		t.Fatalf("GET /api/chat/questions: %v", err)
	}
	var listBody struct {
		Questions []hitl.PendingQuestion `json:"questions"`
	}
	if err := json.NewDecoder(listResp.Body).Decode(&listBody); err != nil {
		t.Fatalf("decode questions: %v", err)
	}
	_ = listResp.Body.Close()
	if len(listBody.Questions) != 1 || listBody.Questions[0].RequestID != pending.RequestID {
		t.Fatalf("unexpected pending list: %+v", listBody.Questions)
	}

	// Verify GET /api/chat/sessions/{id} includes pendingQuestion while blocked.
	sessReq, _ := http.NewRequest(http.MethodGet, httpSrv.URL+"/api/chat/sessions/"+pending.SessionID, nil)
	setTestIdentity(sessReq, "local")
	sessResp, err := httpSrv.Client().Do(sessReq)
	if err != nil {
		t.Fatalf("GET session: %v", err)
	}
	var sessBody struct {
		Running         bool                  `json:"running"`
		PendingQuestion *hitl.PendingQuestion `json:"pendingQuestion"`
	}
	if err := json.NewDecoder(sessResp.Body).Decode(&sessBody); err != nil {
		t.Fatalf("decode session: %v", err)
	}
	_ = sessResp.Body.Close()
	if !sessBody.Running || sessBody.PendingQuestion == nil || sessBody.PendingQuestion.RequestID != pending.RequestID {
		t.Fatalf("expected running session with pendingQuestion, got %+v", sessBody)
	}

	// Submit the user's answer.
	answerPayload := `{"status":"answered","answers":[{"questionId":"q_db","selected":["SQLite (Recommended)"]}]}`
	ansReq, _ := http.NewRequest(
		http.MethodPost,
		httpSrv.URL+"/api/chat/sessions/"+pending.SessionID+"/questions/"+pending.RequestID+"/answer",
		bytes.NewBufferString(answerPayload),
	)
	setTestIdentity(ansReq, "local")
	ansReq.Header.Set("Content-Type", "application/json")
	ansResp, err := httpSrv.Client().Do(ansReq)
	if err != nil {
		t.Fatalf("POST answer: %v", err)
	}
	_ = ansResp.Body.Close()
	if ansResp.StatusCode != http.StatusOK {
		t.Fatalf("answer status = %d, want 200", ansResp.StatusCode)
	}

	select {
	case out := <-sseDone:
		if out.err != nil {
			t.Fatalf("SSE error: %v", out.err)
		}
		if out.status != http.StatusOK {
			t.Fatalf("SSE status = %d, want 200", out.status)
		}
		if !strings.Contains(out.body, "SQLite (Recommended)") {
			t.Fatalf("expected final SSE answer to echo user's choice, body:\n%s", out.body)
		}
		if !strings.Contains(out.body, "event: done") {
			t.Fatalf("expected done SSE event, body:\n%s", out.body)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("timed out waiting for SSE completion after answering question")
	}
}

func TestAskUserDismissAndCancelOverAPI(t *testing.T) {
	broker := hitl.NewBroker()
	askTool, err := tools.NewAskUserTool(broker)
	if err != nil {
		t.Fatalf("NewAskUserTool: %v", err)
	}
	testModel := &askUserTestModel{}
	ag, err := agentapp.New(agentapp.Config{
		Model: testModel,
		Tools: []adktool.Tool{askTool},
	})
	if err != nil {
		t.Fatalf("agentapp.New: %v", err)
	}
	sessions := session.InMemoryService()
	r, err := runner.New(runner.Config{
		AppName:           "tuke",
		Agent:             ag,
		SessionService:    sessions,
		AutoCreateSession: true,
	})
	if err != nil {
		t.Fatalf("runner.New: %v", err)
	}
	srv, err := NewServer(Config{
		AppName:        "tuke",
		Runner:         r,
		Sessions:       sessions,
		InternalAPIKey: testInternalAPIKey,
		Questions:      broker,
	})
	if err != nil {
		t.Fatalf("NewServer: %v", err)
	}

	requestedC := make(chan hitl.PendingQuestion, 2)
	broker.AddHooks(hitl.Hooks{
		OnRequested: func(q hitl.PendingQuestion) { requestedC <- q },
	})

	httpSrv := httptest.NewServer(srv)
	defer httpSrv.Close()

	// 1. Dismiss flow
	sseDone := make(chan string, 1)
	go func() {
		req, _ := http.NewRequest(http.MethodPost, httpSrv.URL+"/api/chat/run_sse", bytes.NewBufferString(`{"message":"dismiss test"}`))
		setTestIdentity(req, "local")
		req.Header.Set("Content-Type", "application/json")
		resp, err := httpSrv.Client().Do(req)
		if err != nil {
			sseDone <- "ERR:" + err.Error()
			return
		}
		defer resp.Body.Close()
		var buf bytes.Buffer
		_, _ = buf.ReadFrom(resp.Body)
		sseDone <- buf.String()
	}()

	var pending hitl.PendingQuestion
	select {
	case pending = <-requestedC:
	case <-time.After(5 * time.Second):
		t.Fatal("timed out waiting for pending question")
	}

	dismissReq, _ := http.NewRequest(
		http.MethodPost,
		httpSrv.URL+"/api/chat/sessions/"+pending.SessionID+"/questions/"+pending.RequestID+"/answer",
		bytes.NewBufferString(`{"status":"dismissed"}`),
	)
	setTestIdentity(dismissReq, "local")
	dismissResp, err := httpSrv.Client().Do(dismissReq)
	if err != nil {
		t.Fatalf("POST dismiss: %v", err)
	}
	_ = dismissResp.Body.Close()
	if dismissResp.StatusCode != http.StatusOK {
		t.Fatalf("dismiss status = %d, want 200", dismissResp.StatusCode)
	}
	select {
	case body := <-sseDone:
		if !strings.Contains(body, `"dismissed"`) || !strings.Contains(body, "event: done") {
			t.Fatalf("expected dismissed result and done frame, got:\n%s", body)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("timed out waiting for SSE after dismiss")
	}

	// 2. Cancel flow while blocked on ask_user
	testModel.step.Store(0)
	cancelDone := make(chan struct{}, 1)
	go func() {
		req, _ := http.NewRequest(http.MethodPost, httpSrv.URL+"/api/chat/run_sse", bytes.NewBufferString(`{"message":"cancel test"}`))
		setTestIdentity(req, "local")
		req.Header.Set("Content-Type", "application/json")
		resp, err := httpSrv.Client().Do(req)
		if err == nil {
			_, _ = bytes.NewBuffer(nil).ReadFrom(resp.Body)
			_ = resp.Body.Close()
		}
		cancelDone <- struct{}{}
	}()

	select {
	case pending = <-requestedC:
	case <-time.After(5 * time.Second):
		t.Fatal("timed out waiting for second pending question")
	}

	cancelReq, _ := http.NewRequest(http.MethodPost, httpSrv.URL+"/api/chat/sessions/"+pending.SessionID+"/cancel", nil)
	setTestIdentity(cancelReq, "local")
	cancelResp, err := httpSrv.Client().Do(cancelReq)
	if err != nil {
		t.Fatalf("POST cancel: %v", err)
	}
	_ = cancelResp.Body.Close()

	select {
	case <-cancelDone:
	case <-time.After(5 * time.Second):
		t.Fatal("timed out waiting for cancelled run to finish")
	}
	if p := broker.PendingForSession("local", pending.SessionID); p != nil {
		t.Fatalf("expected pending question cleared after cancel, got %+v", p)
	}
}
