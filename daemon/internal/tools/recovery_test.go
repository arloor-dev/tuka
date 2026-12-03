package tools

import (
	"errors"
	"testing"
)

func TestRecoverToolErrorReturnsStructuredFailure(t *testing.T) {
	failure := retryableToolError(ErrorRateLimited, "web_search", "provider rate limit exceeded", 429, nil)
	failure.RequestID = "request-1"
	result, err := RecoverToolError(nil, nil, nil, failure)
	if err != nil {
		t.Fatal(err)
	}
	if result["error_code"] != string(ErrorRateLimited) || result["retryable"] != true ||
		result["status_code"] != 429 || result["request_id"] != "request-1" {
		t.Fatalf("unexpected recovery response: %#v", result)
	}
}

func TestRecoverToolErrorLeavesUnknownErrorsToADK(t *testing.T) {
	result, err := RecoverToolError(nil, nil, nil, errors.New("unknown failure"))
	if result != nil || err != nil {
		t.Fatalf("result=%#v err=%v, want ADK fallback", result, err)
	}
}
