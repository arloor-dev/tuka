package adkbridge

import (
	"slices"

	"google.golang.org/genai"
)

const abortedToolCallMessage = "aborted: tool call has no recorded result (interrupted turn or expired confirmation)"

type pendingToolCall struct {
	id           string
	name         string
	contentIndex int
	partIndex    int
}

// normalizeToolHistory makes the final ADK request acceptable to strict
// provider protocols without changing the durable Session Event history.
//
// A response whose call was replaced by a context checkpoint is preserved by
// reintroducing a minimal historical call. A call that truly has no response
// is closed with an aborted result when the bridge is invoked directly. ADK
// v2.5 Runner request assembly normally drops those unanswered calls before
// they reach the bridge. Clean histories are returned verbatim so their
// cacheable prefix remains stable.
func normalizeToolHistory(contents []*genai.Content) []*genai.Content {
	pending := make(map[string]pendingToolCall)
	orphanCallsByContent := make(map[int][]pendingToolCall)
	callOrder := 0
	for contentIndex, content := range contents {
		if content == nil {
			continue
		}
		for partIndex, part := range content.Parts {
			if part == nil {
				continue
			}
			if call := part.FunctionCall; call != nil && call.ID != "" {
				if _, exists := pending[call.ID]; !exists {
					pending[call.ID] = pendingToolCall{
						id: call.ID, name: call.Name, contentIndex: contentIndex, partIndex: callOrder,
					}
					callOrder++
				}
			}
			if response := part.FunctionResponse; response != nil && response.ID != "" {
				if _, exists := pending[response.ID]; exists {
					delete(pending, response.ID)
					continue
				}
				orphanCallsByContent[contentIndex] = append(orphanCallsByContent[contentIndex], pendingToolCall{
					id: response.ID, name: response.Name, contentIndex: contentIndex, partIndex: partIndex,
				})
			}
		}
	}
	if len(pending) == 0 && len(orphanCallsByContent) == 0 {
		return contents
	}

	abortsByContent := make(map[int][]pendingToolCall, len(pending))
	for _, call := range pending {
		abortsByContent[call.contentIndex] = append(abortsByContent[call.contentIndex], call)
	}
	for index := range abortsByContent {
		slices.SortFunc(abortsByContent[index], func(left, right pendingToolCall) int {
			return left.partIndex - right.partIndex
		})
	}

	normalized := make([]*genai.Content, 0, len(contents)+len(orphanCallsByContent)+len(abortsByContent))
	for contentIndex, content := range contents {
		if orphans := orphanCallsByContent[contentIndex]; len(orphans) > 0 {
			parts := make([]*genai.Part, 0, len(orphans))
			for _, orphan := range orphans {
				parts = append(parts, &genai.Part{FunctionCall: &genai.FunctionCall{
					ID: orphan.id, Name: orphan.name, Args: map[string]any{},
				}})
			}
			normalized = append(normalized, &genai.Content{Role: genai.RoleModel, Parts: parts})
		}
		normalized = append(normalized, content)
		if aborts := abortsByContent[contentIndex]; len(aborts) > 0 {
			parts := make([]*genai.Part, 0, len(aborts))
			for _, abort := range aborts {
				parts = append(parts, &genai.Part{FunctionResponse: &genai.FunctionResponse{
					ID: abort.id, Name: abort.name,
					Response: map[string]any{"error": abortedToolCallMessage},
				}})
			}
			normalized = append(normalized, &genai.Content{Role: genai.RoleUser, Parts: parts})
		}
	}
	return normalized
}
