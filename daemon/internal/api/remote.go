package api

import (
	"context"
	"crypto/sha256"
	"crypto/subtle"
	"net"
	"net/http"
	"net/url"
	"os"
	"runtime"
	"strings"

	"github.com/arloor/tuka/daemon/internal/localsettings"
	"github.com/arloor/tuka/daemon/internal/tunnel"
)

// AuthScope distinguishes requests arriving via the local sidecar listener from
// requests arriving via the optional remote listener.
type AuthScope string

const (
	ScopeLocalAdmin   AuthScope = "local_admin"
	ScopeRemoteClient AuthScope = "remote_client"
)

type authScopeContextKey struct{}

// WithAuthScope attaches an AuthScope to a request context.
func WithAuthScope(ctx context.Context, scope AuthScope) context.Context {
	return context.WithValue(ctx, authScopeContextKey{}, scope)
}

// AuthScopeFromContext returns the AuthScope for the request (defaulting to ScopeLocalAdmin).
func AuthScopeFromContext(ctx context.Context) AuthScope {
	if v, ok := ctx.Value(authScopeContextKey{}).(AuthScope); ok && v != "" {
		return v
	}
	return ScopeLocalAdmin
}

// TunnelStatus describes the live state of the optional outbound tunnel.
type TunnelStatus struct {
	State       string `json:"state"` // "disabled" | "connecting" | "connected" | "error"
	RelayURL    string `json:"relayUrl,omitempty"`
	InstanceID  string `json:"instanceId,omitempty"`
	ConnectedAt string `json:"connectedAt,omitempty"`
	LastError   string `json:"lastError,omitempty"`
}

// RemoteStatus describes the live state of the optional remote HTTP listener.
type RemoteStatus struct {
	State         string       `json:"state"` // "disabled" | "listening" | "error"
	Enabled       bool         `json:"enabled"`
	Addr          string       `json:"addr"`
	BoundAddr     string       `json:"boundAddr,omitempty"`
	PublicBaseURL string       `json:"publicBaseUrl,omitempty"`
	LastError     string       `json:"lastError,omitempty"`
	Tunnel        TunnelStatus `json:"tunnel"`
}

// RemoteController bridges API remote endpoints with the harness RemoteListenerManager.
type RemoteController interface {
	Status() RemoteStatus
	Apply(ctx context.Context, cfg localsettings.RemoteAccessConfig) RemoteStatus
}

// BuildConnectURI builds a standard pairing URI for QR / copy-paste import by Web and Android clients.
func BuildConnectURI(baseURL, token, name string) string {
	q := url.Values{}
	q.Set("v", "1")
	q.Set("url", strings.TrimRight(strings.TrimSpace(baseURL), "/"))
	q.Set("token", strings.TrimSpace(token))
	if trimmedName := strings.TrimSpace(name); trimmedName != "" {
		q.Set("name", trimmedName)
	}
	return "tuka://connect?" + q.Encode()
}

// RemoteHandler returns an http.Handler for the optional remote listener.
// Requests handled here authenticate against the hot-swappable remote token
// (or a short-lived read-only media ticket derived from it) and execute under ScopeRemoteClient.
func (s *Server) RemoteHandler() http.Handler {
	return s.remoteHandler
}

// SetRemoteRuntime updates the remote listener's active token and CORS allowlist.
func (s *Server) SetRemoteRuntime(token string, allowedOrigins []string) {
	s.remoteMu.Lock()
	defer s.remoteMu.Unlock()
	trimmed := strings.TrimSpace(token)
	if len(trimmed) >= MinimumInternalAPIKeyBytes {
		s.remoteAPIKeyHash = sha256.Sum256([]byte(trimmed))
		s.hasRemoteAPIKey = true
	} else {
		s.remoteAPIKeyHash = [sha256.Size]byte{}
		s.hasRemoteAPIKey = false
	}
	origins := make(map[string]struct{}, len(allowedOrigins))
	for _, o := range allowedOrigins {
		if cleaned := strings.TrimRight(strings.TrimSpace(o), "/"); cleaned != "" {
			origins[cleaned] = struct{}{}
		}
	}
	s.remoteAllowedOrigins = origins
}

