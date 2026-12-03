// Package tools contains the agent's bounded, framework-friendly built-in tools.
package tools

import (
	"context"
	"errors"
	"fmt"
	"net"
	"strings"
)

// ErrorCode is the stable, provider-independent category of a tool failure.
type ErrorCode string

const (
	ErrorInvalidArgument     ErrorCode = "invalid_argument"
	ErrorAuthRequired        ErrorCode = "auth_required"
	ErrorPermissionDenied    ErrorCode = "permission_denied"
	ErrorNotFound            ErrorCode = "not_found"
	ErrorUnsupportedMedia    ErrorCode = "unsupported_media"
	ErrorUnsupportedEncoding ErrorCode = "unsupported_encoding"
	ErrorRateLimited         ErrorCode = "rate_limited"
	ErrorUnavailable         ErrorCode = "unavailable"
	ErrorTimeout             ErrorCode = "timeout"
	ErrorCancelled           ErrorCode = "cancelled"
	ErrorRedirect            ErrorCode = "redirect_error"
	ErrorProtocol            ErrorCode = "protocol_error"
	ErrorExtract             ErrorCode = "extract_error"
	ErrorOutputLimit         ErrorCode = "output_limit"
)

// ToolError is safe to return through ADK. Detail is deliberately a short,
// non-provider string: request URLs, response bodies, and credentials never
// become part of Error().
type ToolError struct {
	Code       ErrorCode
	Operation  string
	Detail     string
	Retryable  bool
	StatusCode int
	RequestID  string
	cause      error
}

func (e *ToolError) Error() string {
	if e == nil {
		return "<nil>"
	}
	if e.Detail == "" {
		return fmt.Sprintf("%s: %s", e.Operation, e.Code)
	}
	return fmt.Sprintf("%s: %s: %s", e.Operation, e.Code, e.Detail)
}

func (e *ToolError) Unwrap() error { return e.cause }

func toolError(code ErrorCode, operation, detail string, cause error) *ToolError {
	return &ToolError{Code: code, Operation: operation, Detail: detail, cause: cause}
}

func retryableToolError(code ErrorCode, operation, detail string, status int, cause error) *ToolError {
	return &ToolError{
		Code:       code,
		Operation:  operation,
		Detail:     detail,
		Retryable:  true,
		StatusCode: status,
		cause:      cause,
	}
}

// ErrorCodeOf returns the stable category carried by err.
func ErrorCodeOf(err error) (ErrorCode, bool) {
	var target *ToolError
	if !errors.As(err, &target) {
		return "", false
	}
	return target.Code, true
}

func rewriteToolOperation(err error, operation string) error {
	if err == nil || strings.TrimSpace(operation) == "" {
		return err
	}
	var typed *ToolError
	if !errors.As(err, &typed) || typed.Operation == operation {
		return err
	}
	rewritten := *typed
	rewritten.Operation = operation
	return &rewritten
}

func contextToolError(operation string, err error) error {
	switch {
	case errors.Is(err, context.Canceled):
		return toolError(ErrorCancelled, operation, "request was cancelled", err)
	case errors.Is(err, context.DeadlineExceeded):
		return toolError(ErrorTimeout, operation, "request deadline exceeded", err)
	}
	var networkError net.Error
	if errors.As(err, &networkError) && networkError.Timeout() {
		return toolError(ErrorTimeout, operation, "network request timed out", err)
	}
	return retryableToolError(ErrorUnavailable, operation, "network request failed", 0, err)
}
