package openaioauth

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"testing"
	"time"
)

func makeTestJWT(t *testing.T, payload map[string]any) string {
	t.Helper()
	hdr := base64.RawURLEncoding.EncodeToString([]byte(`{"alg":"RS256","typ":"JWT"}`))
	raw, err := json.Marshal(payload)
	if err != nil {
		t.Fatalf("marshal jwt payload: %v", err)
	}
	body := base64.RawURLEncoding.EncodeToString(raw)
	return hdr + "." + body + ".sig"
}

func TestQueryLocalCodexUsage_NotFound(t *testing.T) {
	snap, err := QueryLocalCodexUsage(context.Background(), nil, CodexUsageOptions{
		AuthFilePath: filepath.Join(t.TempDir(), "missing-auth.json"),
	})
	if err != nil {
		t.Fatalf("unexpected err: %v", err)
	}
	if snap.Available || snap.Reason != "not_found" {
		t.Fatalf("unexpected snapshot: %+v", snap)
	}
}

func TestQueryLocalCodexUsage_ExpiredTokenStillMatchesAccount(t *testing.T) {
	now := time.Date(2026, 12, 16, 10, 0, 0, 0, time.UTC)
	dir := t.TempDir()
	authPath := filepath.Join(dir, "auth.json")
	accessToken := makeTestJWT(t, map[string]any{
		"exp": now.Add(-time.Hour).Unix(),
		"https://api.openai.com/profile": map[string]any{
			"email": "User@Example.com",
			"name":  "Demo User",
		},
		"https://api.openai.com/auth": map[string]any{
			"chatgpt_account_id": "ws-123",
			"chatgpt_plan_type":  "prolite",
		},
	})
	raw, _ := json.Marshal(map[string]any{
		"auth_mode": "chatgpt",
		"tokens": map[string]any{
			"access_token": accessToken,
			"account_id":   "ws-123",
		},
	})
	if err := os.WriteFile(authPath, raw, 0o600); err != nil {
		t.Fatalf("write auth.json: %v", err)
	}

	accounts := []AccountSummary{
		{ID: "acct-other", Active: true, Email: "other@example.com"},
		{ID: "acct-match", Active: false, Email: "user@example.com"},
	}
	snap, err := QueryLocalCodexUsage(context.Background(), accounts, CodexUsageOptions{
		AuthFilePath: authPath,
		Now:          func() time.Time { return now },
	})
	if err != nil {
		t.Fatalf("unexpected err: %v", err)
	}
	if snap.Available || snap.Reason != "token_expired" {
		t.Fatalf("expected token_expired, got %+v", snap)
	}
	if snap.MatchedAccountID != "acct-match" {
		t.Fatalf("matchedAccountId = %q, want acct-match", snap.MatchedAccountID)
	}
	if snap.Email != "User@Example.com" || snap.PlanType != "prolite" {
		t.Fatalf("unexpected identity fields: %+v", snap)
	}
}

