package adkbridge

import (
	"encoding/json"

	"google.golang.org/genai"
)

const abortedToolCallMessage = "aborted: tool call has no recorded result (interrupted turn or expired confirmation)"

// normalizeToolHistory repairs synchronous exchanges on the request copy only.
// Keep a slot per call, even after receiving its result. A second result is
// a duplicate until another call explicitly reuses that ID.
func normalizeToolHistory(contents []*genai.Content, nativeGemini bool) []*genai.Content {
	type position struct{ content, part int }
	type slot struct {
		call   *genai.FunctionCall
		result *genai.Part
		at     position
	}
	latest := make(map[string]*slot)
	batches := make(map[int][]*slot)
	recovered := make(map[int][]*genai.Part)
	remove := make(map[position]bool)
	late := make(map[int][]*genai.Part)
	for i, content := range contents {
		if content == nil {
			continue
		}
		for j, part := range content.Parts {
			if part == nil {
				continue
			}
			if call := part.FunctionCall; call != nil && call.ID != "" {
				if prev := latest[call.ID]; prev != nil && prev.result == nil && prev.at.content == i {
					remove[position{i, j}] = true
					continue
				}
				s := &slot{call: call, at: position{i, j}}
				latest[call.ID] = s
				batches[i] = append(batches[i], s)
			}
			r := part.FunctionResponse
			if r == nil || r.ID == "" {
				continue
			}
			s := latest[r.ID]
			if s == nil {
				// Compaction may have removed the call before a late result arrived.
				s = &slot{call: &genai.FunctionCall{ID: r.ID, Name: r.Name, Args: map[string]any{}}}
				latest[r.ID] = s
				if nativeGemini {
					// There is no original signed Part to restore. Preserve the
					// historical result as labelled data, never an unsigned call.
					record := *r
					record.Parts = nil
					if data, err := json.Marshal(record); err == nil {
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
						remove[position{i, j}] = true
					}
				} else {
					recovered[i] = append(recovered[i], &genai.Part{FunctionCall: s.call})
				}
			}
			if s.result != nil {
				// A real result arriving after a previous interruption wins
				// over our own placeholder, but never over another real result.
				if s.result.FunctionResponse.Response["error"] != abortedToolCallMessage || r.Response["error"] == abortedToolCallMessage || remove[s.at] {
					remove[position{i, j}] = true
					continue
				}
				remove[s.at] = true
			}
			s.result, s.at = part, position{i, j}
		}
	}

	// Already adjacent and ordered results may span several events. Leave
	// these intact even when a later batch requires repair.
	insert := make(map[int][]*genai.Part)
	for i, batch := range batches {
		next := position{i + 1, 0}
		for _, s := range batch {
			if s.result == nil || s.at != next || s.result.FunctionResponse.Name != s.call.Name ||
				len(recovered[next.content]) > 0 || len(late[next.content]) > 0 {
				insert[i] = make([]*genai.Part, 0, len(batch))
				break
			}
			next.part++
			if next.part == len(contents[next.content].Parts) {
				next = position{next.content + 1, 0}
			}
		}
		if insert[i] == nil {
			continue
		}
		for _, s := range batch {
			part := s.result
			if part == nil {
				part = &genai.Part{FunctionResponse: &genai.FunctionResponse{
					ID: s.call.ID, Name: s.call.Name, Response: map[string]any{"error": abortedToolCallMessage},
				}}
			} else {
				remove[s.at] = true
				if part.FunctionResponse.Name != s.call.Name {
					cp, r := *part, *part.FunctionResponse
					r.Name = s.call.Name
					cp.FunctionResponse = &r
					part = &cp
				}
			}
			insert[i] = append(insert[i], part)
		}
	}
	if len(remove)+len(insert)+len(recovered) == 0 {
		return contents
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
	return out
}
