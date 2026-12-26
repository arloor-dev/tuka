package openairesponses

import (
	"cmp"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"slices"
	"strings"
	"time"

	"github.com/arloor/tuka/daemon/internal/model"
)

// CatalogHTTPError contains only the upstream status, never the response or request.
type CatalogHTTPError struct {
	StatusCode int
}

func (e *CatalogHTTPError) Error() string {
	return fmt.Sprintf("model catalog HTTP %d", e.StatusCode)
}

// The ChatGPT and Grok catalogs can include both shapes in one response.
// Only project picker metadata; in particular never consume base_instructions.
type catalogEntry struct {
	Aliases       []string          `json:"aliases"`
	ID            string            `json:"id"`
	Slug          string            `json:"slug"`
	DisplayName   string            `json:"display_name"`
	Visibility    string            `json:"visibility"`
	Default       string            `json:"default_reasoning_level"`
	Levels        []json.RawMessage `json:"supported_reasoning_levels"`
	Efforts       []json.RawMessage `json:"reasoning_efforts"`
	ContextLength int64             `json:"context_length"`
	ContextWindow int64             `json:"context_window"`
	MaxOutput     int64             `json:"max_output_tokens"`
	InputLimit    int64             `json:"input_token_limit"`
	Effort        struct {
		Levels  []json.RawMessage `json:"supported_levels"`
		Default string            `json:"default_level"`
	} `json:"effort"`
	ImagePrice   *int64            `json:"image_price"`
	Pricing      []json.RawMessage `json:"pricing"`
	Capabilities *struct {
		Efforts []json.RawMessage `json:"reasoning_effort"`
		Default string            `json:"default_reasoning_effort"`
	} `json:"capabilities"`
}

