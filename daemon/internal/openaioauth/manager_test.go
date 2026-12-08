package openaioauth

import (
	"context"
	"crypto"
	"crypto/rand"
	"crypto/rsa"
	"crypto/sha256"
	"encoding/base64"
	"encoding/json"
	"math/big"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
)

type mockOIDCServer struct {
	server *httptest.Server
	key    *rsa.PrivateKey
	kid    string

	mu                  sync.Mutex
	tokenRequests       []url.Values
	revokeRequests      []url.Values
	nextScope           string
	nextRefreshError    string
	earliestRefreshAt   int64
	refreshCounter      atomic.Int32
	refreshDelay        time.Duration
	issuedClientID      string
	expectNonce         string
	returnPlanType      string
	lastRefreshTokenOut string
}

func newMockOIDCServer(t *testing.T) *mockOIDCServer {
	t.Helper()
	priv, err := rsa.GenerateKey(rand.Reader, 2048)
	if err != nil {
		t.Fatalf("generate rsa key: %v", err)
	}
	m := &mockOIDCServer{
		key:            priv,
		kid:            "test-key-1",
		nextScope:      "openid profile email offline_access " + ScopeDirectPlanUsage,
		issuedClientID: "oaiapp_dynamic_123",
		returnPlanType: "pro",
	}
	mux := http.NewServeMux()
	mux.HandleFunc("GET /.well-known/openid-configuration", func(w http.ResponseWriter, r *http.Request) {
		issuer := m.server.URL
		_ = json.NewEncoder(w).Encode(map[string]any{
			"issuer":                 issuer,
			"authorization_endpoint": issuer + "/api/accounts/authorize",
			"token_endpoint":         issuer + "/api/accounts/oauth/token",
			"revocation_endpoint":    issuer + "/api/accounts/oauth/revoke",
			"jwks_uri":               issuer + "/.well-known/jwks.json",
		})
	})
	mux.HandleFunc("GET /.well-known/jwks.json", func(w http.ResponseWriter, r *http.Request) {
		eBytes := big.NewInt(int64(m.key.PublicKey.E)).Bytes()
		_ = json.NewEncoder(w).Encode(map[string]any{
			"keys": []map[string]any{{
				"kty": "RSA",
				"kid": m.kid,
				"use": "sig",
				"alg": "RS256",
				"n":   base64.RawURLEncoding.EncodeToString(m.key.PublicKey.N.Bytes()),
				"e":   base64.RawURLEncoding.EncodeToString(eBytes),
			}},
		})
	})
	mux.HandleFunc("POST /api/accounts/oauth/token", func(w http.ResponseWriter, r *http.Request) {
		if err := r.ParseForm(); err != nil {
			http.Error(w, "bad form", http.StatusBadRequest)
			return
		}
		m.mu.Lock()
		m.tokenRequests = append(m.tokenRequests, r.Form)
		grant := r.Form.Get("grant_type")
		nextScope := m.nextScope
		refreshErr := m.nextRefreshError
		earliest := m.earliestRefreshAt
		delay := m.refreshDelay
		nonce := m.expectNonce
		planType := m.returnPlanType
		m.mu.Unlock()

		if grant == "refresh_token" {
			if delay > 0 {
				time.Sleep(delay)
			}
			n := m.refreshCounter.Add(1)
			if refreshErr != "" {
				w.WriteHeader(http.StatusBadRequest)
				_ = json.NewEncoder(w).Encode(map[string]any{
					"error":             refreshErr,
					"error_description": "refresh token rejected",
				})
				return
			}
			newRT := "rt_rotated_" + string(rune('0'+n))
			m.mu.Lock()
			m.lastRefreshTokenOut = newRT
			m.mu.Unlock()
			resp := map[string]any{
				"access_token":  "at_refreshed_" + string(rune('0'+n)),
				"refresh_token": newRT,
				"token_type":    "Bearer",
				"expires_in":    3600,
				"scope":         nextScope,
			}
			if earliest > 0 {
				resp["earliest_refresh_at"] = earliest
			}
			_ = json.NewEncoder(w).Encode(resp)
			return
		}

		clientID := r.Form.Get("client_id")
		idTok := m.signIDToken(t, m.server.URL, clientID, nonce, "alice@example.com", "Alice", planType)
		resp := map[string]any{
			"access_token":  "at_initial_1",
			"refresh_token": "rt_initial_1",
			"id_token":      idTok,
			"token_type":    "Bearer",
			"expires_in":    3600,
			"scope":         nextScope,
		}
		if earliest > 0 {
			resp["earliest_refresh_at"] = earliest
		}
		_ = json.NewEncoder(w).Encode(resp)
	})
	mux.HandleFunc("POST /api/accounts/oauth/revoke", func(w http.ResponseWriter, r *http.Request) {
		_ = r.ParseForm()
		m.mu.Lock()
		m.revokeRequests = append(m.revokeRequests, r.Form)
		m.mu.Unlock()
		w.WriteHeader(http.StatusOK)
	})
	m.server = httptest.NewServer(mux)
	t.Cleanup(m.server.Close)
	return m
}

