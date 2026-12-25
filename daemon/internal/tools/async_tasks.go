package tools

import (
	"errors"
	"time"

	"github.com/arloor/tuka/daemon/internal/asynctask"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
)

type waitInput struct {
	IDs     []string `json:"task_ids"`
	WaitFor string   `json:"wait_for,omitempty"`
	Timeout *int     `json:"timeout_seconds,omitempty"`
}

func AsyncTools() ([]tool.Tool, error) {
	wait, err := functiontool.New(functiontool.Config{
		Name:        "await_task",
		Description: "Wait for any (default: first completion) or all (completion) of 1-8 background tasks and return their results (including shell output tails/log paths or subagent results/screenshots). Timeout 0-300 seconds, default 60. Background tasks do not wake an idle session after your turn ends; await dependencies before finishing or cancel unneeded tasks.",
	}, func(ctx agent.Context, in waitInput) (map[string]any, error) {
		r, err := asynctask.Caller(ctx, false)
		if err != nil {
			return nil, err
		}
		seconds := 60
		if in.Timeout != nil {
			seconds = *in.Timeout
		}
		if seconds < 0 || seconds > 300 || in.WaitFor != "" && in.WaitFor != "any" && in.WaitFor != "all" {
			return nil, errors.New("invalid wait options")
		}
		return r.Wait(ctx, in.IDs, in.WaitFor == "all", time.Duration(seconds)*time.Second)
	})
	if err != nil {
		return nil, err
	}
	cancel, err := functiontool.New(functiontool.Config{
		Name:        "cancel_task",
		Description: "Stop one background task when no longer needed. Cannot undo prior effects.",
	}, func(ctx agent.Context, in struct {
		ID string `json:"task_id"`
	}) (asynctask.View, error) {
		r, err := asynctask.Caller(ctx, true)
		if err != nil {
			return asynctask.View{}, err
		}
		return r.M.Cancel(r.Owner, in.ID)
	})
	return []tool.Tool{wait, cancel}, err
}
