package api

import (
	"context"
	"errors"
	"io"
	"net/http"
	"net/url"
	"strings"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/openaioauth"
)

// OpenAIOAuthController abstracts the desktop-hosted Sign in with ChatGPT manager.
type OpenAIOAuthController interface {
	Token(context.Context) (string, error)
	Status() openaioauth.Status
	StartWithOptions(ctx context.Context, opts openaioauth.StartOptions) (openaioauth.StartResult, error)
	SwitchAccount(accountID string, remote bool) (openaioauth.Status, error)
	Cancel(remote bool) bool
	LogoutAccount(ctx context.Context, accountID string, resetClient, remote bool) error
}

func (s *Server) requireOpenAIOAuth(w http.ResponseWriter, request *http.Request) bool {
	if _, ok := s.userID(w, request); !ok {
		return false
	}
	if s.cfg.Headless || s.cfg.OpenAIOAuth == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "当前模式不支持 Sign in with ChatGPT（仅本地桌面模式可用）")
		return false
	}
	if !manage(request) {
		writeError(w, http.StatusForbidden, "forbidden", "此连接无权管理 ChatGPT 订阅登录")
		return false
	}
	return true
}

func (s *Server) writeOpenAIOAuthError(w http.ResponseWriter, op string, err error) {
	if errors.Is(err, openaioauth.ErrApplyAccount) {
		writeError(w, http.StatusInternalServerError, "settings_failed", err.Error())
		return
	}
	if errors.Is(err, openaioauth.ErrAccountNotFound) {
		writeError(w, http.StatusNotFound, "not_found", err.Error())
		return
	}
	switch contracts.CodeOf(err) {
	case contracts.ErrInvalidArgument:
		writeError(w, http.StatusBadRequest, "invalid_argument", err.Error())
	default:
		s.internalError(w, op, err)
	}
}

var queryLocalCodexUsage = openaioauth.QueryLocalCodexUsage

func (s *Server) getOpenAIOAuthStatus(w http.ResponseWriter, request *http.Request) {
	if !s.requireOpenAIOAuth(w, request) {
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"status": s.cfg.OpenAIOAuth.Status(),
	})
}

func (s *Server) getOpenAIOAuthUsage(w http.ResponseWriter, request *http.Request) {
	if !s.requireOpenAIOAuth(w, request) {
		return
	}
	st := s.cfg.OpenAIOAuth.Status()
	snapshot, err := queryLocalCodexUsage(request.Context(), st.Accounts, openaioauth.CodexUsageOptions{})
	if err != nil {
		writeError(w, http.StatusBadGateway, "unavailable", "查询本机 Codex 订阅用量失败，请检查网络")
		return
	}
	w.Header().Set("Cache-Control", "no-store")
	writeJSON(w, http.StatusOK, snapshot)
}

func (s *Server) startOpenAIOAuth(w http.ResponseWriter, request *http.Request) {
	if !s.requireOpenAIOAuth(w, request) {
		return
	}
	var req struct {
		CallbackPort uint16 `json:"callbackPort"`
		AddAccount   bool   `json:"addAccount"`
		AccountID    string `json:"accountId"`
	}
	if request.Body != nil {
		if err := decodeJSON(request.Body, 4<<10, &req); err != nil && err != io.EOF {
			writeError(w, http.StatusBadRequest, "invalid_argument", "登录请求格式无效")
			return
		}
	}
	if directManagement(request) && req.CallbackPort < 1024 {
		writeError(w, 400, "invalid_argument", "缺少有效客户端回调端口")
		return
	}
	res, err := s.cfg.OpenAIOAuth.StartWithOptions(request.Context(), openaioauth.StartOptions{CallbackPort: req.CallbackPort,
		AddAccount: req.AddAccount,
		AccountID:  strings.TrimSpace(req.AccountID),
	})
	if err != nil {
		s.writeOpenAIOAuthError(w, "start openai oauth", err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"flowId":       res.FlowID,
		"authorizeUrl": res.AuthorizeURL,
		"expiresAt":    res.ExpiresAt,
		"status":       s.cfg.OpenAIOAuth.Status(),
	})
}

