package codingagent

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"runtime"
	"slices"
	"strings"
	"sync"

	"github.com/arloor/tuka/daemon/internal/agentworker"
	"github.com/arloor/tuka/daemon/internal/asynctask"
	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/hitl"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/subagentrun"
	"github.com/arloor/tuka/daemon/internal/tools"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"google.golang.org/genai"
)

// Shared across providers and runtime reloads. Only the owner removes a key.
var busy sync.Map

func acquire(ctx context.Context, root string, queued func()) (func(), error) {
	if runtime.GOOS == "windows" || runtime.GOOS == "darwin" {
		root = strings.ToLower(root)
	}
	done := make(chan struct{})
	for {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		other, loaded := busy.LoadOrStore(root, done)
		if !loaded {
			return func() { busy.Delete(root); close(done) }, nil
		}
		if queued != nil {
			queued()
			queued = nil
		}
		select {
		case <-ctx.Done():
			return nil, ctx.Err()
		case <-other.(chan struct{}):
		}
	}
}

func (cfg ToolConfig) run(parent agent.Context, p Parent, j *subagentrun.Run, c *asynctask.Capture, root, prompt string) (out CodingAgentOutput, err error) {
	out = CodingAgentOutput{
		Model: subagentrun.ModelName(parent, cfg.Model, cfg.Model.Name()),
		RunID: j.ID, SubagentSessionID: j.ID, SubagentAppName: SubagentName,
		ChangedFiles: []string{}, Verification: []Verification{}, Blockers: []string{}, StepRecords: []subagentrun.StepRecord{},
	}
	defer func() {
		out.Usage = j.Usage()
		out.Compaction = j.Compaction()
		status := "succeeded"
		switch {
		case errors.Is(err, context.Canceled):
			status = "cancelled"
			out.StopReason = "cancelled"
		case errors.Is(err, context.DeadlineExceeded) || out.StopReason == "timeout":
			status = "timed_out"
			out.StopReason = "timeout"
		case err != nil:
			status = "failed"
			out.StopReason = "error"
		case out.Partial:
			status = "partial"
		default:
			out.StopReason = "completed"
		}
		if err != nil {
			out.Blockers = append(out.Blockers, err.Error())
			out.Partial = true
		}
		if out.Summary == "" {
			out.Summary = fmt.Sprintf("coding_agent: %s (%d steps)", out.StopReason, out.Steps)
		}
		finishErr := j.Finish(parent, map[string]any{"status": status, "stop_reason": out.StopReason, "changed_files": out.ChangedFiles, "usage": out.Usage})
		if err == nil {
			err = finishErr
		}
	}()
	ctx := asynctask.WithRun(parent, nil)
	compact := compactionbridge.RunnerConfig(cfg.Compaction)
	if compact != nil && compact.Summarizer != nil {
		compact.Summarizer = agentworker.WithSummaryUsage(compact.Summarizer, func(usage *genai.GenerateContentResponseUsageMetadata) { j.RecordUsage(usage, nil) })
	}
	if b, ok := cfg.Model.(interface {
		BindWorker(context.Context, int32, int) (context.Context, int)
	}); ok {
		threshold := 0
		if cfg.Compaction != nil {
			threshold = cfg.Compaction.TokenThreshold
		}
		ctx, _ = b.BindWorker(ctx, cfg.MaxOutputTokens, threshold)
	}
	progress := func(step int, action string) {
		if c != nil {
			c.Progress(step, action)
		}
		if cfg.OnProgress != nil {
			cfg.OnProgress(p, step, action)
		}
	}
	release, err := acquire(ctx, root, func() { progress(0, "queued") })
	if err != nil {
		return out, err
	}
	defer release()
	if c != nil {
		c.BindJournal(j.ScreenshotDir)
		c.Started()
	}
	progress(0, "running")
	j.SetOnUsage(func(u subagentrun.UsageSummary) {
		if c != nil {
			c.Usage(p.Session, p.Invocation, p.Call, u)
		}
		if cfg.OnUsage != nil {
			cfg.OnUsage(p, u)
		}
	})
	var publish func(*session.Event)
	if cfg.NewEventStream != nil {
		publish = cfg.NewEventStream(p)
	}
	var mu sync.Mutex
	steps := map[string]subagentrun.StepRecord{}
	before := func(tc agent.Context, t tool.Tool, args map[string]any) (map[string]any, error) {
		mu.Lock()
		defer mu.Unlock()
		path, _ := args["path"].(string)
		action := strings.TrimSpace(t.Name() + " " + path)
		if t.Name() == "shell" {
			action = fmt.Sprint("shell: ", args["command"])
		}
		action = strings.Join(strings.Fields(action), " ")
		if runes := []rune(action); len(runes) > 200 {
			action = string(runes[:200]) + "…"
		}
		out.Steps++
		record := subagentrun.StepRecord{Step: out.Steps, Action: action}
		steps[tc.FunctionCallID()] = record
		out.StepRecords = append(out.StepRecords, record)
		j.Record("step", map[string]any{"step": out.Steps, "action": action})
		progress(out.Steps, action)
		return nil, nil
	}
	after := func(tc agent.Context, t tool.Tool, args, result map[string]any, toolErr error) (map[string]any, error) {
		mu.Lock()
		defer mu.Unlock()
		record, ok := steps[tc.FunctionCallID()]
		if !ok {
			return nil, nil
		}
		delete(steps, tc.FunctionCallID())
		out.track(t.Name(), args, result, toolErr)
		progress(record.Step, record.Action)
		return nil, nil
	}
	steer := func(tc agent.Context, req *model.LLMRequest) (*model.LLMResponse, error) {
		if cfg.Steer != nil {
			all, _ := cfg.Steer.ConsumeForInvocationUntil(p.User, p.Session, ToolName+":"+p.Invocation+":"+p.Call, ToolName, c.InlineDone())
			if len(all) > 0 {
				hitl.InjectSteeringIntoRequest(req, all)
			}
		}
		return nil, nil
	}
	run := func(runCtx context.Context, phase, message string, available []tool.Tool, limit int) (string, error) {
		ws, err := cfg.Workspace.Plugin(cfg.Sessions)
		if err != nil {
			return "", err
		}
		child, err := llmagent.New(llmagent.Config{
			Name: SubagentName, Instruction: instruction, Mode: llmagent.ModeChat,
			Model: &subagentrun.Model{LLM: cfg.Model, Run: j, Phase: phase}, Tools: available,
			GenerateContentConfig:    &genai.GenerateContentConfig{MaxOutputTokens: cfg.MaxOutputTokens},
			DisallowTransferToParent: true, DisallowTransferToPeers: true,
			BeforeModelCallbacks: []llmagent.BeforeModelCallback{cfg.Workspace.BeforeModel, steer},
			BeforeToolCallbacks:  []llmagent.BeforeToolCallback{cfg.Workspace.BeforeTool, before},
			AfterToolCallbacks:   []llmagent.AfterToolCallback{after},
			OnToolErrorCallbacks: []llmagent.OnToolErrorCallback{func(tc agent.Context, t tool.Tool, args map[string]any, e error) (map[string]any, error) {
				after(tc, t, args, nil, e)
				return tools.RecoverToolError(tc, t, args, e)
			}},
		})
		if err != nil {
			return "", err
		}
		r, err := runner.New(runner.Config{
			AppName: SubagentName, Agent: child, SessionService: cfg.Sessions,
			Compaction: compact, PluginConfig: runner.PluginConfig{Plugins: []*plugin.Plugin{ws}},
		})
		if err != nil {
			return "", err
		}
		var text string
		for ev, e := range r.Run(runCtx, p.User, j.ID, genai.NewContentFromText(message, genai.RoleUser), agent.RunConfig{StreamingMode: agent.StreamingModeSSE, MaxLLMCalls: limit}) {
			if ev != nil {
				if publish != nil {
					publish(ev)
				}
				if raw, ok := ev.CustomMetadata[contracts.CompactionStatusMetadataKey].(map[string]any); ok {
					status, _ := raw["status"].(string)
					n := func(k string) int { v, _ := raw[k].(int); return v }
					info := j.RecordCompaction(agentworker.CompactionEvent{Status: status, BudgetBefore: n("budget_before"), BudgetAfter: n("budget_after"), Threshold: n("threshold"), EventCount: n("event_count")})
					if c != nil {
						c.Compaction(info)
					}
					if cfg.OnCompaction != nil {
						cfg.OnCompaction(p, info)
					}
				}
				if !ev.Partial && ev.Content != nil && ev.Content.Role == genai.RoleModel {
					var b strings.Builder
					for _, part := range ev.Content.Parts {
						if part != nil && !part.Thought {
							b.WriteString(part.Text)
						}
					}
					text = strings.TrimSpace(b.String())
				}
			}
			if e != nil {
				return text, e
			}
		}
		return text, runCtx.Err()
	}
	out.Summary, err = run(ctx, "execute", prompt, cfg.Tools, cfg.MaxLLMCalls)
	if parent.Err() != nil {
		return out, parent.Err()
	}
	switch {
	case errors.Is(err, context.DeadlineExceeded):
		out.StopReason = "timeout"
	case errors.Is(err, agent.ErrLLMCallsLimitExceeded):
		out.StopReason = "max_llm_calls"
	default:
		if err == nil && out.Summary == "" {
			err = errors.New("no final coding report")
		}
		return out, err
	}
	out.Partial = true
	out.Blockers = append(out.Blockers, out.StopReason)
	_, repairErr := tukaruntime.CloseInterruptedToolCalls(ctx, cfg.Sessions, SubagentName, p.User, j.ID)
	if repairErr == nil {
		out.Summary, repairErr = run(ctx, "summary", out.StopReason+"\n最终汇报", nil, 1)
	}
	if repairErr != nil {
		out.Blockers = append(out.Blockers, repairErr.Error())
	}
	return out, parent.Err()
}

func (out *CodingAgentOutput) track(name string, args, result map[string]any, err error) {
	if name == "shell" {
		cmd, _ := args["command"].(string)
		v := Verification{Command: cmd}
		raw, _ := json.Marshal(result)
		_ = json.Unmarshal(raw, &v)
		if err != nil {
			v.Error = err.Error()
		}
		out.Verification = append(out.Verification, v)
		return
	}
	if err != nil || result["error"] != nil {
		return
	}
	add := func(path string) {
		if path != "" && !slices.Contains(out.ChangedFiles, path) {
			out.ChangedFiles = append(out.ChangedFiles, path)
		}
	}
	switch name {
	case "Edit", "Write":
		path, _ := result["path"].(string)
		if path == "" {
			path, _ = args["path"].(string)
		}
		add(path)
	case "apply_patch":
		var patch tools.ApplyPatchOutput
		raw, _ := json.Marshal(result)
		if json.Unmarshal(raw, &patch) == nil {
			for _, change := range patch.Changes {
				add(change.Path)
				add(change.MoveTo)
			}
		}
	}
}