func (m *mockOIDCServer) signIDToken(t *testing.T, iss, aud, nonce, email, name, planType string) string {
	t.Helper()
	hdrBytes, _ := json.Marshal(map[string]any{"alg": "RS256", "typ": "JWT", "kid": m.kid})
	claimsBytes, _ := json.Marshal(map[string]any{
		"iss":   iss,
		"sub":   "user_123",
		"aud":   aud,
		"exp":   time.Now().Add(time.Hour).Unix(),
		"nonce": nonce,
		"email": email,
		"name":  name,
		"https://api.openai.com/auth": map[string]any{
			"chatgpt_plan_type": planType,
		},
	})
	signingInput := base64.RawURLEncoding.EncodeToString(hdrBytes) + "." + base64.RawURLEncoding.EncodeToString(claimsBytes)
	digest := sha256.Sum256([]byte(signingInput))
	sig, err := rsa.SignPKCS1v15(rand.Reader, m.key, crypto.SHA256, digest[:])
	if err != nil {
		t.Fatalf("sign id token: %v", err)
	}
	return signingInput + "." + base64.RawURLEncoding.EncodeToString(sig)
}

func TestDynamicRegistrationAndReauthReuse(t *testing.T) {
	mock := newMockOIDCServer(t)
	dataDir := t.TempDir()
	now := time.Now().UTC()

	var changes []Status
	var mu sync.Mutex
	mgr, err := NewManager(Config{
		DataDir: dataDir,
		AppName: "Tuka",
		Issuer:  mock.server.URL,
		Now:     func() time.Time { return now },
		OnChange: func(s Status) {
			mu.Lock()
			changes = append(changes, s)
			mu.Unlock()
		},
	})
	if err != nil {
		t.Fatalf("NewManager: %v", err)
	}
	t.Cleanup(mgr.Close)

	startRes, err := mgr.Start(context.Background())
	if err != nil {
		t.Fatalf("Start: %v", err)
	}
	authURL, err := url.Parse(startRes.AuthorizeURL)
	if err != nil {
		t.Fatalf("parse authorize URL: %v", err)
	}
	q := authURL.Query()
	if q.Get("client_id") != DynamicAgentClientID {
		t.Fatalf("initial client_id = %q, want %q", q.Get("client_id"), DynamicAgentClientID)
	}
	if q.Get("agent_name_hint") != "Tuka" {
		t.Fatalf("agent_name_hint = %q, want Tuka", q.Get("agent_name_hint"))
	}
	hostID := q.Get("ext_agent_host_id")
	if !strings.HasPrefix(hostID, "urn:uuid:") {
		t.Fatalf("unexpected ext_agent_host_id = %q", hostID)
	}
	if q.Get("resource") != DefaultResource {
		t.Fatalf("resource = %q, want %q", q.Get("resource"), DefaultResource)
	}
	if !strings.Contains(q.Get("scope"), "resource.invoke") || !strings.Contains(q.Get("scope"), ScopeDirectPlanUsage) {
		t.Fatalf("scope = %q, must include resource.invoke and %s", q.Get("scope"), ScopeDirectPlanUsage)
	}

	mock.mu.Lock()
	mock.expectNonce = q.Get("nonce")
	mock.mu.Unlock()

	cbURL := q.Get("redirect_uri") + "?code=auth_code_1&state=" + url.QueryEscape(q.Get("state")) + "&client_id=" + mock.issuedClientID
	resp, err := http.Get(cbURL)
	if err != nil {
		t.Fatalf("GET callback: %v", err)
	}
	resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("callback status = %d, want 200", resp.StatusCode)
	}

	st := mgr.Status()
	if !st.Connected || !st.PlanUsageGranted || st.NeedsReauth {
		t.Fatalf("unexpected status after login: %+v", st)
	}
	if st.Email != "alice@example.com" || st.Name != "Alice" || st.PlanType != "pro" {
		t.Fatalf("unexpected account info: %+v", st)
	}

	// Verify 0600 file permissions and persisted client_id.
	storePath := DefaultStorePath(dataDir)
	info, err := os.Stat(storePath)
	if err != nil {
		t.Fatalf("stat store: %v", err)
	}
	if info.Mode().Perm() != 0o600 {
		t.Fatalf("store mode = %o, want 0600", info.Mode().Perm())
	}
	rec, err := LoadRecord(storePath)
	if err != nil {
		t.Fatalf("LoadRecord: %v", err)
	}
	if rec.ClientID != mock.issuedClientID || rec.HostID != hostID {
		t.Fatalf("persisted record mismatch: %+v", rec)
	}

	// Token exchange must have used the issued client_id, not dynamic_agent_client.
	mock.mu.Lock()
	if len(mock.tokenRequests) != 1 || mock.tokenRequests[0].Get("client_id") != mock.issuedClientID {
		t.Fatalf("token request client_id mismatch: %+v", mock.tokenRequests)
	}
	mock.mu.Unlock()

	// Second Start() should reuse issued client_id, keep hostID, and omit agent_name_hint.
	startRes2, err := mgr.Start(context.Background())
	if err != nil {
		t.Fatalf("Start 2: %v", err)
	}
	authURL2, _ := url.Parse(startRes2.AuthorizeURL)
	q2 := authURL2.Query()
	if q2.Get("client_id") != mock.issuedClientID {
		t.Fatalf("second client_id = %q, want %q", q2.Get("client_id"), mock.issuedClientID)
	}
	if q2.Get("agent_name_hint") != "" {
		t.Fatalf("second start must omit agent_name_hint, got %q", q2.Get("agent_name_hint"))
	}
	if q2.Get("ext_agent_host_id") != hostID {
		t.Fatalf("ext_agent_host_id changed across runs: %q vs %q", q2.Get("ext_agent_host_id"), hostID)
	}
	mgr.Cancel()
}

