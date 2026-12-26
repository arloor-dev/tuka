package localsettings

import (
	"errors"
	"slices"
	"strings"
	"unicode"

	"github.com/arloor/tuka/daemon/internal/model"
)

var ErrConnection = errors.New("三方 Responses API 配置无效：请检查名称、地址、模型目录 URL、模型、密钥和限制；变更地址请新建连接，停用默认连接前请另选默认")

type ConnectionFields struct {
	ID              string                 `json:"id"`
	Name            string                 `json:"name"`
	BaseURL         string                 `json:"baseUrl"`
	CatalogURL      string                 `json:"catalogUrl,omitempty"`
	CatalogSendKey  bool                   `json:"catalogSendKey,omitempty"`
	Model           string                 `json:"model"`
	ThinkingLevel   model.ThinkingLevel    `json:"thinkingLevel"`
	MaxInputTokens  int64                  `json:"maxInputTokens,omitempty"`
	MaxOutputTokens int32                  `json:"maxOutputTokens,omitempty"`
	HostedTools     []model.HostedToolType `json:"hostedTools,omitempty"`
}
type ResponsesConnection struct {
	ConnectionFields
	APIKey string `json:"apiKey,omitempty"`
}
type ConnectionView struct {
	ConnectionFields
	HasAPIKey bool `json:"hasApiKey"`
}
type ConnectionPatch struct {
	ID              string                  `json:"id"`
	Name            *string                 `json:"name,omitempty"`
	BaseURL         *string                 `json:"baseUrl,omitempty"`
	CatalogURL      *string                 `json:"catalogUrl,omitempty"`
	CatalogSendKey  *bool                   `json:"catalogSendKey,omitempty"`
	APIKey          *string                 `json:"apiKey,omitempty"`
	ClearAPIKey     bool                    `json:"clearApiKey,omitempty"`
	Model           *string                 `json:"model,omitempty"`
	ThinkingLevel   *model.ThinkingLevel    `json:"thinkingLevel,omitempty"`
	MaxInputTokens  *int64                  `json:"maxInputTokens,omitempty"`
	MaxOutputTokens *int32                  `json:"maxOutputTokens,omitempty"`
	HostedTools     *[]model.HostedToolType `json:"hostedTools,omitempty"`
}
type ConnectionEdits struct {
	Create []ResponsesConnection `json:"create"`
	Update []ConnectionPatch     `json:"update"`
	Remove []string              `json:"remove"`
}

func (cfg FileConfig) Connection(id string) ResponsesConnection {
	for _, c := range cfg.ThirdPartyResponses {
		if c.ID == id {
			return c
		}
	}
	return ResponsesConnection{}
}
func (cfg FileConfig) connectionViews() []ConnectionView {
	out := make([]ConnectionView, 0, len(cfg.ThirdPartyResponses))
	for _, c := range cfg.ThirdPartyResponses {
		fields := c.ConnectionFields
		fields.HostedTools = slices.Clone(c.HostedTools)
		out = append(out, ConnectionView{fields, c.APIKey != ""})
	}
	return out
}
func (cfg *FileConfig) validateConnections() error {
	ids, names := map[string]bool{}, map[string]bool{}
	for i := range cfg.ThirdPartyResponses {
		c := &cfg.ThirdPartyResponses[i]
		c.Name = strings.TrimSpace(c.Name)
		c.APIKey = strings.TrimSpace(c.APIKey)
		c.Model = strings.TrimSpace(c.Model)
		name := strings.ToLower(c.Name)
		if !model.IsResponsesConnection(c.ID) || ids[c.ID] || names[name] || name == "" || len(name) > 128 || strings.IndexFunc(name, unicode.IsControl) >= 0 || !model.ValidResponsesModel(c.Model) || len(c.APIKey) > 16384 || strings.ContainsAny(c.APIKey, "\r\n\t ") || c.MaxInputTokens < 0 || c.MaxInputTokens > 100000000 || c.MaxOutputTokens < 0 || c.MaxOutputTokens > 100000000 {
			return ErrConnection
		}
		ids[c.ID], names[name] = true, true
		base, err := model.ResponsesBaseURL(c.BaseURL)
		if err != nil {
			return ErrConnection
		}
		c.BaseURL = base
		catalogURL, err := model.ResponsesCatalogURL(c.CatalogURL)
		if err != nil {
			return ErrConnection
		}
		c.CatalogURL = catalogURL
		if model.CatalogUsesKey(base, catalogURL, false) {
			c.CatalogSendKey = false
		}
		if c.ThinkingLevel == "" {
			c.ThinkingLevel = model.ThinkingAuto
		}
		if _, err := model.MapThinking("openai", c.ThinkingLevel, false); err != nil && c.ThinkingLevel != model.ThinkingAuto {
			return ErrInvalidThinking
		}
		hostedTools, ok := model.NormalizeThirdPartyHostedTools(c.HostedTools)
		if !ok {
			return ErrConnection
		}
		c.HostedTools = hostedTools
	}
	return nil
}
func (cfg *FileConfig) editConnections(edits ConnectionEdits) error {
	rows := slices.Clone(cfg.ThirdPartyResponses)
	seen := map[string]bool{}
	for _, id := range edits.Remove {
		if !model.IsResponsesConnection(id) || cfg.Connection(id).ID == "" || seen[id] {
			return ErrConnection
		}
		seen[id] = true
	}
	rows = slices.DeleteFunc(rows, func(c ResponsesConnection) bool { return seen[c.ID] })
	for _, p := range edits.Update {
		idx := slices.IndexFunc(rows, func(c ResponsesConnection) bool { return c.ID == p.ID })
		if idx < 0 || seen[p.ID] {
			return ErrConnection
		}
		seen[p.ID] = true
		c := &rows[idx]
		if p.BaseURL != nil {
			if base, err := model.ResponsesBaseURL(*p.BaseURL); err != nil || base != c.BaseURL {
				return ErrConnection
			}
		}
		if p.CatalogURL != nil {
			catalog, err := model.ResponsesCatalogURL(*p.CatalogURL)
			if err != nil {
				return ErrConnection
			}
			if catalog != c.CatalogURL {
				c.CatalogSendKey = false
			}
			c.CatalogURL = catalog
		}
		if p.CatalogSendKey != nil {
			c.CatalogSendKey = *p.CatalogSendKey
		}
		if p.Name != nil {
			c.Name = *p.Name
		}
		if p.Model != nil && c.Model != *p.Model {
			c.Model = *p.Model
			c.ThinkingLevel = model.ThinkingAuto
		}
		if p.ThinkingLevel != nil {
			c.ThinkingLevel = *p.ThinkingLevel
		}
		if p.MaxInputTokens != nil {
			c.MaxInputTokens = *p.MaxInputTokens
		}
		if p.MaxOutputTokens != nil {
			c.MaxOutputTokens = *p.MaxOutputTokens
		}
		if p.HostedTools != nil {
			c.HostedTools = slices.Clone(*p.HostedTools)
		}
		if p.APIKey != nil && strings.TrimSpace(*p.APIKey) != "" {
			if p.ClearAPIKey {
				return ErrConnection
			}
			c.APIKey = *p.APIKey
		}
		if p.ClearAPIKey {
			c.APIKey = ""
		}
	}
	for _, c := range edits.Create {
		if c.ID != "" || strings.TrimSpace(c.APIKey) == "" {
			return ErrConnection
		}
		c.ID = "responses-" + generateRandomTokenHex(16)
		rows = append(rows, c)
	}
	cfg.ThirdPartyResponses = rows
	return cfg.validateConnections()
}
