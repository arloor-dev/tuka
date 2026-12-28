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
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

type askUserTestModel struct {
	step         atomic.Int32
	parallelTool bool
	modelResumed chan struct{}
	finishModel  chan struct{}
}

func (*askUserTestModel) Capabilities() model.Capabilities { return model.Capabilities{} }

func (m *askUserTestModel) Name() string { return "ask-user-test-model" }

func (m *askUserTestModel) GenerateContent(ctx context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		n := m.step.Add(1)
		if n == 1 {
			response := &model.LLMResponse{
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
			}
			if m.parallelTool {
				response.Content.Parts = append(response.Content.Parts, &genai.Part{
					FunctionCall: &genai.FunctionCall{ID: "call-parallel", Name: "blocking_tool", Args: map[string]any{}},
				})
			}
			yield(response, nil)
			return
		}

		if m.modelResumed != nil {
			close(m.modelResumed)
			select {
			case <-m.finishModel:
			case <-ctx.Done():
				return
			}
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
	testAskUserEndToEndOverAPI(t, false)
}

func TestAskUserEarlyResultWhileParallelToolIsRunning(t *testing.T) {
	testAskUserEndToEndOverAPI(t, true)
}

func testAskUserEndToEndOverAPI(t *testing.T, parallel bool) {
	t.Helper()
	broker := hitl.NewBroker()
	askTool, err := tools.NewAskUserTool(broker)
	if err != nil {
		t.Fatalf("NewAskUserTool: %v", err)
	}
	testModel := &askUserTestModel{}
	var srv *Server
	agentConfig := agentapp.Config{Model: testModel, Tools: []adktool.Tool{askTool}}
	releaseTool := make(chan struct{})
	toolStarted := make(chan struct{})
	askCompleted := make(chan struct{})
	if parallel {
		testModel.parallelTool = true
		testModel.modelResumed = make(chan struct{})
		testModel.finishModel = make(chan struct{})
		blockingTool, err := functiontool.New(functiontool.Config{
			Name: "blocking_tool", Description: "Waits for the test to release it.",
		}, func(ctx agent.Context, _ struct{}) (map[string]any, error) {
			close(toolStarted)
			select {
			case <-releaseTool:
				return map[string]any{"status": "done"}, nil
			case <-ctx.Done():
				return nil, ctx.Err()
			}
		})
		if err != nil {
			t.Fatal(err)
		}
		agentConfig.Tools = append(agentConfig.Tools, blockingTool)
		agentConfig.AfterToolCallbacks = []llmagent.AfterToolCallback{
			func(ctx agent.Context, tool adktool.Tool, _ map[string]any, result map[string]any, err error) (map[string]any, error) {
				if err == nil {
					srv.RecordEarlyToolResult(ctx.UserID(), ctx.SessionID(), ctx.InvocationID(), ctx.FunctionCallID(), tool.Name(), result)
					if tool.Name() == tools.AskUserToolName {
						close(askCompleted)
					}
				}
				return nil, nil
			},
		}
	}
	ag, err := agentapp.New(agentConfig)
	if err != nil {
		t.Fatalf("agentapp.New: %v", err)
	}
	sessions := session.InMemoryService()
	r, err := runner.New(runner.Config{
		AppName:           "tuka",
		Agent:             ag,
		SessionService:    sessions,
		AutoCreateSession: true,
	})
	if err != nil {
		t.Fatalf("runner.New: %v", err)
	}
	srv, err = NewServer(Config{
		AppName:        "tuka",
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

	runCtx, cancelRun := context.WithCancel(context.Background())
	defer cancelRun()

	// Run the SSE handler in the background so the session can be inspected
	// and the question answered while the handler is still running.
	sseDone := make(chan *httptest.ResponseRecorder, 1)
	go func() {
		req := httptest.NewRequestWithContext(runCtx, http.MethodPost, "/api/chat/run_sse", strings.NewReader(`{"message":"set up storage"}`))
		setTestIdentity(req, "local")
		req.Header.Set("Content-Type", "application/json")
		rec := httptest.NewRecorder()
		srv.ServeHTTP(rec, req)
		sseDone <- rec
	}()

	var pending hitl.PendingQuestion
	select {
	case pending = <-requestedC:
	case <-time.After(5 * time.Second):
		t.Fatal("timed out waiting for ask_user pending question")
	}

	// Verify GET /api/chat/questions exposes the pending question.
	listReq := httptest.NewRequest(http.MethodGet, "/api/chat/questions", nil)
	setTestIdentity(listReq, "local")
	listResp := httptest.NewRecorder()
	srv.ServeHTTP(listResp, listReq)
	var listBody struct {
		Questions []hitl.PendingQuestion `json:"questions"`
	}
	if err := json.Unmarshal(listResp.Body.Bytes(), &listBody); err != nil || listResp.Code != http.StatusOK {
		t.Fatalf("GET questions: status %d, decode %v, body %s", listResp.Code, err, listResp.Body)
	}
	if len(listBody.Questions) != 1 || listBody.Questions[0].RequestID != pending.RequestID {
		t.Fatalf("unexpected pending list: %+v", listBody.Questions)
	}
	if strings.Contains(listResp.Body.String(), `"runningSessionIds"`) {
		t.Fatal("default response must stay unchanged")
	}
	listReq.URL.RawQuery = "includeRunning=1"
	snapshot := httptest.NewRecorder()
	srv.ServeHTTP(snapshot, listReq)
	var activity struct {
		Running []string `json:"runningSessionIds"`
	}
	if err := json.Unmarshal(snapshot.Body.Bytes(), &activity); err != nil || len(activity.Running) != 1 || activity.Running[0] != pending.SessionID {
		t.Fatalf("missing running session: %v, %v", activity, err)
	}

	// Verify GET /api/chat/sessions/{id} includes pendingQuestion while blocked.
	sessReq := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/"+pending.SessionID, nil)
	setTestIdentity(sessReq, "local")
	sessResp := httptest.NewRecorder()
	srv.ServeHTTP(sessResp, sessReq)
	var sessBody struct {
		Running         bool                  `json:"running"`
		PendingQuestion *hitl.PendingQuestion `json:"pendingQuestion"`
	}
	if err := json.Unmarshal(sessResp.Body.Bytes(), &sessBody); err != nil || sessResp.Code != http.StatusOK {
		t.Fatalf("GET session: status %d, decode %v, body %s", sessResp.Code, err, sessResp.Body)
	}
	if !sessBody.Running || sessBody.PendingQuestion == nil || sessBody.PendingQuestion.RequestID != pending.RequestID {
		t.Fatalf("expected running session with pendingQuestion, got %+v", sessBody)
	}

	// Submit the user's answer.
	answerPayload := `{"status":"answered","answers":[{"questionId":"q_db","selected":["SQLite (Recommended)"]}]}`
	expectedAnswer := "SQLite (Recommended)"
	if parallel {
		select {
		case <-toolStarted:
		case <-time.After(5 * time.Second):
			t.Fatal("timed out waiting for parallel tool")
		}
		expectedAnswer = "Use a temporary database"
		answerPayload = `{"status":"answered","answers":[{"questionId":"q_db","customText":"Use a temporary database"}]}`
	}
	ansReq := httptest.NewRequest(
		http.MethodPost,
		"/api/chat/sessions/"+pending.SessionID+"/questions/"+pending.RequestID+"/answer",
		strings.NewReader(answerPayload),
	)
	setTestIdentity(ansReq, "local")
	ansReq.Header.Set("Content-Type", "application/json")
	ansResp := httptest.NewRecorder()
	srv.ServeHTTP(ansResp, ansReq)
	if ansResp.Code != http.StatusOK {
		t.Fatalf("answer status = %d, want 200, body %s", ansResp.Code, ansResp.Body)
	}

	if parallel {
		select {
		case <-askCompleted:
		case <-time.After(5 * time.Second):
			t.Fatal("timed out waiting for ask_user completion callback")
		}
		checkSnapshots := func(wantEarly bool) {
			t.Helper()
			for _, suffix := range []string{"", "/run_events"} {
				req := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/"+pending.SessionID+suffix, nil)
				setTestIdentity(req, "local")
				rec := httptest.NewRecorder()
				srv.ServeHTTP(rec, req)
				var detail struct {
					Running          bool
					PendingQuestion  *hitl.PendingQuestion
					EarlyToolResults []EarlyToolResult
					Events           []EventView
				}
				if err := json.Unmarshal(rec.Body.Bytes(), &detail); err != nil || rec.Code != http.StatusOK {
					t.Fatalf("GET session%s: status %d, decode %v, body %s", suffix, rec.Code, err, rec.Body)
				}
				if !detail.Running || detail.PendingQuestion != nil {
					t.Fatalf("GET session%s: expected running with no pending question, got %+v", suffix, detail)
				}
				if wantEarly {
					items := detail.EarlyToolResults
					if len(items) != 1 || items[0].CallID != pending.CallID || items[0].Name != tools.AskUserToolName {
						t.Fatalf("GET session%s: unexpected early results %+v", suffix, items)
					}
					result, err := json.Marshal(items[0].Result)
					if err != nil || !strings.Contains(string(result), expectedAnswer) {
						t.Fatalf("GET session%s: missing custom answer in %s (%v)", suffix, result, err)
					}
					continue
				}
				if len(detail.EarlyToolResults) != 0 {
					t.Fatalf("GET session%s: expected early results to be cleared, got %+v", suffix, detail.EarlyToolResults)
				}
				found := false
				for _, event := range detail.Events {
					for _, part := range event.Parts {
						found = found || (part.Type == "tool_result" && part.CallID == pending.CallID)
					}
				}
				if !found {
					t.Fatalf("GET session%s: missing canonical ask_user result", suffix)
				}
			}
		}
		checkSnapshots(true)
		close(releaseTool)
		select {
		case <-testModel.modelResumed:
		case <-time.After(5 * time.Second):
			t.Fatal("timed out waiting for model to resume")
		}
		checkSnapshots(false)
		close(testModel.finishModel)
	}

	select {
	case out := <-sseDone:
		if out.Code != http.StatusOK {
			t.Fatalf("SSE status = %d, want 200", out.Code)
		}
		body := out.Body.String()
		if !strings.Contains(body, "Got your answer:") || !strings.Contains(body, expectedAnswer) {
			t.Fatalf("expected final SSE answer to echo user's choice, body:\n%s", body)
		}
		if !strings.Contains(body, "event: done") {
			t.Fatalf("expected done SSE event, body:\n%s", body)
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
		AppName:           "tuka",
		Agent:             ag,
		SessionService:    sessions,
		AutoCreateSession: true,
	})
	if err != nil {
		t.Fatalf("runner.New: %v", err)
	}
	srv, err := NewServer(Config{
		AppName:        "tuka",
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
		defer func() { _ = resp.Body.Close() }()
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