func (s *Server) switchOpenAIOAuth(w http.ResponseWriter, request *http.Request) {
	if !s.requireOpenAIOAuth(w, request) {
		return
	}
	var req struct {
		AccountID string `json:"accountId"`
	}
	if err := decodeJSON(request.Body, 4<<10, &req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_argument", "切换账号请求格式无效")
		return
	}
	accountID := strings.TrimSpace(req.AccountID)
	if accountID == "" {
		writeError(w, http.StatusBadRequest, "invalid_argument", "accountId 不能为空")
		return
	}
	st, err := s.cfg.OpenAIOAuth.SwitchAccount(accountID, directManagement(request))
	if err != nil {
		s.writeOpenAIOAuthError(w, "switch openai oauth account", err)
		return
	}
	restartRequired := s.cfg.PrepareSettings == nil && !s.runtime().OpenAIOAuthActive && st.Connected && st.PlanUsageGranted
	writeJSON(w, http.StatusOK, map[string]any{
		"status":          st,
		"restartRequired": restartRequired,
	})
}

func (s *Server) cancelOpenAIOAuth(w http.ResponseWriter, request *http.Request) {
	if !s.requireOpenAIOAuth(w, request) {
		return
	}
	cancelled := s.cfg.OpenAIOAuth.Cancel(directManagement(request))
	writeJSON(w, http.StatusOK, map[string]any{
		"cancelled": cancelled,
		"status":    s.cfg.OpenAIOAuth.Status(),
	})
}

func (s *Server) logoutOpenAIOAuth(w http.ResponseWriter, request *http.Request) {
	if !s.requireOpenAIOAuth(w, request) {
		return
	}
	var req struct {
		AccountID   string `json:"accountId"`
		ResetClient bool   `json:"resetClient"`
	}
	if request.Body != nil {
		if err := decodeJSON(request.Body, 4<<10, &req); err != nil && err != io.EOF {
			writeError(w, http.StatusBadRequest, "invalid_argument", "登出请求格式无效")
			return
		}
	}
	if err := s.cfg.OpenAIOAuth.LogoutAccount(request.Context(), strings.TrimSpace(req.AccountID), req.ResetClient, directManagement(request)); err != nil {
		s.writeOpenAIOAuthError(w, "logout openai oauth", err)
		return
	}
	st := s.cfg.OpenAIOAuth.Status()
	restartRequired := s.cfg.PrepareSettings == nil && ((s.runtime().OpenAIOAuthActive && !st.Connected) || (!s.runtime().OpenAIOAuthActive && st.Connected && st.PlanUsageGranted))
	writeJSON(w, http.StatusOK, map[string]any{
		"status":          st,
		"restartRequired": restartRequired,
	})
}

func (s *Server) completeOAuth(w http.ResponseWriter, r *http.Request) {
	if !s.requireOpenAIOAuth(w, r) {
		return
	}
	var input struct {
		FlowID string     `json:"flowId"`
		Params url.Values `json:"params"`
	}
	controller, ok := s.cfg.OpenAIOAuth.(interface {
		CompleteRemote(http.ResponseWriter, *http.Request, string, url.Values)
	})
	if !ok || decodeJSON(r.Body, 16384, &input) != nil || input.FlowID == "" {
		writeError(w, 400, "invalid_argument", "无效回调")
		return
	}
	w.Header().Set("Cache-Control", "no-store")
	controller.CompleteRemote(w, r, input.FlowID, input.Params)
}

// ApplyOAuthAccount runs outside the OAuth mutex. A probe can cause a status
// notification while modelChoiceMu is held, so serialize via the store only.
func (s *Server) ApplyOAuthAccount(st openaioauth.Status, activate bool) error {
	before := s.defaultModel()
	activate = activate && st.Connected && st.PlanUsageGranted && !st.NeedsReauth
	err := s.cfg.Settings.RefreshOAuth(s.cfg.DaemonContext, activate, s.cfg.PrepareSettings)
	if err != nil {
		s.cfg.Logger.Warn("could not apply OAuth settings")
	} else if current := s.defaultModel(); current != before {
		s.setDefaultModel(current)
	}
	s.cfg.Events.Publish("instance_settings_changed", nil)
	return err
}
