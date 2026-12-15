package openaioauth

import (
	"cmp"
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"math"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/arloor/tuka/daemon/internal/hostenv"
)

const (
	DefaultCodexUsageEndpoint = "https://chatgpt.com/backend-api/wham/usage"
	codexUsageUserAgent       = "codex_cli_rs/0.0.0"
	maxCodexAuthFileBytes     = 256 << 10
	maxCodexUsageBodyBytes    = 256 << 10
)

// CodexUsageOptions customizes local Codex CLI usage queries (primarily for tests).
type CodexUsageOptions struct {
	AuthFilePath  string
	UsageEndpoint string
	HTTPClient    *http.Client
	Now           func() time.Time
}

// CodexUsageWindow represents one rolling quota window returned by ChatGPT wham/usage.
type CodexUsageWindow struct {
	ID                 string `json:"id"`
	UsedPercent        int    `json:"usedPercent"`
	LimitWindowSeconds int64  `json:"limitWindowSeconds,omitempty"`
	ResetAt            string `json:"resetAt,omitempty"`
}

// CodexUsageCredits represents optional extra credits info from wham/usage.
type CodexUsageCredits struct {
	HasCredits bool   `json:"hasCredits"`
	Unlimited  bool   `json:"unlimited"`
	Balance    string `json:"balance,omitempty"`
}

// CodexUsageSnapshot is the secret-redacted ChatGPT subscription usage snapshot
// fetched using local Codex CLI credentials (~/.codex/auth.json).
type CodexUsageSnapshot struct {
	Available        bool               `json:"available"`
	Reason           string             `json:"reason,omitempty"`
	Message          string             `json:"message,omitempty"`
	Source           string             `json:"source,omitempty"`
	Email            string             `json:"email,omitempty"`
	Name             string             `json:"name,omitempty"`
	ChatGPTAccountID string             `json:"chatgptAccountId,omitempty"`
	PlanType         string             `json:"planType,omitempty"`
	MatchedAccountID string             `json:"matchedAccountId,omitempty"`
	Allowed          bool               `json:"allowed,omitempty"`
	LimitReached     bool               `json:"limitReached,omitempty"`
	Windows          []CodexUsageWindow `json:"windows,omitempty"`
	Credits          *CodexUsageCredits `json:"credits,omitempty"`
	FetchedAt        string             `json:"fetchedAt,omitempty"`
}

type codexAuthFile struct {
	AuthMode string `json:"auth_mode"`
	Tokens   struct {
		IDToken     string `json:"id_token"`
		AccessToken string `json:"access_token"`
		AccountID   string `json:"account_id"`
	} `json:"tokens"`
}

type codexJWTClaims struct {
	Email   string `json:"email"`
	Name    string `json:"name"`
	Exp     int64  `json:"exp"`
	Profile struct {
		Email string `json:"email"`
		Name  string `json:"name"`
	} `json:"https://api.openai.com/profile"`
	Auth struct {
		ChatGPTAccountID string `json:"chatgpt_account_id"`
		ChatGPTPlanType  string `json:"chatgpt_plan_type"`
	} `json:"https://api.openai.com/auth"`
}

type whamUsageWindow struct {
	UsedPercent        float64 `json:"used_percent"`
	LimitWindowSeconds int64   `json:"limit_window_seconds"`
	ResetAfterSeconds  int64   `json:"reset_after_seconds"`
	ResetAt            int64   `json:"reset_at"`
}

type whamUsageResponse struct {
	AccountID string `json:"account_id"`
	Email     string `json:"email"`
	PlanType  string `json:"plan_type"`
	RateLimit *struct {
		Allowed         bool             `json:"allowed"`
		LimitReached    bool             `json:"limit_reached"`
		PrimaryWindow   *whamUsageWindow `json:"primary_window"`
		SecondaryWindow *whamUsageWindow `json:"secondary_window"`
	} `json:"rate_limit"`
	Credits *struct {
		HasCredits bool            `json:"has_credits"`
		Unlimited  bool            `json:"unlimited"`
		Balance    json.RawMessage `json:"balance"`
	} `json:"credits"`
}

