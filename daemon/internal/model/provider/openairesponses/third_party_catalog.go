package openairesponses

import (
	"cmp"
	"encoding/json"
	"slices"
	"strings"

	"github.com/arloor/tuka/daemon/internal/model"
)

// Normalize extensions per model. A single catalog can mix field formats.
type gatewayModel struct {
	ID         string   `json:"id"`
	Slug       string   `json:"slug"`
	Display    string   `json:"display_name"`
	Name       string   `json:"name"`
	Visibility string   `json:"visibility"`
	Inputs     []string `json:"input_modalities"`
	Outputs    []string `json:"output_modalities"`
	Tools      *bool    `json:"supports_tools"`
	Parameters []string `json:"supported_parameters"`
	Window     int64    `json:"context_window"`
	Length     int64    `json:"context_length"`
	MaxInput   int64    `json:"max_input_tokens"`
	Input      int64    `json:"input_token_limit"`
	Output     int64    `json:"max_output_tokens"`
	Top        struct {
		Length int64 `json:"context_length"`
		Output int64 `json:"max_completion_tokens"`
	} `json:"top_provider"`
	Architecture struct {
		Inputs  []string `json:"input_modalities"`
		Outputs []string `json:"output_modalities"`
	} `json:"architecture"`
	RequestPolicy struct {
		Levels  []json.RawMessage `json:"reasoning_efforts"`
		Default string            `json:"default_reasoning_effort"`
	} `json:"asi_request_policy"`
	Reasoning struct {
		Levels    []json.RawMessage `json:"supported_efforts"`
		Default   string            `json:"default_effort"`
		Mandatory bool              `json:"mandatory"`
		Enabled   *bool             `json:"default_enabled"`
	} `json:"reasoning"`
	Levels  []json.RawMessage `json:"supported_reasoning_levels"`
	Efforts []json.RawMessage `json:"reasoning_efforts"`
	Default string            `json:"default_reasoning_level"`
}

func (g gatewayModel) thinking() ([]model.ThinkingLevel, model.ThinkingLevel, bool) {
	// nil means absent/null. A declared empty array explicitly rules out inference.
	levels, def := g.Levels, g.Default
	if levels == nil {
		levels = g.Efforts
	}
	mandatory := g.Reasoning.Mandatory
	if g.RequestPolicy.Levels != nil {
		levels, def = g.RequestPolicy.Levels, g.RequestPolicy.Default
	} else if g.Reasoning.Levels != nil {
		levels, def = g.Reasoning.Levels, g.Reasoning.Default
		if g.Reasoning.Enabled != nil && !*g.Reasoning.Enabled {
			def = "none"
		}
	}
	if levels == nil && (slices.Contains(g.Parameters, "reasoning") || slices.Contains(g.Parameters, "reasoning_effort")) {
		return []model.ThinkingLevel{model.ThinkingLow, model.ThinkingMedium, model.ThinkingHigh}, "", true
	}
	found := map[model.ThinkingLevel]bool{}
	for _, v := range levels {
		var level string
		if json.Unmarshal(v, &level) != nil {
			var obj struct{ Effort, ID, Value, Level string }
			if json.Unmarshal(v, &obj) != nil {
				continue
			}
			level = cmp.Or(obj.Effort, obj.ID, obj.Value, obj.Level)
		}
		found[catalogLevel(level)] = true
	}
	out := []model.ThinkingLevel{}
	for _, l := range []model.ThinkingLevel{model.ThinkingOff, model.ThinkingMinimal, model.ThinkingLow, model.ThinkingMedium, model.ThinkingHigh, model.ThinkingXHigh, model.ThinkingMax} {
		if found[l] && !(mandatory && l == model.ThinkingOff) {
			out = append(out, l)
		}
	}
	hint := catalogLevel(def)
	if !slices.Contains(out, hint) {
		hint = ""
	}
	return out, hint, false
}

func thirdPartyModels(raw []byte) ([]model.ModelDescriptor, error) {
	var list struct{ Data, Models []json.RawMessage }
	if json.Unmarshal(raw, &list) != nil {
		return nil, model.ErrNoCatalogModels
	}
	if len(list.Data) == 0 {
		list.Data = list.Models
	}
	seen := map[string]bool{}
	var out []model.ModelDescriptor
	for _, item := range list.Data {
		var g gatewayModel
		if json.Unmarshal(item, &g) != nil {
			continue
		}
		id := cmp.Or(g.ID, g.Slug)
		lower := strings.ToLower(id)
		if !model.ValidResponsesModel(id) || seen[id] || g.Visibility != "" && g.Visibility != "list" && g.Visibility != "public" || strings.HasSuffix(lower, ":batch") || strings.HasPrefix(lower, "doubao-seedream-") {
			continue
		}
		inputs, outputs := g.Inputs, g.Outputs
		if inputs == nil {
			inputs = g.Architecture.Inputs
		}
		if outputs == nil {
			outputs = g.Architecture.Outputs
		}
		if outputs != nil && !slices.Contains(outputs, "text") || g.Tools != nil && !*g.Tools || len(g.Parameters) > 0 && !slices.Contains(g.Parameters, "tools") {
			continue
		}
		seen[id] = true
		images := slices.Contains(inputs, "image")
		levels, hint, inferred := g.thinking()
		limits := model.TokenLimits{Context: max(0, cmp.Or(g.Window, g.Length, g.Top.Length)), Input: max(0, cmp.Or(g.MaxInput, g.Input)), Output: max(0, cmp.Or(g.Output, g.Top.Output))}
		out = append(out, model.ModelDescriptor{
			ID: id, DisplayName: cmp.Or(g.Display, g.Name), SupportsImages: &images, TokenLimits: limits,
			DefaultThinking: model.ThinkingAuto, AdvertisedDefaultThinking: hint, InferredLevels: inferred,
			Capabilities: model.Capabilities{
				Protocol: model.ProtocolOpenAIResponses, Streaming: true, ToolCalls: true, ModelDiscovery: "remote",
				ThinkingLevels: levels, MaxContextTokens: limits.Context, MaxOutputTokens: limits.Output,
			},
		})
	}
	if len(out) == 0 {
		return nil, model.ErrNoCatalogModels
	}
	return out, nil
}
