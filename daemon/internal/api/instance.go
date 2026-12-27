package api

import (
	"context"
	"crypto/sha256"
	"crypto/subtle"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/google/uuid"
)

// Management is deliberately orthogonal to local-admin (artifacts, secret reveal).
// BFFs replace Authorization with Bearer and attach a delegated user identity.
type managementKey struct{}

func directManagement(r *http.Request) bool { return r.Context().Value(managementKey{}) == true }
func manage(r *http.Request) bool {
	return directManagement(r) || AuthScopeFromContext(r.Context()) == ScopeLocalAdmin
}

// Both instance and paired credentials must identify a single, non-delegated caller.
func (s *Server) validManagementRequest(r *http.Request) bool {
	q := r.URL.Query()
	return len(r.Header.Values("Authorization")) == 1 &&
		len(r.Header.Values(s.cfg.UserHeader)) == 0 && len(r.Header.Values(defaultUserHeader)) == 0 &&
		!q.Has("token") && !q.Has("ticket")
}

func (s *Server) authorizeInstance(r *http.Request, key [32]byte) (*http.Request, bool) {
	f := strings.Fields(r.Header.Get("Authorization"))
	if len(f) != 2 || !strings.EqualFold(f[0], "Tuka-Instance") || !s.validManagementRequest(r) {
		return r, false
	}
	sum := sha256.Sum256([]byte(f[1]))
	if subtle.ConstantTimeCompare(sum[:], key[:]) != 1 {
		return r, false
	}
	ctx := WithAuthScope(r.Context(), ScopeRemoteClient)
	return r.WithContext(context.WithValue(ctx, managementKey{}, true)), true
}
func (s *Server) requireDesktopSettings(w http.ResponseWriter, r *http.Request) bool {
	if !manage(r) || s.cfg.Headless {
		writeError(w, 403, "forbidden", "此连接不支持管理桌面实例")
		return false
	}
	return true
}
func persistentID(dir string) string {
	if dir == "" {
		return ""
	}
	path := filepath.Join(dir, "instance-id")
	if b, err := os.ReadFile(path); err == nil {
		if id, err := uuid.Parse(strings.TrimSpace(string(b))); err == nil {
			return id.String()
		}
		return ""
	}
	id := uuid.NewString()
	f, err := os.OpenFile(path, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0600)
	if err != nil {
		return ""
	}
	_, err = f.WriteString(id)
	if f.Close() != nil || err != nil {
		return ""
	}
	return id
}

// Keep admission closed from the final busy check to shutdown, not just until
// the response is sent. Streams and reads must not block a managed restart.
func (s *Server) guardWrites(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if expected := r.Header.Get("Tuka-Expected-Instance"); expected != "" && expected != s.instanceID {
			writeError(w, 409, "instance_changed", "实例身份已变化")
			return
		}
		if r.Method != "GET" && r.Method != "HEAD" && r.URL.Path != "/api/chat/instance/restart" {
			if !s.writes.TryRLock() {
				writeError(w, 409, "instance_busy", "引擎正在重启")
				return
			}
			defer s.writes.RUnlock()
		}
		next.ServeHTTP(w, r)
	})
}
func (s *Server) restartEngine(w http.ResponseWriter, r *http.Request) {
	if !s.requireDesktopSettings(w, r) {
		return
	}
	if s.cfg.RestartEngine == nil {
		writeError(w, 403, "unsupported", "非托管引擎")
		return
	}
	var input struct {
		ExpectedBootID string `json:"expectedBootId"`
		RequestID      string `json:"requestId"`
	}
	if decodeJSON(r.Body, 2048, &input) != nil || !safeIdentity.MatchString(input.RequestID) {
		writeError(w, 400, "invalid_argument", "无效重启请求")
		return
	}
	busy := func() { writeError(w, 409, "instance_busy", "引擎忙或已经重启，请刷新后重试") }
	if input.ExpectedBootID != s.bootID || !s.writes.TryLock() {
		busy()
		return
	}
	if s.cfg.Settings != nil {
		if _, err := s.cfg.Settings.Load(r.Context()); err != nil {
			s.writes.Unlock()
			writeError(w, 409, "settings_invalid", "配置不可读，不能重启")
			return
		}
	}
	restart := false
	if c := s.cfg.SessionRuns; c != nil {
		c.Frozen.Store(true)
		defer func() {
			if !restart {
				c.Frozen.Store(false)
				c.Notify()
			}
		}()
	}
	if guard, ok := s.cfg.Sessions.(interface{ FreezeForRestart() bool }); ok && !guard.FreezeForRestart() {
		s.writes.Unlock()
		busy()
		return
	}
	if s.cfg.Async != nil && !s.cfg.Async.Freeze() || s.cfg.ControlRuns != nil && !s.cfg.ControlRuns.FreezeForRestart() {
		if s.cfg.Async != nil {
			s.cfg.Async.Thaw()
		}
		if g, ok := s.cfg.Sessions.(interface{ ThawAfterBusy() }); ok {
			g.ThawAfterBusy()
		}
		s.writes.Unlock()
		busy()
		return
	}
	restart = true
	writeJSON(w, 202, map[string]string{"bootId": s.bootID, "requestId": input.RequestID})
	_ = http.NewResponseController(w).Flush()
	time.AfterFunc(200*time.Millisecond, func() {
		s.SetRemoteTerminalEnabled(false)
		s.cfg.RestartEngine()
	})
}
