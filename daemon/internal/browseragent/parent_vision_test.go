package browseragent

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"image"
	"image/color"
	"image/png"
	"iter"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/subagentvision"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/genai"
)

type parentVisionCaptureModel struct {
	calls          int
	imagesPerCall  []int
	headersPerCall []string
}

func (*parentVisionCaptureModel) Capabilities() adkmodel.Capabilities { return adkmodel.Capabilities{} }

func (*parentVisionCaptureModel) Name() string { return "parent-vision-capture" }

func (m *parentVisionCaptureModel) GenerateContent(_ context.Context, req *adkmodel.LLMRequest, _ bool) iter.Seq2[*adkmodel.LLMResponse, error] {
	m.calls++
	call := m.calls
	imgCount := 0
	var headers []string
	for _, c := range req.Contents {
		if c == nil {
			continue
		}
		for _, p := range c.Parts {
			if p == nil {
				continue
			}
			if p.InlineData != nil && len(p.InlineData.Data) > 0 {
				imgCount++
			}
			if strings.Contains(p.Text, "[Subagent Screenshot") {
				headers = append(headers, p.Text)
			}
		}
	}
	m.imagesPerCall = append(m.imagesPerCall, imgCount)
	m.headersPerCall = append(m.headersPerCall, strings.Join(headers, "\n"))

	return func(yield func(*adkmodel.LLMResponse, error) bool) {
		switch call {
		case 1:
			yield(&adkmodel.LLMResponse{
				Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{
					FunctionCall: &genai.FunctionCall{
						ID:   "call-browser-1",
						Name: ToolName,
						Args: map[string]any{
							"task": "Open dashboard and take a clean screenshot",
							"url":  "https://example.com/dashboard",
						},
					},
				}}},
			}, nil)
		default:
			yield(&adkmodel.LLMResponse{
				Content:      genai.NewContentFromText("Dashboard screenshots returned.", genai.RoleModel),
				TurnComplete: true,
			}, nil)
		}
	}
}

type twoShotBrowserSubagentModel struct {
	calls int
}

func (*twoShotBrowserSubagentModel) Capabilities() adkmodel.Capabilities {
	return adkmodel.Capabilities{}
}

func (*twoShotBrowserSubagentModel) Name() string { return "two-shot-browser-subagent" }

func (m *twoShotBrowserSubagentModel) GenerateContent(_ context.Context, _ *adkmodel.LLMRequest, _ bool) iter.Seq2[*adkmodel.LLMResponse, error] {
	m.calls++
	call := m.calls
	return func(yield func(*adkmodel.LLMResponse, error) bool) {
		switch call {
		case 1:
			yield(&adkmodel.LLMResponse{
				Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{
					FunctionCall: &genai.FunctionCall{
						ID:   "ab-1",
						Name: "agent_browser",
						Args: map[string]any{"args": []any{"screenshot", "--annotate"}},
					},
				}}},
			}, nil)
		case 2:
			yield(&adkmodel.LLMResponse{
				Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{
					FunctionCall: &genai.FunctionCall{
						ID:   "ab-2",
						Name: "agent_browser",
						Args: map[string]any{"args": []any{"screenshot"}},
					},
				}}},
			}, nil)
		default:
			yield(&adkmodel.LLMResponse{
				Content:      genai.NewContentFromText("仪表盘见 shot-1.png 和 shot-2.png。", genai.RoleModel),
				TurnComplete: true,
			}, nil)
		}
	}
}

