package openaioauth

import (
	"context"
	"crypto"
	"crypto/rand"
	"crypto/rsa"
	"crypto/sha256"
	"encoding/base64"
	"encoding/json"
	"errors"
	"math/big"
	"net/http"
	"net/http/httptest"
	"net/url"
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
	onRefresh           func(form url.Values)
	issuedClientID      string
	expectNonce         string
	returnSub           string
	returnChatGPTAcctID string
	returnEmail         string
	returnName          string
	returnPlanType      string
	returnAccessToken   string
	returnRefreshToken  string
	lastRefreshTokenOut string
}

func newMockOIDCServer(t *testing.T) *mockOIDCServer {
	t.Helper()
	priv, err := rsa.GenerateKey(rand.Reader, 2048)
	if err != nil {
		t.Fatalf("generate rsa key: %v", err)
	}
	m := &mockOIDCServer{
		key:                priv,
		kid:                "test-key-1",
		nextScope:          "openid profile email offline_access " + ScopeDirectPlanUsage,
		issuedClientID:     "oaiapp_dynamic_123",
		returnSub:          "user_123",
		returnEmail:        "alice@example.com",
		returnName:         "Alice",
		returnPlanType:     "pro",
		returnAccessToken:  "at_initial_1",
		returnRefreshToken: "rt_initial_1",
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
				"n":   base64.RawURLEncoding.EncodeToString(m.key.N.Bytes()),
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
		earliest := m.earliestRefreshAt
		delay := m.refreshDelay
		onRefresh := m.onRefresh
		nonce := m.expectNonce
		sub := m.returnSub
		chatgptAcctID := m.returnChatGPTAcctID
		email := m.returnEmail
		name := m.returnName
		planType := m.returnPlanType
		accessTok := m.returnAccessToken
		refreshTok := m.returnRefreshToken
		m.mu.Unlock()

		if grant == "refresh_token" {
			if onRefresh != nil {
				onRefresh(r.Form)
			}
			if delay > 0 {
				time.Sleep(delay)
			}
			m.mu.Lock()
			refreshErr := m.nextRefreshError
			m.mu.Unlock()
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
		idTok := m.signIDTokenWithAccount(t, m.server.URL, clientID, nonce, sub, chatgptAcctID, email, name, planType)
		resp := map[string]any{
			"access_token":  accessTok,
			"refresh_token": refreshTok,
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

func (m *mockOIDCServer) signIDTokenWithAccount(t *testing.T, iss, aud, nonce, sub, chatgptAcctID, email, name, planType string) string {
	t.Helper()
	hdrBytes, _ := json.Marshal(map[string]any{"alg": "RS256", "typ": "JWT", "kid": m.kid})
	authClaim := map[string]any{
		"chatgpt_plan_type": planType,
	}
	if chatgptAcctID != "" {
		authClaim["chatgpt_account_id"] = chatgptAcctID
	}
	claimsBytes, _ := json.Marshal(map[string]any{
		"iss":                         iss,
		"sub":                         sub,
		"aud":                         aud,
		"exp":                         time.Now().Add(time.Hour).Unix(),
		"nonce":                       nonce,
		"email":                       email,
		"name":                        name,
		"https://api.openai.com/auth": authClaim,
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
	_ = resp.Body.Close()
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

	// Verify the persisted credential is private on this platform.
	storePath := DefaultStorePath(dataDir)
	assertPrivateStore(t, storePath)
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
	mgr.Cancel(false)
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
	defer mgr.Cancel(false)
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

func TestMultiAccountLoginSwitchReauthAndLogout(t *testing.T) {
	mock := newMockOIDCServer(t)
	dataDir := t.TempDir()
	now := time.Now().UTC()

	mgr, err := NewManager(Config{
		DataDir: dataDir,
		AppName: "Tuka",
		Issuer:  mock.server.URL,
		Now:     func() time.Time { return now },
	})
	if err != nil {
		t.Fatalf("NewManager: %v", err)
	}
	t.Cleanup(mgr.Close)

	// 1. Sign in first account (Alice / Pro / personal workspace).
	mock.mu.Lock()
	mock.returnSub = "user_alice"
	mock.returnChatGPTAcctID = "ws_alice_personal"
	mock.returnEmail = "alice@example.com"
	mock.returnName = "Alice"
	mock.returnPlanType = "pro"
	mock.returnAccessToken = "at_alice_1"
	mock.returnRefreshToken = "rt_alice_1"
	mock.mu.Unlock()

	res1, err := mgr.StartWithOptions(context.Background(), StartOptions{AddAccount: true})
	if err != nil {
		t.Fatalf("Start account 1: %v", err)
	}
	u1, _ := url.Parse(res1.AuthorizeURL)
	q1 := u1.Query()
	if q1.Get("client_id") != DynamicAgentClientID || q1.Get("prompt") != "" {
		t.Fatalf("first login params unexpected: client_id=%q prompt=%q", q1.Get("client_id"), q1.Get("prompt"))
	}
	hostID := q1.Get("ext_agent_host_id")
	mock.mu.Lock()
	mock.expectNonce = q1.Get("nonce")
	mock.mu.Unlock()
	cb1, err := http.Get(q1.Get("redirect_uri") + "?code=code_alice&state=" + url.QueryEscape(q1.Get("state")) + "&client_id=oaiapp_alice")
	if err != nil {
		t.Fatalf("callback 1: %v", err)
	}
	_ = cb1.Body.Close()

	st1 := mgr.Status()
	if len(st1.Accounts) != 1 || st1.Email != "alice@example.com" || st1.ActiveAccountID == "" {
		t.Fatalf("unexpected status after account 1: %+v", st1)
	}
	aliceID := st1.ActiveAccountID

	// 2. Add second account (Bob / Plus) — must use dynamic_agent_client + prompt=login + same hostID.
	mock.mu.Lock()
	mock.returnSub = "user_bob"
	mock.returnChatGPTAcctID = "ws_bob_plus"
	mock.returnEmail = "bob@example.com"
	mock.returnName = "Bob"
	mock.returnPlanType = "plus"
	mock.returnAccessToken = "at_bob_1"
	mock.returnRefreshToken = "rt_bob_1"
	mock.mu.Unlock()

	res2, err := mgr.StartWithOptions(context.Background(), StartOptions{AddAccount: true})
	if err != nil {
		t.Fatalf("Start account 2: %v", err)
	}
	u2, _ := url.Parse(res2.AuthorizeURL)
	q2 := u2.Query()
	if q2.Get("client_id") != DynamicAgentClientID || q2.Get("prompt") != "login" || q2.Get("ext_agent_host_id") != hostID {
		t.Fatalf("add account params unexpected: client_id=%q prompt=%q host=%q", q2.Get("client_id"), q2.Get("prompt"), q2.Get("ext_agent_host_id"))
	}
	mock.mu.Lock()
	mock.expectNonce = q2.Get("nonce")
	mock.mu.Unlock()
	cb2, err := http.Get(q2.Get("redirect_uri") + "?code=code_bob&state=" + url.QueryEscape(q2.Get("state")) + "&client_id=oaiapp_bob")
	if err != nil {
		t.Fatalf("callback 2: %v", err)
	}
	_ = cb2.Body.Close()

	st2 := mgr.Status()
	if len(st2.Accounts) != 2 || st2.Email != "bob@example.com" {
		t.Fatalf("expected 2 accounts with bob active, got %+v", st2)
	}
	bobID := st2.ActiveAccountID
	if bobID == aliceID {
		t.Fatalf("expected distinct account IDs for alice and bob")
	}
	tok, err := mgr.Token(context.Background())
	if err != nil || tok != "at_bob_1" {
		t.Fatalf("active token = (%q, %v), want at_bob_1", tok, err)
	}

	// 3. Add a second workspace under Alice's same sub (different chatgpt_account_id).
	mock.mu.Lock()
	mock.returnSub = "user_alice"
	mock.returnChatGPTAcctID = "ws_alice_team"
	mock.returnEmail = "alice@example.com"
	mock.returnName = "Alice"
	mock.returnPlanType = "business"
	mock.returnAccessToken = "at_alice_team"
	mock.returnRefreshToken = "rt_alice_team"
	mock.mu.Unlock()

	res3, err := mgr.StartWithOptions(context.Background(), StartOptions{AddAccount: true})
	if err != nil {
		t.Fatalf("Start workspace 3: %v", err)
	}
	u3, _ := url.Parse(res3.AuthorizeURL)
	q3 := u3.Query()
	mock.mu.Lock()
	mock.expectNonce = q3.Get("nonce")
	mock.mu.Unlock()
	cb3, err := http.Get(q3.Get("redirect_uri") + "?code=code_alice_team&state=" + url.QueryEscape(q3.Get("state")) + "&client_id=oaiapp_alice_team")
	if err != nil {
		t.Fatalf("callback 3: %v", err)
	}
	_ = cb3.Body.Close()
	if len(mgr.Status().Accounts) != 3 {
		t.Fatalf("expected 3 accounts (two workspaces for alice + bob), got %+v", mgr.Status().Accounts)
	}

	// 4. Switch back to Alice personal and verify Token() + persisted legacy mirror.
	beforeSwitch := mgr.Status()
	switched, err := mgr.SwitchAccount(aliceID, false)
	if err != nil {
		t.Fatalf("SwitchAccount(alice): %v", err)
	}
	if switched.ActiveAccountID != aliceID || switched.Email != "alice@example.com" || switched.PlanType != "pro" {
		t.Fatalf("unexpected switched status: %+v", switched)
	}
	if switched.AccountSelection != beforeSwitch.AccountSelection+1 {
		t.Fatalf("account selection revision did not advance: before=%d after=%d", beforeSwitch.AccountSelection, switched.AccountSelection)
	}
	tok, err = mgr.Token(context.Background())
	if err != nil || tok != "at_alice_1" {
		t.Fatalf("token after switch = (%q, %v), want at_alice_1", tok, err)
	}
	diskRec, err := LoadRecord(DefaultStorePath(dataDir))
	if err != nil {
		t.Fatalf("LoadRecord: %v", err)
	}
	if diskRec.ActiveAccountID != aliceID || diskRec.AccessToken != "at_alice_1" || len(diskRec.Accounts) != 3 {
		t.Fatalf("persisted multi-account record mismatch: %+v", diskRec)
	}

	// 5. Re-authorize Bob specifically — must reuse oaiapp_bob + login_hint=bob@example.com and deduplicate.
	reauthRes, err := mgr.StartWithOptions(context.Background(), StartOptions{AccountID: bobID})
	if err != nil {
		t.Fatalf("StartWithOptions(reauth bob): %v", err)
	}
	uRe, _ := url.Parse(reauthRes.AuthorizeURL)
	qRe := uRe.Query()
	if qRe.Get("client_id") != "oaiapp_bob" || qRe.Get("login_hint") != "bob@example.com" {
		t.Fatalf("reauth bob params unexpected: client_id=%q login_hint=%q", qRe.Get("client_id"), qRe.Get("login_hint"))
	}
	mock.mu.Lock()
	mock.returnSub = "user_bob"
	mock.returnChatGPTAcctID = "ws_bob_plus"
	mock.returnEmail = "bob@example.com"
	mock.returnPlanType = "plus"
	mock.returnAccessToken = "at_bob_2"
	mock.returnRefreshToken = "rt_bob_2"
	mock.expectNonce = qRe.Get("nonce")
	mock.mu.Unlock()
	cbRe, err := http.Get(qRe.Get("redirect_uri") + "?code=code_bob_2&state=" + url.QueryEscape(qRe.Get("state")))
	if err != nil {
		t.Fatalf("callback reauth bob: %v", err)
	}
	_ = cbRe.Body.Close()
	if len(mgr.Status().Accounts) != 3 || mgr.Status().ActiveAccountID != bobID {
		t.Fatalf("reauth should deduplicate and activate bob: %+v", mgr.Status())
	}
	tok, err = mgr.Token(context.Background())
	if err != nil || tok != "at_bob_2" {
		t.Fatalf("token after bob reauth = (%q, %v), want at_bob_2", tok, err)
	}

	// 6. Logout active Bob — revokes rt_bob_2 and auto-switches to remaining usable account (Alice).
	if err := mgr.LogoutAccount(context.Background(), bobID, false, false); err != nil {
		t.Fatalf("LogoutAccount(bob): %v", err)
	}
	mock.mu.Lock()
	if len(mock.revokeRequests) != 1 || mock.revokeRequests[0].Get("token") != "rt_bob_2" {
		t.Fatalf("expected revocation for rt_bob_2, got %+v", mock.revokeRequests)
	}
	mock.mu.Unlock()
	stAfterLogout := mgr.Status()
	if len(stAfterLogout.Accounts) != 2 || !stAfterLogout.Connected || stAfterLogout.ActiveAccountID != aliceID {
		t.Fatalf("expected auto-switch to alice after bob logout, got %+v", stAfterLogout)
	}
}

func TestRefreshDoesNotClobberConcurrentAccountSwitch(t *testing.T) {
	mock := newMockOIDCServer(t)
	mock.refreshDelay = 80 * time.Millisecond
	dataDir := t.TempDir()
	now := time.Now().UTC()

	seed := Record{
		HostID:          "urn:uuid:host-switch",
		ActiveAccountID: "acct-a",
		Accounts: []AccountRecord{
			{
				ID:            "acct-a",
				ClientID:      "oaiapp_a",
				AccessToken:   "at_a_expired",
				RefreshToken:  "rt_a_1",
				ExpiresAt:     now.Add(-time.Minute),
				GrantedScopes: []string{"openid", "offline_access", ScopeDirectPlanUsage},
				Account:       Account{Sub: "sub_a", Email: "a@example.com"},
			},
			{
				ID:            "acct-b",
				ClientID:      "oaiapp_b",
				AccessToken:   "at_b_fresh",
				RefreshToken:  "rt_b_1",
				ExpiresAt:     now.Add(time.Hour),
				GrantedScopes: []string{"openid", "offline_access", ScopeDirectPlanUsage},
				Account:       Account{Sub: "sub_b", Email: "b@example.com"},
			},
		},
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

	done := make(chan error, 1)
	go func() {
		_, tokErr := mgr.Token(context.Background())
		done <- tokErr
	}()

	time.Sleep(20 * time.Millisecond)
	if _, err := mgr.SwitchAccount("acct-b", false); err != nil {
		t.Fatalf("SwitchAccount(acct-b): %v", err)
	}
	if err := <-done; err != nil {
		t.Fatalf("background refresh error: %v", err)
	}

	// Active account MUST stay acct-b, while acct-a MUST retain its rotated refresh token.
	st := mgr.Status()
	if st.ActiveAccountID != "acct-b" || st.Email != "b@example.com" {
		t.Fatalf("concurrent refresh clobbered active account: %+v", st)
	}
	reloaded, err := LoadRecord(DefaultStorePath(dataDir))
	if err != nil {
		t.Fatalf("LoadRecord: %v", err)
	}
	acctA, idx := reloaded.FindAccount("acct-a")
	if idx < 0 || acctA.RefreshToken != "rt_rotated_1" || acctA.AccessToken != "at_refreshed_1" {
		t.Fatalf("acct-a rotated tokens not persisted: %+v", acctA)
	}
	tok, err := mgr.Token(context.Background())
	if err != nil || tok != "at_b_fresh" {
		t.Fatalf("active token should be acct-b's token, got (%q, %v)", tok, err)
	}
}

func TestBackgroundRefreshDueAccountsSweepsIdleAndRespectsEarliestRefreshAt(t *testing.T) {
	mock := newMockOIDCServer(t)
	dataDir := t.TempDir()
	now := time.Now().UTC()

	seed := Record{
		HostID:          "urn:uuid:host-bg",
		ActiveAccountID: "acct-active-fresh",
		Accounts: []AccountRecord{
			{
				ID:            "acct-active-fresh",
				ClientID:      "oaiapp_active",
				AccessToken:   "at_active_fresh",
				RefreshToken:  "rt_active",
				ExpiresAt:     now.Add(50 * time.Minute),
				GrantedScopes: []string{"openid", "offline_access", ScopeDirectPlanUsage},
				Account:       Account{Sub: "sub_active", Email: "active@example.com"},
				UpdatedAt:     now.Add(-10 * time.Minute),
			},
			{
				ID:            "acct-backup-expired",
				ClientID:      "oaiapp_backup_exp",
				AccessToken:   "at_backup_old",
				RefreshToken:  "rt_backup_exp",
				ExpiresAt:     now.Add(-time.Minute),
				GrantedScopes: []string{"openid", "offline_access", ScopeDirectPlanUsage},
				Account:       Account{Sub: "sub_exp", Email: "expired@example.com"},
				UpdatedAt:     now.Add(-2 * time.Hour),
			},
			{
				ID:            "acct-backup-stale-age",
				ClientID:      "oaiapp_backup_age",
				AccessToken:   "at_backup_long",
				RefreshToken:  "rt_backup_age",
				ExpiresAt:     now.Add(10 * 24 * time.Hour),
				GrantedScopes: []string{"openid", "offline_access", ScopeDirectPlanUsage},
				Account:       Account{Sub: "sub_age", Email: "stale@example.com"},
				UpdatedAt:     now.Add(-4 * 24 * time.Hour),
			},
			{
				ID:                "acct-backup-earliest",
				ClientID:          "oaiapp_backup_early",
				AccessToken:       "at_backup_early",
				RefreshToken:      "rt_backup_early",
				ExpiresAt:         now.Add(3 * time.Minute),
				EarliestRefreshAt: now.Add(2 * time.Minute),
				GrantedScopes:     []string{"openid", "offline_access", ScopeDirectPlanUsage},
				Account:           Account{Sub: "sub_early", Email: "early@example.com"},
				UpdatedAt:         now.Add(-4 * 24 * time.Hour),
			},
		},
	}
	if err := SaveRecord(DefaultStorePath(dataDir), seed); err != nil {
		t.Fatalf("SaveRecord: %v", err)
	}

	var (
		mu      sync.Mutex
		changes []Status
	)
	mgr, err := NewManager(Config{
		DataDir:                 dataDir,
		Issuer:                  mock.server.URL,
		Now:                     func() time.Time { return now },
		BackgroundRefreshMaxAge: 3 * 24 * time.Hour,
		OnChange: func(st Status) {
			mu.Lock()
			changes = append(changes, st)
			mu.Unlock()
		},
	})
	if err != nil {
		t.Fatalf("NewManager: %v", err)
	}

	refreshed := mgr.RefreshDueAccounts(context.Background())
	if refreshed != 2 {
		t.Fatalf("RefreshDueAccounts refreshed = %d, want 2", refreshed)
	}
	if mock.refreshCounter.Load() != 2 {
		t.Fatalf("token endpoint refresh count = %d, want 2", mock.refreshCounter.Load())
	}

	reloaded, err := LoadRecord(DefaultStorePath(dataDir))
	if err != nil {
		t.Fatalf("LoadRecord: %v", err)
	}
	if reloaded.ActiveAccountID != "acct-active-fresh" {
		t.Fatalf("ActiveAccountID changed to %q, want acct-active-fresh", reloaded.ActiveAccountID)
	}
	activeRec, _ := reloaded.FindAccount("acct-active-fresh")
	if activeRec.RefreshToken != "rt_active" {
		t.Fatalf("fresh active account should not have been refreshed: %+v", activeRec)
	}
	earlyRec, _ := reloaded.FindAccount("acct-backup-earliest")
	if earlyRec.RefreshToken != "rt_backup_early" {
		t.Fatalf("account before earliest_refresh_at should not have been refreshed: %+v", earlyRec)
	}
	expRec, _ := reloaded.FindAccount("acct-backup-expired")
	if expRec.RefreshToken == "rt_backup_exp" {
		t.Fatalf("expired backup account should have been refreshed: %+v", expRec)
	}
	ageRec, _ := reloaded.FindAccount("acct-backup-stale-age")
	if ageRec.RefreshToken == "rt_backup_age" {
		t.Fatalf("stale-age backup account should have been refreshed: %+v", ageRec)
	}

	mu.Lock()
	if len(changes) != 1 || !changes[0].Silent {
		t.Fatalf("expected 1 silent OnChange notification, got %+v", changes)
	}
	mu.Unlock()
}

func TestBackgroundRefreshTickerRunsAndStopsCleanly(t *testing.T) {
	mock := newMockOIDCServer(t)
	dataDir := t.TempDir()
	now := time.Now().UTC()

	seed := Record{
		HostID:          "urn:uuid:host-ticker",
		ActiveAccountID: "acct-exp",
		Accounts: []AccountRecord{
			{
				ID:            "acct-exp",
				ClientID:      "oaiapp_ticker",
				AccessToken:   "at_old",
				RefreshToken:  "rt_old",
				ExpiresAt:     now.Add(-time.Minute),
				GrantedScopes: []string{"openid", "offline_access", ScopeDirectPlanUsage},
				Account:       Account{Sub: "sub_ticker", Email: "ticker@example.com"},
				UpdatedAt:     now.Add(-time.Hour),
			},
		},
	}
	if err := SaveRecord(DefaultStorePath(dataDir), seed); err != nil {
		t.Fatalf("SaveRecord: %v", err)
	}

	mgr, err := NewManager(Config{
		DataDir:                       dataDir,
		Issuer:                        mock.server.URL,
		Now:                           func() time.Time { return now },
		BackgroundRefreshInterval:     50 * time.Millisecond,
		BackgroundRefreshInitialDelay: 10 * time.Millisecond,
	})
	if err != nil {
		t.Fatalf("NewManager: %v", err)
	}
	defer mgr.Close()

	deadline := time.Now().Add(2 * time.Second)
	for time.Now().Before(deadline) {
		if mock.refreshCounter.Load() >= 1 {
			break
		}
		time.Sleep(15 * time.Millisecond)
	}
	if mock.refreshCounter.Load() != 1 {
		t.Fatalf("expected background ticker to refresh expired account once, got %d", mock.refreshCounter.Load())
	}
	mgr.Close()
}

func TestRefreshDoesNotOverwriteConcurrentReauthCredentials(t *testing.T) {
	mock := newMockOIDCServer(t)
	now := time.Date(2026, 4, 17, 12, 0, 0, 0, time.UTC)

	refreshEntered := make(chan struct{})
	releaseRefresh := make(chan struct{})
	mock.onRefresh = func(form url.Values) {
		close(refreshEntered)
		<-releaseRefresh
	}

	dataDir := t.TempDir()
	seed := Record{
		HostID:          "urn:uuid:host-reauth-race",
		ActiveAccountID: "acct-1",
		Accounts: []AccountRecord{
			{
				ID:            "acct-1",
				ClientID:      "oaiapp_reauth",
				AccessToken:   "at_old",
				RefreshToken:  "rt_old",
				ExpiresAt:     now.Add(-time.Minute),
				GrantedScopes: []string{"openid", "offline_access", ScopeDirectPlanUsage},
				Account:       Account{Sub: "sub_reauth", Email: "alice@example.com", Name: "Alice", PlanType: "pro"},
				UpdatedAt:     now.Add(-time.Hour),
			},
		},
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
	defer mgr.Close()

	// Start background refresh with the old refresh token and wait until it is in flight.
	bgDone := make(chan int, 1)
	go func() {
		bgDone <- mgr.RefreshDueAccounts(context.Background())
	}()
	select {
	case <-refreshEntered:
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for background refresh to start")
	}

	// Complete interactive re-authorization for the same account while the old refresh is in flight.
	mock.mu.Lock()
	mock.returnSub = "sub_reauth"
	mock.returnEmail = "alice@example.com"
	mock.returnAccessToken = "at_reauthed_fresh"
	mock.returnRefreshToken = "rt_reauthed_fresh"
	mock.mu.Unlock()

	startRes, err := mgr.StartWithOptions(context.Background(), StartOptions{AccountID: "acct-1"})
	if err != nil {
		t.Fatalf("StartWithOptions: %v", err)
	}
	authURL, err := url.Parse(startRes.AuthorizeURL)
	if err != nil {
		t.Fatalf("parse authorize url: %v", err)
	}
	q := authURL.Query()
	mock.mu.Lock()
	mock.expectNonce = q.Get("nonce")
	mock.mu.Unlock()

	cbURL := q.Get("redirect_uri") + "?code=code_reauth_1&state=" + url.QueryEscape(q.Get("state")) + "&client_id=oaiapp_reauth"
	cbResp, err := http.Get(cbURL)
	if err != nil {
		t.Fatalf("GET callback: %v", err)
	}
	_ = cbResp.Body.Close()
	if cbResp.StatusCode != http.StatusOK {
		t.Fatalf("callback status=%d, want 200", cbResp.StatusCode)
	}

	// Now let the stale background refresh finish with its own rotated token.
	close(releaseRefresh)
	refreshed := <-bgDone
	if refreshed != 0 {
		t.Fatalf("stale refresh should not count as refreshed after concurrent reauth, got %d", refreshed)
	}

	tok, err := mgr.Token(context.Background())
	if err != nil {
		t.Fatalf("Token after race: %v", err)
	}
	if tok != "at_reauthed_fresh" {
		t.Fatalf("expected re-authorized access token to be preserved, got %q", tok)
	}
	persisted, err := LoadRecord(DefaultStorePath(dataDir))
	if err != nil {
		t.Fatalf("LoadRecord: %v", err)
	}
	acct, idx := persisted.FindAccount("acct-1")
	if idx < 0 {
		t.Fatalf("expected acct-1 to exist")
	}
	if acct.RefreshToken != "rt_reauthed_fresh" || acct.AccessToken != "at_reauthed_fresh" {
		t.Fatalf("stale refresh overwrote re-authorized credentials: %+v", acct)
	}
}

func TestRefreshInvalidGrantDoesNotMarkReauthedAccountFailed(t *testing.T) {
	mock := newMockOIDCServer(t)
	now := time.Date(2026, 4, 17, 12, 0, 0, 0, time.UTC)

	refreshEntered := make(chan struct{})
	releaseRefresh := make(chan struct{})
	mock.onRefresh = func(form url.Values) {
		close(refreshEntered)
		<-releaseRefresh
	}

	dataDir := t.TempDir()
	seed := Record{
		HostID:          "urn:uuid:host-reauth-invalid-grant",
		ActiveAccountID: "acct-1",
		Accounts: []AccountRecord{
			{
				ID:            "acct-1",
				ClientID:      "oaiapp_reauth2",
				AccessToken:   "at_old",
				RefreshToken:  "rt_old",
				ExpiresAt:     now.Add(-time.Minute),
				GrantedScopes: []string{"openid", "offline_access", ScopeDirectPlanUsage},
				Account:       Account{Sub: "sub_reauth2", Email: "alice@example.com", Name: "Alice", PlanType: "pro"},
				UpdatedAt:     now.Add(-time.Hour),
			},
		},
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
	defer mgr.Close()

	bgDone := make(chan int, 1)
	go func() {
		bgDone <- mgr.RefreshDueAccounts(context.Background())
	}()
	select {
	case <-refreshEntered:
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for background refresh to start")
	}

	// Re-authorize the same account, then let the stale refresh fail with invalid_grant.
	mock.mu.Lock()
	mock.returnSub = "sub_reauth2"
	mock.returnEmail = "alice@example.com"
	mock.returnAccessToken = "at_new_ok"
	mock.returnRefreshToken = "rt_new_ok"
	mock.nextRefreshError = "invalid_grant"
	mock.mu.Unlock()

	startRes, err := mgr.StartWithOptions(context.Background(), StartOptions{AccountID: "acct-1"})
	if err != nil {
		t.Fatalf("StartWithOptions: %v", err)
	}
	authURL, err := url.Parse(startRes.AuthorizeURL)
	if err != nil {
		t.Fatalf("parse authorize url: %v", err)
	}
	q := authURL.Query()
	mock.mu.Lock()
	mock.expectNonce = q.Get("nonce")
	mock.mu.Unlock()

	cbURL := q.Get("redirect_uri") + "?code=code_reauth_2&state=" + url.QueryEscape(q.Get("state")) + "&client_id=oaiapp_reauth2"
	cbResp, err := http.Get(cbURL)
	if err != nil {
		t.Fatalf("GET callback: %v", err)
	}
	_ = cbResp.Body.Close()

	close(releaseRefresh)
	<-bgDone

	st := mgr.Status()
	if st.NeedsReauth {
		t.Fatalf("stale invalid_grant marked re-authorized account as NeedsReauth: %+v", st)
	}
	tok, err := mgr.Token(context.Background())
	if err != nil || tok != "at_new_ok" {
		t.Fatalf("Token after stale invalid_grant = (%q, %v), want (at_new_ok, nil)", tok, err)
	}
}

func TestBackupAccountRefreshDoesNotBlockActiveAccount(t *testing.T) {
	mock := newMockOIDCServer(t)
	now := time.Date(2026, 4, 17, 12, 0, 0, 0, time.UTC)

	backupEntered := make(chan struct{})
	releaseBackup := make(chan struct{})
	mock.onRefresh = func(form url.Values) {
		if form.Get("refresh_token") == "rt_backup" {
			close(backupEntered)
			<-releaseBackup
		}
	}

	dataDir := t.TempDir()
	seed := Record{
		HostID:          "urn:uuid:host-per-acct-lock",
		ActiveAccountID: "acct-active",
		Accounts: []AccountRecord{
			{
				ID:            "acct-backup",
				ClientID:      "oaiapp_backup",
				AccessToken:   "at_backup_old",
				RefreshToken:  "rt_backup",
				ExpiresAt:     now.Add(-time.Minute),
				GrantedScopes: []string{"openid", "offline_access", ScopeDirectPlanUsage},
				Account:       Account{Sub: "sub_backup", Email: "backup@example.com"},
				UpdatedAt:     now.Add(-time.Hour),
			},
			{
				ID:            "acct-active",
				ClientID:      "oaiapp_active",
				AccessToken:   "at_active_old",
				RefreshToken:  "rt_active",
				ExpiresAt:     now.Add(-time.Minute),
				GrantedScopes: []string{"openid", "offline_access", ScopeDirectPlanUsage},
				Account:       Account{Sub: "sub_active", Email: "active@example.com"},
				UpdatedAt:     now.Add(-time.Hour),
			},
		},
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
	defer mgr.Close()

	// Kick off a slow background refresh specifically on the backup account.
	bgDone := make(chan error, 1)
	go func() {
		_, _, err := mgr.refreshAccountLocked(context.Background(), "acct-backup", "", false, true)
		bgDone <- err
	}()
	select {
	case <-backupEntered:
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for backup refresh to start")
	}

	// While backup refresh is blocked, active account's Token() must succeed immediately.
	activeCtx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	tok, err := mgr.Token(activeCtx)
	if err != nil {
		close(releaseBackup)
		t.Fatalf("active account Token() blocked or failed while backup refresh hung: %v", err)
	}
	if !strings.HasPrefix(tok, "at_refreshed_") {
		close(releaseBackup)
		t.Fatalf("unexpected active refreshed token: %q", tok)
	}

	close(releaseBackup)
	if err := <-bgDone; err != nil {
		t.Fatalf("backup refresh failed: %v", err)
	}
}

func TestRefreshWaitHonorsContextCancellation(t *testing.T) {
	mock := newMockOIDCServer(t)
	now := time.Date(2026, 4, 17, 12, 0, 0, 0, time.UTC)

	firstEntered := make(chan struct{})
	releaseFirst := make(chan struct{})
	mock.onRefresh = func(form url.Values) {
		close(firstEntered)
		<-releaseFirst
	}

	dataDir := t.TempDir()
	seed := Record{
		HostID:          "urn:uuid:host-cancel-wait",
		ActiveAccountID: "acct-1",
		Accounts: []AccountRecord{
			{
				ID:            "acct-1",
				ClientID:      "oaiapp_cancel",
				AccessToken:   "at_old",
				RefreshToken:  "rt_old",
				ExpiresAt:     now.Add(-time.Minute),
				GrantedScopes: []string{"openid", "offline_access", ScopeDirectPlanUsage},
				Account:       Account{Sub: "sub_cancel", Email: "cancel@example.com"},
				UpdatedAt:     now.Add(-time.Hour),
			},
		},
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
	defer mgr.Close()

	firstDone := make(chan error, 1)
	go func() {
		_, err := mgr.Token(context.Background())
		firstDone <- err
	}()
	select {
	case <-firstEntered:
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for first refresh to start")
	}

	// Second caller waiting on the same account's lock must exit promptly when ctx is cancelled.
	waitCtx, cancel := context.WithTimeout(context.Background(), 80*time.Millisecond)
	defer cancel()
	start := time.Now()
	_, err = mgr.Token(waitCtx)
	elapsed := time.Since(start)
	if err == nil {
		close(releaseFirst)
		t.Fatal("expected cancelled waiting caller to return an error")
	}
	if elapsed > time.Second {
		close(releaseFirst)
		t.Fatalf("cancelled caller waited too long: %v", elapsed)
	}
	if contracts.CodeOf(err) != contracts.ErrTimeout && contracts.CodeOf(err) != contracts.ErrCancelled {
		close(releaseFirst)
		t.Fatalf("unexpected error code for cancelled wait: %v (code=%s)", err, contracts.CodeOf(err))
	}

	close(releaseFirst)
	if err := <-firstDone; err != nil {
		t.Fatalf("first refresh failed: %v", err)
	}
}

func TestFormatOAuthExchangeErrorIncludesStatusAndProxyHint(t *testing.T) {
	if got := formatOAuthExchangeError("换取 ChatGPT 访问令牌失败", oauthErrorResponse{}, http.StatusForbidden, errors.New("oauth token endpoint returned 403 ()")); !strings.Contains(got, "HTTP 403") || !strings.Contains(got, "代理") {
		t.Fatalf("403 non-JSON error = %q, want HTTP 403 and proxy hint", got)
	}
	if got := formatOAuthExchangeError("换取 ChatGPT 访问令牌失败", oauthErrorResponse{Error: "invalid_grant", ErrorDescription: "code expired"}, http.StatusBadRequest, errors.New("400")); got != "换取 ChatGPT 访问令牌失败: code expired" {
		t.Fatalf("OAuth JSON error = %q", got)
	}
	if got := formatOAuthExchangeError("换取 ChatGPT 访问令牌失败", oauthErrorResponse{}, http.StatusBadGateway, errors.New("502")); !strings.Contains(got, "HTTP 502") {
		t.Fatalf("502 non-JSON error = %q, want HTTP 502", got)
	}
	if got := formatOAuthExchangeError("换取 ChatGPT 访问令牌失败", oauthErrorResponse{}, 0, context.DeadlineExceeded); !strings.Contains(got, "超时") {
		t.Fatalf("timeout error = %q, want timeout hint", got)
	}
}

func TestTokenExchangeForbiddenHTMLSurfacesHTTP403(t *testing.T) {
	blockedSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "text/html")
		w.WriteHeader(http.StatusForbidden)
		_, _ = w.Write([]byte("<html><body>Access denied</body></html>"))
	}))
	defer blockedSrv.Close()

	mgr, err := NewManager(Config{
		DataDir: t.TempDir(),
		Issuer:  blockedSrv.URL,
	})
	if err != nil {
		t.Fatalf("NewManager: %v", err)
	}
	defer mgr.Close()

	startRes, err := mgr.Start(context.Background())
	if err != nil {
		t.Fatalf("Start: %v", err)
	}
	authURL, err := url.Parse(startRes.AuthorizeURL)
	if err != nil {
		t.Fatalf("parse authorize url: %v", err)
	}
	q := authURL.Query()
	cbURL := q.Get("redirect_uri") + "?code=code_403&state=" + url.QueryEscape(q.Get("state")) + "&client_id=oaiapp_403"
	cbResp, err := http.Get(cbURL)
	if err != nil {
		t.Fatalf("GET callback: %v", err)
	}
	_ = cbResp.Body.Close()

	st := mgr.Status()
	if !strings.Contains(st.LastError, "HTTP 403") {
		t.Fatalf("Status().LastError = %q, want HTTP 403", st.LastError)
	}
}

func TestRemoteCallbackSingleUse(t *testing.T) {
	mock := newMockOIDCServer(t)
	var events []Status
	m, err := NewManager(Config{CallbackAddr: "invalid", OnChange: func(st Status) { events = append(events, st) }, DataDir: t.TempDir(), AppName: "Tuka", Issuer: mock.server.URL})
	if err != nil {
		t.Fatal(err)
	}
	defer m.Close()
	start, e := m.StartWithOptions(context.Background(), StartOptions{CallbackPort: 42319})
	if e != nil {
		t.Fatal(e)
	}
	u, _ := url.Parse(start.AuthorizeURL)
	q := u.Query()
	mock.mu.Lock()
	mock.expectNonce = q.Get("nonce")
	mock.mu.Unlock()
	send := func(state string, want int) {
		r := httptest.NewRequest("POST", "/", nil)
		w := httptest.NewRecorder()
		m.CompleteRemote(w, r, start.FlowID, url.Values{"code": {"auth_code_1"}, "state": {state}, "client_id": {mock.issuedClientID}})
		if w.Code != want {
			t.Fatal(w.Code)
		}
	}
	send("bad", 400)
	send(q.Get("state"), 200)
	if !m.Status().Connected {
		t.Fatal("not connected")
	}
	send(q.Get("state"), 410)
	ctx := context.Background()
	if _, err := m.SwitchAccount(m.Status().ActiveAccountID, true); err != nil {
		t.Fatal(err)
	}
	if _, err := m.StartWithOptions(ctx, StartOptions{CallbackPort: 42319}); err != nil || !m.Cancel(true) {
		t.Fatal("cancel remote", err)
	}
	failed, err := m.StartWithOptions(ctx, StartOptions{CallbackPort: 42319})
	if err != nil {
		t.Fatal(err)
	}
	auth, _ := url.Parse(failed.AuthorizeURL)
	m.CompleteRemote(httptest.NewRecorder(), httptest.NewRequest("POST", "/", nil), failed.FlowID, url.Values{"state": {auth.Query().Get("state")}, "error": {"access_denied"}})
	if err := m.LogoutAccount(ctx, "", false, true); err != nil {
		t.Fatal(err)
	}
	if len(events) != 5 {
		t.Fatal(len(events))
	}
	for i, event := range events {
		if !event.RemoteCallback {
			t.Fatalf("event %d leaked into local OAuth channel", i)
		}
	}
}

func TestAccountCredentialsStayPinnedUntilLogout(t *testing.T) {
	dir := t.TempDir()
	rec := Record{ActiveAccountID: "a"}
	for _, id := range []string{"a", "b"} {
		rec.Accounts = append(rec.Accounts, AccountRecord{ID: id, ClientID: id, AccessToken: "fixture-" + id, GrantedScopes: []string{ScopeDirectPlanUsage}, ExpiresAt: time.Now().Add(time.Hour)})
	}
	if err := SaveRecord(DefaultStorePath(dir), rec); err != nil {
		t.Fatal(err)
	}
	m, err := NewManager(Config{DataDir: dir, AppName: "Tuka"})
	if err != nil {
		t.Fatal(err)
	}
	defer m.Close()
	resolve, refresh := m.AccountCredentials("a")
	if _, err = m.SwitchAccount("b", false); err != nil {
		t.Fatal(err)
	}
	if token, err := resolve(t.Context()); err != nil || token != "fixture-a" {
		t.Fatal("old generation followed account switch")
	}
	if token, err := refresh(t.Context(), "stale"); err != nil || token != "fixture-a" {
		t.Fatal("refresh followed account switch")
	}
	if err = m.LogoutAccount(t.Context(), "a", false, false); err != nil {
		t.Fatal(err)
	}
	if _, err = resolve(t.Context()); err == nil {
		t.Fatal("logged-out generation must fail closed")
	}
}
