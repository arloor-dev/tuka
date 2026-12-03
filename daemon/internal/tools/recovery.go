package tools

import (
	"errors"

	"google.golang.org/adk/v2/agent"
	adktool "google.golang.org/adk/v2/tool"
)

// RecoverToolError converts Tuke's safe, provider-independent tool failures
// into ordinary function responses. ADK can then give the model a chance to
// retry, use a different tool, or explain the limitation instead of treating
// the tool failure as the terminal result of the workflow.
//
// Run cancellation is deliberately not recovered: once the parent context is
// cancelled there is no valid model continuation to execute.
func RecoverToolError(ctx agent.Context, _ adktool.Tool, _ map[string]any, err error) (map[string]any, error) {
	if err == nil {
		return nil, nil
	}
	if ctx != nil && ctx.Err() != nil {
		return nil, ctx.Err()
	}
	var typed *ToolError
	if !errors.As(err, &typed) {
		return nil, nil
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
