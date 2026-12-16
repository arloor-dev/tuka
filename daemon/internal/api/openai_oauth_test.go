package api

import (
	"bytes"
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/localsettings"
	"github.com/arloor/tuka/daemon/internal/openaioauth"
	"google.golang.org/adk/v2/session"
)

type stubOpenAIOAuth struct {
	status          openaioauth.Status
	startRes        openaioauth.StartResult
	lastStartOpts   openaioauth.StartOptions
	cancelCalled    bool
	switchCalled    bool
	lastSwitchID    string
	logoutCalled    bool
	lastLogoutID    string
	lastResetClient bool
}

func (s *stubOpenAIOAuth) Token(context.Context) (string, error) { return "fixture", nil }
func (s *stubOpenAIOAuth) Status() openaioauth.Status            { return s.status }
func (s *stubOpenAIOAuth) StartWithOptions(_ context.Context, opts openaioauth.StartOptions) (openaioauth.StartResult, error) {
	s.lastStartOpts = opts
	s.status.Pending = true
	return s.startRes, nil
}
func (s *stubOpenAIOAuth) SwitchAccount(accountID string, _ bool) (openaioauth.Status, error) {
	s.switchCalled = true
	s.lastSwitchID = accountID
	found := false
	for i := range s.status.Accounts {
		if s.status.Accounts[i].ID == accountID {
			found = true
			s.status.Accounts[i].Active = true
			s.status.ActiveAccountID = accountID
			s.status.Email = s.status.Accounts[i].Email
			s.status.PlanUsageGranted = s.status.Accounts[i].PlanUsageGranted
			s.status.Connected = true
		} else {
			s.status.Accounts[i].Active = false
		}
	}
	if !found {
		return openaioauth.Status{}, openaioauth.ErrAccountNotFound
	}
	return s.status, nil
}
func (s *stubOpenAIOAuth) Cancel(_ bool) bool {
	s.cancelCalled = true
	s.status.Pending = false
	return true
}
func (s *stubOpenAIOAuth) LogoutAccount(_ context.Context, accountID string, resetClient, _ bool) error {
	s.logoutCalled = true
	s.lastLogoutID = accountID
	s.lastResetClient = resetClient
	if accountID == "" || len(s.status.Accounts) <= 1 {
		s.status = openaioauth.Status{}
		return nil
	}
	remaining := make([]openaioauth.AccountSummary, 0, len(s.status.Accounts)-1)
	for _, acct := range s.status.Accounts {
		if acct.ID != accountID {
			remaining = append(remaining, acct)
		}
	}
	if len(remaining) == len(s.status.Accounts) {
		return openaioauth.ErrAccountNotFound
	}
	remaining[0].Active = true
	s.status.Accounts = remaining
	s.status.ActiveAccountID = remaining[0].ID
	s.status.Email = remaining[0].Email
	s.status.Connected = true
	s.status.PlanUsageGranted = remaining[0].PlanUsageGranted
	return nil
}

