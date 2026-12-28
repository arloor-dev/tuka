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
	"google.golang.org/adk/v2/session"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

type parentVisionCaptureModel struct {
	async          bool
	calls          int
	imagesPerCall  []int
	headersPerCall []string
	images         [][]byte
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
				m.images = append(m.images, p.InlineData.Data)
			}
			if strings.Contains(p.Text, "subagent screenshot source=") {
				headers = append(headers, p.Text)
			}
		}
	}
	m.imagesPerCall = append(m.imagesPerCall, imgCount)
	m.headersPerCall = append(m.headersPerCall, strings.Join(headers, "\n"))

	return func(yield func(*adkmodel.LLMResponse, error) bool) {
		switch call {
		case 1:
			args := map[string]any{
				"task": "Open dashboard and take a clean screenshot",
				"url":  "https://example.com/dashboard",
			}
			if m.async {
				args["background"] = true
			}
			yield(&adkmodel.LLMResponse{
				Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{
					FunctionCall: &genai.FunctionCall{
						ID:   "call-browser-1",
						Name: ToolName,
						Args: args,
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
	selected bool
	calls    int
}

func (*twoShotBrowserSubagentModel) Capabilities() adkmodel.Capabilities {
	return adkmodel.Capabilities{}
}

func (*twoShotBrowserSubagentModel) Name() string { return "two-shot-browser-subagent" }

func (m *twoShotBrowserSubagentModel) GenerateContent(_ context.Context, req *adkmodel.LLMRequest, _ bool) iter.Seq2[*adkmodel.LLMResponse, error] {
	m.calls++
	call := m.calls
	return func(yield func(*adkmodel.LLMResponse, error) bool) {
		switch call {
		case 1:
			yield(&adkmodel.LLMResponse{
				UsageMetadata: &genai.GenerateContentResponseUsageMetadata{PromptTokenCount: 11, CandidatesTokenCount: 3},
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
				UsageMetadata: &genai.GenerateContentResponseUsageMetadata{PromptTokenCount: 11, CandidatesTokenCount: 3},
				Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{
					FunctionCall: &genai.FunctionCall{
						ID:   "ab-2",
						Name: "agent_browser",
						Args: map[string]any{"args": []any{"screenshot"}},
					},
				}}},
			}, nil)
		default:
			summary := "仪表盘见 shot-1.png 和 shot-2.png。"
			if m.selected {
				var latest string
				for _, c := range req.Contents {
					for _, p := range c.Parts {
						if fr := p.FunctionResponse; fr != nil && fr.Name == "agent_browser" {
							latest, _ = fr.Response["screenshot_path"].(string)
						}
					}
				}
				refs, _ := json.Marshal([]string{latest, "./screenshots/shot-1.png"})
				summary += "\n<selected_screenshots>" + string(refs) + "</selected_screenshots>"
			}
			yield(&adkmodel.LLMResponse{
				UsageMetadata: &genai.GenerateContentResponseUsageMetadata{PromptTokenCount: 11, CandidatesTokenCount: 3},
				Content:       genai.NewContentFromText(summary, genai.RoleModel),
				TurnComplete:  true,
			}, nil)
		}
	}
}

func TestBrowserSubagentScreenshotSelection(t *testing.T) {
	for _, mode := range []string{"sync", "selected", "inline", "inline-turn-steer", "async", "async-queued-cancel"} {
		t.Run(mode, func(t *testing.T) { testParentVision(t, mode) })
	}
}

func testParentVision(t *testing.T, mode string) {
	queued := mode == "async-queued-cancel"
	async := mode == "async" || queued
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

	controls := controlrun.New()
	var holder *controlrun.Lease
	if queued {
		holder, err = controls.Begin(t.Context(), "alice", "holder", ToolName, "")
		if err != nil {
			t.Fatal(err)
		}
		defer holder.Finish(nil)
	}
	steer := hitl.NewSteerBroker()
	if _, err := steer.Enqueue("alice", "conv-parent-vision", "check the title"); err != nil {
		t.Fatal(err)
	}
	var progress, screenshots int
	var tokens int64
	parentVision := subagentvision.NewImageBroker()
	parentVision.RunDirs = []string{t.TempDir()}
	browserTool, err := NewTool(ToolConfig{
		Steer: steer,
		OnProgress: func(user, sid, inv, id string, _ int, action string) {
			if user != "alice" || sid != "conv-parent-vision" || inv == "" || id != "call-browser-1" || action == "" {
				t.Errorf("wrong live progress: %s %s %s %s %s", user, sid, inv, id, action)
			}
			progress++
		},
		OnScreenshot:   func(_, _, _, _ string, _ int, _, _ string) { screenshots++ },
		OnUsage:        func(_, _, _, _ string, usage subagentrun.UsageSummary) { tokens = usage.TotalTokens },
		ControlRuns:    controls,
		SessionService: persistent.Sessions,
		Manager:        m,
		Model:          &twoShotBrowserSubagentModel{selected: mode == "selected"},
		Images:         parentVision,
		RunLogDir:      parentVision.RunDirs[0],
	})
	if err != nil {
		t.Fatalf("NewTool: %v", err)
	}

	parentModel := &parentVisionCaptureModel{async: async}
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
		ctx, run = tasks.Bind(ctx, asynctask.Owner{App: "tuka-test", User: "alice", Session: "conv-parent-vision", Agent: "parent"}, asynctask.Origin{}, true, false)
	}
	var toolOutput BrowserAgentOutput
	for ev, runErr := range parentRunner.Run(
		ctx,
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
					receipt = p.FunctionResponse.Response
					raw, _ := json.Marshal(receipt)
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
		if progress == 0 || screenshots == 0 || tokens == 0 {
			t.Fatalf("background subagent did not keep updating original subagent card: %d/%d/%d", progress, screenshots, tokens)
		}
		if task.Status != "succeeded" || task.Usage == nil || task.Usage.TotalTokens != 42 {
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
	if !async && (progress == 0 || screenshots != 2 || tokens != 42) {
		t.Fatalf("missing inline events: %d/%d/%d", progress, screenshots, tokens)
	}
	wantPending := async || mode == "inline-turn-steer"
	if pending := steer.Pending("alice", "conv-parent-vision"); (len(pending) != 0) != wantPending {
		t.Fatalf("wrong steer owner: mode=%s pending=%v", mode, pending)
	}
	if len(toolOutput.Screenshots) != 2 {
		t.Fatalf("expected 2 total screenshots, got %v", toolOutput.Screenshots)
	}

	want := []int{0, 0, 0}
	if mode == "selected" {
		want[1] = 2
		if toolOutput.Summary != "仪表盘见 shot-1.png 和 shot-2.png。" || !slices.Equal(toolOutput.SelectedShots, []string{toolOutput.Screenshots[1], toolOutput.Screenshots[0]}) {
			t.Fatalf("unexpected selection: %+v", toolOutput)
		}
		for i, path := range toolOutput.SelectedShots {
			expected, err := subagentvision.PrepareImage(path, subagentvision.PrepareOptions{})
			if err != nil || i >= len(parentModel.images) || !bytes.Equal(expected.Data, parentModel.images[i]) {
				t.Fatalf("image %d does not match %s: %v", i+1, path, err)
			}
		}
		headers := parentModel.headersPerCall[1]
		if !strings.Contains(headers, "shot-2.png") || strings.Index(headers, "shot-2.png") >= strings.Index(headers, "shot-1.png") {
			t.Fatalf("wrong image order: %s", headers)
		}
	} else if parentModel.headersPerCall[1] != "" {
		t.Fatalf("unexpected parent header: %q", parentModel.headersPerCall[1])
	}
	if !slices.Equal(parentModel.imagesPerCall, want) {
		t.Fatalf("parentModel.imagesPerCall = %v, want %v", parentModel.imagesPerCall, want)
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
