// Package openaioauth implements local-only "Sign in with ChatGPT" (SIWC)
// OAuth 2.0 + PKCE dynamic client registration, multi-account token persistence,
// account switching, and single-flight refresh rotation for OpenAI Responses API plan usage.
package openaioauth

import (
	"crypto/sha256"
	"encoding/hex"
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
	Sub              string `json:"sub,omitempty"`
	ChatGPTAccountID string `json:"chatgptAccountId,omitempty"`
	Email            string `json:"email,omitempty"`
	Name             string `json:"name,omitempty"`
	PlanType         string `json:"planType,omitempty"`
}

// AccountRecord stores local credentials and profile metadata for one signed-in ChatGPT account.
type AccountRecord struct {
	ID                string    `json:"id"`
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

// IsConnected reports whether this account slot holds tokens or an authenticated identity.
func (a AccountRecord) IsConnected() bool {
	return strings.TrimSpace(a.AccessToken) != "" ||
		strings.TrimSpace(a.RefreshToken) != "" ||
		strings.TrimSpace(a.Account.Sub) != ""
}

// IsUsable reports whether this account has non-revoked credentials authorized for plan usage.
func (a AccountRecord) IsUsable() bool {
	if a.NeedsReauth || !HasPlanUsageScope(a.GrantedScopes) {
		return false
	}
	return strings.TrimSpace(a.AccessToken) != "" || strings.TrimSpace(a.RefreshToken) != ""
}

// HasPlanUsageCredentials reports whether this account has granted direct plan usage and at least one token.
func (a AccountRecord) HasPlanUsageCredentials() bool {
	if !HasPlanUsageScope(a.GrantedScopes) {
		return false
	}
	return strings.TrimSpace(a.AccessToken) != "" || strings.TrimSpace(a.RefreshToken) != ""
}

// Record is the local-only persistent credential state stored in <data_dir>/openai-oauth.json.
// Per OpenAI's Sign in with ChatGPT Terms, this file must remain strictly local under user control.
//
// Top-level credential fields mirror the active account for backward compatibility with
// legacy single-account readers, while Accounts + ActiveAccountID store all signed-in accounts.
type Record struct {
	HostID          string          `json:"hostId"`
	ActiveAccountID string          `json:"activeAccountId,omitempty"`
	Accounts        []AccountRecord `json:"accounts,omitempty"`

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

// Normalize migrates legacy single-account fields into Accounts and keeps
// ActiveAccountID and top-level mirror fields consistent.
func (r *Record) Normalize() {
	if len(r.Accounts) == 0 {
		legacy := AccountRecord{
			ClientID:          strings.TrimSpace(r.ClientID),
			AccessToken:       r.AccessToken,
			RefreshToken:      r.RefreshToken,
			ExpiresAt:         r.ExpiresAt,
			EarliestRefreshAt: r.EarliestRefreshAt,
			GrantedScopes:     cloneStrings(r.GrantedScopes),
			Account:           r.Account,
			NeedsReauth:       r.NeedsReauth,
			LastError:         r.LastError,
			UpdatedAt:         r.UpdatedAt,
		}
		if legacy.IsConnected() {
			legacy.ID = deriveFallbackAccountID(legacy.Account, legacy.ClientID, 0)
			r.Accounts = []AccountRecord{legacy}
			r.ActiveAccountID = legacy.ID
		}
	}

	seenIDs := make(map[string]struct{}, len(r.Accounts))
	cleaned := make([]AccountRecord, 0, len(r.Accounts))
	for i := range r.Accounts {
		acct := r.Accounts[i]
		acct.ID = strings.TrimSpace(acct.ID)
		if acct.ID == "" {
			acct.ID = deriveFallbackAccountID(acct.Account, acct.ClientID, i)
		}
		if _, dup := seenIDs[acct.ID]; dup {
			acct.ID = fmt.Sprintf("%s-%d", acct.ID, i+1)
		}
		seenIDs[acct.ID] = struct{}{}
		acct.ClientID = strings.TrimSpace(acct.ClientID)
		acct.GrantedScopes = cloneStrings(acct.GrantedScopes)
		cleaned = append(cleaned, acct)
	}
	r.Accounts = cleaned

	if len(r.Accounts) == 0 {
		r.ActiveAccountID = ""
		r.clearActiveMirror(false)
		return
	}

	activeIdx := -1
	if strings.TrimSpace(r.ActiveAccountID) != "" {
		for i := range r.Accounts {
			if r.Accounts[i].ID == r.ActiveAccountID {
				activeIdx = i
				break
			}
		}
	}
	if activeIdx < 0 {
		for i := range r.Accounts {
			if r.Accounts[i].IsUsable() {
				activeIdx = i
				break
			}
		}
	}
	if activeIdx < 0 {
		activeIdx = 0
	}
	r.ActiveAccountID = r.Accounts[activeIdx].ID
	r.syncActiveMirror(r.Accounts[activeIdx])
}

func (r *Record) syncActiveMirror(active AccountRecord) {
	r.ClientID = active.ClientID
	r.AccessToken = active.AccessToken
	r.RefreshToken = active.RefreshToken
	r.ExpiresAt = active.ExpiresAt
	r.EarliestRefreshAt = active.EarliestRefreshAt
	r.GrantedScopes = cloneStrings(active.GrantedScopes)
	r.Account = active.Account
	r.NeedsReauth = active.NeedsReauth
	r.LastError = active.LastError
	if !active.UpdatedAt.IsZero() {
		r.UpdatedAt = active.UpdatedAt
	}
}

func (r *Record) clearActiveMirror(clearClientID bool) {
	if clearClientID {
		r.ClientID = ""
	}
	r.AccessToken = ""
	r.RefreshToken = ""
	r.ExpiresAt = time.Time{}
	r.EarliestRefreshAt = time.Time{}
	r.GrantedScopes = nil
	r.Account = Account{}
	r.NeedsReauth = false
}

// ActiveAccount returns the currently selected account record, if any.
func (r Record) ActiveAccount() (AccountRecord, bool) {
	r.Normalize()
	if len(r.Accounts) == 0 {
		return AccountRecord{}, false
	}
	for _, acct := range r.Accounts {
		if acct.ID == r.ActiveAccountID {
			return acct, true
		}
	}
	return r.Accounts[0], true
}

// FindAccount returns the stored account matching id and its slice index, or -1 if not found.
func (r Record) FindAccount(id string) (AccountRecord, int) {
	target := strings.TrimSpace(id)
	if target == "" {
		return AccountRecord{}, -1
	}
	for i, acct := range r.Accounts {
		if acct.ID == target {
			return acct, i
		}
	}
	return AccountRecord{}, -1
}

// HasPlanUsageAccount reports whether any stored account holds plan-usage credentials.
func (r Record) HasPlanUsageAccount() bool {
	r.Normalize()
	for _, acct := range r.Accounts {
		if acct.HasPlanUsageCredentials() {
			return true
		}
	}
	return false
}

func deriveFallbackAccountID(acct Account, clientID string, idx int) string {
	key := strings.Join([]string{
		strings.TrimSpace(acct.Sub),
		strings.TrimSpace(acct.ChatGPTAccountID),
		strings.ToLower(strings.TrimSpace(acct.Email)),
		strings.TrimSpace(clientID),
	}, "|")
	if strings.Trim(key, "|") == "" {
		return fmt.Sprintf("acct-%d", idx+1)
	}
	sum := sha256.Sum256([]byte(key))
	return "acct_" + hex.EncodeToString(sum[:8])
}

func cloneStrings(in []string) []string {
	if len(in) == 0 {
		return nil
	}
	out := make([]string, len(in))
	copy(out, in)
	return out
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

// IsUsable reports whether rec's active account has non-revoked credentials authorized for plan usage.
func IsUsable(rec Record) bool {
	active, ok := rec.ActiveAccount()
	if !ok {
		return false
	}
	return active.IsUsable()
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
	rec.Normalize()
	return rec, nil
}

// SaveRecord atomically writes the local OAuth record with 0600 permissions on
// Unix and a current-user-only ACL on Windows.
func SaveRecord(path string, rec Record) error {
	if strings.TrimSpace(path) == "" {
		return fmt.Errorf("openai oauth store path is empty")
	}
	rec.Normalize()
	dir := filepath.Dir(path)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return fmt.Errorf("create openai oauth directory: %w", err)
	}
	encoded, err := json.MarshalIndent(rec, "", "  ")
	if err != nil {
		return fmt.Errorf("encode openai oauth record: %w", err)
	}
	encoded = append(encoded, '\n')
	tmp, err := createPrivateStoreTemp(dir)
	if err != nil {
		return fmt.Errorf("create private temp openai oauth file: %w", err)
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
	if err := os.Rename(tmpPath, path); err != nil {
		_ = os.Remove(tmpPath)
		return fmt.Errorf("replace openai oauth file: %w", err)
	}
	return nil
}
