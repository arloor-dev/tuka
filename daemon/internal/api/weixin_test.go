package api

import (
	"bytes"
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"testing"

	"github.com/arloor/tuka/daemon/internal/channels/weixin"
)

type fakeWeixinController struct {
	status      weixin.StatusSnapshot
	loginState  weixin.LoginState
	reconnected bool
	loggedOut   bool
}

func (f *fakeWeixinController) Status() weixin.StatusSnapshot { return f.status }
func (f *fakeWeixinController) StartLogin(context.Context) (weixin.LoginState, error) {
	return f.loginState, nil
}
func (f *fakeWeixinController) LoginStatus(string) (weixin.LoginState, bool) {
	if f.loginState.SessionID == "" {
		return weixin.LoginState{}, false
	}
	return f.loginState, true
}
func (f *fakeWeixinController) SubmitVerifyCode(_, code string) (weixin.LoginState, error) {
	f.loginState.NeedVerifyCode = false
	f.loginState.Status = "scaned"
	f.loginState.Message = "code:" + code
	return f.loginState, nil
}
func (f *fakeWeixinController) Reconnect(context.Context) error {
	f.reconnected = true
	return nil
}
func (f *fakeWeixinController) Logout(context.Context) (bool, error) {
	f.loggedOut = true
	f.status = weixin.StatusSnapshot{State: "unconfigured"}
	return true, nil
}

func TestWeixinEndpointsDesktopOnlyAndHeadlessRejected(t *testing.T) {
	ctrl := &fakeWeixinController{
		status: weixin.StatusSnapshot{
			State:       "connected",
			Bound:       true,
			AccountID:   "bot-1@im.bot",
			ILinkUserID: "wx-u1",
		},
		loginState: weixin.LoginState{
			SessionID: "login-1",
			Status:    "wait",
			QRCodeURL: "https://weixin.qq.com/x/1",
		},
	}

	desktopServer, _ := testServer(t, func(cfg *Config) {
		cfg.Weixin = ctrl
		cfg.Headless = false
	})

	// 1. Capabilities advertises weixin=true on desktop.
	req := httptest.NewRequest(http.MethodGet, "/api/chat/capabilities", nil)
	setTestIdentity(req, "local")
	rec := httptest.NewRecorder()
	desktopServer.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("capabilities status = %d", rec.Code)
	}
	var capBody struct {
		Features map[string]bool `json:"features"`
	}
	if err := json.Unmarshal(rec.Body.Bytes(), &capBody); err != nil {
		t.Fatal(err)
	}
	if !capBody.Features["weixin"] {
		t.Fatalf("expected features.weixin=true, got %+v", capBody.Features)
	}

	// 2. Local admin can query status, start login, verify, reconnect, and logout.
	for _, tc := range []struct {
		method, path, body string
		wantStatus         int
	}{
		{http.MethodGet, "/api/chat/weixin/status", "", http.StatusOK},
		{http.MethodPost, "/api/chat/weixin/login/start", "", http.StatusOK},
		{http.MethodGet, "/api/chat/weixin/login/status?sessionId=login-1", "", http.StatusOK},
		{http.MethodPost, "/api/chat/weixin/login/verify", `{"sessionId":"login-1","code":"1234"}`, http.StatusOK},
		{http.MethodPost, "/api/chat/weixin/reconnect", "", http.StatusOK},
		{http.MethodDelete, "/api/chat/weixin/account", "", http.StatusOK},
	} {
		r := httptest.NewRequest(tc.method, tc.path, bytes.NewBufferString(tc.body))
		setTestIdentity(r, "local")
		w := httptest.NewRecorder()
		desktopServer.ServeHTTP(w, r)
		if w.Code != tc.wantStatus {
			t.Fatalf("%s %s = %d (%s), want %d", tc.method, tc.path, w.Code, w.Body.String(), tc.wantStatus)
		}
	}
	if !ctrl.reconnected || !ctrl.loggedOut {
		t.Fatalf("expected reconnect and logout invoked: %+v", ctrl)
	}

	// 3. Remote listener (ScopeRemoteClient) is rejected with 403 Forbidden.
	desktopServer.SetRemoteRuntime("remote-secret-0123456789abcdef0123456789", nil)
	remoteReq := httptest.NewRequest(http.MethodGet, "/api/chat/weixin/status", nil)
	remoteReq.Header.Set("Authorization", "Bearer remote-secret-0123456789abcdef0123456789")
	remoteReq.Header.Set(defaultUserHeader, "local")
	remoteRec := httptest.NewRecorder()
	desktopServer.RemoteHandler().ServeHTTP(remoteRec, remoteReq)
	if remoteRec.Code != http.StatusForbidden {
		t.Fatalf("remote weixin status = %d, want 403", remoteRec.Code)
	}

	// 4. Headless mode disables weixin capability and rejects endpoints.
	headlessServer, _ := testServer(t, func(cfg *Config) {
		cfg.Headless = true
		cfg.Weixin = nil
	})
	hCapReq := httptest.NewRequest(http.MethodGet, "/api/chat/capabilities", nil)
	setTestIdentity(hCapReq, "local")
	hCapRec := httptest.NewRecorder()
	headlessServer.ServeHTTP(hCapRec, hCapReq)
	if err := json.Unmarshal(hCapRec.Body.Bytes(), &capBody); err != nil {
		t.Fatal(err)
	}
	if capBody.Features["weixin"] {
		t.Fatalf("expected features.weixin=false in headless mode")
	}

	hStatusReq := httptest.NewRequest(http.MethodGet, "/api/chat/weixin/status", nil)
	setTestIdentity(hStatusReq, "local")
	hStatusRec := httptest.NewRecorder()
	headlessServer.ServeHTTP(hStatusRec, hStatusReq)
	if hStatusRec.Code != http.StatusForbidden {
		t.Fatalf("headless weixin status = %d, want 403", hStatusRec.Code)
	}
}