func TestSingleFlightRefreshAndEarliestRefreshAt(t *testing.T) {
	mock := newMockOIDCServer(t)
	mock.refreshDelay = 40 * time.Millisecond
	dataDir := t.TempDir()
	now := time.Now().UTC()

	// Seed a record whose token is within RefreshLead (3 min left) but before earliest_refresh_at.
	seed := Record{
		HostID:            "urn:uuid:host-1",
		ClientID:          "oaiapp_1",
		AccessToken:       "at_cached",
		RefreshToken:      "rt_1",
		ExpiresAt:         now.Add(3 * time.Minute),
		EarliestRefreshAt: now.Add(2 * time.Minute),
		GrantedScopes:     []string{"openid", "offline_access", ScopeDirectPlanUsage},
	}
	if err := SaveRecord(DefaultStorePath(dataDir), seed); err != nil {
		t.Fatalf("SaveRecord: %v", err)
	}

	mgr, err := NewManager(Config{
		DataDir: dataDir,
		Issuer:  mock.server.URL,
		Now:     func() time.Time { return now },
	})
	if err != nil {
		t.Fatalf("NewManager: %v", err)
	}

	// Before earliest_refresh_at, Token() should return cached token without hitting token endpoint.
	tok, err := mgr.Token(context.Background())
	if err != nil || tok != "at_cached" {
		t.Fatalf("expected cached token before earliest_refresh_at, got (%q, %v)", tok, err)
	}
	if mock.refreshCounter.Load() != 0 {
		t.Fatalf("unexpected refresh before earliest_refresh_at")
	}

	// Advance clock past earliest_refresh_at and fire 8 concurrent Token() calls.
	now = now.Add(2*time.Minute + 10*time.Second)
	var wg sync.WaitGroup
	results := make([]string, 8)
	errs := make([]error, 8)
	for i := range 8 {
		wg.Add(1)
		go func(idx int) {
			defer wg.Done()
			results[idx], errs[idx] = mgr.Token(context.Background())
		}(i)
	}
	wg.Wait()

	if mock.refreshCounter.Load() != 1 {
		t.Fatalf("concurrent refresh count = %d, want 1", mock.refreshCounter.Load())
	}
	for i := range 8 {
		if errs[i] != nil || results[i] != "at_refreshed_1" {
			t.Fatalf("worker %d got (%q, %v), want (at_refreshed_1, nil)", i, results[i], errs[i])
		}
	}

	// Verify rotated refresh token was persisted.
	reloaded, err := LoadRecord(DefaultStorePath(dataDir))
	if err != nil {
		t.Fatalf("LoadRecord: %v", err)
	}
	if reloaded.RefreshToken != "rt_rotated_1" {
		t.Fatalf("persisted refresh token = %q, want rt_rotated_1", reloaded.RefreshToken)
	}
}

