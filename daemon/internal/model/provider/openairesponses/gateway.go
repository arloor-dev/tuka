package openairesponses

import (
	"bytes"
	"encoding/json"
	"maps"
	"strings"

	"github.com/openai/openai-go/v3/responses"
)

// Merge fields from added, done and completed only for the same call.
func (acc *toolAccumulator) observeSignatures(item responses.ResponseOutputItemUnion) {
	if acc.id != "" && item.CallID != "" && acc.id != item.CallID {
		if acc.ended {
			return
		}
		acc.signatures = nil
	}
	fields := gatewaySignatures(item.RawJSON())
	if acc.signatures == nil {
		acc.signatures = fields
	} else {
		maps.Copy(acc.signatures, fields)
	}
}

// Gateway signature fields are opaque. Whitelist their paths both when saving
// and when replaying, so a stored item cannot override ADK's name or arguments.
func gatewaySignatures(raw string) map[string]any {
	var fields struct {
		Signature string `json:"thought_signature"`
		Camel     string `json:"thoughtSignature"`
		Extra     struct {
			Google struct {
				Signature string `json:"thought_signature"`
			} `json:"google"`
		} `json:"extra_content"`
	}
	if json.Unmarshal([]byte(raw), &fields) != nil {
		return nil
	}
	result := make(map[string]any)
	if fields.Signature != "" {
		result["thought_signature"] = fields.Signature
	}
	if fields.Camel != "" {
		result["thoughtSignature"] = fields.Camel
	}
	if sig := fields.Extra.Google.Signature; sig != "" {
		result["extra_content"] = map[string]any{"google": map[string]string{"thought_signature": sig}}
	}
	return result
}

// Streamed and terminal copies may each contain only part of the
// reasoning or hosted tool state. Never combine different identities.
func mergeReplaySnapshots(previous, latest json.RawMessage) json.RawMessage {
	if bytes.Equal(previous, latest) {
		return previous
	}
	var prior, current map[string]json.RawMessage
	if json.Unmarshal(previous, &prior) != nil || json.Unmarshal(latest, &current) != nil ||
		!bytes.Equal(prior["type"], current["type"]) {
		return latest
	}
	for _, key := range []string{"id", "call_id", "name"} {
		var oldID, newID string
		_ = json.Unmarshal(prior[key], &oldID)
		_ = json.Unmarshal(current[key], &newID)
		if oldID != "" && newID != "" && oldID != newID {
			return latest
		}
	}
	changed := false
	for key, value := range prior {
		v, ok := current[key]
		// A completed action can contain the final query but omit sources
		// supplied on item.done. Keep the two together for the same action.
		if key == "action" && len(v) > 2 && v[0] == '{' && len(value) > 2 && value[0] == '{' {
			var earlier, later map[string]json.RawMessage
			if json.Unmarshal(value, &earlier) == nil && json.Unmarshal(v, &later) == nil &&
				bytes.Equal(earlier["type"], later["type"]) && len(earlier["sources"]) > 2 && len(later["sources"]) <= 2 {
				later["sources"] = earlier["sources"]
				current[key], _ = json.Marshal(later)
				changed = true
			}
			continue
		}
		if ok {
			switch string(v) {
			case `""`, "null", "[]", "{}":
			default:
				continue
			}
			switch key {
			case "id", "encrypted_content", "summary", "content", "results", "outputs", "action", "code", "input", "call_id", "name", "container_id":
			default:
				continue
			}
		}
		current[key] = value
		changed = true
	}
	if !changed {
		return latest
	}
	merged, _ := json.Marshal(current)
	return merged
}

// Each output item uses the first non-empty source, plaintext or summary.
// Store the displayed summary prefix per summary_index for terminal snapshots.
type gatewayThought struct {
	plain     bool
	summaries map[int64]*strings.Builder
}

func (g *gatewayThought) delta(rawType string, index int64, text string) string {
	if text == "" || (!g.plain && g.summaries == nil && strings.TrimSpace(text) == "") {
		return ""
	}
	if rawType == "response.reasoning_text.delta" {
		if g.summaries != nil {
			return ""
		}
		g.plain = true
		return text
	}
	if g.plain {
		return ""
	}
	if g.summaries == nil {
		g.summaries = make(map[int64]*strings.Builder)
	}
	part := g.summaries[index]
	prefix := ""
	if part == nil {
		if len(g.summaries) > 0 {
			prefix = "\n\n"
		}
		part = &strings.Builder{}
		g.summaries[index] = part
	}
	if rawType != "response.reasoning_summary_text.delta" {
		// Do not replace already displayed text if the final summary differs.
		suffix, ok := strings.CutPrefix(text, part.String())
		if !ok || suffix == "" {
			return ""
		}
		text = suffix
	}
	part.WriteString(text)
	return prefix + text
}

func rejectsGatewayParameter(raw []byte, parameter string) bool {
	var body struct {
		Error  struct{ Code, Param, Message string }
		Detail []struct {
			Loc  []any
			Type string
		}
	}
	if json.Unmarshal(raw, &body) != nil {
		return false
	}
	// FastAPI reports unknown top-level fields as a 422 validation error.
	if len(body.Detail) > 0 {
		for _, d := range body.Detail {
			if d.Type != "extra_forbidden" || len(d.Loc) < 2 || d.Loc[0] != "body" {
				continue
			}
			if parameter == "reasoning.summary" {
				if len(d.Loc) == 3 && d.Loc[1] == "reasoning" && d.Loc[2] == "summary" {
					return true
				}
				continue
			}
			if len(d.Loc) == 2 && d.Loc[1] == parameter {
				return true
			}
		}
		return false
	}
	e := body.Error
	message := strings.ToLower(e.Message)
	param := e.Param
	if param == "include[0]" || param == "include.0" || param == "reasoning.encrypted_content" {
		param = "include"
	}
	switch param {
	case parameter:
		switch e.Code {
		case "unsupported_parameter", "unknown_parameter", "unknown_field", "unsupported_value", "invalid_value", "invalid_enum_value":
			return true
		}
	case "":
		// Require the full parameter path. Avoid matching unrelated errors
		// such as "unsupported values include ...".
		switch parameter {
		case "reasoning.summary":
			if !strings.Contains(message, "reasoning.summary") {
				return false
			}
		case "prompt_cache_key":
			if !strings.Contains(message, "prompt_cache_key") {
				return false
			}
		case "include":
			if !strings.Contains(message, "reasoning.encrypted_content") &&
				!strings.Contains(message, "'include'") && !strings.Contains(message, `"include"`) &&
				!strings.HasPrefix(message, "include ") && !strings.Contains(message, "parameter: include") {
				return false
			}
		default:
			return false
		}
	default:
		return false
	}
	return strings.Contains(message, "unsupported") || strings.Contains(message, "not supported") ||
		strings.Contains(message, "unknown parameter") || strings.Contains(message, "unknown field") || strings.Contains(message, "unrecognized") ||
		strings.Contains(message, "not permitted") || strings.Contains(message, "not allowed")
}
