package localsettings

import (
	"context"
	"encoding/json"
	"errors"
	"slices"
	"strings"

	"github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
)

const KeySubagentModels = "subagent_models"

var ErrInvalidSubagentModel = errors.New("不支持的子代理模型配置")

// SubagentModelSpec selects an independent provider, optional concrete model ID,
// and optional thinking level for one subagent role. An empty Provider inherits
// the active conversation model (or instance default for standalone tasks).
type SubagentModelSpec struct {
	Provider      string              `json:"provider,omitempty"`
	Model         string              `json:"model,omitempty"`
	ThinkingLevel model.ThinkingLevel `json:"thinkingLevel,omitempty"`
}

// Resolve applies a role override to the target worker's defaults. The API and
// runtime must agree even when the child selects a different model on the same connection.
func (spec SubagentModelSpec) Resolve(id string, thinking model.ThinkingRequest) (string, model.ThinkingRequest) {
	if spec.Provider != "deepseek" && spec.Model != "" {
		id = spec.Model
		if spec.Provider == "opencode-go" || model.IsResponsesConnection(spec.Provider) {
			thinking.Level = model.ThinkingAuto
		}
	}
	if spec.ThinkingLevel != "" {
		thinking.Level = spec.ThinkingLevel
	}
	thinking.PreserveItems = true
	return id, thinking
}

// SubagentModelsConfig configures independent model overrides for coding,
// browser, and computer subagents.
type SubagentModelsConfig struct {
	Coding   SubagentModelSpec `json:"coding,omitzero"`
	Browser  SubagentModelSpec `json:"browser,omitzero"`
	Computer SubagentModelSpec `json:"computer,omitzero"`
}

// SubagentModelUpdateRequest patches one subagent role's model override.
type SubagentModelUpdateRequest struct {
	Provider      *string              `json:"provider,omitempty"`
	Model         *string              `json:"model,omitempty"`
	ThinkingLevel *model.ThinkingLevel `json:"thinkingLevel,omitempty"`
}

// SubagentModelsUpdateRequest patches one or more subagent model overrides.
type SubagentModelsUpdateRequest struct {
	Coding   *SubagentModelUpdateRequest `json:"coding,omitempty"`
	Browser  *SubagentModelUpdateRequest `json:"browser,omitempty"`
	Computer *SubagentModelUpdateRequest `json:"computer,omitempty"`
}

// ValidSubagentProvider reports whether provider is a known built-in provider
// or third-party Responses connection ID.
func ValidSubagentProvider(provider string) bool {
	switch provider {
	case "openai", "deepseek", "opencode-go", "gemini", "grok":
		return true
	default:
		return model.IsResponsesConnection(provider)
	}
}

// NormalizeSubagentModelSpec trims, normalizes, and validates a subagent model spec.
func NormalizeSubagentModelSpec(spec SubagentModelSpec) (SubagentModelSpec, error) {
	provider := strings.ToLower(strings.TrimSpace(spec.Provider))
	if provider == "" {
		return SubagentModelSpec{}, nil
	}
	if !ValidSubagentProvider(provider) {
		return SubagentModelSpec{}, ErrInvalidSubagentModel
	}
	modelID := strings.TrimSpace(spec.Model)
	if len(modelID) > 256 || strings.ContainsAny(modelID, " \t\r\n\x00") {
		return SubagentModelSpec{}, ErrInvalidSubagentModel
	}
	if provider == "deepseek" {
		modelID = ""
	}
	if model.IsResponsesConnection(provider) && modelID != "" && !model.ValidResponsesModel(modelID) {
		return SubagentModelSpec{}, ErrInvalidSubagentModel
	}
	level := model.ThinkingLevel(strings.ToLower(strings.TrimSpace(string(spec.ThinkingLevel))))
	if level != "" {
		if err := validateSubagentThinking(provider, level); err != nil {
			return SubagentModelSpec{}, err
		}
	}
	return SubagentModelSpec{
		Provider:      provider,
		Model:         modelID,
		ThinkingLevel: level,
	}, nil
}