// DefaultCodexAuthPath resolves the local Codex CLI auth.json path ($CODEX_HOME/auth.json or ~/.codex/auth.json).
func DefaultCodexAuthPath() (string, error) {
	if codexHome := strings.TrimSpace(os.Getenv("CODEX_HOME")); codexHome != "" {
		return filepath.Join(codexHome, "auth.json"), nil
	}
	home, err := os.UserHomeDir()
	if err != nil {
		return "", err
	}
	return filepath.Join(home, ".codex", "auth.json"), nil
}

// QueryLocalCodexUsage reads ~/.codex/auth.json strictly read-only, queries ChatGPT's
// wham/usage endpoint, and matches the resolved ChatGPT identity to one of Tuka's
// signed-in Sign in with ChatGPT accounts.
func QueryLocalCodexUsage(ctx context.Context, accounts []AccountSummary, opts CodexUsageOptions) (CodexUsageSnapshot, error) {
	nowFn := opts.Now
	if nowFn == nil {
		nowFn = time.Now
	}
	now := nowFn().UTC()

	authPath := strings.TrimSpace(opts.AuthFilePath)
	if authPath == "" {
		var err error
		authPath, err = DefaultCodexAuthPath()
		if err != nil {
			return CodexUsageSnapshot{
				Available: false,
				Reason:    "not_found",
				Source:    "codex_auth_json",
			}, nil
		}
	}

	f, err := os.Open(authPath)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return CodexUsageSnapshot{
				Available: false,
				Reason:    "not_found",
				Source:    "codex_auth_json",
			}, nil
		}
		return CodexUsageSnapshot{}, fmt.Errorf("read codex auth.json: %w", err)
	}
	defer func() { _ = f.Close() }()

	var auth codexAuthFile
	if err := json.NewDecoder(io.LimitReader(f, maxCodexAuthFileBytes)).Decode(&auth); err != nil {
		return CodexUsageSnapshot{
			Available: false,
			Reason:    "invalid_auth_file",
			Message:   "本机 ~/.codex/auth.json 格式无效",
			Source:    "codex_auth_json",
		}, nil
	}

	authMode := strings.TrimSpace(auth.AuthMode)
	if authMode != "" && !strings.EqualFold(authMode, "chatgpt") && !strings.EqualFold(authMode, "chatgpt_auth_tokens") {
		return CodexUsageSnapshot{
			Available: false,
			Reason:    "not_chatgpt_mode",
			Source:    "codex_auth_json",
		}, nil
	}

	accessToken := strings.TrimSpace(auth.Tokens.AccessToken)
	if accessToken == "" {
		return CodexUsageSnapshot{
			Available: false,
			Reason:    "missing_token",
			Source:    "codex_auth_json",
		}, nil
	}

	idClaims := decodeUnverifiedJWTClaims(auth.Tokens.IDToken)
	atClaims := decodeUnverifiedJWTClaims(accessToken)

	email := strings.TrimSpace(cmp.Or(idClaims.Email, atClaims.Profile.Email, atClaims.Email))
	name := strings.TrimSpace(cmp.Or(idClaims.Name, atClaims.Profile.Name, atClaims.Name))
	accountID := strings.TrimSpace(cmp.Or(auth.Tokens.AccountID, idClaims.Auth.ChatGPTAccountID, atClaims.Auth.ChatGPTAccountID))
	planType := strings.TrimSpace(cmp.Or(idClaims.Auth.ChatGPTPlanType, atClaims.Auth.ChatGPTPlanType))

	if atClaims.Exp > 0 && time.Unix(atClaims.Exp, 0).Before(now.Add(10*time.Second)) {
		return CodexUsageSnapshot{
			Available:        false,
			Reason:           "token_expired",
			Message:          "本机 Codex CLI 登录凭据已过期，请先重新登录 Codex 后刷新",
			Source:           "codex_auth_json",
			Email:            email,
			Name:             name,
			ChatGPTAccountID: accountID,
			PlanType:         planType,
			MatchedAccountID: MatchCodexUsageAccount(accounts, accountID, email, name),
			FetchedAt:        now.Format(time.RFC3339),
		}, nil
	}

	endpoint := strings.TrimSpace(opts.UsageEndpoint)
	if endpoint == "" {
		endpoint = DefaultCodexUsageEndpoint
	}

	req, err := http.NewRequestWithContext(ctx, http.MethodGet, endpoint, nil)
	if err != nil {
		return CodexUsageSnapshot{}, fmt.Errorf("create codex usage request: %w", err)
	}
	req.Header.Set("Authorization", "Bearer "+accessToken)
	req.Header.Set("Accept", "application/json")
	req.Header.Set("User-Agent", codexUsageUserAgent)
	if accountID != "" {
		req.Header.Set("ChatGPT-Account-Id", accountID)
	}

	client := opts.HTTPClient
	if client == nil {
		var transport http.RoundTripper
		if defaultTr, ok := http.DefaultTransport.(*http.Transport); ok && defaultTr != nil {
			cloned := defaultTr.Clone()
			cloned.Proxy = hostenv.ProxyFromEnvironment
			transport = cloned
		}
		client = &http.Client{
			Transport: transport,
			Timeout:   10 * time.Second,
		}
	} else {
		copied := *client
		client = &copied
	}
	// Never forward Authorization headers across redirects.
	client.CheckRedirect = func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }

	resp, err := client.Do(req)
	if err != nil {
		return CodexUsageSnapshot{}, fmt.Errorf("query codex usage: %w", err)
	}
	defer func() { _ = resp.Body.Close() }()

	if resp.StatusCode == http.StatusUnauthorized || resp.StatusCode == http.StatusForbidden {
		return CodexUsageSnapshot{
			Available:        false,
			Reason:           "token_expired",
			Message:          "本机 Codex CLI 登录凭据已失效，请先重新登录 Codex 后刷新",
			Source:           "codex_auth_json",
			Email:            email,
			Name:             name,
			ChatGPTAccountID: accountID,
			PlanType:         planType,
			MatchedAccountID: MatchCodexUsageAccount(accounts, accountID, email, name),
			FetchedAt:        now.Format(time.RFC3339),
		}, nil
	}
	if resp.StatusCode != http.StatusOK {
		return CodexUsageSnapshot{}, fmt.Errorf("codex usage returned status %d", resp.StatusCode)
	}

	var raw whamUsageResponse
	if err := json.NewDecoder(io.LimitReader(resp.Body, maxCodexUsageBodyBytes)).Decode(&raw); err != nil {
		return CodexUsageSnapshot{}, fmt.Errorf("decode codex usage response: %w", err)
	}

	finalEmail := strings.TrimSpace(cmp.Or(raw.Email, email))
	finalAccountID := strings.TrimSpace(cmp.Or(raw.AccountID, accountID))
	finalPlanType := strings.TrimSpace(cmp.Or(raw.PlanType, planType))

	snapshot := CodexUsageSnapshot{
		Available:        true,
		Source:           "codex_auth_json",
		Email:            finalEmail,
		Name:             name,
		ChatGPTAccountID: finalAccountID,
		PlanType:         finalPlanType,
		MatchedAccountID: MatchCodexUsageAccount(accounts, finalAccountID, finalEmail, name),
		FetchedAt:        now.Format(time.RFC3339),
	}

	if raw.RateLimit != nil {
		snapshot.Allowed = raw.RateLimit.Allowed
		snapshot.LimitReached = raw.RateLimit.LimitReached
		if w := normalizeWhamWindow("primary", raw.RateLimit.PrimaryWindow, now); w != nil {
			snapshot.Windows = append(snapshot.Windows, *w)
		}
		if w := normalizeWhamWindow("secondary", raw.RateLimit.SecondaryWindow, now); w != nil {
			snapshot.Windows = append(snapshot.Windows, *w)
		}
		if len(snapshot.Windows) == 2 &&
			snapshot.Windows[0].LimitWindowSeconds > 0 &&
			snapshot.Windows[1].LimitWindowSeconds > 0 &&
			snapshot.Windows[1].LimitWindowSeconds < snapshot.Windows[0].LimitWindowSeconds {
			snapshot.Windows[0], snapshot.Windows[1] = snapshot.Windows[1], snapshot.Windows[0]
		}
	}

	if raw.Credits != nil {
		snapshot.Credits = &CodexUsageCredits{
			HasCredits: raw.Credits.HasCredits,
			Unlimited:  raw.Credits.Unlimited,
			Balance:    decodeFlexibleJSONString(raw.Credits.Balance),
		}
	}

	return snapshot, nil
}

