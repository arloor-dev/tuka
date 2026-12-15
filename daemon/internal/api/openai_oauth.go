package api

import (
	"context"
	"errors"
	"io"
	"net/http"
	"strings"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/openaioauth"
)

// OpenAIOAuthController abstracts the local-only Sign in with ChatGPT manager.
type OpenAIOAuthController interface {
	Token(context.Context) (string, error)
	Status() openaioauth.Status
	StartWithOptions(ctx context.Context, opts openaioauth.StartOptions) (openaioauth.StartResult, error)
	SwitchAccount(accountID string) (openaioauth.Status, error)
	Cancel() bool
	LogoutAccount(ctx context.Context, accountID string, resetClient bool) error
}

func (s *Server) requireLocalOpenAIOAuth(w http.ResponseWriter, request *http.Request) bool {
	if _, ok := s.userID(w, request); !ok {
		return false
	}
	if s.cfg.Headless || s.cfg.OpenAIOAuth == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "当前模式不支持 Sign in with ChatGPT（仅本地桌面模式可用）")
		return false
	}
	if AuthScopeFromContext(request.Context()) != ScopeLocalAdmin {
		writeError(w, http.StatusForbidden, "forbidden", "仅允许在本机桌面端操作 ChatGPT 订阅登录")
		return false
	}
	return true
}

func (s *Server) writeOpenAIOAuthError(w http.ResponseWriter, op string, err error) {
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
	if !s.requireLocalOpenAIOAuth(w, request) {
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"status": s.cfg.OpenAIOAuth.Status(),
	})
}

func (s *Server) getOpenAIOAuthUsage(w http.ResponseWriter, request *http.Request) {
	if !s.requireLocalOpenAIOAuth(w, request) {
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
	if !s.requireLocalOpenAIOAuth(w, request) {
		return
	}
	var req struct {
		AddAccount bool   `json:"addAccount"`
		AccountID  string `json:"accountId"`
	}
	if request.Body != nil {
		if err := decodeJSON(request.Body, 4<<10, &req); err != nil && err != io.EOF {
			writeError(w, http.StatusBadRequest, "invalid_argument", "登录请求格式无效")
			return
		}
	}
	res, err := s.cfg.OpenAIOAuth.StartWithOptions(request.Context(), openaioauth.StartOptions{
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
	if !s.requireLocalOpenAIOAuth(w, request) {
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
	st, err := s.cfg.OpenAIOAuth.SwitchAccount(accountID)
	if err != nil {
		s.writeOpenAIOAuthError(w, "switch openai oauth account", err)
		return
	}
	restartRequired := !s.cfg.OpenAIOAuthActive && st.Connected && st.PlanUsageGranted
	writeJSON(w, http.StatusOK, map[string]any{
		"status":          st,
		"restartRequired": restartRequired,
	})
}

func (s *Server) cancelOpenAIOAuth(w http.ResponseWriter, request *http.Request) {
	if !s.requireLocalOpenAIOAuth(w, request) {
		return
	}
	cancelled := s.cfg.OpenAIOAuth.Cancel()
	writeJSON(w, http.StatusOK, map[string]any{
		"cancelled": cancelled,
		"status":    s.cfg.OpenAIOAuth.Status(),
	})
}

func (s *Server) logoutOpenAIOAuth(w http.ResponseWriter, request *http.Request) {
	if !s.requireLocalOpenAIOAuth(w, request) {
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
	if err := s.cfg.OpenAIOAuth.LogoutAccount(request.Context(), strings.TrimSpace(req.AccountID), req.ResetClient); err != nil {
		s.writeOpenAIOAuthError(w, "logout openai oauth", err)
		return
	}
	st := s.cfg.OpenAIOAuth.Status()
	restartRequired := (s.cfg.OpenAIOAuthActive && !st.Connected) || (!s.cfg.OpenAIOAuthActive && st.Connected && st.PlanUsageGranted)
	writeJSON(w, http.StatusOK, map[string]any{
		"status":          st,
		"restartRequired": restartRequired,
	})
}
