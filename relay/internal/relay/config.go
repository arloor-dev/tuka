package relay

import (
	"fmt"
	"log/slog"
	"regexp"
	"strconv"
	"strings"
	"time"
)

const (
	DefaultListen = "127.0.0.1:4580"

	defaultHandshakeTimeout          = 15 * time.Second
	defaultKeepAliveInterval         = 20 * time.Second
	defaultStreamWindowSize          = 256 * 1024
	defaultOpenStreamTimeout         = 10 * time.Second
	defaultResponseHeaderTimeout     = 60 * time.Second
	defaultLongResponseHeaderTimeout = 5 * time.Minute
	defaultUploadTimeout             = 5 * time.Minute
	defaultMaxBodyBytes              = 64 << 20
	defaultMaxStreamsPerInstance     = 64
	defaultMaxGlobalStreams          = 96
	defaultMaxOpenWait               = 128
	defaultWriteIdleTimeout          = 60 * time.Second
	defaultShutdownTimeout           = 10 * time.Second
	defaultRateGlobalPerMinute       = 120
	defaultRateInstancePerMinute     = 20
	defaultRateSourcePerMinute       = 30
	defaultRateMaxKeys               = 2048
)

var (
	instanceIDPattern = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`)
	secretPattern     = regexp.MustCompile(`^[0-9a-f]{64}$`)
)

// Config configures a relay server. Zero values take documented defaults.
type Config struct {
	Listen     string
	Instances  map[string]string // instance ID -> 64-char lowercase hex secret
	Public     bool              // Enable dynamic v2 alongside a private v1 allowlist.
	TrustProxy bool
	Logger     *slog.Logger

	HandshakeTimeout          time.Duration
	KeepAliveInterval         time.Duration
	StreamWindowSize          uint32
	OpenStreamTimeout         time.Duration
	ResponseHeaderTimeout     time.Duration
	LongResponseHeaderTimeout time.Duration
	UploadTimeout             time.Duration
	MaxBodyBytes              int64
	MaxStreamsPerInstance     int
	MaxGlobalStreams          int
	MaxOpenWait               int
	WriteIdleTimeout          time.Duration
	ShutdownTimeout           time.Duration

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
	if c.ResponseHeaderTimeout <= 0 {
		c.ResponseHeaderTimeout = defaultResponseHeaderTimeout
	}
	if c.LongResponseHeaderTimeout <= 0 {
		c.LongResponseHeaderTimeout = defaultLongResponseHeaderTimeout
	}
	if c.UploadTimeout <= 0 {
		c.UploadTimeout = defaultUploadTimeout
	}
	if c.MaxBodyBytes <= 0 {
		c.MaxBodyBytes = defaultMaxBodyBytes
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
	if c.WriteIdleTimeout <= 0 {
		c.WriteIdleTimeout = defaultWriteIdleTimeout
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

// ValidateInstanceID validates an instance ID with the same rules as the daemon.
func ValidateInstanceID(raw string) (string, error) {
	id := strings.TrimSpace(raw)
	if id == "" {
		return "", fmt.Errorf("instance id is required")
	}
	if strings.EqualFold(id, "api") || strings.EqualFold(id, "healthz") {
		return "", fmt.Errorf("instance id %q is reserved", id)
	}
	if !instanceIDPattern.MatchString(id) {
		return "", fmt.Errorf("instance id %q is invalid", id)
	}
	return id, nil
}

// ValidateSecret reports whether secret is a 32-byte lowercase hex value.
func ValidateSecret(secret string) bool {
	return secretPattern.MatchString(secret)
}

// ParseInstances parses the TUKA_RELAY_INSTANCES env format (id=secret,...).
// Error messages never include secret values.
func ParseInstances(raw string) (map[string]string, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return nil, fmt.Errorf("TUKA_RELAY_INSTANCES is required")
	}
	instances := make(map[string]string)
	seenSecrets := make(map[string]struct{})
	for _, entry := range strings.Split(trimmed, ",") {
		item := strings.TrimSpace(entry)
		if item == "" {
			return nil, fmt.Errorf("TUKA_RELAY_INSTANCES contains an empty entry")
		}
		idPart, secretPart, ok := strings.Cut(item, "=")
		if !ok {
			return nil, fmt.Errorf("TUKA_RELAY_INSTANCES entry is missing '='")
		}
		id, err := ValidateInstanceID(idPart)
		if err != nil {
			return nil, err
		}
		secret := strings.TrimSpace(secretPart)
		if !ValidateSecret(secret) {
			return nil, fmt.Errorf("instance %q has an invalid secret format", id)
		}
		if _, dup := instances[id]; dup {
			return nil, fmt.Errorf("duplicate instance id %q", id)
		}
		if _, dup := seenSecrets[secret]; dup {
			return nil, fmt.Errorf("duplicate secret for instance %q", id)
		}
		instances[id] = secret
		seenSecrets[secret] = struct{}{}
	}
	if len(instances) == 0 {
		return nil, fmt.Errorf("TUKA_RELAY_INSTANCES is empty")
	}
	return instances, nil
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
	var instances map[string]string
	if raw := getenv("TUKA_RELAY_INSTANCES"); strings.TrimSpace(raw) != "" {
		var err error
		instances, err = ParseInstances(raw)
		if err != nil {
			return Config{}, err
		}
	}
	public := len(instances) == 0
	if raw := strings.TrimSpace(getenv("TUKA_RELAY_PUBLIC")); raw != "" {
		enabled, err := strconv.ParseBool(raw)
		if err != nil || (!enabled && len(instances) == 0) {
			return Config{}, fmt.Errorf("TUKA_RELAY_PUBLIC requires a boolean and private mode requires TUKA_RELAY_INSTANCES")
		}
		public = enabled
	}
	cfg := Config{
		Public:     public,
		Listen:     strings.TrimSpace(getenv("TUKA_RELAY_LISTEN")),
		Instances:  instances,
		TrustProxy: ParseBoolEnv(getenv("TUKA_RELAY_TRUST_PROXY")),
		Logger:     logger,
	}
	if cfg.Listen == "" {
		cfg.Listen = DefaultListen
	}
	if raw := strings.TrimSpace(getenv("TUKA_RELAY_MAX_STREAMS")); raw != "" {
		if n, convErr := strconv.Atoi(raw); convErr == nil && n > 0 {
			cfg.MaxGlobalStreams = n
		}
	}
	cfg.applyDefaults()
	return cfg, nil
}