func (s *Server) currentRemoteKeyHash() ([sha256.Size]byte, bool) {
	s.remoteMu.RLock()
	defer s.remoteMu.RUnlock()
	return s.remoteAPIKeyHash, s.hasRemoteAPIKey
}

func (s *Server) isOriginAllowed(origin string) bool {
	cleaned := strings.TrimRight(strings.TrimSpace(origin), "/")
	if cleaned == "" {
		return false
	}
	if _, ok := s.staticAllowedOrigins[cleaned]; ok {
		return true
	}
	s.remoteMu.RLock()
	_, ok := s.remoteAllowedOrigins[cleaned]
	s.remoteMu.RUnlock()
	if ok {
		return true
	}
	// Always allow loopback origins for local Web development / same-host Web UI.
	parsed, err := url.Parse(cleaned)
	if err != nil {
		return false
	}
	if parsed.Scheme != "http" && parsed.Scheme != "https" {
		return false
	}
	host := strings.ToLower(parsed.Hostname())
	return host == "localhost" || host == "127.0.0.1" || host == "::1"
}

func (s *Server) requireLocalAdmin(w http.ResponseWriter, r *http.Request) bool {
	if AuthScopeFromContext(r.Context()) != ScopeLocalAdmin {
		writeError(w, http.StatusForbidden, "forbidden", "该操作仅允许在本机桌面端执行")
		return false
	}
	return true
}

func (s *Server) withRemoteAuthentication(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/healthz" || r.Method == http.MethodOptions {
			next.ServeHTTP(w, r)
			return
		}
		remoteHash, ok := s.currentRemoteKeyHash()
		if !ok {
			writeError(w, http.StatusUnauthorized, "unauthorized", "远程访问凭据未配置")
			return
		}
		if pin, encrypted := r.Context().Value(tunnel.DeviceIDKey{}).(string); encrypted {
			ctx, cancel := context.WithCancel(WithAuthScope(r.Context(), ScopeRemoteClient))
			defer cancel()
			if r.TLS == nil || !s.authorizeDevice(r, remoteHash, pin, &cancel) {
				writeError(w, 401, "unauthorized", "设备未配对或配对码已失效，请重新扫码")
				return
			}
			defer func() {
				s.paired.mu.Lock()
				delete(s.paired.active, &cancel)
				s.paired.mu.Unlock()
			}()
			next.ServeHTTP(w, r.WithContext(ctx))
			return
		}
		if managed, ok := s.authorizeInstance(r, remoteHash); ok {
			next.ServeHTTP(w, managed)
			return
		}
		if s.authenticateRequest(r, remoteHash) {
			next.ServeHTTP(w, r.WithContext(WithAuthScope(r.Context(), ScopeRemoteClient)))
			return
		}
		writeError(w, http.StatusUnauthorized, "unauthorized", "缺少有效的访问凭据")
	})
}

func (s *Server) authenticateRequest(r *http.Request, keyHash [sha256.Size]byte) bool {
	if len(r.Header.Values("Authorization")) > 1 {
		return false
	}
	parts := strings.Fields(r.Header.Get("Authorization"))
	if len(parts) == 2 && strings.EqualFold(parts[0], "Bearer") {
		providedHash := sha256.Sum256([]byte(parts[1]))
		return subtle.ConstantTimeCompare(providedHash[:], keyHash[:]) == 1
	}
	if len(parts) > 0 {
		return false
	}
	if isReadOnlyMediaRequest(r) {
		if ticket := strings.TrimSpace(r.URL.Query().Get("ticket")); ticket != "" {
			return s.verifyMediaTicket(ticket, keyHash)
		}
		if token := strings.TrimSpace(r.URL.Query().Get("token")); token != "" {
			providedHash := sha256.Sum256([]byte(token))
			return subtle.ConstantTimeCompare(providedHash[:], keyHash[:]) == 1
		}
	}
	return false
}

