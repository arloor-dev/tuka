package relay

import (
	"crypto/sha256"
	"fmt"
	"log/slog"
	"regexp"
	"strconv"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"
)

const (
	DefaultListen = "127.0.0.1:4580"

	defaultHandshakeTimeout  = 15 * time.Second
	defaultKeepAliveInterval = 20 * time.Second
	defaultStreamWindowSize  = 256 * 1024
	defaultOpenStreamTimeout = 10 * time.Second

	defaultMaxStreamsPerInstance = 64
	defaultMaxGlobalStreams      = 96
	defaultMaxOpenWait           = 128

	defaultShutdownTimeout       = 10 * time.Second
	defaultRateGlobalPerMinute   = 120
	defaultRateInstancePerMinute = 20
	defaultRateSourcePerMinute   = 30
	defaultRateMaxKeys           = 2048
)

var (
	tokenNamePattern = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`)
	deviceIDPattern  = regexp.MustCompile(`^[0-9a-f]{64}$`)
)

// Config configures a relay server. Zero values take documented defaults.
type Config struct {
	Listen         string
	AccessTokens   map[string]string // name -> bearer token, hashed at startup
	AllowedIDs     map[string]struct{}
	AllowAnonymous bool
	TrustProxy     bool
	Logger         *slog.Logger

	HandshakeTimeout  time.Duration
	KeepAliveInterval time.Duration
	StreamWindowSize  uint32
	OpenStreamTimeout time.Duration

	MaxStreamsPerInstance int
	MaxGlobalStreams      int
	MaxOpenWait           int

	ShutdownTimeout time.Duration

	RateGlobalPerMinute   int
	RateInstancePerMinute int
	RateSourcePerMinute   int
	RateMaxKeys           int
}

func (c *Config) applyDefaults() {
	if strings.TrimSpace(c.Listen) == "" {
		c.Listen = DefaultListen
	}
	if c.Logger == nil {
		c.Logger = slog.Default()
	}
	if c.HandshakeTimeout <= 0 {
		c.HandshakeTimeout = defaultHandshakeTimeout
	}
	if c.KeepAliveInterval <= 0 {
		c.KeepAliveInterval = defaultKeepAliveInterval
	}
	if c.StreamWindowSize == 0 {
		c.StreamWindowSize = defaultStreamWindowSize
	}
	if c.OpenStreamTimeout <= 0 {
		c.OpenStreamTimeout = defaultOpenStreamTimeout
	}
	if c.MaxStreamsPerInstance <= 0 {
		c.MaxStreamsPerInstance = defaultMaxStreamsPerInstance
	}
	if c.MaxGlobalStreams <= 0 {
		c.MaxGlobalStreams = defaultMaxGlobalStreams
	}
	if c.MaxOpenWait <= 0 {
		c.MaxOpenWait = defaultMaxOpenWait
	}
	if c.ShutdownTimeout <= 0 {
		c.ShutdownTimeout = defaultShutdownTimeout
	}
	if c.RateGlobalPerMinute <= 0 {
		c.RateGlobalPerMinute = defaultRateGlobalPerMinute
	}
	if c.RateInstancePerMinute <= 0 {
		c.RateInstancePerMinute = defaultRateInstancePerMinute
	}
	if c.RateSourcePerMinute <= 0 {
		c.RateSourcePerMinute = defaultRateSourcePerMinute
	}
	if c.RateMaxKeys <= 0 {
		c.RateMaxKeys = defaultRateMaxKeys
	}
}

func ValidateDeviceID(id string) bool { return deviceIDPattern.MatchString(id) }

// Validate direct Config callers as strictly as environment configuration.
// Never echo an entry, even if it appears to be a malformed name.
func (c Config) authHashes() (map[string][sha256.Size]byte, error) {
	if !c.AllowAnonymous && len(c.AccessTokens) == 0 && len(c.AllowedIDs) == 0 {
		return nil, fmt.Errorf("configure TUKA_RELAY_ACCESS_TOKENS or TUKA_RELAY_ALLOWED_IDS, or explicitly enable TUKA_RELAY_ALLOW_ANONYMOUS")
	}
	for id := range c.AllowedIDs {
		if !ValidateDeviceID(id) {
			return nil, fmt.Errorf("invalid TUKA_RELAY_ALLOWED_IDS fingerprint")
		}
	}
	hashes := make(map[string][sha256.Size]byte, len(c.AccessTokens))
	seen := make(map[[sha256.Size]byte]bool)
	for name, token := range c.AccessTokens {
		if !tokenNamePattern.MatchString(name) || !utf8.ValidString(token) || utf8.RuneCountInString(token) < 16 ||
			strings.IndexFunc(token, func(r rune) bool { return unicode.IsSpace(r) || unicode.IsControl(r) }) >= 0 {
			return nil, fmt.Errorf("invalid name or token in TUKA_RELAY_ACCESS_TOKENS")
		}
		sum := sha256.Sum256([]byte(token))
		if seen[sum] {
			return nil, fmt.Errorf("duplicate token in TUKA_RELAY_ACCESS_TOKENS")
		}
		seen[sum] = true
		hashes[name] = sum
	}
	return hashes, nil
}

// ParseBoolEnv parses simple boolean environment values.
func ParseBoolEnv(raw string) bool {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "1", "true", "yes", "on":
		return true
	default:
		return false
	}
}

// ConfigFromEnv builds a Config from TUKA_RELAY_* environment variables.
func ConfigFromEnv(getenv func(string) string, logger *slog.Logger) (Config, error) {
	cfg := Config{
		AccessTokens: make(map[string]string),
		AllowedIDs:   make(map[string]struct{}),
		Listen:       strings.TrimSpace(getenv("TUKA_RELAY_LISTEN")),
		TrustProxy:   ParseBoolEnv(getenv("TUKA_RELAY_TRUST_PROXY")),
		Logger:       logger,
	}
	if raw := strings.TrimSpace(getenv("TUKA_RELAY_ALLOW_ANONYMOUS")); raw != "" {
		enabled, err := strconv.ParseBool(raw)
		if err != nil {
			return Config{}, fmt.Errorf("TUKA_RELAY_ALLOW_ANONYMOUS requires a boolean")
		}
		cfg.AllowAnonymous = enabled
	}
	if raw := getenv("TUKA_RELAY_ACCESS_TOKENS"); raw != "" {
		for entry := range strings.SplitSeq(raw, ",") {
			name, token, ok := strings.Cut(entry, "=")
			if !ok {
				return Config{}, fmt.Errorf("expected name=token in TUKA_RELAY_ACCESS_TOKENS")
			}
			if _, dup := cfg.AccessTokens[name]; dup {
				return Config{}, fmt.Errorf("duplicate name in TUKA_RELAY_ACCESS_TOKENS")
			}
			cfg.AccessTokens[name] = token
		}
	}
	if raw := getenv("TUKA_RELAY_ALLOWED_IDS"); raw != "" {
		for id := range strings.SplitSeq(raw, ",") {
			cfg.AllowedIDs[strings.TrimSpace(id)] = struct{}{}
		}
	}
	if _, err := cfg.authHashes(); err != nil {
		return Config{}, err
	}
	if raw := strings.TrimSpace(getenv("TUKA_RELAY_MAX_STREAMS")); raw != "" {
		if n, convErr := strconv.Atoi(raw); convErr == nil && n > 0 {
			cfg.MaxGlobalStreams = n
		}
	}
	cfg.applyDefaults()
	return cfg, nil
}
