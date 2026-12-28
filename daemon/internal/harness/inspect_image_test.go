package harness

import (
	"encoding/json"
	"fmt"
	"image"
	"image/png"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

func TestInspectImageOnWireWithoutAutomation(t *testing.T) {
	root := t.TempDir()
	dir := filepath.Join(root, "workspace")
	if err := os.Mkdir(dir, 0700); err != nil {
		t.Fatal(err)
	}
	for i := 1; i <= 2; i++ {
		f, err := os.Create(filepath.Join(dir, fmt.Sprintf("%d.png", i)))
		if err != nil {
			t.Fatal(err)
		}
		if err := png.Encode(f, image.NewRGBA(image.Rect(0, 0, i, 1))); err != nil {
			t.Fatal(err)
		}
		_ = f.Close()
	}
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != "POST" {
			http.NotFound(w, r)
			return
		}
		var body struct {
			Input json.RawMessage `json:"input"`
		}
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
			t.Error(err)
			return
		}
		n := calls.Add(1)
		input := string(body.Input)
		out := `[{"type":"message","role":"assistant","id":"msg","content":[{"type":"output_text","text":"done"}]}]`
		if n == 1 {
			out = `[{"type":"function_call","name":"inspect_image","call_id":"call_img","arguments":"{\"images\":[{\"path\":\"2.png\",\"label\":\"before\"},{\"path\":\"1.png\",\"label\":\"after\"}],\"question\":\"compare widths\"}"}]`
		}
		if n == 2 {
			at := strings.Index(input, "function_call_output")
			if at < 0 || strings.Index(input, "input_image") < at || strings.Count(input, "input_image") != 2 || !strings.Contains(input, "history") || !strings.Contains(input[at:], "compare widths") {
				t.Errorf("invalid tool/image tail: %.900s", input)
			}
		} else if strings.Contains(input, "input_image") {
			t.Error("temporary image escaped its request")
		}
		w.Header().Set("Content-Type", "text/event-stream")
		_, _ = fmt.Fprintf(w, "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_%d\",\"model\":\"gpt-test\",\"status\":\"completed\",\"output\":%s}}\n\n", n, out)
	}))
	defer server.Close()
	var a agent.Agent
	app, err := Bootstrap(t.Context(), Config{
		AppName: "image-test", Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
		Isolation: IsolationConfig{DatabasePath: filepath.Join(root, "sessions", "test.db"), WorkspaceDir: dir},
		HTTP:      HTTPConfig{InternalAPIKey: strings.Repeat("k", 32)},
		Models:    []ModelConfig{{ID: "fixture", Provider: ProviderOpenAI, Model: "gpt-test", APIKey: "fixture", BaseURL: server.URL}},
		Tools:     ToolsConfig{InspectImage: true},
		NewAgent: func(cfg agentapp.Config) (agent.Agent, error) {
			var err error
			a, err = agentapp.New(cfg)
			return a, err
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	defer app.Close(t.Context())
	run, err := runner.New(runner.Config{AppName: "image-test", Agent: a, SessionService: session.InMemoryService(), AutoCreateSession: true})
	if err != nil {
		t.Fatal(err)
	}
	for _, msg := range []string{"history", "continue"} {
		for _, err := range run.Run(t.Context(), "user", "session", genai.NewContentFromText(msg, "user"), agent.RunConfig{MaxLLMCalls: 4}) {
			if err != nil {
				t.Fatal(err)
			}
		}
	}
	if calls.Load() != 3 {
		t.Fatalf("unexpected requests: %d", calls.Load())
	}
}
