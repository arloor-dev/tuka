package api

import (
	"testing"
	"time"

	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func TestIsCompactionEvent(t *testing.T) {
	if isCompactionEvent(nil) {
		t.Fatal("nil event should not be a compaction event")
	}
	plain := session.NewEvent(t.Context(), "turn")
	if isCompactionEvent(plain) {
		t.Fatal("plain event should not be a compaction event")
	}
	compacted := session.NewEvent(t.Context(), "compact")
	compacted.Actions.Compaction = &session.EventCompaction{
		StartTimestamp:   time.Unix(1, 0).UTC(),
		EndTimestamp:     time.Unix(2, 0).UTC(),
		CompactedContent: genai.NewContentFromText("earlier turns", genai.RoleModel),
	}
	if !isCompactionEvent(compacted) {
		t.Fatal("event with Actions.Compaction should be skipped")
	}
}
