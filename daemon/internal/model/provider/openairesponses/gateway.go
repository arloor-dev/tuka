package openairesponses

import (
	"bytes"
	"encoding/json"
	"maps"
	"strings"

	"github.com/arloor/tuka/daemon/internal/contracts"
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

func gatewayDowngradeNotice(dropped []string) []contracts.CompatibilityNoticeRecord {
	if len(dropped) == 0 {
		return nil
	}
	labels := make([]string, 0, len(dropped))
	for _, param := range dropped {
		switch param {
		case "reasoning.summary":
			labels = append(labels, "思考摘要 (reasoning.summary)")
		case "include":
			labels = append(labels, "加密推理回放 (include)")
		case "prompt_cache_key":
			labels = append(labels, "缓存路由键 (prompt_cache_key)")
		default:
			labels = append(labels, param)
		}
	}
	return []contracts.CompatibilityNoticeRecord{{
		Code:    contracts.CompatibilityNoticeGatewayParamsDowngraded,
		Summary: "上游网关拒绝部分可选参数，已自动降级并省略：" + strings.Join(labels, "、"),
	}}
}
