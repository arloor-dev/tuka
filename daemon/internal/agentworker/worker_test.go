package agentworker

import (
	"context"
	"fmt"
	"iter"
	"os"
	"sync/atomic"
	"testing"
	"time"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/genai"
)

func TestMain(m *testing.M) {
	if len(os.Args) == 2 && os.Args[1] == Argument {
		if err := Serve(); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		os.Exit(0)
	}
	os.Exit(m.Run())
}

type workerTestModel struct {
	calls   atomic.Int32
	block   bool
	entered chan struct{}
}

func (m *workerTestModel) Name() string { return "worker-test" }
func (m *workerTestModel) GenerateContent(ctx context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		if m.block {
			close(m.entered)
			<-ctx.Done()
			yield(nil, ctx.Err())
			return
		}
		if m.calls.Add(1) == 1 {
			yield(&model.LLMResponse{Content: &genai.Content{Role: "model", Parts: []*genai.Part{genai.NewPartFromFunctionCall("probe", map[string]any{"value": "hello"})}}}, nil)
		} else {
			yield(&model.LLMResponse{Content: genai.NewContentFromText("finished", "model")}, nil)
		}
	}
}
func TestWorkerRoundTripPersistsToolHistory(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	sessions := session.InMemoryService()
	_, err := sessions.Create(ctx, &session.CreateRequest{AppName: "worker_test", UserID: "u", SessionID: "s"})
	if err != nil {
		t.Fatal(err)
	}
	var called bool
	probe, err := functiontool.New(functiontool.Config{Name: "probe", Description: "probe"}, func(ctx agent.Context, args struct {
		Value string `json:"value"`
	}) (map[string]any, error) {
		called = true
		if ctx.AppName() != "worker_test" || ctx.SessionID() != "s" || ctx.UserID() != "u" || ctx.FunctionCallID() == "" {
			t.Errorf("wrong callback identity: %s %s %s %s", ctx.AppName(), ctx.SessionID(), ctx.UserID(), ctx.FunctionCallID())
		}
		return map[string]any{"echo": args.Value}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	exe, _ := os.Executable()
	var pid int
	r, err := New(llmagent.Config{Name: "worker_test", Instruction: "test", Model: &workerTestModel{}, Tools: []tool.Tool{probe}}, exe, nil, sessions, func(p int) { pid = p })
	if err != nil {
		t.Fatal(err)
	}
	var final string
	for event, err := range r.Run(ctx, "u", "s", genai.NewContentFromText("go", "user"), agent.RunConfig{MaxLLMCalls: 5}) {
		if err != nil {
			t.Fatal(err)
		}
		if event.Content != nil {
			for _, p := range event.Content.Parts {
				final += p.Text
			}
		}
	}
	if !called || pid == 0 || pid == os.Getpid() || final != "finished" {
		t.Fatalf("called=%v pid=%d final=%q", called, pid, final)
	}
	stored, err := sessions.Get(ctx, &session.GetRequest{AppName: "worker_test", UserID: "u", SessionID: "s"})
	if err != nil {
		t.Fatal(err)
	}
	var user, call, response bool
	for e := range stored.Session.Events().All() {
		if e.Content == nil {
			continue
		}
		user = user || e.Content.Role == "user"
		for _, p := range e.Content.Parts {
			call = call || p.FunctionCall != nil
			response = response || p.FunctionResponse != nil
		}
	}
	if !user || !call || !response {
		t.Fatalf("history missing: user=%v call=%v response=%v", user, call, response)
	}
}
func TestWorkerCancellationDuringModelCall(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	sessions := session.InMemoryService()
	_, _ = sessions.Create(ctx, &session.CreateRequest{AppName: "worker_cancel", UserID: "u", SessionID: "s"})
	m := &workerTestModel{block: true, entered: make(chan struct{})}
	exe, _ := os.Executable()
	r, err := New(llmagent.Config{Name: "worker_cancel", Instruction: "test", Model: m}, exe, nil, sessions, nil)
	if err != nil {
		t.Fatal(err)
	}
	done := make(chan error, 1)
	go func() {
		for _, err := range r.Run(ctx, "u", "s", genai.NewContentFromText("go", "user"), agent.RunConfig{}) {
			if err != nil {
				done <- err
				return
			}
		}
		done <- nil
	}()
	select {
	case <-m.entered:
	case <-time.After(5 * time.Second):
		t.Fatal("worker did not request model")
	}
	cancel()
	select {
	case err := <-done:
		if err == nil {
			t.Fatal("expected cancellation")
		}
	case <-time.After(3 * time.Second):
		t.Fatal("worker did not exit")
	}
}

func TestWorkerCrashIsReported(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	sessions := session.InMemoryService()
	_, _ = sessions.Create(ctx, &session.CreateRequest{AppName: "worker_crash", UserID: "u", SessionID: "s"})
	exe, _ := os.Executable()
	r, err := New(llmagent.Config{Name: "worker_crash", Instruction: "test", Model: &workerTestModel{}}, exe, nil, sessions, func(pid int) { p, _ := os.FindProcess(pid); _ = p.Kill() })
	if err != nil {
		t.Fatal(err)
	}
	var failure error
	for _, err := range r.Run(ctx, "u", "s", genai.NewContentFromText("go", "user"), agent.RunConfig{}) {
		if err != nil {
			failure = err
		}
	}
	if failure == nil {
		t.Fatal("worker crash incorrectly reported as completed")
	}
}
