package subagentrun

import "testing"

func TestJournalWriteFailure(t *testing.T) {
	run, err := New(t.TempDir(), "alice", "disk-error")
	if err != nil {
		t.Fatal(err)
	}
	if err := run.file.Close(); err != nil {
		t.Fatal(err)
	}
	run.Record("tool_start", map[string]any{"step": 1})
	if err := run.Close(); err == nil {
		t.Fatal("journal write failure must not be silently reported as complete")
	}
}
