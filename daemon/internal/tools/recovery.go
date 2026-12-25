package tools

import (
	"context"
	"errors"

	"github.com/arloor/tuka/daemon/internal/asynctask"

	"github.com/arloor/tuka/daemon/internal/hitl"
	"google.golang.org/adk/v2/agent"
	adktool "google.golang.org/adk/v2/tool"
)

// SteerInterruptedToolMessage is recorded as the tool result when a running
// tool is interrupted immediately by a mid-run user steering message.
const SteerInterruptedToolMessage = "interrupted: cancelled by user steering guidance"

// RecoverToolError converts Tuka's safe, provider-independent tool failures
// into ordinary function responses. ADK can then give the model a chance to
// retry, use a different tool, or explain the limitation instead of treating
// the tool failure as the terminal result of the workflow.
//
// Run cancellation is deliberately not recovered unless the cancellation cause
// is hitl.ErrSteerInterrupted, in which case a structured interrupted response
// is recorded so the tool call closes cleanly before the user's steering turn.
func RecoverToolError(ctx agent.Context, fn adktool.Tool, args map[string]any, err error) (map[string]any, error) {
	if err == nil {
		return nil, nil
	}
	if ctx != nil && ctx.Err() != nil {
		if errors.Is(context.Cause(ctx), hitl.ErrSteerInterrupted) {
			defaults := map[string]any{
				"error":          SteerInterruptedToolMessage,
				"error_code":     string(ErrorCancelled),
				"interrupted_by": "steer",
			}
			result := hitl.TurnToolResult(ctx, ctx.FunctionCallID())
			if len(result) == 0 {
				return defaults, nil
			}
			for key, value := range defaults {
				if _, exists := result[key]; !exists {
					result[key] = value
				}
			}
			return result, nil
		}
		return nil, ctx.Err()
	}
	var typed *ToolError
	if !errors.As(err, &typed) {
		if fn == nil {
			return nil, nil
		}
		switch fn.Name() {
		case "await_task", "task_output", "cancel_task":
		case "shell", "computer_agent", "browser_agent":
			if args["yield_time_ms"] == nil && args["notify_on"] == nil {
				return nil, nil
			}
		default:
			return nil, nil
		}
		code := ErrorInvalidArgument
		if errors.Is(err, asynctask.ErrMissing) {
			code = ErrorNotFound
		} else if errors.Is(err, asynctask.ErrDenied) {
			code = ErrorPermissionDenied
		} else if errors.Is(err, asynctask.ErrOutputExpired) {
			code = "output_expired"
		}
		typed = toolError(code, fn.Name(), "background operation rejected", err)
	}
	result := map[string]any{
		"error":      typed.Error(),
		"error_code": string(typed.Code),
		"retryable":  typed.Retryable,
	}
	if typed.StatusCode > 0 {
		result["status_code"] = typed.StatusCode
	}
	if typed.RequestID != "" {
		result["request_id"] = typed.RequestID
	}
	return result, nil
}