func (b *Backend) listModels(ctx context.Context) ([]model.ModelDescriptor, error) {
	ctx, cancel := context.WithTimeout(ctx, 10*time.Second)
	defer cancel()
	var key string
	if model.CatalogUsesKey(b.cfg.BaseURL, b.cfg.CatalogURL, b.cfg.CatalogSendKey) {
		var err error
		key, err = b.cfg.APIKey(ctx)
		if err != nil || strings.TrimSpace(key) == "" {
			return nil, errors.New("missing model catalog credential")
		}
	}
	endpoint := b.cfg.BaseURL + "/models"
	dialect := CatalogDialectGeneric
	if b.profile.ID == "opencode-go" {
		endpoint = OpenCodeGoEndpoint + "/v1/models"
		dialect = CatalogDialectOpenCodeGo
	} else if b.profile.ThirdParty {
		dialect = DetectCatalogDialect(b.cfg.BaseURL)
		endpoint = catalogEndpoint(b.cfg.BaseURL, dialect)
		if b.cfg.CatalogURL != "" {
			endpoint = b.cfg.CatalogURL
		}
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, endpoint, nil)
	if err != nil {
		return nil, err
	}
	if key != "" {
		req.Header.Set("Authorization", "Bearer "+strings.TrimSpace(key))
	}
	// Signed queries can also be echoed by upstream error pages and url.Error.
	logEndpoint, _, signed := strings.Cut(endpoint, "?")
	snippet := func(raw []byte) string {
		if signed {
			return "[redacted]"
		}
		return sanitize(raw, strings.TrimSpace(key))
	}
	req.Header.Set("Accept", "application/json")
	req.Header.Set("User-Agent", model.DefaultUserAgent)
	resp, err := b.cfg.HTTPClient.Do(req)
	if err != nil {
		if b.profile.ThirdParty {
			if signed {
				if ctx.Err() != nil {
					err = ctx.Err()
				} else {
					err = errors.New("model catalog request failed")
				}
			}
			b.logger().WarnContext(ctx, "third-party Responses model catalog request failed",
				"provider", b.profile.ID,
				"base_url", b.cfg.BaseURL,
				"endpoint", logEndpoint,
				"dialect", string(dialect),
				"error", err,
			)
		}
		return nil, err
	}
	defer func() { _ = resp.Body.Close() }()
	if resp.StatusCode != http.StatusOK {
		if b.profile.ThirdParty {
			errBody, _ := io.ReadAll(io.LimitReader(resp.Body, errorBodyBytes+1))
			b.logger().WarnContext(ctx, "third-party Responses model catalog HTTP error",
				"provider", b.profile.ID,
				"base_url", b.cfg.BaseURL,
				"endpoint", logEndpoint,
				"dialect", string(dialect),
				"status", resp.StatusCode,
				"body_snippet", logField(snippet(errBody)),
			)
		}
		return nil, &CatalogHTTPError{StatusCode: resp.StatusCode}
	}
	raw, err := io.ReadAll(io.LimitReader(resp.Body, b.cfg.MaxBody+1))
	if err != nil {
		return nil, err
	}
	if int64(len(raw)) > b.cfg.MaxBody {
		return nil, errResponseTooLarge
	}
	if b.profile.ID == "opencode-go" {
		return b.openCodeModels(raw)
	}
	if b.profile.ThirdParty {
		models, parseErr := thirdPartyModelsForDialect(raw, dialect, b.cfg.CatalogURL != "")
		if parseErr != nil {
			b.logger().WarnContext(ctx, "third-party Responses model catalog parse failed",
				"provider", b.profile.ID,
				"base_url", b.cfg.BaseURL,
				"endpoint", logEndpoint,
				"dialect", string(dialect),
				"body_bytes", len(raw),
				"body_snippet", logField(snippet(raw)),
				"error", parseErr,
			)
			return nil, parseErr
		}
		return models, nil
	}
	var catalog struct {
		Models []catalogEntry `json:"models"`
		Data   []catalogEntry `json:"data"`
	}
	if err := json.Unmarshal(raw, &catalog); err != nil {
		return nil, err
	}
	entries := catalog.Models
	if len(entries) == 0 {
		entries = catalog.Data
	}
	seen := map[string]bool{}
	var out []model.ModelDescriptor
	for _, entry := range entries {
		id := strings.TrimSpace(entry.Slug)
		if id == "" {
			id = strings.TrimSpace(entry.ID)
		}
		if id == "" || seen[id] || len(id) > 256 || strings.ContainsAny(id, "\r\n\t ") || (entry.Visibility != "" && entry.Visibility != "list") {
			continue
		}
		if b.profile.FixedModel != "" && id != b.profile.FixedModel {
			continue
		}
		name := strings.ToLower(id)
		if b.profile.ID == "grok" && name != "latest" && !strings.HasPrefix(name, "grok-") {
			continue
		}
		if !textModel(name) || (b.profile.ID == "grok" && (entry.ImagePrice != nil || len(entry.Pricing) > 0)) {
			continue
		}
		seen[id] = true
		caps := b.models[0].Capabilities
		caps.ModelDiscovery = "remote"
		caps.ThinkingLevels = nil
		window := max(0, entry.ContextLength)
		if window == 0 {
			window = max(0, entry.ContextWindow)
		}
		if window > 0 {
			caps.MaxContextTokens = window
		}
		if b.profile.ID == "deepseek" {
			entry.Levels = entry.Effort.Levels
			entry.Default = entry.Effort.Default
		}
		if entry.MaxOutput > 0 {
			caps.MaxOutputTokens = entry.MaxOutput
		}
		def := catalogLevel(entry.Default)
		inferred := entry.Levels == nil && entry.Efforts == nil
		efforts := slices.Concat(entry.Efforts, entry.Levels)
		explicitDefault := false
		if b.profile.ID == "grok" && entry.Capabilities != nil && entry.Capabilities.Efforts != nil {
			efforts = entry.Capabilities.Efforts
			def = catalogLevel(entry.Capabilities.Default)
			inferred = false
			explicitDefault = true
		}
		for _, raw := range efforts {
			var item struct {
				Effort  string `json:"effort"`
				ID      string `json:"id"`
				Value   string `json:"value"`
				Default bool   `json:"default"`
			}
			if json.Unmarshal(raw, &item) != nil && json.Unmarshal(raw, &item.Effort) != nil {
				continue
			}
			level := catalogLevel(cmp.Or(item.Effort, item.Value, item.ID))
			if level == "" {
				continue
			}
			if _, err := model.MapThinking(b.profile.ThinkingProvider, level, false); err != nil {
				continue
			}
			if !explicitDefault && item.Default && def == "" {
				def = level
			}
			if !slices.Contains(caps.ThinkingLevels, level) {
				caps.ThinkingLevels = append(caps.ThinkingLevels, level)
			}
		}
		if !explicitDefault && !inferred && len(efforts) > 0 && len(caps.ThinkingLevels) == 0 {
			// An unreadable nonempty effort list is not a usable gateway result.
			continue
		}
		if inferred {
			caps.ThinkingLevels = InferredLevels(b.profile.ID, name)
		}
		if b.profile.ID == "deepseek" {
			if inferred {
				caps.ThinkingLevels = b.models[0].Capabilities.ThinkingLevels
			} else if !slices.Contains(caps.ThinkingLevels, model.ThinkingOff) {
				caps.ThinkingLevels = append([]model.ThinkingLevel{model.ThinkingOff}, caps.ThinkingLevels...)
			}
		}
		if !slices.Contains(caps.ThinkingLevels, def) {
			def = model.ThinkingAuto
			if !explicitDefault && slices.Contains(caps.ThinkingLevels, model.ThinkingHigh) {
				def = model.ThinkingHigh
			}
		}
		out = append(out, model.ModelDescriptor{ID: id, Aliases: entry.Aliases, DisplayName: entry.DisplayName, Capabilities: caps, DefaultThinking: def, InferredLevels: inferred,
			TokenLimits: model.TokenLimits{Context: window, Input: max(0, entry.InputLimit), Output: max(0, entry.MaxOutput)}})
	}
	if len(out) == 0 {
		return nil, model.ErrNoCatalogModels
	}
	return out, nil
}

