package agentworker

import (
	"bytes"
	"context"
	"fmt"
	"image"
	"image/png"
	"iter"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/subagentvision"
	"github.com/arloor/tuka/daemon/internal/tools"
	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/genai"
)

type inspectModel struct{ calls int }

func (*inspectModel) Capabilities() model.Capabilities { return model.Capabilities{} }

func (*inspectModel) Name() string { return "inspect-test" }

func (m *inspectModel) GenerateContent(_ context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		m.calls++
		var text string
		var widths []int
		for _, c := range req.Contents {
			for _, p := range c.Parts {
				text += p.Text

				if p.InlineData != nil {
					cfg, err := png.DecodeConfig(bytes.NewReader(p.InlineData.Data))
					if err != nil {
						yield(nil, err)
						return
					}
					widths = append(widths, cfg.Width)
				}
			}
		}
		if !strings.Contains(text, "history") || (m.calls == 2 && (fmt.Sprint(widths) != "[4 2]" || !strings.Contains(text, "focus here"))) || (m.calls != 2 && len(widths) != 0) {
			yield(nil, fmt.Errorf("call %d: widths=%v text=%q", m.calls, widths, text))
			return
		}
		if m.calls == 1 {
			yield(&model.LLMResponse{Content: &genai.Content{Role: "model", Parts: []*genai.Part{genai.NewPartFromFunctionCall("inspect_image", map[string]any{"images": []any{map[string]any{"source": "four.png", "label": "before"}, map[string]any{"source": "two.png", "label": "after"}}, "question": "focus here"})}}}, nil)
			return
		}
		if m.calls == 2 {
			yield(&model.LLMResponse{Content: &genai.Content{Role: "model", Parts: []*genai.Part{genai.NewPartFromFunctionCall("probe", map[string]any{})}}}, nil)
			return
		}
		yield(&model.LLMResponse{Content: genai.NewContentFromText("done", "model")}, nil)
	}
}

func TestInspectImageWorkerAndLocal(t *testing.T) {
	root := t.TempDir()
	for name, w := range map[string]int{"two.png": 2, "four.png": 4} {
		f, err := os.Create(filepath.Join(root, name))
		if err != nil {
			t.Fatal(err)
		}
		if err := png.Encode(f, image.NewRGBA(image.Rect(0, 0, w, 1))); err != nil {
			t.Fatal(err)
		}
		_ = f.Close()
	}
	exe, _ := os.Executable()
	for _, bin := range []string{"", exe} {
		t.Run(fmt.Sprintf("worker=%t", bin != ""), func(t *testing.T) {
			ctx := t.Context()
			sessions := session.InMemoryService()
			if _, err := sessions.Create(ctx, &session.CreateRequest{AppName: "worker_test", UserID: "u", SessionID: "s"}); err != nil {
				t.Fatal(err)
			}
			b := subagentvision.NewImageBroker()
			inspect, err := tools.NewInspectImageTool(tools.InspectImageConfig{Files: tools.FileServiceConfig{WorkingDirectory: t.TempDir()}, Enqueue: b.Enqueue})
			if err != nil {
				t.Fatal(err)
			}
			probe, err := functiontool.New(functiontool.Config{Name: "probe", Description: "continue"}, func(agent.Context, struct{}) (map[string]any, error) { return map[string]any{"status": "ok"}, nil })
			if err != nil {
				t.Fatal(err)
			}
			loader := workspace.Loader{Fallback: root}
			m := &inspectModel{}
			r, err := New(llmagent.Config{
				Name: "worker_test", Instruction: "test",
				Model:                &subagentvision.FallbackModel{Inner: m, Images: b},
				Tools:                []tool.Tool{inspect, probe},
				BeforeToolCallbacks:  []llmagent.BeforeToolCallback{loader.BeforeTool},
				BeforeModelCallbacks: []llmagent.BeforeModelCallback{b.BeforeModel},
			}, bin, nil, sessions, nil)
			if err != nil {
				t.Fatal(err)
			}

			for _, err := range r.Run(ctx, "u", "s", genai.NewContentFromText("history", "user"), agent.RunConfig{MaxLLMCalls: 4}) {
				if err != nil {
					t.Fatal(err)
				}
			}
			if m.calls != 3 {
				t.Fatalf("unexpected model calls: %d", m.calls)
			}
			stored, err := sessions.Get(ctx, &session.GetRequest{AppName: "worker_test", UserID: "u", SessionID: "s"})
			if err != nil {
				t.Fatal(err)
			}
			for e := range stored.Session.Events().All() {
				if e.Content != nil {
					for _, p := range e.Content.Parts {
						if p.InlineData != nil {
							t.Fatal("persisted temporary images")
						}
					}
				}
			}
		})
	}
}