func isReadOnlyMediaRequest(r *http.Request) bool {
	if r.Method != http.MethodGet && r.Method != http.MethodHead {
		return false
	}
	return strings.HasPrefix(r.URL.Path, "/api/chat/media/") ||
		r.URL.Path == "/api/chat/image_proxy" ||
		r.URL.Path == "/api/chat/workspace/file"
}

func (s *Server) getCapabilities(w http.ResponseWriter, r *http.Request) {
	if _, ok := s.userID(w, r); !ok {
		return
	}
	mode := "desktop"
	if s.cfg.Headless {
		mode = "headless"
	}
	version := strings.TrimSpace(s.cfg.Version)
	if version == "" {
		version = "dev"
	}
	manager := manage(r)
	desktop := manager && !s.cfg.Headless
	writeJSON(w, http.StatusOK, map[string]any{
		"app":        s.cfg.AppName,
		"instanceId": s.instanceID,
		"bootId":     s.bootID,
		"platform":   runtime.GOOS,
		"permissions": map[string]bool{
			"editSettings":       manager && s.cfg.Settings != nil,
			"browseDirectories":  manager,
			"manageRemoteAccess": desktop && s.cfg.Remote != nil,
			"manageOAuth":        desktop && s.cfg.OpenAIOAuth != nil,
			"manageWeixin":       desktop && s.cfg.Weixin != nil,
			"restartEngine":      desktop && s.cfg.RestartEngine != nil && s.instanceID != "",
		},
		"version": version,
		"mode":    mode,
		"features": map[string]bool{
			"instanceManagementV1": true,
			"directoryBrowser":     true,
			"projects":             s.cfg.Projects != nil,
			"workspaceFiles":       true,
			"git":                  true,
			"browserAgent":         len(s.cfg.BrowserTasks) > 0,
			"computerAgent":        len(s.cfg.ComputerTasks) > 0,
			"askUser":              s.cfg.Questions != nil,
			"steer":                s.cfg.Steer != nil,
			"memories":             s.cfg.Memories != nil,
			"schedules":            s.cfg.Schedules != nil,
			"feishu":               s.cfg.FeishuBind != nil,
			"weixin":               !s.cfg.Headless && s.cfg.Weixin != nil,
			"mediaThumbnails":      s.cfg.Media != nil,
			"mediaTickets":         true,
			"manualCompaction":     s.cfg.ManualCompaction != nil,
		},
	})
}

func (s *Server) getRemoteStatus(w http.ResponseWriter, r *http.Request) {
	if !s.requireDesktopSettings(w, r) {
		return
	}
	if _, ok := s.userID(w, r); !ok {
		return
	}
	status := RemoteStatus{
		State:  "disabled",
		Addr:   localsettings.DefaultRemoteAddr,
		Tunnel: TunnelStatus{State: "disabled"},
	}
	if s.cfg.Remote != nil {
		status = s.cfg.Remote.Status()
		if status.Tunnel.State == "" {
			status.Tunnel.State = "disabled"
		}
	} else if s.cfg.Settings != nil {
		if cfg, err := s.cfg.Settings.RemoteAccess(r.Context()); err == nil {
			status.Enabled = cfg.Enabled
			status.Addr = cfg.Addr
			status.PublicBaseURL = cfg.PublicBaseURL
			status.Tunnel = TunnelStatus{
				State:      "disabled",
				RelayURL:   cfg.Tunnel.RelayURL,
				InstanceID: cfg.Tunnel.InstanceID,
			}
		}
	}
	writeJSON(w, http.StatusOK, map[string]any{"remote": status})
}