func TestOpenAIOAuthRoutesSecurityAndLifecycle(t *testing.T) {
	const localToken = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
	const remoteToken = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210"

	dataDir := t.TempDir()
	settingsStore, err := localsettings.New(context.Background(), dataDir, "", nil)
	if err != nil {
		t.Fatalf("localsettings.New: %v", err)
	}
	stub := &stubOpenAIOAuth{
		status: openaioauth.Status{
			Connected:        true,
			PlanUsageGranted: true,
			ActiveAccountID:  "acct-1",
			Email:            "dev@example.com",
			Accounts: []openaioauth.AccountSummary{
				{ID: "acct-1", Active: true, PlanUsageGranted: true, Email: "dev@example.com"},
				{ID: "acct-2", Active: false, PlanUsageGranted: true, Email: "work@example.com"},
			},
		},
		startRes: openaioauth.StartResult{
			FlowID:       "flow-1",
			AuthorizeURL: "https://auth.openai.com/api/accounts/authorize?client_id=dynamic_agent_client",
			ExpiresAt:    "2026-12-08T18:00:00Z",
		},
	}

	srv, err := NewServer(Config{
		AppName:           "tuka",
		DefaultUserID:     "local",
		Sessions:          session.InMemoryService(),
		InternalAPIKey:    localToken,
		Settings:          settingsStore,
		WorkspaceDir:      dataDir,
		OpenAIOAuth:       stub,
		OpenAIOAuthActive: true,
	})
	if err != nil {
		t.Fatalf("NewServer: %v", err)
	}
	srv.SetRemoteRuntime(remoteToken, nil)

	t.Run("remote handler rejects OAuth endpoints with 403", func(t *testing.T) {
		for _, path := range []string{"/api/chat/auth/openai/start", "/api/chat/auth/openai/switch"} {
			req := httptest.NewRequest(http.MethodPost, path, bytes.NewBufferString(`{"accountId":"acct-2"}`))
			req.Header.Set("Authorization", "Bearer "+remoteToken)
			rec := httptest.NewRecorder()
			srv.RemoteHandler().ServeHTTP(rec, req)
			if rec.Code != http.StatusForbidden {
				t.Fatalf("remote %s status = %d, want 403 (body=%s)", path, rec.Code, rec.Body.String())
			}
		}
		reqUsage := httptest.NewRequest(http.MethodGet, "/api/chat/auth/openai/usage", nil)
		reqUsage.Header.Set("Authorization", "Bearer "+remoteToken)
		recUsage := httptest.NewRecorder()
		srv.RemoteHandler().ServeHTTP(recUsage, reqUsage)
		if recUsage.Code != http.StatusForbidden {
			t.Fatalf("remote /api/chat/auth/openai/usage status = %d, want 403", recUsage.Code)
		}
	})

	t.Run("local admin queries codex usage snapshot", func(t *testing.T) {
		prev := queryLocalCodexUsage
		defer func() { queryLocalCodexUsage = prev }()
		queryLocalCodexUsage = func(_ context.Context, accounts []openaioauth.AccountSummary, _ openaioauth.CodexUsageOptions) (openaioauth.CodexUsageSnapshot, error) {
			return openaioauth.CodexUsageSnapshot{
				Available:        true,
				Source:           "codex_auth_json",
				Email:            "dev@example.com",
				PlanType:         "prolite",
				MatchedAccountID: openaioauth.MatchCodexUsageAccount(accounts, "", "dev@example.com", ""),
				Allowed:          true,
				Windows: []openaioauth.CodexUsageWindow{
					{ID: "primary", UsedPercent: 9, LimitWindowSeconds: 604800, ResetAt: "2026-12-22T00:00:00Z"},
				},
			}, nil
		}
		req := httptest.NewRequest(http.MethodGet, "/api/chat/auth/openai/usage", nil)
		req.Header.Set("Authorization", "Bearer "+localToken)
		rec := httptest.NewRecorder()
		srv.ServeHTTP(rec, req)
		if rec.Code != http.StatusOK {
			t.Fatalf("usage status = %d, want 200 (body=%s)", rec.Code, rec.Body.String())
		}
		if rec.Header().Get("Cache-Control") != "no-store" {
			t.Fatalf("Cache-Control = %q, want no-store", rec.Header().Get("Cache-Control"))
		}
		if !strings.Contains(rec.Body.String(), `"matchedAccountId":"acct-1"`) || !strings.Contains(rec.Body.String(), `"usedPercent":9`) {
			t.Fatalf("unexpected usage body: %s", rec.Body.String())
		}
	})

	t.Run("remote handler omits openAiOAuth from settings", func(t *testing.T) {
		req := httptest.NewRequest(http.MethodGet, "/api/chat/settings", nil)
		req.Header.Set("Authorization", "Bearer "+remoteToken)
		rec := httptest.NewRecorder()
		srv.RemoteHandler().ServeHTTP(rec, req)
		if rec.Code != http.StatusOK {
			t.Fatalf("remote settings status = %d, want 200", rec.Code)
		}
		var payload struct {
			Settings localsettings.PublicView `json:"settings"`
		}
		if err := json.Unmarshal(rec.Body.Bytes(), &payload); err != nil {
			t.Fatalf("unmarshal remote settings: %v", err)
		}
		if payload.Settings.OpenAIOAuth != nil {
			t.Fatalf("remote client must not receive openAiOAuth accounts, got %+v", payload.Settings.OpenAIOAuth)
		}
		if strings.Contains(rec.Body.String(), "dev@example.com") || strings.Contains(rec.Body.String(), "work@example.com") {
			t.Fatalf("remote settings body leaked OAuth emails: %s", rec.Body.String())
		}
	})

	t.Run("local admin gets settings with redacted openAiOAuth", func(t *testing.T) {
		req := httptest.NewRequest(http.MethodGet, "/api/chat/settings", nil)
		req.Header.Set("Authorization", "Bearer "+localToken)
		rec := httptest.NewRecorder()
		srv.ServeHTTP(rec, req)
		if rec.Code != http.StatusOK {
			t.Fatalf("settings status = %d, want 200", rec.Code)
		}
		var payload struct {
			Settings localsettings.PublicView `json:"settings"`
		}
		if err := json.Unmarshal(rec.Body.Bytes(), &payload); err != nil {
			t.Fatalf("unmarshal settings: %v", err)
		}
		if payload.Settings.OpenAIOAuth == nil || payload.Settings.OpenAIOAuth.Email != "dev@example.com" || len(payload.Settings.OpenAIOAuth.Accounts) != 2 {
			t.Fatalf("expected openAiOAuth status with 2 accounts in settings, got %+v", payload.Settings.OpenAIOAuth)
		}
	})

	t.Run("local admin start switch cancel logout", func(t *testing.T) {
		req := httptest.NewRequest(http.MethodPost, "/api/chat/auth/openai/start", bytes.NewBufferString(`{"addAccount":true}`))
		req.Header.Set("Authorization", "Bearer "+localToken)
		rec := httptest.NewRecorder()
		srv.ServeHTTP(rec, req)
		if rec.Code != http.StatusOK || !strings.Contains(rec.Body.String(), "dynamic_agent_client") || !stub.lastStartOpts.AddAccount {
			t.Fatalf("start failed: %d %s opts=%+v", rec.Code, rec.Body.String(), stub.lastStartOpts)
		}

		reqCancel := httptest.NewRequest(http.MethodPost, "/api/chat/auth/openai/cancel", nil)
		reqCancel.Header.Set("Authorization", "Bearer "+localToken)
		recCancel := httptest.NewRecorder()
		srv.ServeHTTP(recCancel, reqCancel)
		if recCancel.Code != http.StatusOK || !stub.cancelCalled {
			t.Fatalf("cancel failed: %d", recCancel.Code)
		}

		reqSwitchBad := httptest.NewRequest(http.MethodPost, "/api/chat/auth/openai/switch", bytes.NewBufferString(`{"accountId":""}`))
		reqSwitchBad.Header.Set("Authorization", "Bearer "+localToken)
		recSwitchBad := httptest.NewRecorder()
		srv.ServeHTTP(recSwitchBad, reqSwitchBad)
		if recSwitchBad.Code != http.StatusBadRequest {
			t.Fatalf("switch empty accountId status = %d, want 400", recSwitchBad.Code)
		}

		reqSwitchMissing := httptest.NewRequest(http.MethodPost, "/api/chat/auth/openai/switch", bytes.NewBufferString(`{"accountId":"missing"}`))
		reqSwitchMissing.Header.Set("Authorization", "Bearer "+localToken)
		recSwitchMissing := httptest.NewRecorder()
		srv.ServeHTTP(recSwitchMissing, reqSwitchMissing)
		if recSwitchMissing.Code != http.StatusNotFound {
			t.Fatalf("switch missing accountId status = %d, want 404", recSwitchMissing.Code)
		}

		reqSwitch := httptest.NewRequest(http.MethodPost, "/api/chat/auth/openai/switch", bytes.NewBufferString(`{"accountId":"acct-2"}`))
		reqSwitch.Header.Set("Authorization", "Bearer "+localToken)
		recSwitch := httptest.NewRecorder()
		srv.ServeHTTP(recSwitch, reqSwitch)
		if recSwitch.Code != http.StatusOK || !stub.switchCalled || stub.lastSwitchID != "acct-2" {
			t.Fatalf("switch failed: %d %s", recSwitch.Code, recSwitch.Body.String())
		}
		if !strings.Contains(recSwitch.Body.String(), `"restartRequired":false`) || !strings.Contains(recSwitch.Body.String(), `"email":"work@example.com"`) {
			t.Fatalf("unexpected switch body: %s", recSwitch.Body.String())
		}

		// Logging out one of two accounts should NOT require restart.
		reqLogoutOne := httptest.NewRequest(http.MethodPost, "/api/chat/auth/openai/logout", bytes.NewBufferString(`{"accountId":"acct-2"}`))
		reqLogoutOne.Header.Set("Authorization", "Bearer "+localToken)
		recLogoutOne := httptest.NewRecorder()
		srv.ServeHTTP(recLogoutOne, reqLogoutOne)
		if recLogoutOne.Code != http.StatusOK || stub.lastLogoutID != "acct-2" {
			t.Fatalf("logout acct-2 failed: %d %s", recLogoutOne.Code, recLogoutOne.Body.String())
		}
		if !strings.Contains(recLogoutOne.Body.String(), `"restartRequired":false`) {
			t.Fatalf("expected restartRequired=false when another account remains, got %s", recLogoutOne.Body.String())
		}

		// Logging out the last remaining account DOES require restart.
		reqLogout := httptest.NewRequest(http.MethodPost, "/api/chat/auth/openai/logout", bytes.NewBufferString(`{"resetClient":true}`))
		reqLogout.Header.Set("Authorization", "Bearer "+localToken)
		recLogout := httptest.NewRecorder()
		srv.ServeHTTP(recLogout, reqLogout)
		if recLogout.Code != http.StatusOK || !stub.logoutCalled || !stub.lastResetClient {
			t.Fatalf("logout failed: %d %s", recLogout.Code, recLogout.Body.String())
		}
		if !strings.Contains(recLogout.Body.String(), `"restartRequired":true`) {
			t.Fatalf("expected restartRequired=true on active OAuth logout, got %s", recLogout.Body.String())
		}
	})

	t.Run("headless server rejects OAuth routes with 503", func(t *testing.T) {
		headlessSrv, err := NewServer(Config{
			AppName:        "tuka",
			DefaultUserID:  "local",
			Sessions:       session.InMemoryService(),
			InternalAPIKey: localToken,
			Headless:       true,
			OpenAIOAuth:    stub,
		})
		if err != nil {
			t.Fatalf("NewServer headless: %v", err)
		}
		req := httptest.NewRequest(http.MethodGet, "/api/chat/auth/openai/status", nil)
		req.Header.Set("Authorization", "Bearer "+localToken)
		rec := httptest.NewRecorder()
		headlessSrv.ServeHTTP(rec, req)
		if rec.Code != http.StatusServiceUnavailable {
			t.Fatalf("headless status = %d, want 503", rec.Code)
		}
	})
}