func TestInvalidGrantMarksReauthAndLogoutRevokes(t *testing.T) {
	mock := newMockOIDCServer(t)
	mock.nextRefreshError = "invalid_grant"
	dataDir := t.TempDir()
	now := time.Now().UTC()

	seed := Record{
		HostID:        "urn:uuid:host-2",
		ClientID:      "oaiapp_2",
		AccessToken:   "at_old",
		RefreshToken:  "rt_bad",
		ExpiresAt:     now.Add(-time.Minute),
		GrantedScopes: []string{"openid", "offline_access", ScopeDirectPlanUsage},
	}
	if err := SaveRecord(DefaultStorePath(dataDir), seed); err != nil {
		t.Fatalf("SaveRecord: %v", err)
	}

	mgr, err := NewManager(Config{
		DataDir: dataDir,
		Issuer:  mock.server.URL,
		Now:     func() time.Time { return now },
	})
	if err != nil {
		t.Fatalf("NewManager: %v", err)
	}

	_, err = mgr.Token(context.Background())
	if contracts.CodeOf(err) != contracts.ErrAuthRequired {
		t.Fatalf("expected ErrAuthRequired on invalid_grant, got %v", err)
	}
	if !mgr.Status().NeedsReauth {
		t.Fatalf("expected NeedsReauth=true after invalid_grant")
	}

	if err := mgr.Logout(context.Background(), false); err != nil {
		t.Fatalf("Logout: %v", err)
	}
	mock.mu.Lock()
	if len(mock.revokeRequests) != 1 || mock.revokeRequests[0].Get("token") != "rt_bad" {
		t.Fatalf("expected revoke call for rt_bad, got %+v", mock.revokeRequests)
	}
	mock.mu.Unlock()

	rec, err := LoadRecord(DefaultStorePath(dataDir))
	if err != nil {
		t.Fatalf("LoadRecord: %v", err)
	}
	if rec.AccessToken != "" || rec.RefreshToken != "" || rec.HostID != "urn:uuid:host-2" || rec.ClientID != "oaiapp_2" {
		t.Fatalf("unexpected record after logout: %+v", rec)
	}
}

func TestMissingPlanUsageScopeRejected(t *testing.T) {
	dataDir := t.TempDir()
	seed := Record{
		HostID:        "urn:uuid:host-3",
		ClientID:      "oaiapp_3",
		AccessToken:   "at_id_only",
		RefreshToken:  "rt_id_only",
		ExpiresAt:     time.Now().Add(time.Hour),
		GrantedScopes: []string{"openid", "profile", "email", "offline_access"},
	}
	if err := SaveRecord(DefaultStorePath(dataDir), seed); err != nil {
		t.Fatalf("SaveRecord: %v", err)
	}
	mgr, err := NewManager(Config{DataDir: dataDir})
	if err != nil {
		t.Fatalf("NewManager: %v", err)
	}
	st := mgr.Status()
	if !st.Connected || st.PlanUsageGranted {
		t.Fatalf("expected Connected=true PlanUsageGranted=false, got %+v", st)
	}
	_, err = mgr.Token(context.Background())
	if contracts.CodeOf(err) != contracts.ErrPermissionDenied {
		t.Fatalf("expected ErrPermissionDenied, got %v", err)
	}
	// Re-authorizing when plan usage is not granted must pass prompt=consent.
	startRes, err := mgr.Start(context.Background())
	if err != nil {
		t.Fatalf("Start: %v", err)
	}
	defer mgr.Cancel()
	parsed, _ := url.Parse(startRes.AuthorizeURL)
	if parsed.Query().Get("prompt") != "consent" {
		t.Fatalf("expected prompt=consent when reauthorizing without plan scope, got %q", parsed.Query().Get("prompt"))
	}
}

func TestRefreshRotationSurvivesCallerCancellation(t *testing.T) {
	mock := newMockOIDCServer(t)
	mock.refreshDelay = 80 * time.Millisecond
	dataDir := t.TempDir()
	now := time.Now().UTC()

	seed := Record{
		HostID:        "urn:uuid:host-cancel",
		ClientID:      "oaiapp_cancel",
		AccessToken:   "at_expired",
		RefreshToken:  "rt_sole_valid",
		ExpiresAt:     now.Add(-time.Minute),
		GrantedScopes: []string{"openid", "offline_access", "resource.invoke", ScopeDirectPlanUsage},
	}
	if err := SaveRecord(DefaultStorePath(dataDir), seed); err != nil {
		t.Fatalf("SaveRecord: %v", err)
	}
	mgr, err := NewManager(Config{
		DataDir: dataDir,
		Issuer:  mock.server.URL,
		Now:     func() time.Time { return now },
	})
	if err != nil {
		t.Fatalf("NewManager: %v", err)
	}

	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Millisecond)
	defer cancel()
	_, err = mgr.Token(ctx)
	if contracts.CodeOf(err) != contracts.ErrTimeout {
		t.Fatalf("expected ErrTimeout to caller, got %v", err)
	}
	// Even though the caller timed out mid-refresh, the rotated refresh token must be persisted!
	reloaded, err := LoadRecord(DefaultStorePath(dataDir))
	if err != nil {
		t.Fatalf("LoadRecord: %v", err)
	}
	if reloaded.RefreshToken != "rt_rotated_1" || reloaded.AccessToken != "at_refreshed_1" {
		t.Fatalf("rotated credentials lost after caller cancel: %+v", reloaded)
	}
}
