package adkbridge

import (
	"encoding/json"
	"errors"
	"math"

	"google.golang.org/adk/v2/tuka/compactionbridge/native"

	"google.golang.org/genai"
)

const abortedToolCallMessage = "aborted: tool call has no recorded result (interrupted turn or expired confirmation)"

// Rust chooses the edits. Only local ordinals and sparse positions cross
// the ABI. Keep provider parts, private signatures and files in this process.
func normalizeToolHistory(contents []*genai.Content, nativeGemini bool) ([]*genai.Content, error) {
	if len(contents) > math.MaxUint32 {
		return nil, errors.New("history exceeds position limit")
	}
	symbols := make(map[string]uint32)
	intern := func(s string) uint32 {
		if id := symbols[s]; id != 0 {
			return id
		}
		id := uint32(len(symbols) + 1)
		symbols[s] = id
		return id
	}
	var entries []native.HistoryPart
	for i, c := range contents {
		if c == nil {
			continue
		}
		if len(c.Parts) > math.MaxUint32 {
			return nil, errors.New("history exceeds part limit")
		}
		for j, part := range c.Parts {
			if part == nil {
				continue
			}
			if call := part.FunctionCall; call != nil && call.ID != "" {
				entries = append(entries, native.HistoryPart{Message: uint32(i), Part: uint32(j), Width: uint32(len(c.Parts)), ID: intern(call.ID), Name: intern(call.Name), Kind: native.HistoryCall})
			}
			if r := part.FunctionResponse; r != nil && r.ID != "" {
				kind := native.HistoryResult
				if r.Response["error"] == abortedToolCallMessage {
					kind = native.HistoryAborted
				}
				entries = append(entries, native.HistoryPart{Message: uint32(i), Part: uint32(j), Width: uint32(len(c.Parts)), ID: intern(r.ID), Name: intern(r.Name), Kind: kind})
			}
		}
	}
	dirty, err := native.AlignHistory(entries, nativeGemini)
	if err != nil {
		return nil, err
	}
	if !dirty {
		return contents, nil
	}

	type position struct{ content, part int }
	recovered := make(map[int][]*genai.Part)
	remove := make(map[position]bool)
	late := make(map[int][]*genai.Part)
	insert := make(map[int][]*genai.Part)
	for _, entry := range entries {
		if entry.Flags == 0 {
			continue
		}
		i, j := int(entry.Message), int(entry.Part)
		if entry.Flags&native.HistoryRemove != 0 {
			remove[position{i, j}] = true
		}
		if entry.Flags&native.HistoryRecover != 0 {
			r := contents[i].Parts[j].FunctionResponse
			if !nativeGemini {
				call := &genai.FunctionCall{ID: r.ID, Name: r.Name, Args: map[string]any{}}
				recovered[i] = append(recovered[i], &genai.Part{FunctionCall: call})
				continue
			}
			// The signed call cannot be reconstructed. Label the orphan and
			// keep its media in the same order as the saved receipt.
			record := *r
			record.Parts = nil
			data, err := json.Marshal(record)
			if err != nil {
				return nil, errors.New("cannot encode historical tool result")
			}
			late[i] = append(late[i], genai.NewPartFromText("[tool_result] "+string(data)))
			for _, m := range r.Parts {
				if m == nil {
					continue
				}
				if d := m.InlineData; d != nil {
					late[i] = append(late[i], genai.NewPartFromBytes(d.Data, d.MIMEType))
				}
				if d := m.FileData; d != nil {
					late[i] = append(late[i], genai.NewPartFromURI(d.FileURI, d.MIMEType))
				}
			}
		}
		if entry.Flags&native.HistoryAppend != 0 {
			call := contents[i].Parts[j].FunctionCall
			var part *genai.Part
			if entry.Source == 0 {
				part = &genai.Part{FunctionResponse: &genai.FunctionResponse{ID: call.ID, Name: call.Name, Response: map[string]any{"error": abortedToolCallMessage}}}
			} else {
				source := entries[entry.Source-1]
				part = contents[source.Message].Parts[source.Part]
				if part.FunctionResponse.Name != call.Name {
					cp, r := *part, *part.FunctionResponse
					r.Name = call.Name
					cp.FunctionResponse = &r
					part = &cp
				}
			}
			insert[i] = append(insert[i], part)
		}
	}
	out := make([]*genai.Content, 0, len(contents)+len(recovered)+len(insert))
	for i, content := range contents {
		if parts := late[i]; len(parts) > 0 {
			out = append(out, &genai.Content{Role: genai.RoleUser, Parts: parts})
		}
		if calls := recovered[i]; len(calls) > 0 {
			out = append(out, &genai.Content{Role: genai.RoleModel, Parts: calls})
		}
		if content != nil {
			var kept []*genai.Part
			for j, part := range content.Parts {
				if remove[position{i, j}] {
					if kept == nil {
						kept = make([]*genai.Part, j, len(content.Parts))
						copy(kept, content.Parts)
					}
				} else if kept != nil {
					kept = append(kept, part)
				}
			}
			if kept != nil {
				if len(kept) == 0 {
					continue
				}
				cp := *content
				cp.Parts = kept
				content = &cp
			}
		}
		out = append(out, content)
		if results := insert[i]; len(results) > 0 {
			out = append(out, &genai.Content{Role: genai.RoleUser, Parts: results})
		}
	}
	return out, nil
}