func TestBrowserSubagentReturnsPathsWithoutAutomaticImages(t *testing.T) {
	home := t.TempDir()
	edgeBin := filepath.Join(home, "edge")
	abBin := filepath.Join(home, "agent-browser")
	if err := os.WriteFile(edgeBin, []byte("#!/bin/sh\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(abBin, []byte("#!/bin/sh\n"), 0o755); err != nil {
		t.Fatal(err)
	}

	writeDummyPNG := func(p string, w, h int, c color.RGBA) error {
		img := image.NewRGBA(image.Rect(0, 0, w, h))
		img.SetRGBA(5, 5, c)
		var buf bytes.Buffer
		if err := png.Encode(&buf, img); err != nil {
			return err
		}
		return os.WriteFile(p, buf.Bytes(), 0o600)
	}

	shotIndex := 0
	m := NewManager(ManagerConfig{
		goos:    "darwin",
		homeDir: func() (string, error) { return home, nil },
		lookPath: func(file string) (string, error) {
			if file == "agent-browser" {
				return abBin, nil
			}
			return "", errors.New("not found")
		},
		ExecutablePath: edgeBin,
		launchBrowser: func(_ context.Context, _ BrowserSpec, _ string, _ bool, _ []string) (*launchedBrowser, error) {
			done := make(chan struct{})
			return &launchedBrowser{done: done, wsURL: "ws://127.0.0.1:41239/devtools/browser/fake", stop: func() { close(done) }}, nil
		},
		connectSession: func(_ context.Context, _, _, _ string, _ bool, _ []string) error { return nil },
		closeABSession: func(_ context.Context, _, _ string, _ []string) error { return nil },
		runCLICommandFn: func(_ context.Context, _ string, args []string, _ string, _ []string) (cliExecResult, error) {
			for i, a := range args {
				switch a {
				case "screenshot":
					shotIndex++
					shotPath := args[len(args)-1]
					col := color.RGBA{R: 255, G: 0, B: 0, A: 255}
					if shotIndex == 2 {
						col = color.RGBA{R: 0, G: 255, B: 0, A: 255}
					}
					if err := writeDummyPNG(shotPath, 1200, 800, col); err != nil {
						return cliExecResult{}, err
					}
					return cliExecResult{Stdout: shotPath}, nil
				case "eval":
					return cliExecResult{Stdout: `"{\"w\":1200,\"h\":800,\"dpr\":1,\"scrollX\":0,\"scrollY\":0,\"url\":\"https://example.com/dashboard\",\"title\":\"Dashboard\"}"`}, nil
				case "get":
					if i+1 < len(args) && args[i+1] == "url" {
						return cliExecResult{Stdout: "https://example.com/dashboard"}, nil
					}
					return cliExecResult{Stdout: "Dashboard"}, nil
				}
			}
			return cliExecResult{Stdout: "ok"}, nil
		},
	})
	defer m.Close(context.Background())

	persistent, err := tukaruntime.NewPersistentServices(context.Background(), filepath.Join(t.TempDir(), "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = persistent.Close() })

	parentVision := subagentvision.NewImageBroker()
	browserTool, err := NewTool(ToolConfig{
		SessionService: persistent.Sessions,
		Manager:        m,
		Model:          &twoShotBrowserSubagentModel{},
		Images:         parentVision,
		RunLogDir:      t.TempDir(),
	})
	if err != nil {
		t.Fatalf("NewTool: %v", err)
	}

	parentModel := &parentVisionCaptureModel{}
	parentAgent, err := llmagent.New(llmagent.Config{
		Name:                 "parent",
		Model:                &subagentvision.FallbackModel{Inner: parentModel, Images: parentVision},
		Tools:                []adktool.Tool{browserTool},
		BeforeModelCallbacks: []llmagent.BeforeModelCallback{parentVision.BeforeModel},
	})
	if err != nil {
		t.Fatalf("parent llmagent: %v", err)
	}
	parentRunner, err := runner.New(runner.Config{
		AppName:           "tuka-test",
		Agent:             parentAgent,
		SessionService:    persistent.Sessions,
		AutoCreateSession: true,
	})
	if err != nil {
		t.Fatalf("parent runner: %v", err)
	}

	var toolOutput BrowserAgentOutput
	for ev, runErr := range parentRunner.Run(
		context.Background(),
		"alice",
		"conv-parent-vision",
		genai.NewContentFromText("check dashboard", genai.RoleUser),
		agent.RunConfig{},
	) {
		if runErr != nil {
			t.Fatalf("turn 1 error: %v", runErr)
		}
		if ev != nil && ev.Content != nil {
			for _, p := range ev.Content.Parts {
				if p != nil && p.FunctionResponse != nil && p.FunctionResponse.Name == ToolName {
					raw, _ := json.Marshal(p.FunctionResponse.Response)
					_ = json.Unmarshal(raw, &toolOutput)
				}
			}
		}
	}

	// Follow-up user turn must NOT see the ephemeral screenshot again.
	for _, runErr := range parentRunner.Run(
		context.Background(),
		"alice",
		"conv-parent-vision",
		genai.NewContentFromText("thanks, summarize one more detail", genai.RoleUser),
		agent.RunConfig{},
	) {
		if runErr != nil {
			t.Fatalf("turn 2 error: %v", runErr)
		}
	}

	if len(toolOutput.Screenshots) != 2 {
		t.Fatalf("expected 2 total screenshots, got %v", toolOutput.Screenshots)
	}

	if !slices.Equal(parentModel.imagesPerCall, []int{0, 0, 0}) {
		t.Fatalf("parentModel.imagesPerCall = %v, want [0 0 0]", parentModel.imagesPerCall)
	}
	if parentModel.headersPerCall[1] != "" {
		t.Fatalf("unexpected parent header on call 2: %q", parentModel.headersPerCall[1])
	}

	// Persisted parent session history must contain no inline image blobs.
	gotSess, err := persistent.Sessions.Get(context.Background(), &session.GetRequest{
		AppName: "tuka-test", UserID: "alice", SessionID: "conv-parent-vision",
	})
	if err != nil {
		t.Fatalf("session Get: %v", err)
	}
	for ev := range gotSess.Session.Events().All() {
		if ev == nil || ev.Content == nil {
			continue
		}
		for _, p := range ev.Content.Parts {
			if p != nil && p.InlineData != nil {
				t.Fatalf("persisted parent event unexpectedly contains inline image data: event=%s", ev.ID)
			}
		}
	}
}