func validateSubagentThinking(provider string, level model.ThinkingLevel) error {
	if level == "" {
		return nil
	}
	if provider == "deepseek" {
		if !slices.Contains(openairesponses.DeepSeekProfile().ThinkingLevels, level) {
			return ErrInvalidThinking
		}
		return nil
	}
	if level == model.ThinkingAuto {
		return nil
	}
	target := provider
	switch {
	case provider == "opencode-go" || model.IsResponsesConnection(provider):
		target = "openai"
	case provider == "grok":
		target = "grok_responses"
	}
	if _, err := model.MapThinking(target, level, false); err != nil {
		return ErrInvalidThinking
	}
	return nil
}

// NormalizeSubagentModels normalizes and validates all three subagent entries.
func NormalizeSubagentModels(cfg SubagentModelsConfig) (SubagentModelsConfig, error) {
	var err error
	if cfg.Coding, err = NormalizeSubagentModelSpec(cfg.Coding); err != nil {
		return SubagentModelsConfig{}, err
	}
	if cfg.Browser, err = NormalizeSubagentModelSpec(cfg.Browser); err != nil {
		return SubagentModelsConfig{}, err
	}
	if cfg.Computer, err = NormalizeSubagentModelSpec(cfg.Computer); err != nil {
		return SubagentModelsConfig{}, err
	}
	return cfg, nil
}

func applySubagentRoleUpdate(dst *SubagentModelSpec, patch *SubagentModelUpdateRequest) (bool, error) {
	if patch == nil {
		return false, nil
	}
	next := *dst
	if patch.Provider != nil {
		nextProvider := strings.ToLower(strings.TrimSpace(*patch.Provider))
		if nextProvider != next.Provider {
			next.Provider = nextProvider
			if patch.Model == nil {
				next.Model = ""
			}
			if patch.ThinkingLevel == nil {
				next.ThinkingLevel = ""
			}
		}
	}
	if patch.Model != nil {
		nextModel := strings.TrimSpace(*patch.Model)
		if nextModel != next.Model {
			next.Model = nextModel
			if patch.ThinkingLevel == nil {
				next.ThinkingLevel = ""
			}
		}
	}
	if patch.ThinkingLevel != nil {
		next.ThinkingLevel = *patch.ThinkingLevel
	}
	normalized, err := NormalizeSubagentModelSpec(next)
	if err != nil {
		return false, err
	}
	changed := normalized != *dst
	*dst = normalized
	return changed, nil
}

func applySubagentModelsUpdate(dst *SubagentModelsConfig, patch SubagentModelsUpdateRequest) (bool, error) {
	next := *dst
	cChanged, err := applySubagentRoleUpdate(&next.Coding, patch.Coding)
	if err != nil {
		return false, err
	}
	bChanged, err := applySubagentRoleUpdate(&next.Browser, patch.Browser)
	if err != nil {
		return false, err
	}
	mChanged, err := applySubagentRoleUpdate(&next.Computer, patch.Computer)
	if err != nil {
		return false, err
	}
	*dst = next
	return cChanged || bChanged || mChanged, nil
}

func (s *Store) readSubagentModelsLocked(ctx context.Context) (*SubagentModelsConfig, error) {
	raw, err := s.getKV(ctx, KeySubagentModels)
	if err != nil {
		if errors.Is(err, ErrNotFound) {
			if s.subagentModelsMemory != nil {
				copyVal := *s.subagentModelsMemory
				return &copyVal, nil
			}
			return nil, nil
		}
		return nil, err
	}
	if strings.TrimSpace(raw) == "" {
		return nil, nil
	}
	var cfg SubagentModelsConfig
	if err := json.Unmarshal([]byte(raw), &cfg); err != nil {
		return nil, err
	}
	normalized, err := NormalizeSubagentModels(cfg)
	if err != nil {
		return nil, err
	}
	return &normalized, nil
}
