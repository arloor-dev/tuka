// Package openaioauth implements local-only "Sign in with ChatGPT" (SIWC)
// OAuth 2.0 + PKCE dynamic client registration, token persistence, and
// single-flight refresh rotation for OpenAI Responses API plan usage.
package openaioauth

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"
)

const (
	// DefaultModel is the default model used when authenticating via ChatGPT subscription OAuth.
	DefaultModel = "gpt-6.2-sol"

	// ScopeDirectPlanUsage authorizes spending the user's ChatGPT/Codex plan allowance.
	ScopeDirectPlanUsage = "chatgpt.tokens.use.direct"

	storeFileName = "openai-oauth.json"
)

// Account holds non-secret profile metadata extracted from a verified OIDC ID token.
type Account struct {
	Sub      string `json:"sub,omitempty"`
	Email    string `json:"email,omitempty"`
	Name     string `json:"name,omitempty"`
	PlanType string `json:"planType,omitempty"`
}

// Record is the local-only persistent credential state stored in <data_dir>/openai-oauth.json (0600).
// Per OpenAI's Sign in with ChatGPT Terms, this file must remain strictly local under user control.
type Record struct {
	HostID            string    `json:"hostId"`
	ClientID          string    `json:"clientId,omitempty"`
	AccessToken       string    `json:"accessToken,omitempty"`
	RefreshToken      string    `json:"refreshToken,omitempty"`
	ExpiresAt         time.Time `json:"expiresAt,omitempty"`
	EarliestRefreshAt time.Time `json:"earliestRefreshAt,omitempty"`
	GrantedScopes     []string  `json:"grantedScopes,omitempty"`
	Account           Account   `json:"account,omitempty"`
	NeedsReauth       bool      `json:"needsReauth,omitempty"`
	LastError         string    `json:"lastError,omitempty"`
	UpdatedAt         time.Time `json:"updatedAt,omitempty"`
}

// DefaultStorePath returns <dataDir>/openai-oauth.json.
func DefaultStorePath(dataDir string) string {
	return filepath.Join(strings.TrimSpace(dataDir), storeFileName)
}

// HasPlanUsageScope reports whether the granted scopes authorize direct plan usage.
func HasPlanUsageScope(scopes []string) bool {
	for _, s := range scopes {
		if strings.TrimSpace(s) == ScopeDirectPlanUsage {
			return true
		}
	}
	return false
}

// IsUsable reports whether rec has non-revoked credentials authorized for plan usage.
func IsUsable(rec Record) bool {
	if rec.NeedsReauth || !HasPlanUsageScope(rec.GrantedScopes) {
		return false
	}
	return strings.TrimSpace(rec.AccessToken) != "" || strings.TrimSpace(rec.RefreshToken) != ""
}

// LoadRecord reads the local OAuth record from disk, returning an empty Record if absent.
func LoadRecord(path string) (Record, error) {
	if strings.TrimSpace(path) == "" {
		return Record{}, fmt.Errorf("openai oauth store path is empty")
	}
	raw, err := os.ReadFile(path)
	if errors.Is(err, os.ErrNotExist) {
		return Record{}, nil
	}
	if err != nil {
		return Record{}, fmt.Errorf("read openai oauth record %q: %w", path, err)
	}
	if len(strings.TrimSpace(string(raw))) == 0 {
		return Record{}, nil
	}
	var rec Record
	if err := json.Unmarshal(raw, &rec); err != nil {
		return Record{}, fmt.Errorf("parse openai oauth record %q: %w", path, err)
	}
	return rec, nil
}

// SaveRecord atomically writes the local OAuth record with 0600 permissions.
func SaveRecord(path string, rec Record) error {
	if strings.TrimSpace(path) == "" {
		return fmt.Errorf("openai oauth store path is empty")
	}
	dir := filepath.Dir(path)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return fmt.Errorf("create openai oauth directory: %w", err)
	}
	encoded, err := json.MarshalIndent(rec, "", "  ")
	if err != nil {
		return fmt.Errorf("encode openai oauth record: %w", err)
	}
	encoded = append(encoded, '\n')
	tmp, err := os.CreateTemp(dir, ".tuka-openai-oauth-*")
	if err != nil {
		return fmt.Errorf("create temp openai oauth file: %w", err)
	}
	tmpPath := tmp.Name()
	if _, err := tmp.Write(encoded); err != nil {
		_ = tmp.Close()
		_ = os.Remove(tmpPath)
		return fmt.Errorf("write temp openai oauth file: %w", err)
	}
	if err := tmp.Close(); err != nil {
		_ = os.Remove(tmpPath)
		return fmt.Errorf("close temp openai oauth file: %w", err)
	}
	if err := os.Chmod(tmpPath, 0o600); err != nil {
		_ = os.Remove(tmpPath)
		return fmt.Errorf("chmod temp openai oauth file: %w", err)
	}
	if err := os.Rename(tmpPath, path); err != nil {
		_ = os.Remove(tmpPath)
		return fmt.Errorf("replace openai oauth file: %w", err)
	}
	return nil
}
