package localsettings

import (
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/sha256"
	"crypto/x509"
	"encoding/base64"
	"encoding/hex"
	"errors"
	"fmt"
	"net/url"
	"regexp"
	"strconv"
	"strings"
)

// ErrInvalidRemoteAccess marks user-provided remote access validation failures
// so the settings API can map them to 400 invalid_argument.
var ErrInvalidRemoteAccess = errors.New("远程访问配置无效")

type remoteAccessValidationError struct{ msg string }

func (e *remoteAccessValidationError) Error() string { return e.msg }
func (e *remoteAccessValidationError) Is(target error) bool {
	return target == ErrInvalidRemoteAccess
}

func invalidRemoteAccess(format string, args ...any) error {
	return &remoteAccessValidationError{msg: fmt.Sprintf(format, args...)}
}

// TunnelConfig configures the outbound WSS tunnel from desktop tukad to a relay.
type TunnelConfig struct {
	E2EE bool `json:"e2ee,omitempty"`
	// Never exported in TunnelView or accepted from an API patch.
	Identity      string `json:"identity,omitempty"`
	Enabled       bool   `json:"enabled"`
	RelayURL      string `json:"relayUrl,omitempty"`
	InstanceID    string `json:"instanceId,omitempty"`
	PublicBaseURL string `json:"publicBaseUrl,omitempty"`
	Secret        string `json:"secret,omitempty"`
}

type PairedDevice struct {
	Client  string `json:"client"`
	Created string `json:"created"`
}

// TunnelView is the redacted view of TunnelConfig returned to local admin UI.
type TunnelView struct {
	Devices       map[string]PairedDevice `json:"devices,omitempty"`
	E2EE          bool                    `json:"e2ee"`
	Enabled       bool                    `json:"enabled"`
	RelayURL      string                  `json:"relayUrl"`
	InstanceID    string                  `json:"instanceId"`
	PublicBaseURL string                  `json:"publicBaseUrl,omitempty"`
	HasSecret     bool                    `json:"hasSecret"`
	SecretMasked  string                  `json:"secretMasked,omitempty"`
}

// TunnelUpdateRequest updates tunnel settings via PUT /api/chat/settings.
type TunnelUpdateRequest struct {
	E2EE          *bool   `json:"e2ee,omitempty"`
	Enabled       *bool   `json:"enabled,omitempty"`
	RelayURL      *string `json:"relayUrl,omitempty"`
	InstanceID    *string `json:"instanceId,omitempty"`
	PublicBaseURL *string `json:"publicBaseUrl,omitempty"`
	Secret        *string `json:"secret,omitempty"`
}

