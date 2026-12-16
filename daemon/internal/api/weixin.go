package api

import (
	"context"
	"net/http"
	"strings"

	"github.com/arloor/tuka/daemon/internal/channels/weixin"
)

// WeixinController exposes desktop-only Weixin ClawBot lifecycle and QR login controls.
type WeixinController interface {
	Status() weixin.StatusSnapshot
	StartLogin(ctx context.Context) (weixin.LoginState, error)
	LoginStatus(sessionID string) (weixin.LoginState, bool)
	SubmitVerifyCode(sessionID, code string) (weixin.LoginState, error)
	Reconnect(ctx context.Context) error
	Logout(ctx context.Context) (bool, error)
}

func (s *Server) weixinEnabled(w http.ResponseWriter, r *http.Request) bool {
	if !s.requireDesktopSettings(w, r) {
		return false
	}
	if s.cfg.Headless || s.cfg.Weixin == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "微信个人账号连接仅在 Tuka 桌面端本地模式下可用")
		return false
	}
	return true
}

func (s *Server) getWeixinStatus(w http.ResponseWriter, r *http.Request) {
	if _, ok := s.userID(w, r); !ok {
		return
	}
	if !s.requireDesktopSettings(w, r) {
		return
	}
	if s.cfg.Headless || s.cfg.Weixin == nil {
		writeJSON(w, http.StatusOK, weixin.StatusSnapshot{State: "disabled"})
		return
	}
	writeJSON(w, http.StatusOK, s.cfg.Weixin.Status())
}

func (s *Server) startWeixinLogin(w http.ResponseWriter, r *http.Request) {
	if _, ok := s.userID(w, r); !ok || !s.weixinEnabled(w, r) {
		return
	}
	state, err := s.cfg.Weixin.StartLogin(r.Context())
	if err != nil {
		writeError(w, http.StatusBadGateway, "unavailable", err.Error())
		return
	}
	writeJSON(w, http.StatusOK, state)
}

func (s *Server) getWeixinLoginStatus(w http.ResponseWriter, r *http.Request) {
	if _, ok := s.userID(w, r); !ok || !s.weixinEnabled(w, r) {
		return
	}
	sessionID := strings.TrimSpace(r.URL.Query().Get("sessionId"))
	state, ok := s.cfg.Weixin.LoginStatus(sessionID)
	if !ok {
		writeJSON(w, http.StatusOK, weixin.LoginState{Status: "none"})
		return
	}
	writeJSON(w, http.StatusOK, state)
}

type weixinVerifyRequest struct {
	SessionID string `json:"sessionId"`
	Code      string `json:"code"`
}

func (s *Server) verifyWeixinLogin(w http.ResponseWriter, r *http.Request) {
	if _, ok := s.userID(w, r); !ok || !s.weixinEnabled(w, r) {
		return
	}
	var body weixinVerifyRequest
	if err := decodeJSON(r.Body, 1<<12, &body); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_argument", "请求必须是包含 code 的 JSON")
		return
	}
	state, err := s.cfg.Weixin.SubmitVerifyCode(body.SessionID, body.Code)
	if err != nil {
		writeError(w, http.StatusBadRequest, "invalid_argument", err.Error())
		return
	}
	writeJSON(w, http.StatusOK, state)
}

func (s *Server) reconnectWeixin(w http.ResponseWriter, r *http.Request) {
	if _, ok := s.userID(w, r); !ok || !s.weixinEnabled(w, r) {
		return
	}
	if err := s.cfg.Weixin.Reconnect(r.Context()); err != nil {
		s.internalError(w, "reconnect weixin", err)
		return
	}
	writeJSON(w, http.StatusOK, s.cfg.Weixin.Status())
}

func (s *Server) deleteWeixinAccount(w http.ResponseWriter, r *http.Request) {
	if _, ok := s.userID(w, r); !ok || !s.weixinEnabled(w, r) {
		return
	}
	removed, err := s.cfg.Weixin.Logout(r.Context())
	if err != nil {
		s.internalError(w, "logout weixin", err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"ok":      true,
		"removed": removed,
		"status":  s.cfg.Weixin.Status(),
	})
}