func TestQueryLocalCodexUsage_SuccessAndAccountMatching(t *testing.T) {
	now := time.Date(2026, 12, 16, 10, 0, 0, 0, time.UTC)
	var gotAuth, gotAcctID string
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		gotAuth = r.Header.Get("Authorization")
		gotAcctID = r.Header.Get("ChatGPT-Account-Id")
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{
			"account_id": "09f00b9f-d630-4e9e-802f-24d3065763f5",
			"email": "njuliugh@gmail.com",
			"plan_type": "prolite",
			"rate_limit": {
				"allowed": true,
				"limit_reached": false,
				"primary_window": {
					"used_percent": 9.4,
					"limit_window_seconds": 604800,
					"reset_after_seconds": 541254,
					"reset_at": 1797900452
				},
				"secondary_window": {
					"used_percent": 42,
					"limit_window_seconds": 18000,
					"reset_after_seconds": 7200,
					"reset_at": 0
				}
			},
			"credits": {
				"has_credits": true,
				"unlimited": false,
				"balance": "12.50"
			}
		}`))
	}))
	defer srv.Close()

	dir := t.TempDir()
	authPath := filepath.Join(dir, "auth.json")
	accessToken := makeTestJWT(t, map[string]any{
		"exp": now.Add(24 * time.Hour).Unix(),
		"https://api.openai.com/profile": map[string]any{
			"email": "njuliugh@gmail.com",
			"name":  "few we",
		},
	})
	raw, _ := json.Marshal(map[string]any{
		"auth_mode": "chatgpt",
		"tokens": map[string]any{
			"access_token": accessToken,
			"account_id":   "09f00b9f-d630-4e9e-802f-24d3065763f5",
		},
	})
	if err := os.WriteFile(authPath, raw, 0o600); err != nil {
		t.Fatalf("write auth.json: %v", err)
	}

	accounts := []AccountSummary{
		{ID: "acct-1", Active: false, Email: "other@example.com"},
		{ID: "acct-2", Active: true, Email: "njuliugh@gmail.com", Name: "few we"},
	}

	snap, err := QueryLocalCodexUsage(context.Background(), accounts, CodexUsageOptions{
		AuthFilePath:  authPath,
		UsageEndpoint: srv.URL,
		HTTPClient:    srv.Client(),
		Now:           func() time.Time { return now },
	})
	if err != nil {
		t.Fatalf("QueryLocalCodexUsage: %v", err)
	}
	if gotAuth != "Bearer "+accessToken {
		t.Fatalf("unexpected Authorization header")
	}
	if gotAcctID != "09f00b9f-d630-4e9e-802f-24d3065763f5" {
		t.Fatalf("ChatGPT-Account-Id = %q", gotAcctID)
	}
	if !snap.Available || snap.MatchedAccountID != "acct-2" {
		t.Fatalf("unexpected snapshot: %+v", snap)
	}
	if snap.PlanType != "prolite" || snap.Email != "njuliugh@gmail.com" || snap.Name != "few we" {
		t.Fatalf("unexpected metadata: %+v", snap)
	}
	if len(snap.Windows) != 2 {
		t.Fatalf("windows len = %d, want 2", len(snap.Windows))
	}
	// Shorter window (5h) is sorted before longer window (7d).
	if snap.Windows[0].ID != "secondary" || snap.Windows[0].UsedPercent != 42 || snap.Windows[0].LimitWindowSeconds != 18000 || snap.Windows[0].ResetAt != now.Add(7200*time.Second).Format(time.RFC3339) {
		t.Fatalf("first (5h) window = %+v", snap.Windows[0])
	}
	if snap.Windows[1].ID != "primary" || snap.Windows[1].UsedPercent != 9 || snap.Windows[1].LimitWindowSeconds != 604800 || snap.Windows[1].ResetAt != time.Unix(1797900452, 0).UTC().Format(time.RFC3339) {
		t.Fatalf("second (7d) window = %+v", snap.Windows[1])
	}
	if snap.Credits == nil || !snap.Credits.HasCredits || snap.Credits.Balance != "12.50" {
		t.Fatalf("credits = %+v", snap.Credits)
	}
}

func TestMatchCodexUsageAccount_PriorityAndSafety(t *testing.T) {
	accounts := []AccountSummary{
		{ID: "acct-a", Active: false, Email: "same@example.com", ChatGPTAccountID: "ws-a", Name: "Alice"},
		{ID: "acct-b", Active: true, Email: "same@example.com", ChatGPTAccountID: "ws-b", Name: "Alice"},
		{ID: "acct-c", Active: false, Email: "other@example.com", Name: "Bob"},
	}

	// 1. Exact workspace account ID wins over active flag
	if got := MatchCodexUsageAccount(accounts, "ws-a", "same@example.com", "Alice"); got != "acct-a" {
		t.Fatalf("workspace match = %q, want acct-a", got)
	}
	// 2. Duplicate email without matching workspace ID prefers active account
	if got := MatchCodexUsageAccount(accounts, "ws-unknown", "same@example.com", "Alice"); got != "acct-b" {
		t.Fatalf("email match = %q, want acct-b", got)
	}
	// 3. Different email must NOT fall back to matching same display name
	if got := MatchCodexUsageAccount(accounts, "", "different@example.com", "Bob"); got != "" {
		t.Fatalf("different email matched %q, want empty", got)
	}
	// 4. Name fallback allowed when email is absent
	if got := MatchCodexUsageAccount(accounts, "", "", "Bob"); got != "acct-c" {
		t.Fatalf("name fallback = %q, want acct-c", got)
	}
}
