package localsettings

import (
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
	"unicode"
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
	// Never exported in TunnelView or accepted from an API patch.
	Identity      string `json:"identity,omitempty"`
	Enabled       bool   `json:"enabled"`
	RelayURL      string `json:"relayUrl,omitempty"`
	InstanceID    string `json:"instanceId,omitempty"`
	PublicBaseURL string `json:"publicBaseUrl,omitempty"`
	AccessToken   string `json:"accessToken,omitempty"`
}

type PairedDevice struct {
	Client  string `json:"client"`
	Created string `json:"created"`
}

// TunnelView is the redacted view of TunnelConfig returned to local admin UI.
type TunnelView struct {
	Devices           map[string]PairedDevice `json:"devices,omitempty"`
	Enabled           bool                    `json:"enabled"`
	RelayURL          string                  `json:"relayUrl"`
	InstanceID        string                  `json:"instanceId"`
	PublicBaseURL     string                  `json:"publicBaseUrl,omitempty"`
	HasAccessToken    bool                    `json:"hasAccessToken"`
	AccessTokenMasked string                  `json:"accessTokenMasked,omitempty"`
}

// TunnelUpdateRequest updates tunnel settings via PUT /api/chat/settings.
type TunnelUpdateRequest struct {
	Enabled          *bool   `json:"enabled,omitempty"`
	RelayURL         *string `json:"relayUrl,omitempty"`
	AccessToken      *string `json:"accessToken,omitempty"`
	ClearAccessToken bool    `json:"clearAccessToken,omitempty"`
}

var hex64Pattern = regexp.MustCompile(`^[0-9a-f]{64}$`)

func IsValidHex64(s string) bool { return hex64Pattern.MatchString(s) }

// NormalizeTunnelRelayURL validates relayUrl and returns a canonical
// scheme://host[:port] without a trailing slash.
func NormalizeTunnelRelayURL(raw string) (string, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return "", invalidRemoteAccess("请填写自建中继的 HTTPS 地址")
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
	return scheme + "://" + strings.TrimSuffix(strings.ToLower(u.Host), ":443"), nil
}

// DefaultTunnelPublicBaseURL derives the standard public pairing URL
// https://<relay-host>/i/<instance-id> from a valid relay URL and instance ID.
func DefaultTunnelPublicBaseURL(relayURL, instanceID string) string {
	relay, err := NormalizeTunnelRelayURL(relayURL)
	if err != nil {
		return ""
	}
	if !IsValidHex64(instanceID) {
		return ""
	}
	return strings.Replace(relay, "wss://", "https://", 1) + "/i/" + instanceID
}

func validateAccessToken(token string) error {
	if strings.IndexFunc(token, func(r rune) bool { return unicode.IsSpace(r) || unicode.IsControl(r) }) >= 0 {
		return invalidRemoteAccess("中继接入令牌不能包含空白或控制字符")
	}
	return nil
}

// ValidateTunnelRuntime rejects stale or inconsistent identities without
// preventing the independent LAN listener from starting.
func ValidateTunnelRuntime(cfg RemoteAccessConfig) error {
	t := cfg.Tunnel
	if !t.Enabled {
		return nil
	}
	_, id, err := t.DeviceKey()
	if err != nil || id != t.InstanceID {
		return invalidRemoteAccess("加密中继身份无效，请重新保存配置启用 V2 公网中继")
	}
	if base := DefaultTunnelPublicBaseURL(t.RelayURL, id); base == "" || t.PublicBaseURL != base {
		return invalidRemoteAccess("加密中继地址无效，请重新保存配置")
	}
	if len(strings.TrimSpace(cfg.Token)) < 32 {
		return invalidRemoteAccess("远程访问 Token 未生成或长度不足")
	}
	return validateAccessToken(strings.TrimSpace(t.AccessToken))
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

func applyRemoteAccessConfigUpdate(cfg *FileConfig, patch RemoteAccessUpdateRequest) error {
	ra := &cfg.RemoteAccess
	if patch.AllowRemoteTerminal != nil {
		ra.AllowRemoteTerminal = new(*patch.AllowRemoteTerminal)
	}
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
	t := &ra.Tunnel
	tp := patch.Tunnel
	disabling := t.Enabled && tp != nil && tp.Enabled != nil && !*tp.Enabled
	if tp != nil && tp.Enabled != nil {
		t.Enabled = *tp.Enabled
	}
	if strings.TrimSpace(ra.Addr) == "" {
		ra.Addr = DefaultRemoteAddr
	}

	needAuth := ra.Enabled || ra.Tunnel.Enabled
	if needAuth && len(strings.TrimSpace(ra.Token)) < 32 {
		ra.Token = generateRandomTokenHex(32)
	}

	// LAN-only updates never repair or activate an invalid stored identity.
	if tp == nil {
		return nil
	}
	if tp.ClearAccessToken {
		t.AccessToken = ""
	} else if !disabling && tp.AccessToken != nil && strings.TrimSpace(*tp.AccessToken) != "" {
		t.AccessToken = strings.TrimSpace(*tp.AccessToken)
	}
	// Disabling honors explicit removal but ignores all draft values.
	if disabling {
		return nil
	}
	if err := validateAccessToken(t.AccessToken); err != nil {
		return err
	}
	if tp.RelayURL != nil {
		t.RelayURL = strings.TrimSpace(*tp.RelayURL)
	}
	relay, err := NormalizeTunnelRelayURL(t.RelayURL)
	if err != nil {
		return err
	}
	if err := t.ensureDeviceIdentity(); err != nil {
		return err
	}
	t.RelayURL = relay
	t.PublicBaseURL = DefaultTunnelPublicBaseURL(relay, t.InstanceID)
	return nil
}

// InitTunnelIdentity provisions a fresh desktop before a relay is configured.
// Leave stale or incomplete identities for an explicit tunnel settings update.
func (s *Store) InitTunnelIdentity() error {
	s.mu.Lock()
	defer s.mu.Unlock()
	cfg, err := LoadFile(s.configPath)
	if err != nil {
		return err
	}
	t := &cfg.RemoteAccess.Tunnel
	if t.Enabled || t.Identity != "" || t.InstanceID != "" || t.PublicBaseURL != "" {
		return nil
	}
	if err := t.ensureDeviceIdentity(); err != nil {
		return err
	}
	return SaveFile(s.configPath, cfg)
}

func (t *TunnelConfig) ensureDeviceIdentity() error {
	_, id, err := t.DeviceKey()
	if err != nil {
		key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
		if err != nil {
			return err
		}
		der, err := x509.MarshalECPrivateKey(key)
		if err != nil {
			return err
		}
		t.Identity = base64.StdEncoding.EncodeToString(der)
		_, id, err = t.DeviceKey()
		if err != nil {
			return err
		}
	}
	t.InstanceID = id
	return nil
}

func TunnelConnectURL(relayURL string) (string, error) {
	normalized, err := NormalizeTunnelRelayURL(relayURL)
	if err != nil {
		return "", err
	}
	return strings.Replace(normalized, "https://", "wss://", 1) + "/tunnel/v2/connect", nil
}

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