var (
	tunnelInstanceIDPattern = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`)
	tunnelSecretPattern     = regexp.MustCompile(`^[0-9a-f]{64}$`)
)

func isLoopbackHost(host string) bool {
	h := strings.ToLower(strings.TrimSpace(host))
	return h == "localhost" || h == "127.0.0.1" || h == "::1"
}

// ValidateTunnelInstanceID validates and returns a trimmed instance ID.
func ValidateTunnelInstanceID(raw string) (string, error) {
	id := strings.TrimSpace(raw)
	if id == "" {
		return "", invalidRemoteAccess("隧道实例 ID 不能为空")
	}
	if strings.EqualFold(id, "api") || strings.EqualFold(id, "healthz") {
		return "", invalidRemoteAccess("隧道实例 ID 不能使用保留名 api 或 healthz")
	}
	if !tunnelInstanceIDPattern.MatchString(id) {
		return "", invalidRemoteAccess("隧道实例 ID 格式无效")
	}
	return id, nil
}

// NormalizeTunnelRelayURL validates relayUrl and returns a canonical
// scheme://host[:port] without a trailing slash.
func NormalizeTunnelRelayURL(raw string) (string, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return "", invalidRemoteAccess("隧道 Relay 地址不能为空")
	}
	u, err := url.Parse(trimmed)
	if err != nil {
		return "", invalidRemoteAccess("隧道 Relay 地址格式无效")
	}
	if u.Opaque != "" || u.Host == "" || u.User != nil {
		return "", invalidRemoteAccess("隧道 Relay 地址格式无效")
	}
	if u.RawQuery != "" || u.ForceQuery || u.Fragment != "" || strings.Contains(trimmed, "#") || strings.Contains(trimmed, "?") {
		return "", invalidRemoteAccess("隧道 Relay 地址不能包含查询串或片段")
	}
	scheme := strings.ToLower(u.Scheme)
	if scheme != "https" && scheme != "wss" {
		return "", invalidRemoteAccess("隧道 Relay 地址必须使用 https:// 或 wss://")
	}
	if strings.HasSuffix(u.Host, ":") {
		return "", invalidRemoteAccess("隧道 Relay 端口无效")
	}
	if port := u.Port(); port != "" {
		n, convErr := strconv.Atoi(port)
		if convErr != nil || n < 1 || n > 65535 {
			return "", invalidRemoteAccess("隧道 Relay 端口无效")
		}
	}
	if u.Path != "" && u.Path != "/" {
		return "", invalidRemoteAccess("隧道 Relay 地址不能包含路径")
	}
	host := u.Hostname()
	if host == "" {
		return "", invalidRemoteAccess("隧道 Relay 地址缺少主机名")
	}
	return scheme + "://" + u.Host, nil
}

// normalizeTunnelPublicBaseURL validates publicBaseUrl while the tunnel is enabled.
func normalizeTunnelPublicBaseURL(raw, instanceID string) (string, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return "", invalidRemoteAccess("启用隧道时必须配置公网访问地址")
	}
	u, err := url.Parse(trimmed)
	if err != nil {
		return "", invalidRemoteAccess("公网访问地址格式无效")
	}
	if u.Opaque != "" || u.Host == "" || u.User != nil {
		return "", invalidRemoteAccess("公网访问地址格式无效")
	}
	if u.RawQuery != "" || u.ForceQuery || u.Fragment != "" || strings.Contains(trimmed, "#") || strings.Contains(trimmed, "?") {
		return "", invalidRemoteAccess("公网访问地址不能包含查询串或片段")
	}
	if strings.HasSuffix(u.Host, ":") {
		return "", invalidRemoteAccess("公网访问地址端口无效")
	}
	if port := u.Port(); port != "" {
		n, convErr := strconv.Atoi(port)
		if convErr != nil || n < 1 || n > 65535 {
			return "", invalidRemoteAccess("公网访问地址端口无效")
		}
	}
	scheme := strings.ToLower(u.Scheme)
	switch {
	case scheme == "https":
	case scheme == "http" && isLoopbackHost(u.Hostname()):
	default:
		return "", invalidRemoteAccess("启用隧道时公网访问地址必须使用 HTTPS")
	}
	expectedPrefix := "/i/" + instanceID
	allowedPath := u.Path == "" || u.Path == "/" || u.Path == expectedPrefix || u.Path == expectedPrefix+"/"
	if !allowedPath {
		return "", invalidRemoteAccess("公网访问地址路径只能是根路径或 /i/%s", instanceID)
	}
	if u.Hostname() == "" {
		return "", invalidRemoteAccess("公网访问地址缺少主机名")
	}
	if u.RawPath != "" {
		if decoded, unescapeErr := url.PathUnescape(u.RawPath); unescapeErr != nil || decoded != u.Path {
			return "", invalidRemoteAccess("公网访问地址路径无效")
		}
	}
	result := scheme + "://" + u.Host + strings.TrimRight(u.Path, "/")
	return result, nil
}

// IsValidTunnelSecret reports whether s is a 64-char lowercase hex secret.
func IsValidTunnelSecret(s string) bool {
	return tunnelSecretPattern.MatchString(s)
}

func generateTunnelSecret(avoid ...string) string {
	for {
		candidate := generateRandomTokenHex(32)
		if candidate == "" {
			continue
		}
		clash := false
		for _, other := range avoid {
			if other != "" && candidate == other {
				clash = true
				break
			}
		}
		if !clash {
			return candidate
		}
	}
}

// DefaultTunnelPublicBaseURL derives the standard public pairing URL
// https://<relay-host>/i/<instance-id> from a valid relay URL and instance ID.
func DefaultTunnelPublicBaseURL(relayURL, instanceID string) string {
	relay, err := NormalizeTunnelRelayURL(relayURL)
	if err != nil {
		return ""
	}
	id, err := ValidateTunnelInstanceID(instanceID)
	if err != nil {
		return ""
	}
	return strings.Replace(relay, "wss://", "https://", 1) + "/i/" + id
}

func sameURLHost(a, b string) bool {
	ua, errA := url.Parse(strings.TrimSpace(a))
	ub, errB := url.Parse(strings.TrimSpace(b))
	if errA != nil || errB != nil || ua.Host == "" || ub.Host == "" {
		return false
	}
	return strings.EqualFold(ua.Host, ub.Host)
}

// IsLegacyRelayPublicURL reports whether top-level PublicBaseURL holds a legacy
// relay pairing URL created before Tunnel.PublicBaseURL existed.
func IsLegacyRelayPublicURL(cfg RemoteAccessConfig) bool {
	if strings.TrimSpace(cfg.Tunnel.PublicBaseURL) != "" {
		return false
	}
	pub := strings.TrimSpace(cfg.PublicBaseURL)
	if pub == "" {
		return false
	}
	relay, relayErr := NormalizeTunnelRelayURL(cfg.Tunnel.RelayURL)
	id, idErr := ValidateTunnelInstanceID(cfg.Tunnel.InstanceID)
	if relayErr != nil || idErr != nil {
		return false
	}
	normalized, err := normalizeTunnelPublicBaseURL(pub, id)
	return err == nil && sameURLHost(normalized, relay)
}

// EffectiveTunnelPublicBaseURL returns the public base URL used to pair clients
// over the public relay tunnel (https://<relay-host>/i/<instance-id>), or ""
// if relay URL or instance ID is incomplete.
func EffectiveTunnelPublicBaseURL(cfg RemoteAccessConfig) string {
	relay, relayErr := NormalizeTunnelRelayURL(cfg.Tunnel.RelayURL)
	id, idErr := ValidateTunnelInstanceID(cfg.Tunnel.InstanceID)
	if relayErr != nil || idErr != nil {
		return ""
	}
	if pub := strings.TrimRight(strings.TrimSpace(cfg.Tunnel.PublicBaseURL), "/"); pub != "" {
		if normalized, err := normalizeTunnelPublicBaseURL(pub, id); err == nil {
			return normalized
		}
	}
	return DefaultTunnelPublicBaseURL(relay, id)
}

// ValidateTunnelRuntime validates a merged remote access configuration for the
// outbound tunnel entry. It is used both when saving settings and at startup.
func ValidateTunnelRuntime(cfg RemoteAccessConfig) error {
	if !cfg.Tunnel.Enabled {
		return nil
	}
	if len(strings.TrimSpace(cfg.Token)) < 32 {
		return invalidRemoteAccess("远程访问 Token 未生成或长度不足")
	}
	if _, err := NormalizeTunnelRelayURL(cfg.Tunnel.RelayURL); err != nil {
		return err
	}
	id, err := ValidateTunnelInstanceID(cfg.Tunnel.InstanceID)
	if err != nil {
		return err
	}
	if cfg.Tunnel.E2EE {
		_, fingerprint, err := cfg.Tunnel.DeviceKey()
		if err != nil || fingerprint != id || cfg.Tunnel.Secret != "" || cfg.Tunnel.PublicBaseURL != DefaultTunnelPublicBaseURL(cfg.Tunnel.RelayURL, id) {
			return invalidRemoteAccess("加密中继身份或地址无效")
		}
		return nil
	}
	if !IsValidTunnelSecret(strings.TrimSpace(cfg.Tunnel.Secret)) {
		return invalidRemoteAccess("隧道密钥未生成或格式无效")
	}
	if strings.TrimSpace(cfg.Tunnel.Secret) == strings.TrimSpace(cfg.Token) {
		return invalidRemoteAccess("隧道密钥不能与远程访问 Token 相同")
	}
	if strings.TrimSpace(cfg.Tunnel.PublicBaseURL) != "" {
		if _, err := normalizeTunnelPublicBaseURL(cfg.Tunnel.PublicBaseURL, id); err != nil {
			return err
		}
	} else if !cfg.Enabled && strings.TrimSpace(cfg.PublicBaseURL) != "" {
		if _, err := normalizeTunnelPublicBaseURL(cfg.PublicBaseURL, id); err != nil {
			return err
		}
	}
	return nil
}

// ValidateLANRuntime reports whether the TCP remote listener can start.
func ValidateLANRuntime(cfg RemoteAccessConfig) error {
	if !cfg.Enabled {
		return nil
	}
	if len(strings.TrimSpace(cfg.Token)) < 32 {
		return invalidRemoteAccess("远程访问 Token 未生成或长度不足")
	}
	return nil
}

// applyRemoteAccessConfigUpdate merges a remote access patch into cfg and
// validates the merged result before persistence. It generates missing token or
// tunnel secret as needed when either entry is enabled.
func applyRemoteAccessConfigUpdate(cfg *FileConfig, patch RemoteAccessUpdateRequest) error {
	ra := &cfg.RemoteAccess
	// Desktop sends enabled on every save. Only an on → off transition
	// bypasses draft validation; an already disabled tunnel can be preconfigured.
	disablingTunnel := ra.Tunnel.Enabled && patch.Tunnel != nil && patch.Tunnel.Enabled != nil && !*patch.Tunnel.Enabled
	wasE2EE := ra.Tunnel.E2EE
	prevDefaultTunnelPublic := DefaultTunnelPublicBaseURL(ra.Tunnel.RelayURL, ra.Tunnel.InstanceID)
	explicitRelayURL := false
	explicitInstanceID := false
	explicitTunnelPublicBaseURL := false
	explicitSecret := ""

	if patch.Enabled != nil {
		ra.Enabled = *patch.Enabled
	}
	if patch.Addr != nil {
		val := strings.TrimSpace(*patch.Addr)
		if val == "" {
			val = DefaultRemoteAddr
		}
		ra.Addr = val
	}
	if patch.PublicBaseURL != nil {
		ra.PublicBaseURL = strings.TrimRight(strings.TrimSpace(*patch.PublicBaseURL), "/")
	}
	if patch.HasAllowedOrigins || patch.AllowedOrigins != nil {
		cleaned := make([]string, 0, len(patch.AllowedOrigins))
		for _, o := range patch.AllowedOrigins {
			if trimmed := strings.TrimRight(strings.TrimSpace(o), "/"); trimmed != "" {
				cleaned = append(cleaned, trimmed)
			}
		}
		ra.AllowedOrigins = cleaned
	}
	if patch.Tunnel != nil {
		tp := patch.Tunnel
		if tp.E2EE == nil && tp.Enabled != nil && *tp.Enabled && tp.InstanceID == nil && tp.Secret == nil && ra.Tunnel.InstanceID == "" && ra.Tunnel.Secret == "" {
			ra.Tunnel.E2EE = true
		}
		if tp.E2EE != nil {
			if ra.Tunnel.E2EE && !*tp.E2EE {
				return invalidRemoteAccess("已启用加密中继，不能降级")
			}
			if *tp.E2EE && IsLegacyRelayPublicURL(*ra) && !ra.Enabled {
				ra.PublicBaseURL = ""
			}
			ra.Tunnel.E2EE = *tp.E2EE
		}
		if tp.Enabled != nil {
			ra.Tunnel.Enabled = *tp.Enabled
		}
		// An explicit disable is unconditional: ignore replacement tunnel fields
		// in the same request, keep previously valid credentials, and leave
		// stale invalid drafts out of the persisted config. An explicit V1 -> V2
		// upgrade in the same request still applies the target relay URL.
		upgradingToE2EE := !wasE2EE && ra.Tunnel.E2EE
		if !disablingTunnel || upgradingToE2EE {
			if tp.RelayURL != nil {
				ra.Tunnel.RelayURL = strings.TrimSpace(*tp.RelayURL)
				explicitRelayURL = true
			}
		}
		if !disablingTunnel {
			if tp.InstanceID != nil {
				ra.Tunnel.InstanceID = strings.TrimSpace(*tp.InstanceID)
				explicitInstanceID = true
			}
			if tp.PublicBaseURL != nil {
				ra.Tunnel.PublicBaseURL = strings.TrimRight(strings.TrimSpace(*tp.PublicBaseURL), "/")
				explicitTunnelPublicBaseURL = true
			}
			if tp.Secret != nil {
				explicitSecret = strings.TrimSpace(*tp.Secret)
				if explicitSecret != "" {
					if !IsValidTunnelSecret(explicitSecret) {
						return invalidRemoteAccess("隧道密钥格式无效")
					}
					ra.Tunnel.Secret = explicitSecret
				}
			}
		}
	}

	if strings.TrimSpace(ra.Addr) == "" {
		ra.Addr = DefaultRemoteAddr
	}

	needAuth := ra.Enabled || ra.Tunnel.Enabled
	if needAuth && len(strings.TrimSpace(ra.Token)) < 32 {
		ra.Token = generateRandomTokenHex(32)
	}

	if ra.Tunnel.E2EE {
		if disablingTunnel && wasE2EE {
			return nil
		}
		t := &ra.Tunnel
		if t.RelayURL == "" {
			t.RelayURL = DefaultRelayURL
		}
		relay, err := NormalizeTunnelRelayURL(t.RelayURL)
		if err != nil {
			return err
		}
		if t.Identity == "" {
			key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
			if err != nil {
				return err
			}
			der, err := x509.MarshalECPrivateKey(key)
			if err != nil {
				return err
			}
			t.Identity = base64.StdEncoding.EncodeToString(der)
		}
		_, id, err := t.DeviceKey()
		if err != nil {
			return err
		}
		// Keep default port and hostname spelling consistent with browser URL normalization.
		relay = strings.TrimSuffix(strings.ToLower(relay), ":443")
		t.RelayURL = relay
		t.InstanceID = id
		t.Secret = ""
		t.PublicBaseURL = DefaultTunnelPublicBaseURL(relay, id)
		return nil
	}
	if ra.Tunnel.Enabled {
		relay, err := NormalizeTunnelRelayURL(ra.Tunnel.RelayURL)
		if err != nil {
			return err
		}
		ra.Tunnel.RelayURL = relay
		instanceID, err := ValidateTunnelInstanceID(ra.Tunnel.InstanceID)
		if err != nil {
			return err
		}
		ra.Tunnel.InstanceID = instanceID
		if explicitSecret != "" && explicitSecret == ra.Token {
			return invalidRemoteAccess("隧道密钥不能与远程访问 Token 相同")
		}
		if !IsValidTunnelSecret(ra.Tunnel.Secret) || ra.Tunnel.Secret == ra.Token {
			ra.Tunnel.Secret = generateTunnelSecret(ra.Token)
		}
		// If the user previously relied on the auto-derived /i/<old-id> URL and
		// updated relayUrl or instanceId without manually customizing it, follow
		// the new default automatically.
		if prevDefaultTunnelPublic != "" && ra.Tunnel.PublicBaseURL == prevDefaultTunnelPublic {
			ra.Tunnel.PublicBaseURL = DefaultTunnelPublicBaseURL(relay, instanceID)
		}
		switch {
		case ra.Tunnel.PublicBaseURL != "":
			publicBase, err := normalizeTunnelPublicBaseURL(ra.Tunnel.PublicBaseURL, instanceID)
			if err != nil {
				return err
			}
			ra.Tunnel.PublicBaseURL = publicBase
		case explicitTunnelPublicBaseURL:
			// Caller explicitly supports independent tunnel.publicBaseUrl and
			// left it blank: auto-derive https://<relay-host>/i/<instance-id>.
			ra.Tunnel.PublicBaseURL = DefaultTunnelPublicBaseURL(relay, instanceID)
		default:
			// Legacy caller without tunnel.publicBaseUrl: validate top-level publicBaseUrl.
			publicBase, err := normalizeTunnelPublicBaseURL(ra.PublicBaseURL, instanceID)
			if err != nil {
				return err
			}
			ra.PublicBaseURL = publicBase
		}
		return nil
	}

	// Tunnel disabled. Validate explicitly supplied preconfiguration, then
	// normalize or drop stale invalid tunnel fields so they never appear in
	// persisted settings or status snapshots.
	if !disablingTunnel {
		if explicitRelayURL && ra.Tunnel.RelayURL != "" {
			relay, err := NormalizeTunnelRelayURL(ra.Tunnel.RelayURL)
			if err != nil {
				return err
			}
			ra.Tunnel.RelayURL = relay
		}
		if explicitInstanceID && ra.Tunnel.InstanceID != "" {
			instanceID, err := ValidateTunnelInstanceID(ra.Tunnel.InstanceID)
			if err != nil {
				return err
			}
			ra.Tunnel.InstanceID = instanceID
		}
		if explicitTunnelPublicBaseURL && ra.Tunnel.PublicBaseURL != "" && ra.Tunnel.InstanceID != "" {
			if prevDefaultTunnelPublic != "" && ra.Tunnel.PublicBaseURL == prevDefaultTunnelPublic {
				if derived := DefaultTunnelPublicBaseURL(ra.Tunnel.RelayURL, ra.Tunnel.InstanceID); derived != "" {
					ra.Tunnel.PublicBaseURL = derived
				}
			}
			publicBase, err := normalizeTunnelPublicBaseURL(ra.Tunnel.PublicBaseURL, ra.Tunnel.InstanceID)
			if err != nil {
				return err
			}
			ra.Tunnel.PublicBaseURL = publicBase
		}
		if explicitSecret != "" && explicitSecret == strings.TrimSpace(ra.Token) {
			return invalidRemoteAccess("隧道密钥不能与远程访问 Token 相同")
		}
	}
	sanitizeDisabledTunnel(ra)
	return nil
}

// sanitizeDisabledTunnel keeps valid preconfigured fields and clears stale
// invalid values while the tunnel is disabled.
func sanitizeDisabledTunnel(ra *RemoteAccessConfig) {
	if strings.TrimSpace(ra.Tunnel.RelayURL) != "" {
		if normalized, err := NormalizeTunnelRelayURL(ra.Tunnel.RelayURL); err == nil {
			ra.Tunnel.RelayURL = normalized
		} else {
			ra.Tunnel.RelayURL = ""
		}
	}
	if strings.TrimSpace(ra.Tunnel.InstanceID) != "" {
		if id, err := ValidateTunnelInstanceID(ra.Tunnel.InstanceID); err == nil {
			ra.Tunnel.InstanceID = id
		} else {
			ra.Tunnel.InstanceID = ""
		}
	}
	if pub := strings.TrimRight(strings.TrimSpace(ra.Tunnel.PublicBaseURL), "/"); pub != "" {
		if ra.Tunnel.InstanceID != "" {
			if normalized, err := normalizeTunnelPublicBaseURL(pub, ra.Tunnel.InstanceID); err == nil {
				ra.Tunnel.PublicBaseURL = normalized
			} else {
				ra.Tunnel.PublicBaseURL = ""
			}
		} else {
			ra.Tunnel.PublicBaseURL = pub
		}
	}
	secret := strings.TrimSpace(ra.Tunnel.Secret)
	if secret != "" && (!IsValidTunnelSecret(secret) || secret == strings.TrimSpace(ra.Token)) {
		ra.Tunnel.Secret = ""
	}
}

// TunnelConnectURL returns the normalized relay base URL plus the fixed
// /tunnel/v1/connect handshake path.
func TunnelConnectURL(relayURL string) (string, error) {
	normalized, err := NormalizeTunnelRelayURL(relayURL)
	if err != nil {
		return "", err
	}
	return strings.Replace(normalized, "https://", "wss://", 1) + "/tunnel/v1/connect", nil
}

// EnsureTunnelSecret guarantees a persistent valid tunnel secret exists and
// differs from the remote access token.
func (s *Store) EnsureTunnelSecret(ctx context.Context) (RemoteAccessConfig, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	cfg, err := LoadFile(s.configPath)
	if err != nil {
		return RemoteAccessConfig{}, err
	}
	if strings.TrimSpace(cfg.RemoteAccess.Addr) == "" {
		cfg.RemoteAccess.Addr = DefaultRemoteAddr
	}
	secret := strings.TrimSpace(cfg.RemoteAccess.Tunnel.Secret)
	if cfg.RemoteAccess.Tunnel.E2EE {
		return RemoteAccessConfig{}, invalidRemoteAccess("加密中继无需隧道密钥")
	}
	if !IsValidTunnelSecret(secret) || secret == strings.TrimSpace(cfg.RemoteAccess.Token) {
		cfg.RemoteAccess.Tunnel.Secret = generateTunnelSecret(cfg.RemoteAccess.Token)
		if err := SaveFile(s.configPath, cfg); err != nil {
			return RemoteAccessConfig{}, err
		}
	}
	return cfg.RemoteAccess, nil
}

// RotateTunnelSecret replaces the persisted tunnel secret with a fresh value.
func (s *Store) RotateTunnelSecret(ctx context.Context) (RemoteAccessConfig, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	cfg, err := LoadFile(s.configPath)
	if err != nil {
		return RemoteAccessConfig{}, err
	}
	if strings.TrimSpace(cfg.RemoteAccess.Addr) == "" {
		cfg.RemoteAccess.Addr = DefaultRemoteAddr
	}
	if cfg.RemoteAccess.Tunnel.E2EE {
		return RemoteAccessConfig{}, invalidRemoteAccess("加密中继无需隧道密钥")
	}
	previous := strings.TrimSpace(cfg.RemoteAccess.Tunnel.Secret)
	cfg.RemoteAccess.Tunnel.Secret = generateTunnelSecret(cfg.RemoteAccess.Token, previous)
	if err := SaveFile(s.configPath, cfg); err != nil {
		return RemoteAccessConfig{}, err
	}
	return cfg.RemoteAccess, nil
}

const DefaultRelayURL = "https://relay.arloor.com"

func (t TunnelConfig) DeviceKey() (*ecdsa.PrivateKey, string, error) {
	der, err := base64.StdEncoding.DecodeString(t.Identity)
	if err != nil {
		return nil, "", invalidRemoteAccess("设备身份无效")
	}
	k, err := x509.ParseECPrivateKey(der)
	if err != nil || k.Curve != elliptic.P256() {
		return nil, "", invalidRemoteAccess("设备身份无效")
	}
	pub, err := x509.MarshalPKIXPublicKey(&k.PublicKey)
	if err != nil {
		return nil, "", err
	}
	hash := sha256.Sum256(pub)
	return k, hex.EncodeToString(hash[:]), nil
}
