package api

import (
	"context"
	"regexp"
	"slices"
	"strings"

	"github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
	"google.golang.org/adk/v2/session"
)

// ChatModel is a model choice within the bound provider. An absent selection inherits
// session state; an explicit empty pair restores the runtime defaults.
type ChatModel struct {
	ID            string              `json:"id"`
	ThinkingLevel model.ThinkingLevel `json:"thinkingLevel"`
}

func SessionChatModel(sess session.Session) ChatModel {
	if sess == nil {
		return ChatModel{}
	}
	id, _ := sess.State().Get("chatModelId")
	level, _ := sess.State().Get("chatThinkingLevel")
	name, _ := id.(string)
	effort, _ := level.(string)
	return ChatModel{name, model.ThinkingLevel(effort)}
}

func (m ChatModel) stateDelta() map[string]any {
	return map[string]any{"chatModelId": m.ID, "chatThinkingLevel": string(m.ThinkingLevel)}
}

var geminiChatModelID = regexp.MustCompile(`^gemini-[a-zA-Z0-9._-]+$`)

func bridgeChatDefaults(llm *adkbridge.Bridge) ChatModel {
	if llm == nil {
		return ChatModel{}
	}
	id, thinking := llm.Defaults()
	return ChatModel{ID: id, ThinkingLevel: thinking.Level}
}

func (m ChatModel) valid(ctx context.Context, llm *adkbridge.Bridge) bool {
	if m == (ChatModel{}) {
		return true
	}
	if llm == nil || m.ID == "" || len(m.ID) > 256 || strings.ContainsAny(m.ID, " \t\r\n\x00") || m.ThinkingLevel == "" {
		return false
	}
	defaults := bridgeChatDefaults(llm)
	provider := llm.Backend.ID()
	if model.IsResponsesConnection(provider) {
		if !model.ValidResponsesModel(m.ID) {
			return false
		}
		provider = "openai"
	}
	switch provider {
	case "deepseek":
		return m.ID == defaults.ID && slices.Contains(openairesponses.DeepSeekProfile().ThinkingLevels, m.ThinkingLevel)
	case "gemini":
		if m.ID != defaults.ID && !geminiChatModelID.MatchString(m.ID) {
			return false
		}
		caps, err := llm.Backend.Capabilities(ctx, m.ID)
		return err == nil && (m.ThinkingLevel == model.ThinkingAuto || slices.Contains(caps.ThinkingLevels, m.ThinkingLevel))
	case "grok":
		if m.ID != defaults.ID && m.ID != "latest" && !strings.HasPrefix(strings.ToLower(m.ID), "grok-") {
			return false
		}
		provider = "grok_responses"
	case "opencode-go":
		// The turn's catalog snapshot validates model-specific effort levels.
		provider = "openai"
	case "openai":
		// Compatible endpoints may expose custom IDs and effort lists.
	default:
		return false
	}
	_, err := model.MapThinking(provider, m.ThinkingLevel, false)
	return err == nil || m.ThinkingLevel == model.ThinkingAuto
}

// Provide offline hints without contacting an upstream on every session load.
// The desktop's explicitly fetched catalog takes precedence over these hints.
func (live RuntimeSnapshot) catalogProviderName(ctx context.Context, llm *adkbridge.Bridge) string {
	provider := llm.Backend.ID()
	switch provider {
	case "openai":
		if live.OpenAIOAuthActive {
			return "openaiOAuth"
		}
	case "gemini":
		caps, _ := llm.Backend.Capabilities(ctx, bridgeChatDefaults(llm).ID)
		if caps.Protocol == model.ProtocolGeminiDeveloper {
			return "googleAiStudio"
		}
	}
	return provider
}

func (s *Server) chatModelView(ctx context.Context, live RuntimeSnapshot, llm *adkbridge.Bridge, m ChatModel) map[string]any {
	provider := llm.Backend.ID()
	if model.IsResponsesConnection(provider) {
		rt := live.Runtimes[provider]
		catalog := s.cfg.ModelCatalogs.cachedCatalog(rt)
		budget := catalog.budgetFor(rt, m.ID)
		if !budget.SupportsThinking(m.ThinkingLevel) {
			m.ThinkingLevel = model.ThinkingAuto
		}
		view := map[string]any{"id": m.ID, "thinkingLevel": m.ThinkingLevel, "thinkingLevels": budget.ThinkingLevels, "catalogProvider": provider, "supportsImages": !budget.TextOnly}
		if opt := catalog.lookup(m.ID); opt != nil {
			view["inferred"] = opt.Inferred
			view["advertisedDefaultThinking"] = opt.AdvertisedDefaultThinking
		}
		return view
	}
	var levels []model.ThinkingLevel
	switch provider {
	case "opencode-go":
		catalog := s.cfg.ModelCatalogs.cachedCatalog(live.Runtimes[provider])
		levels = catalog.openCodeLevels(m.ID)
		if levels != nil && !slices.Contains(levels, m.ThinkingLevel) {
			m.ThinkingLevel = model.ThinkingAuto
		}
	case "openai", "grok":
		levels = openairesponses.InferredLevels(provider, m.ID)
		if provider == "openai" && live.OpenAIOAuthActive {
			provider = "openaiOAuth"
		}
	default:
		caps, _ := llm.Backend.Capabilities(ctx, m.ID)
		levels = caps.ThinkingLevels
		if caps.Protocol == model.ProtocolGeminiDeveloper {
			provider = "googleAiStudio"
		}
	}
	if levels == nil {
		levels = []model.ThinkingLevel{}
	}
	return map[string]any{
		"id": m.ID, "thinkingLevel": m.ThinkingLevel, "thinkingLevels": levels, "catalogProvider": provider,
	}
}
