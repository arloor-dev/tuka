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
	"time"

	"github.com/arloor/tuka/daemon/internal/asynctask"
	"github.com/arloor/tuka/daemon/internal/controlrun"
	"github.com/arloor/tuka/daemon/internal/hitl"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/subagentrun"
	"github.com/arloor/tuka/daemon/internal/subagentvision"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	adkmodel "google.golang.org/adk/v2/model"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

type parentDesktopVisionModel struct {
	async          bool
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
			if strings.Contains(p.Text, "subagent screenshot source=") {
				headers = append(headers, p.Text)
			}
		}
	}
	m.imagesPerCall = append(m.imagesPerCall, imgCount)
	m.headersPerCall = append(m.headersPerCall, strings.Join(headers, "\n"))

	return func(yield func(*adkmodel.LLMResponse, error) bool) {
		if call == 1 {
			args := map[string]any{"task": "Capture the Finder window screenshot", "app": "Finder"}
			if m.async {
				args["background"] = true
			}
			yield(&adkmodel.LLMResponse{
				Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{
					FunctionCall: &genai.FunctionCall{
						ID:   "call-comp-1",
						Name: ToolName,
						Args: args,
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

func TestComputerSubagentScreenshotSelection(t *testing.T) {
	for _, mode := range []string{"sync", "selected", "inline", "inline-turn-steer", "async", "async-queued-cancel"} {
		t.Run(mode, func(t *testing.T) { testParentVision(t, mode) })
	}
}

func testParentVision(t *testing.T, mode string) {
	queued := mode == "async-queued-cancel"
	async := mode == "async" || queued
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

	summary := "已截取 Finder 窗口原图。"
	if mode == "selected" {
		summary += `
<selected_screenshots>["shot-1.png"]</selected_screenshots>`
	}
	subModel := &scriptedModel{
		responses: []*adkmodel.LLMResponse{
			{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
				genai.NewPartFromFunctionCall("computer_ctl", map[string]any{"args": []any{"screenshot", "--window", "88", "--retina"}}),
			}}},
			{Content: genai.NewContentFromText(summary, genai.RoleModel)},
		},
	}

	for _, r := range subModel.responses {
		r.UsageMetadata = &genai.GenerateContentResponseUsageMetadata{PromptTokenCount: 11, CandidatesTokenCount: 3}
	}

	persistent, err := tukaruntime.NewPersistentServices(context.Background(), filepath.Join(t.TempDir(), "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = persistent.Close() })

	controls := controlrun.New()
	var holder *controlrun.Lease
	if queued {
		holder, err = controls.Begin(t.Context(), "u1", "holder", ToolName, "")
		if err != nil {
			t.Fatal(err)
		}
		defer holder.Finish(nil)
	}
	steer := hitl.NewSteerBroker()
	if _, err := steer.Enqueue("u1", "sess-desktop-vision", "check the title"); err != nil {
		t.Fatal(err)
	}
	var progress, screenshots int
	var tokens int64
	parentVision := subagentvision.NewImageBroker()
	parentVision.RunDirs = []string{t.TempDir()}
	compTool, err := NewTool(ToolConfig{
		Steer: steer,
		OnProgress: func(user, sid, inv, id string, _ int, action string) {
			if user != "u1" || sid != "sess-desktop-vision" || inv == "" || id != "call-comp-1" || action == "" {
				t.Errorf("wrong live progress: %s %s %s %s %s", user, sid, inv, id, action)
			}
			progress++
		},
		OnScreenshot:   func(_, _, _, _ string, _ int, _, _ string) { screenshots++ },
		OnUsage:        func(_, _, _, _ string, usage subagentrun.UsageSummary) { tokens = usage.TotalTokens },
		ControlRuns:    controls,
		SessionService: persistent.Sessions,
		RunLogDir:      parentVision.RunDirs[0],
		Manager:        mgr,
		Model:          subModel,
		Images:         parentVision,
	})
	if err != nil {
		t.Fatalf("NewTool: %v", err)
	}

	parentModel := &parentDesktopVisionModel{async: async}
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

	ctx := context.Background()
	var run *asynctask.Run
	var receipt map[string]any
	if mode == "inline-turn-steer" {
		ctx = hitl.WithTurnInterruptSteer(ctx)
	}
	if mode != "sync" && mode != "selected" {
		tasks := asynctask.New(persistent.DB(), persistent.Sessions, nil)
		if err := tasks.Recover(ctx); err != nil {
			t.Fatal(err)
		}
		defer tasks.Close(ctx)
		ctx, run = tasks.Bind(ctx, asynctask.Owner{App: "tuka-test", User: "u1", Session: "sess-desktop-vision", Agent: "parent"}, asynctask.Origin{}, true, false)
	}
	var toolOutput ComputerAgentOutput
	for ev, runErr := range parentRunner.Run(
		ctx,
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
					receipt = p.FunctionResponse.Response
					raw, _ := json.Marshal(receipt)
					_ = json.Unmarshal(raw, &toolOutput)
				}
			}
		}
	}

	if async {
		id, _ := receipt["task_id"].(string)
		if id == "" || !asynctask.IsReceipt(receipt) || len(toolOutput.Screenshots) != 0 {
			t.Fatal("expected only a task receipt")
		}
		if queued {
			deadline := time.Now().Add(5 * time.Second)
			for !strings.Contains(run.M.Snapshot(run.Owner)[0].Action, "排队中") {
				if time.Now().After(deadline) {
					t.Fatal("missing controller queue state")
				}
				time.Sleep(10 * time.Millisecond)
			}
			if _, err := run.M.Cancel(run.Owner, id); err != nil {
				t.Fatal(err)
			}
		}
		if _, err := run.Wait(ctx, []string{id}, true, 10*time.Second); err != nil {
			t.Fatal(err)
		}
		out, err := run.M.Output(run.Owner, id, "", nil, 0)
		if err != nil {
			t.Fatal(err)
		}
		task := out["task"].(asynctask.View)
		if queued {
			if screenshots != 0 || tokens != 0 || task.Status != "cancelled" || task.Usage != nil || task.ScreenshotCount != 0 || holder.Context().Err() != nil {
				t.Fatalf("queue cancel affected lease holder or ran worker: %+v (%d/%d/%d)", task, progress, screenshots, tokens)
			}
			return
		}
		if progress == 0 || screenshots == 0 || tokens != 28 {
			t.Fatalf("background subagent did not keep updating original subagent card: %d/%d/%d", progress, screenshots, tokens)
		}
		if task.Status != "succeeded" || task.Usage == nil || task.Usage.TotalTokens != 28 {
			t.Fatalf("unexpected status or cumulative usage: %s %+v", task.Status, task.Usage)
		}
		raw, err := json.Marshal(out["result"])
		if err != nil {
			t.Fatal(err)
		}
		if err = json.Unmarshal(raw, &toolOutput); err != nil {
			t.Fatal(err)
		}
		if toolOutput.Usage == nil || *toolOutput.Usage != *task.Usage {
			t.Fatal("result and status usage differ")
		}
		if len(toolOutput.ScreenshotDetails) != len(toolOutput.Screenshots) {
			t.Fatal("missing screenshot details in background result")
		}
		for i, path := range toolOutput.Screenshots {
			if !filepath.IsAbs(path) || toolOutput.ScreenshotDetails[i].Path != path {
				t.Fatalf("screenshot path mismatch: %q", path)
			}
			data, err := os.ReadFile(path)
			if err != nil {
				t.Fatal(err)
			}
			if _, err = png.DecodeConfig(bytes.NewReader(data)); err != nil {
				t.Fatal(err)
			}
		}
	}
	if !async && (progress == 0 || screenshots != 1 || tokens != 28) {
		t.Fatalf("missing inline events: %d/%d/%d", progress, screenshots, tokens)
	}
	wantPending := async || mode == "inline-turn-steer"
	if pending := steer.Pending("u1", "sess-desktop-vision"); (len(pending) != 0) != wantPending {
		t.Fatalf("wrong steer owner: mode=%s pending=%v", mode, pending)
	}
	if len(toolOutput.Screenshots) != 1 {
		t.Fatalf("screenshots=%v", toolOutput.Screenshots)
	}
	if mode == "selected" {
		if !slices.Equal(parentModel.imagesPerCall, []int{0, 1}) || !strings.Contains(parentModel.headersPerCall[1], "shot-1.png") || toolOutput.Summary != "已截取 Finder 窗口原图。" {
			t.Fatalf("missing selection: %v %+v", parentModel.imagesPerCall, toolOutput)
		}
		return
	}
	if !slices.Equal(parentModel.imagesPerCall, []int{0, 0}) {
		t.Fatalf("parentModel.imagesPerCall = %v, want [0 0]", parentModel.imagesPerCall)
	}
	if parentModel.headersPerCall[1] != "" {
		t.Fatalf("unexpected desktop parent header: %q", parentModel.headersPerCall[1])
	}
}