func textModel(id string) bool {
	for _, part := range []string{"embedding", "-image", "-audio", "-realtime", "tts-", "-tts", "-transcribe", "-imagine", "-video", "moderation", "whisper-", "dall-e", "sora-"} {
		if strings.Contains(id, part) {
			return false
		}
	}
	return true
}

func catalogLevel(raw string) model.ThinkingLevel {
	value := strings.ToLower(strings.TrimSpace(raw))
	if value == "none" {
		return model.ThinkingOff
	}
	return model.ThinkingLevel(value)
}

// InferredLevels provides conservative hints when /models returns only IDs.
// An explicit (even empty) list always takes precedence over family defaults.
func InferredLevels(provider, id string) []model.ThinkingLevel {
	id = strings.ToLower(id)
	standard := []model.ThinkingLevel{model.ThinkingLow, model.ThinkingMedium, model.ThinkingHigh}
	if provider == "opencode-go" {
		if id == OpenCodeGoModel {
			return []model.ThinkingLevel{model.ThinkingLow, model.ThinkingHigh, model.ThinkingMax}
		}
		return nil
	}
	if provider == "grok" {
		switch {
		case strings.HasPrefix(id, "grok-4.3"):
			return []model.ThinkingLevel{model.ThinkingOff, model.ThinkingLow, model.ThinkingMedium}
		case strings.HasPrefix(id, "grok-4.5"):
			return standard
		case strings.HasPrefix(id, "grok-4.6"), strings.HasPrefix(id, "grok-4.7"):
			return append(standard, model.ThinkingXHigh)
		case strings.HasPrefix(id, "grok-3-mini"):
			return []model.ThinkingLevel{model.ThinkingLow, model.ThinkingHigh}
		}
		return nil
	}
	switch {
	case strings.HasPrefix(id, "o1"), strings.HasPrefix(id, "o3"), strings.HasPrefix(id, "o4"):
		return standard
	case strings.HasPrefix(id, "gpt-5-pro"):
		return []model.ThinkingLevel{model.ThinkingHigh}
	case strings.HasPrefix(id, "gpt-5.1"):
		return append([]model.ThinkingLevel{model.ThinkingOff}, standard...)
	case strings.HasPrefix(id, "gpt-5."), strings.HasPrefix(id, "gpt-6"):
		if strings.Contains(id, "-pro") {
			return []model.ThinkingLevel{model.ThinkingMedium, model.ThinkingHigh, model.ThinkingXHigh}
		}
		if strings.Contains(id, "-codex") {
			return append(standard, model.ThinkingXHigh)
		}
		return []model.ThinkingLevel{model.ThinkingOff, model.ThinkingLow, model.ThinkingMedium, model.ThinkingHigh, model.ThinkingXHigh}
	case strings.HasPrefix(id, "gpt-5"):
		return append([]model.ThinkingLevel{model.ThinkingMinimal}, standard...)
	}
	return nil
}

