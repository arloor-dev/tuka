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
	cancelCalled    bool
	logoutCalled    bool
	lastResetClient bool
}

func (s *stubOpenAIOAuth) Status() openaioauth.Status { return s.status }
func (s *stubOpenAIOAuth) Start(context.Context) (openaioauth.StartResult, error) {
	s.status.Pending = true
	return s.startRes, nil
}
func (s *stubOpenAIOAuth) Cancel() bool {
	s.cancelCalled = true
	s.status.Pending = false
	return true
}
func (s *stubOpenAIOAuth) Logout(_ context.Context, resetClient bool) error {
	s.logoutCalled = true
	s.lastResetClient = resetClient
	s.status = openaioauth.Status{}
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
			Email:            "dev@example.com",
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
		req := httptest.NewRequest(http.MethodPost, "/api/chat/auth/openai/start", nil)
		req.Header.Set("Authorization", "Bearer "+remoteToken)
		rec := httptest.NewRecorder()
		srv.RemoteHandler().ServeHTTP(rec, req)
		if rec.Code != http.StatusForbidden {
			t.Fatalf("remote start status = %d, want 403 (body=%s)", rec.Code, rec.Body.String())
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
		if payload.Settings.OpenAIOAuth == nil || payload.Settings.OpenAIOAuth.Email != "dev@example.com" {
			t.Fatalf("expected openAiOAuth status in settings, got %+v", payload.Settings.OpenAIOAuth)
		}
	})

	t.Run("local admin start cancel logout", func(t *testing.T) {
		req := httptest.NewRequest(http.MethodPost, "/api/chat/auth/openai/start", nil)
		req.Header.Set("Authorization", "Bearer "+localToken)
		rec := httptest.NewRecorder()
		srv.ServeHTTP(rec, req)
		if rec.Code != http.StatusOK || !strings.Contains(rec.Body.String(), "dynamic_agent_client") {
			t.Fatalf("start failed: %d %s", rec.Code, rec.Body.String())
		}

		reqCancel := httptest.NewRequest(http.MethodPost, "/api/chat/auth/openai/cancel", nil)
		reqCancel.Header.Set("Authorization", "Bearer "+localToken)
		recCancel := httptest.NewRecorder()
		srv.ServeHTTP(recCancel, reqCancel)
		if recCancel.Code != http.StatusOK || !stub.cancelCalled {
			t.Fatalf("cancel failed: %d", recCancel.Code)
		}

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
