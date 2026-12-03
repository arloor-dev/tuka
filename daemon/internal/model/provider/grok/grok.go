// Package grok supplies grok-gateway defaults while reusing Tuke's shared
// Responses HTTP/SSE adapter with Grok-specific stateless replay rules.
package grok

import (
	"context"
	"log/slog"
	"net/http"
	"net/url"
	"strings"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
)

const (
	DefaultBaseURL          = "https://us.arloor.dev:8443/v1"
	DefaultModel            = "grok-4.6"
	DefaultMaxContextTokens = 500_000
	DefaultMaxOutputTokens  = 128_000
)

type Config struct {
	BaseURL             string
	APIKey              func(context.Context) (string, error)
	HTTPClient          *http.Client
	Model               string
	MaxContextTokens    int64
	MaxOutputTokens     int64
	Logger           *slog.Logger
	MediaReader      func(ctx context.Context, uri string) ([]byte, string, error)
}

func New(cfg Config) (*openairesponses.Backend, error) {
	if cfg.BaseURL == "" {
		cfg.BaseURL = DefaultBaseURL
	}
	parsedBaseURL, err := url.Parse(strings.TrimSpace(cfg.BaseURL))
	if err != nil || parsedBaseURL.Scheme != "https" || parsedBaseURL.Host == "" || parsedBaseURL.User != nil || parsedBaseURL.RawQuery != "" || parsedBaseURL.Fragment != "" {
		return nil, contracts.E(contracts.ErrInvalidArgument, "Grok base URL must be an absolute HTTPS URL without credentials, query, or fragment", err)
	}
	if cfg.Model == "" {
		cfg.Model = DefaultModel
	}
	if cfg.MaxContextTokens <= 0 {
		cfg.MaxContextTokens = DefaultMaxContextTokens
	}
	if cfg.MaxOutputTokens <= 0 {
		cfg.MaxOutputTokens = DefaultMaxOutputTokens
	}
	profile := openairesponses.GrokProfile()
	return openairesponses.New(openairesponses.Config{
		BaseURL:             cfg.BaseURL,
		APIKey:              cfg.APIKey,
		HTTPClient:          cfg.HTTPClient,
		Model:               cfg.Model,
		MaxContextTokens:    cfg.MaxContextTokens,
		MaxOutputTokens:     cfg.MaxOutputTokens,
		Logger:           cfg.Logger,
		Profile:          &profile,
		MediaReader:      cfg.MediaReader,
	})
}
