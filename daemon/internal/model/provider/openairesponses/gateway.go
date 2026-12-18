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

// Gateways sometimes send ciphertext on item.done and only a summary on
// response.completed (or vice versa). Keep both for the same output slot.
func mergeGatewayReasoning(previous, latest json.RawMessage) json.RawMessage {
	if bytes.Equal(previous, latest) {
		return previous
	}
	var prior, current map[string]json.RawMessage
	if json.Unmarshal(previous, &prior) != nil || json.Unmarshal(latest, &current) != nil ||
		string(prior["type"]) != `"reasoning"` {
		return latest
	}
	var oldID, newID string
	_ = json.Unmarshal(prior["id"], &oldID)
	_ = json.Unmarshal(current["id"], &newID)
	if oldID != "" && newID != "" && oldID != newID {
		return latest
	}
	for key, value := range current {
		switch key {
		case "id", "encrypted_content", "summary", "content":
			switch string(value) {
			case `""`, "null", "[]":
				if _, exists := prior[key]; exists {
					continue
				}
			}
		}
		prior[key] = value
	}
	merged, _ := json.Marshal(prior)
	return merged
}

func rejectsEncryptedInclude(raw []byte) bool {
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
	if len(body.Detail) == 1 {
		d := body.Detail[0]
		return d.Type == "extra_forbidden" && len(d.Loc) == 2 && d.Loc[0] == "body" && d.Loc[1] == "include"
	}
	e := body.Error
	message := strings.ToLower(e.Message)
	switch e.Param {
	case "include", "include[0]", "include.0", "reasoning.encrypted_content":
		switch e.Code {
		case "unsupported_parameter", "unknown_parameter", "unsupported_value", "invalid_value", "invalid_enum_value":
			return true
		}
	case "":
		// Don't mistake prose such as "unsupported values include ..." for
		// rejection of this field. Only accept a named parameter or value.
		if !strings.Contains(message, "reasoning.encrypted_content") &&
			!strings.Contains(message, "'include'") && !strings.Contains(message, `"include"`) &&
			!strings.HasPrefix(message, "include ") && !strings.Contains(message, "parameter: include") {
			return false
		}
	default:
		return false
	}
	return strings.Contains(message, "unsupported") || strings.Contains(message, "not supported") ||
		strings.Contains(message, "unknown parameter") || strings.Contains(message, "unknown field") || strings.Contains(message, "unrecognized") ||
		strings.Contains(message, "not permitted") || strings.Contains(message, "not allowed")
}
