package asynctask

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"strings"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"google.golang.org/genai"
)

// A session's first real input is immutable across model switches and summary
// checkpoints. A replacement history cannot inherit an old mailbox by ID.
func userInput(e *session.Event) bool {
	return e != nil && !e.Partial && e.Author == "user" && e.Branch == "" && e.IsolationScope == "" && e.Actions.Compaction == nil && !strings.HasPrefix(e.InvocationID, "metadata-") && e.Content != nil && len(e.Content.Parts) > 0 && e.Content.Parts[0] != nil && e.Content.Parts[0].FunctionResponse == nil
}
func lineage(s session.Session) string {
	for e := range s.Events().All() {
		if userInput(e) {
			return e.ID
		}
	}
	return ""
}
func (o Owner) marker(first string) string {
	raw, _ := json.Marshal(o)
	return fmt.Sprintf("%x", sha256.Sum256(append(raw, first...)))
}

// Updated only by the main model while holding the session run reservation.
// Rebuild the visible set only when the actual checkpoint changes.
type historyIndex struct {
	count                    int
	last, mark, input, first string
	visible                  map[string]bool
}

func (h *historyIndex) refresh(s session.Session, o Owner) {
	ev := s.Events()
	if ev.Len() < h.count || h.count > 0 && (ev.At(h.count-1) == nil || ev.At(h.count-1).ID != h.last) {
		*h = historyIndex{}
	}
	previous := h.mark
	for ; h.count < ev.Len(); h.count++ {
		e := ev.At(h.count)
		if e == nil {
			continue
		}
		h.last = e.ID
		if e.Branch != o.Branch || e.IsolationScope != o.IsolationScope {
			continue
		}
		if userInput(e) {
			h.input = e.ID
			if h.first == "" {
				h.first = e.ID
			}
		}
		if e.Actions.Compaction != nil {
			h.mark = e.ID
		}
		if h.visible != nil {
			h.visible[e.ID] = true
		}
	}
	if previous != h.mark && h.mark != "" {
		h.visible = map[string]bool{}
		for _, e := range compactionbridge.EffectiveEvents(s) {
			if e != nil && e.Branch == o.Branch && e.IsolationScope == o.IsolationScope {
				h.visible[e.ID] = true
			}
		}
	}
}

// ADK can include ancestor events in branch history. Filter only marked
// content on a request copy, without rewriting the stored event or prefix.
func VisibleContents(ctx context.Context, contents []*genai.Content) []*genai.Content {
	var out []*genai.Content
	var marker string
	for i, c := range contents {
		drop := false
		if c != nil && len(c.Parts) > 0 && c.Parts[0] != nil {
			if tag, ok := c.Parts[0].PartMetadata[metadata].(string); ok {
				if marker == "" {
					if ic, ok := ctx.(agent.InvocationContext); ok && ic.Agent() != nil && ic.Session() != nil {
						s := ic.Session()
						o := Owner{s.AppName(), s.UserID(), s.ID(), ic.Agent().Name(), ic.Branch(), ic.IsolationScope()}
						marker = o.marker(lineage(s))
					} else if r := Current(ctx); r != nil {
						marker = r.Owner.marker(r.history.first)
					}
				}
				drop = marker == "" || tag != marker
			}
		}
		if drop && out == nil {
			out = make([]*genai.Content, i, len(contents))
			copy(out, contents[:i])
		}
		if !drop && out != nil {
			out = append(out, c)
		}
	}
	if out == nil {
		return contents
	}
	return out
}