// The Go directory also contains free-only, embedding and decision endpoints.
// Only include chat models usable by a third-party coding agent.
func (b *Backend) openCodeModels(raw []byte) ([]model.ModelDescriptor, error) {
	return parseOpenCodeGoModels(raw, b.models[0].Capabilities, false, false)
}

func parseOpenCodeGoModels(raw []byte, baseCaps model.Capabilities, thirdParty, custom bool) ([]model.ModelDescriptor, error) {
	var catalog struct {
		Data []struct {
			ID, Name, Type string
			HostedTools    json.RawMessage `json:"hosted_tools"`
			Modalities     struct{ Input []string }
			Limit          struct{ Context, Input, Output int64 }
			Capabilities   struct {
				Tools     struct{ Supported bool }
				Reasoning struct {
					Effort  []string
					Default struct{ Type, Value string }
				}
			}
			Go struct {
				Monthly map[string]json.RawMessage `json:"monthly_usage"`
			}
		}
	}
	if err := json.Unmarshal(raw, &catalog); err != nil {
		return nil, err
	}
	var out []model.ModelDescriptor
	seen := map[string]bool{}
	for _, m := range catalog.Data {
		if m.Type != "chat" || !m.Capabilities.Tools.Supported || len(m.Go.Monthly) == 0 {
			continue
		}
		if m.ID == "" || len(m.ID) > 256 || strings.ContainsAny(m.ID, " \t\r\n\x00") || seen[m.ID] {
			continue
		}
		seen[m.ID] = true
		caps := baseCaps
		caps.ModelDiscovery = "remote"
		caps.ThinkingLevels = []model.ThinkingLevel{}
		for _, effort := range m.Capabilities.Reasoning.Effort {
			level := catalogLevel(effort)
			if _, err := model.MapThinking("openai", level, false); err == nil && level != "" && !slices.Contains(caps.ThinkingLevels, level) {
				caps.ThinkingLevels = append(caps.ThinkingLevels, level)
			}
		}
		def := model.ThinkingAuto
		var hint model.ThinkingLevel
		if d := m.Capabilities.Reasoning.Default; d.Type == "effort" && slices.Contains(caps.ThinkingLevels, catalogLevel(d.Value)) {
			if thirdParty {
				hint = catalogLevel(d.Value)
			} else {
				def = catalogLevel(d.Value)
			}
		}
		caps.MaxContextTokens = max(0, m.Limit.Context)
		caps.MaxOutputTokens = max(0, m.Limit.Output)
		var images *bool
		if len(m.Modalities.Input) > 0 || thirdParty {
			supported := slices.ContainsFunc(m.Modalities.Input, func(mime string) bool {
				return mime == "image" || strings.HasPrefix(mime, "image/")
			})
			images = &supported
		}
		tools, err := catalogTools(m.HostedTools, custom)
		if err != nil {
			return nil, err
		}
		out = append(out, model.ModelDescriptor{
			CatalogTools: tools,
			ID:           m.ID, DisplayName: m.Name, DefaultThinking: def, AdvertisedDefaultThinking: hint,
			Capabilities: caps, SupportsImages: images,
			TokenLimits: model.TokenLimits{Context: caps.MaxContextTokens, Input: max(0, m.Limit.Input), Output: caps.MaxOutputTokens},
		})
	}
	if len(out) == 0 {
		return nil, model.ErrNoCatalogModels
	}
	return out, nil
}