func (s *Server) revealRemoteToken(w http.ResponseWriter, r *http.Request) {
	if !s.requireLocalAdmin(w, r) {
		return
	}
	if _, ok := s.userID(w, r); !ok {
		return
	}
	if s.cfg.Settings == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "本地设置未启用")
		return
	}
	ttl := DefaultPairingTTL
	if values, ok := r.URL.Query()["ttl"]; ok {
		if len(values) != 1 {
			writeError(w, http.StatusBadRequest, "invalid_ttl", "配对码有效期参数无效")
			return
		}
		parsed, err := ParsePairingTTL(values[0])
		if err != nil {
			writeError(w, http.StatusBadRequest, "invalid_ttl", err.Error())
			return
		}
		ttl = parsed
	}
	s.remoteOpsMu.Lock()
	defer s.remoteOpsMu.Unlock()
	cfg, err := s.cfg.Settings.EnsureRemoteToken(r.Context())
	if err != nil {
		s.internalError(w, "ensure remote token", err)
		return
	}
	if s.cfg.Remote != nil && (cfg.Enabled || cfg.Tunnel.Enabled) {
		s.cfg.Remote.Apply(r.Context(), cfg)
	}
	w.Header().Set("Cache-Control", "no-store")
	writeJSON(w, http.StatusOK, s.pairingPayload(cfg, ttl))
}

func (s *Server) rotateRemoteToken(w http.ResponseWriter, r *http.Request) {
	if !s.requireDesktopSettings(w, r) {
		return
	}
	if _, ok := s.userID(w, r); !ok {
		return
	}
	if s.cfg.Settings == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "本地设置未启用")
		return
	}
	s.remoteOpsMu.Lock()
	defer s.remoteOpsMu.Unlock()
	cfg, err := s.cfg.Settings.RotateRemoteToken(r.Context())
	if err != nil {
		s.internalError(w, "rotate remote token", err)
		return
	}
	s.paired.mu.Lock()
	s.paired.pending = ""
	s.paired.grants = make(map[string]localsettings.PairedDevice)
	for c := range s.paired.active {
		(*c)()
	}
	if s.cfg.WorkDataDir != "" {
		_ = os.Remove(s.grantFile())
	}
	s.paired.mu.Unlock()
	// Revoke the previous credential immediately. Switching the transport itself
	// waits for the receipt, so a client cannot lose the newly issued value.
	s.SetRemoteRuntime(cfg.Token, cfg.AllowedOrigins)
	if directManagement(r) && s.cfg.Remote != nil {
		defer s.applyAfterResponse(w)
	} else if s.cfg.Remote != nil {
		s.cfg.Remote.Apply(r.Context(), cfg)
	}
	w.Header().Set("Cache-Control", "no-store")
	if directManagement(r) {
		writeJSON(w, http.StatusOK, map[string]string{"token": cfg.Token})
		return
	}
	writeJSON(w, http.StatusOK, s.pairingPayload(cfg, DefaultPairingTTL))
}

func buildRemoteTokenRevealPayload(cfg localsettings.RemoteAccessConfig, controller RemoteController) map[string]string {
	hostName, _ := os.Hostname()
	relayBaseURL := localsettings.EffectiveTunnelPublicBaseURL(cfg)
	relayConnectURL := ""
	if relayBaseURL != "" && !cfg.Tunnel.E2EE {
		relayConnectURL = BuildConnectURI(relayBaseURL, cfg.Token, hostName)
	}
	lanBaseURL := effectiveLANBaseURL(cfg, controller)
	lanConnectURL := ""
	if lanBaseURL != "" {
		lanConnectURL = BuildConnectURI(lanBaseURL, cfg.Token, hostName)
	}
	baseURL := lanBaseURL
	connectURL := lanConnectURL
	if cfg.Tunnel.Enabled && relayBaseURL != "" {
		baseURL = relayBaseURL
		connectURL = relayConnectURL
	}
	return map[string]string{
		"token":           cfg.Token,
		"addr":            cfg.Addr,
		"publicBaseUrl":   cfg.PublicBaseURL,
		"baseUrl":         baseURL,
		"connectUrl":      connectURL,
		"relayBaseUrl":    relayBaseURL,
		"relayConnectUrl": relayConnectURL,
		"lanBaseUrl":      lanBaseURL,
		"lanConnectUrl":   lanConnectURL,
	}
}