// MatchCodexUsageAccount matches a Codex auth.json / wham/usage identity to one of
// Tuka's logged-in Sign in with ChatGPT accounts.
// Priority:
//  1. Exact chatgptAccountId match (when both non-empty)
//  2. Exact email match (case-insensitive, preferring active account on duplicates)
//  3. Exact name match (only when email is missing on either side, preferring active)
func MatchCodexUsageAccount(accounts []AccountSummary, chatgptAccountID, email, name string) string {
	targetAcctID := strings.TrimSpace(chatgptAccountID)
	targetEmail := strings.TrimSpace(email)
	targetName := strings.TrimSpace(name)

	if targetAcctID != "" {
		for _, acct := range accounts {
			if strings.EqualFold(strings.TrimSpace(acct.ChatGPTAccountID), targetAcctID) {
				return acct.ID
			}
		}
	}

	if targetEmail != "" {
		firstMatch := ""
		for _, acct := range accounts {
			if strings.EqualFold(strings.TrimSpace(acct.Email), targetEmail) {
				if acct.Active {
					return acct.ID
				}
				if firstMatch == "" {
					firstMatch = acct.ID
				}
			}
		}
		if firstMatch != "" {
			return firstMatch
		}
	}

	if targetName != "" {
		firstMatch := ""
		for _, acct := range accounts {
			acctEmail := strings.TrimSpace(acct.Email)
			if targetEmail != "" && acctEmail != "" {
				continue
			}
			if strings.EqualFold(strings.TrimSpace(acct.Name), targetName) {
				if acct.Active {
					return acct.ID
				}
				if firstMatch == "" {
					firstMatch = acct.ID
				}
			}
		}
		if firstMatch != "" {
			return firstMatch
		}
	}

	return ""
}

