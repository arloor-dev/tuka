// Package turncontext preserves ADK's event order in storage while presenting
// newly generated turn context before the corresponding user input to models.
package turncontext

import (
	"maps"
	"slices"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/genai"
)

// ADK copies PartMetadata, but not event metadata, into LLMRequest. Only the
// bridge consumes these markers; they are not part of the provider payload.
const (
	inputKey  = "tuka.turn.input.v1"
	beforeKey = "tuka.turn.before_input.v1"
)

func MarkInput(ctx agent.InvocationContext, msg *genai.Content) (*genai.Content, error) {
	if msg == nil || len(msg.Parts) == 0 || msg.Parts[0] == nil || ctx.InvocationID() == "" {
		return nil, nil
	}
	for _, p := range msg.Parts {
		if p != nil && (p.FunctionResponse != nil || p.FunctionCall != nil) {
			return nil, nil
		}
	}
	input := *msg
	input.Parts = slices.Clone(msg.Parts)
	first := *msg.Parts[0]
	first.PartMetadata = maps.Clone(first.PartMetadata)
	if first.PartMetadata == nil {
		first.PartMetadata = make(map[string]any)
	}
	first.PartMetadata[inputKey] = ctx.InvocationID()
	input.Parts[0] = &first
	return &input, nil
}

// BeforeInput is for BeforeRun snapshots only, never mid-turn updates.
func BeforeInput(invocationID, text string) *genai.Content {
	c := genai.NewContentFromText(text, genai.RoleUser)
	c.Parts[0].PartMetadata = map[string]any{beforeKey: invocationID}
	return c
}

func marker(c *genai.Content, key string) string {
	if c == nil || c.Role != genai.RoleUser || len(c.Parts) == 0 || c.Parts[0] == nil {
		return ""
	}
	id, _ := c.Parts[0].PartMetadata[key].(string)
	return id
}

// ForModel rotates only contiguous, explicitly paired groups. Recompute the
// same order on every replay, including summary forks and restored sessions.
func ForModel(contents []*genai.Content) []*genai.Content {
	var out []*genai.Content
	for i := 0; i+1 < len(contents); i++ {
		id := marker(contents[i], inputKey)
		if id == "" || marker(contents[i+1], beforeKey) != id {
			continue
		}
		if out == nil {
			out = slices.Clone(contents)
		}
		input := contents[i]
		for i+1 < len(contents) && marker(contents[i+1], beforeKey) == id {
			snapshot := contents[i+1]
			out[i] = snapshot
			// Vision and steering can append transient parts to ADK's last
			// user content. Keep them after the input, not inside its context.
			if len(snapshot.Parts) > 1 {
				head, tail := *snapshot, *input
				head.Parts = snapshot.Parts[:1:1]
				tail.Parts = append(slices.Clip(input.Parts), snapshot.Parts[1:]...)
				out[i], input = &head, &tail
			}
			i++
		}
		out[i] = input
	}
	if out == nil {
		return contents
	}
	return out
}