func (s *Server) revealTunnelSecret(w http.ResponseWriter, r *http.Request) {
	if !s.requireLocalAdmin(w, r) {
		return
	}
	if _, ok := s.userID(w, r); !ok {
		return
	}
	if s.cfg.Settings == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "本地设置未启用")
		return
	}
	s.remoteOpsMu.Lock()
	defer s.remoteOpsMu.Unlock()
	cfg, err := s.cfg.Settings.EnsureTunnelSecret(r.Context())
	if err != nil {
		s.internalError(w, "ensure tunnel secret", err)
		return
	}
	if s.cfg.Remote != nil && (cfg.Enabled || cfg.Tunnel.Enabled) {
		s.cfg.Remote.Apply(r.Context(), cfg)
	} else if s.cfg.Remote == nil {
		s.SetRemoteRuntime(cfg.Token, cfg.AllowedOrigins)
	}
	w.Header().Set("Cache-Control", "no-store")
	writeJSON(w, http.StatusOK, map[string]any{"secret": cfg.Tunnel.Secret})
}

func (s *Server) rotateTunnelSecret(w http.ResponseWriter, r *http.Request) {
	if !s.requireDesktopSettings(w, r) {
		return
	}
	if _, ok := s.userID(w, r); !ok {
		return
	}
	if s.cfg.Settings == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "本地设置未启用")
		return
	}
	s.remoteOpsMu.Lock()
	defer s.remoteOpsMu.Unlock()
	cfg, err := s.cfg.Settings.RotateTunnelSecret(r.Context())
	if err != nil {
		s.internalError(w, "rotate tunnel secret", err)
		return
	}
	if directManagement(r) && s.cfg.Remote != nil {
		defer s.applyAfterResponse(w)
	} else if s.cfg.Remote != nil && (cfg.Enabled || cfg.Tunnel.Enabled) {
		s.cfg.Remote.Apply(r.Context(), cfg)
	} else if s.cfg.Remote == nil {
		s.SetRemoteRuntime(cfg.Token, cfg.AllowedOrigins)
	}
	w.Header().Set("Cache-Control", "no-store")
	writeJSON(w, http.StatusOK, map[string]any{"secret": cfg.Tunnel.Secret})
}

func effectiveLANBaseURL(cfg localsettings.RemoteAccessConfig, controller RemoteController) string {
	if pub := strings.TrimRight(strings.TrimSpace(cfg.PublicBaseURL), "/"); pub != "" {
		if cfg.Enabled || !localsettings.IsLegacyRelayPublicURL(cfg) {
			return pub
		}
	}
	addr := strings.TrimSpace(cfg.Addr)
	if controller != nil {
		if bound := strings.TrimSpace(controller.Status().BoundAddr); bound != "" {
			addr = bound
		}
	}
	if addr == "" {
		addr = localsettings.DefaultRemoteAddr
	}
	host, port, err := net.SplitHostPort(addr)
	if err == nil {
		if host == "" || host == "0.0.0.0" || host == "::" {
			if lanIP := detectPreferredLANIP(); lanIP != "" {
				host = lanIP
			} else {
				host = "127.0.0.1"
			}
		}
		addr = net.JoinHostPort(host, port)
	}
	return "http://" + addr
}

func detectPreferredLANIP() string {
	ifaces, err := net.Interfaces()
	if err != nil {
		return ""
	}
	var fallback string
	for _, iface := range ifaces {
		if iface.Flags&net.FlagUp == 0 || iface.Flags&net.FlagLoopback != 0 {
			continue
		}
		addrs, err := iface.Addrs()
		if err != nil {
			continue
		}
		for _, a := range addrs {
			ipNet, ok := a.(*net.IPNet)
			if !ok || ipNet.IP == nil {
				continue
			}
			ip4 := ipNet.IP.To4()
			if ip4 == nil || ip4.IsLoopback() || ip4.IsLinkLocalUnicast() {
				continue
			}
			if ip4.IsPrivate() {
				return ip4.String()
			}
			if fallback == "" {
				fallback = ip4.String()
			}
		}
	}
	return fallback
}