func decodeUnverifiedJWTClaims(token string) codexJWTClaims {
	parts := strings.Split(strings.TrimSpace(token), ".")
	if len(parts) != 3 || parts[1] == "" {
		return codexJWTClaims{}
	}
	payload, err := base64.RawURLEncoding.DecodeString(parts[1])
	if err != nil {
		return codexJWTClaims{}
	}
	var claims codexJWTClaims
	if err := json.Unmarshal(payload, &claims); err != nil {
		return codexJWTClaims{}
	}
	return claims
}

func normalizeWhamWindow(id string, w *whamUsageWindow, now time.Time) *CodexUsageWindow {
	if w == nil {
		return nil
	}
	pct := int(math.Round(w.UsedPercent))
	if pct < 0 {
		pct = 0
	} else if pct > 100 {
		pct = 100
	}
	var resetAt string
	if w.ResetAt > 0 {
		resetAt = time.Unix(w.ResetAt, 0).UTC().Format(time.RFC3339)
	} else if w.ResetAfterSeconds > 0 {
		resetAt = now.Add(time.Duration(w.ResetAfterSeconds) * time.Second).UTC().Format(time.RFC3339)
	}
	return &CodexUsageWindow{
		ID:                 id,
		UsedPercent:        pct,
		LimitWindowSeconds: max(w.LimitWindowSeconds, 0),
		ResetAt:            resetAt,
	}
}

func decodeFlexibleJSONString(raw json.RawMessage) string {
	trimmed := strings.TrimSpace(string(raw))
	if trimmed == "" || trimmed == "null" {
		return ""
	}
	var s string
	if err := json.Unmarshal(raw, &s); err == nil {
		return strings.TrimSpace(s)
	}
	return trimmed
}
