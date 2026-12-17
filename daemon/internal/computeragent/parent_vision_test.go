package computeragent

import (
	"bytes"
	"context"
	"encoding/json"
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
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/genai"
)

type parentDesktopVisionModel struct {
	calls          int
	imagesPerCall  []int
	headersPerCall []string
}

func (*parentDesktopVisionModel) Capabilities() adkmodel.Capabilities { return adkmodel.Capabilities{} }

func (*parentDesktopVisionModel) Name() string { return "parent-desktop-vision" }

func (m *parentDesktopVisionModel) GenerateContent(_ context.Context, req *adkmodel.LLMRequest, _ bool) iter.Seq2[*adkmodel.LLMResponse, error] {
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
		if call == 1 {
			yield(&adkmodel.LLMResponse{
				Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{
					FunctionCall: &genai.FunctionCall{
						ID:   "call-comp-1",
						Name: ToolName,
						Args: map[string]any{"task": "Capture the Finder window screenshot", "app": "Finder"},
					},
				}}},
			}, nil)
			return
		}
		yield(&adkmodel.LLMResponse{
			Content:      genai.NewContentFromText("Finder screenshot returned.", genai.RoleModel),
			TurnComplete: true,
		}, nil)
	}
}

func TestComputerSubagentReturnsPathsWithoutAutomaticImages(t *testing.T) {
	t.Parallel()

	binDir := t.TempDir()
	fakeBin := filepath.Join(binDir, "mac-ctl")
	if err := os.WriteFile(fakeBin, []byte("stub"), 0o600); err != nil {
		t.Fatalf("write stub binary: %v", err)
	}

	writeDummyPNG := func(p string) error {
		img := image.NewRGBA(image.Rect(0, 0, 800, 600))
		img.SetRGBA(5, 5, color.RGBA{R: 20, G: 180, B: 255, A: 255})
		var buf bytes.Buffer
		if err := png.Encode(&buf, img); err != nil {
			return err
		}
		return os.WriteFile(p, buf.Bytes(), 0o600)
	}

	mgr := NewManager(ManagerConfig{
		goos:         "darwin",
		macOSVersion: "14.0",
		ControlBin:   fakeBin,
		runCLICommandFn: func(_ context.Context, _ string, args []string) (cliExecResult, error) {
			if len(args) > 0 && args[0] == "screenshot" {
				for i := 0; i < len(args)-1; i++ {
					if args[i] == "-o" {
						if err := writeDummyPNG(args[i+1]); err != nil {
							return cliExecResult{}, err
						}
					}
				}
				return cliExecResult{Stdout: `{"window":{"windowId":88,"appName":"Finder","title":"Downloads","bounds":{"w":800,"h":600}}}`}, nil
			}
			return cliExecResult{Stdout: `{"ok":true}`}, nil
		},
	})

	subModel := &scriptedModel{
		responses: []*adkmodel.LLMResponse{
			{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
				genai.NewPartFromFunctionCall("computer_ctl", map[string]any{"args": []any{"screenshot", "--window", "88", "--retina"}}),
			}}},
			{Content: genai.NewContentFromText("已截取 Finder 窗口原图。", genai.RoleModel)},
		},
	}

	persistent, err := tukaruntime.NewPersistentServices(context.Background(), filepath.Join(t.TempDir(), "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = persistent.Close() })

	parentVision := subagentvision.NewImageBroker()
	compTool, err := NewTool(ToolConfig{
		SessionService: persistent.Sessions,
		RunLogDir:      t.TempDir(),
		Manager:        mgr,
		Model:          subModel,
		Images:         parentVision,
	})
	if err != nil {
		t.Fatalf("NewTool: %v", err)
	}

	parentModel := &parentDesktopVisionModel{}
	parentAgent, err := llmagent.New(llmagent.Config{
		Name:                 "parent",
		Model:                &subagentvision.FallbackModel{Inner: parentModel, Images: parentVision},
		Tools:                []adktool.Tool{compTool},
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

	var toolOutput ComputerAgentOutput
	for ev, runErr := range parentRunner.Run(
		context.Background(),
		"u1",
		"sess-desktop-vision",
		genai.NewContentFromText("show me Finder", genai.RoleUser),
		agent.RunConfig{},
	) {
		if runErr != nil {
			t.Fatalf("parentRunner.Run: %v", runErr)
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

	if len(toolOutput.Screenshots) != 1 {
		t.Fatalf("screenshots=%v", toolOutput.Screenshots)
	}
	if !slices.Equal(parentModel.imagesPerCall, []int{0, 0}) {
		t.Fatalf("parentModel.imagesPerCall = %v, want [0 0]", parentModel.imagesPerCall)
	}
	if parentModel.headersPerCall[1] != "" {
		t.Fatalf("unexpected desktop parent header: %q", parentModel.headersPerCall[1])
	}
}
