package api

import (
	"context"
	"io"
	"net/http"

	"github.com/arloor/tuka/daemon/internal/openaioauth"
)

// OpenAIOAuthController abstracts the local-only Sign in with ChatGPT manager.
type OpenAIOAuthController interface {
	Status() openaioauth.Status
	Start(ctx context.Context) (openaioauth.StartResult, error)
	Cancel() bool
	Logout(ctx context.Context, resetClient bool) error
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

func (s *Server) getOpenAIOAuthStatus(w http.ResponseWriter, request *http.Request) {
	if !s.requireLocalOpenAIOAuth(w, request) {
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"status": s.cfg.OpenAIOAuth.Status(),
	})
}

func (s *Server) startOpenAIOAuth(w http.ResponseWriter, request *http.Request) {
	if !s.requireLocalOpenAIOAuth(w, request) {
		return
	}
	res, err := s.cfg.OpenAIOAuth.Start(request.Context())
	if err != nil {
		s.internalError(w, "start openai oauth", err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"flowId":       res.FlowID,
		"authorizeUrl": res.AuthorizeURL,
		"expiresAt":    res.ExpiresAt,
		"status":       s.cfg.OpenAIOAuth.Status(),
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
		ResetClient bool `json:"resetClient"`
	}
	if request.Body != nil {
		if err := decodeJSON(request.Body, 4<<10, &req); err != nil && err != io.EOF {
			writeError(w, http.StatusBadRequest, "invalid_argument", "登出请求格式无效")
			return
		}
	}
	if err := s.cfg.OpenAIOAuth.Logout(request.Context(), req.ResetClient); err != nil {
		s.internalError(w, "logout openai oauth", err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"status":          s.cfg.OpenAIOAuth.Status(),
		"restartRequired": s.cfg.OpenAIOAuthActive,
	})
}
