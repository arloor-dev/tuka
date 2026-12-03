package api

import (
	"errors"
	"net/http"
	"strings"
	"time"

	"github.com/arloor/tuka/daemon/internal/feishubind"
)

func (s *Server) feishuBindEnabled(w http.ResponseWriter) bool {
	if s.cfg.FeishuBind == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "飞书账号绑定功能未启用")
		return false
	}
	return true
}

type feishuBindRequest struct {
	Token string `json:"token"`
	Code  string `json:"code"`
}

func (s *Server) getFeishuBind(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok || !s.feishuBindEnabled(w) {
		return
	}
	token := strings.TrimSpace(request.URL.Query().Get("token"))
	if token == "" {
		token = strings.TrimSpace(request.URL.Query().Get("code"))
	}
	if token == "" {
		status, err := s.cfg.FeishuBind.Status(request.Context(), userID)
		if err != nil {
			s.internalError(w, "get feishu bind status", err)
			return
		}
		pending, _ := s.cfg.FeishuBind.ListPending(request.Context())
		pendingViews := make([]map[string]any, 0, len(pending))
		for _, tok := range pending {
			pendingViews = append(pendingViews, map[string]any{
				"code":      tok.Value,
				"openId":    tok.OpenID,
				"expiresAt": tok.ExpiresAt.UTC().Format(time.RFC3339Nano),
				"createdAt": tok.CreatedAt.UTC().Format(time.RFC3339Nano),
			})
		}
		payload := map[string]any{"bound": status.Bound, "pending": pendingViews}
		if status.Bound {
			payload["openId"] = status.OpenID
			payload["boundAt"] = status.BoundAt.UTC().Format(time.RFC3339Nano)
		}
		writeJSON(w, http.StatusOK, payload)
		return
	}
	inspect, err := s.cfg.FeishuBind.InspectToken(request.Context(), token, userID)
	if err != nil {
		s.internalError(w, "inspect feishu pairing code", err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"valid":        inspect.Valid,
		"reason":       inspect.Reason,
		"conflict":     inspect.Conflict,
		"alreadyBound": inspect.AlreadyBound,
		"bound":        inspect.AlreadyBound,
		"openId":       inspect.OpenID,
	})
}

func (s *Server) confirmFeishuBind(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok || !s.feishuBindEnabled(w) {
		return
	}
	var body feishuBindRequest
	if err := decodeJSON(request.Body, 1<<12, &body); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_argument", "请求必须是包含 code 或 token 的 JSON")
		return
	}
	code := strings.TrimSpace(body.Code)
	if code == "" {
		code = strings.TrimSpace(body.Token)
	}
	binding, err := s.cfg.FeishuBind.Confirm(request.Context(), code, userID)
	if err != nil {
		s.writeFeishuBindError(w, "confirm feishu bind", err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"ok":      true,
		"bound":   true,
		"openId":  binding.OpenID,
		"userId":  binding.UserID,
		"boundAt": binding.BoundAt.UTC().Format(time.RFC3339Nano),
	})
}

func (s *Server) deleteFeishuBind(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok || !s.feishuBindEnabled(w) {
		return
	}
	removed, err := s.cfg.FeishuBind.UnbindUser(request.Context(), userID)
	if err != nil {
		s.internalError(w, "unbind feishu account", err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"ok": true, "bound": false, "removed": removed})
}

func (s *Server) writeFeishuBindError(w http.ResponseWriter, operation string, err error) {
	switch {
	case errors.Is(err, feishubind.ErrTokenInvalid):
		writeError(w, http.StatusBadRequest, "invalid_argument", "配对码无效，请在飞书私聊重新发送 /bind")
	case errors.Is(err, feishubind.ErrTokenExpired):
		writeError(w, http.StatusBadRequest, "invalid_argument", "配对码已过期，请在飞书私聊重新发送 /bind")
	case errors.Is(err, feishubind.ErrOpenIDTaken):
		writeError(w, http.StatusConflict, "already_exists", "该飞书账号已绑定其他账号，请先在飞书发送 /unbind")
	case errors.Is(err, feishubind.ErrUserTaken):
		writeError(w, http.StatusConflict, "already_exists", "当前本机已绑定其他飞书账号，请先解绑后再试")
	case errors.Is(err, feishubind.ErrNotConfigured):
		writeError(w, http.StatusServiceUnavailable, "unavailable", "飞书账号绑定功能未启用")
	default:
		s.internalError(w, operation, err)
	}
}
