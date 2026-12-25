package contracts

import (
	"context"
	"errors"
	"fmt"
	"time"
)

// ErrorCode is the stable, provider-neutral classification returned by the
// model boundary. Callers should branch on this value rather than provider
// status text.
type ErrorCode string

const (
	ErrInvalidArgument       ErrorCode = "invalid_argument"
	ErrAuthRequired          ErrorCode = "auth_required"
	ErrPermissionDenied      ErrorCode = "permission_denied"
	ErrRateLimited           ErrorCode = "rate_limited"
	ErrTimeout               ErrorCode = "timeout"
	ErrCancelled             ErrorCode = "cancelled"
	ErrOutputLimit           ErrorCode = "output_limit"
	ErrProviderProtocol      ErrorCode = "provider_protocol_error"
	ErrUnsupportedCapability ErrorCode = "unsupported_capability"
	ErrBudgetExceeded        ErrorCode = "budget_exceeded"
	ErrModelSwitchContext    ErrorCode = "model_switch_context_exceeded"
	ErrUnavailable           ErrorCode = "unavailable"
	ErrInternal              ErrorCode = "internal"
)

const (
	ErrorDetailUserMessage = "user_message"
)

// Error is safe to return across the model boundary. Cause is deliberately
// excluded from JSON and Error() so a credential resolver cannot accidentally
// expose secret material through ordinary logs or API responses.
type Error struct {
	Code      ErrorCode `json:"code"`
	Message   string    `json:"message"`
	Retryable bool      `json:"retryable,omitempty"`
	// RetryAfter is an optional provider hint used internally by resilience
	// decorators. It is not serialized across the model boundary.
	RetryAfter time.Duration  `json:"-"`
	Details    map[string]any `json:"details,omitempty"`
	Cause      error          `json:"-"`
}

func (e *Error) Error() string {
	if e == nil {
		return "<nil>"
	}
	if e.Message == "" {
		return string(e.Code)
	}
	return fmt.Sprintf("%s: %s", e.Code, e.Message)
}

func (e *Error) Unwrap() error { return e.Cause }

// TukaError is kept as a descriptive alias for consumers that prefer a
// repository-specific name.
type TukaError = Error

func E(code ErrorCode, message string, cause error) *Error {
	return &Error{Code: code, Message: message, Cause: cause}
}

func CodeOf(err error) ErrorCode {
	var target *Error
	if errors.As(err, &target) {
		return target.Code
	}
	return ErrInternal
}

// ContextError preserves timeout versus explicit cancellation semantics.
func ContextError(operation string, cause error) *Error {
	if errors.Is(cause, context.DeadlineExceeded) {
		return E(ErrTimeout, operation+" timed out", cause)
	}
	return E(ErrCancelled, operation+" cancelled", cause)
}
