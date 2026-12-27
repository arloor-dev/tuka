package sessionrun

import (
	"encoding/json"
	"os"
	"reflect"
	"testing"
)

func TestSessionRunContract(t *testing.T) {
	read := func(name string, v any) {
		t.Helper()
		raw, err := os.ReadFile("../../../testdata/session-runs/v1/" + name + ".json")
		must(t, err)
		must(t, json.Unmarshal(raw, v))
	}
	var snapshots []Snapshot
	read("cases/snapshots", &snapshots)
	var result Snapshot
	for _, s := range snapshots {
		if s.Instance == "fixture" && s.Boot == "boot" && s.Epoch >= result.Epoch && s.Revision >= result.Revision {
			result = s
		}
	}
	var want, got any
	read("expected/snapshot", &want)
	data, err := json.Marshal(result)
	must(t, err)
	must(t, json.Unmarshal(data, &got))
	if !reflect.DeepEqual(got, want) {
		t.Fatal(string(data))
	}
	var frames []struct {
		BootID, RunID      string
		Cursor, NextCursor int
	}
	read("cases/events", &frames)
	cursor := 0
	received := 0
	for _, frame := range frames {
		if frame.BootID == result.Boot && frame.RunID == "run" && frame.Cursor == cursor && frame.NextCursor > cursor {
			cursor = frame.NextCursor
			received++
		}
	}
	if cursor != 1 || received != 1 {
		t.Fatal("cursor replay or wrong run")
	}
	var cmd Command
	read("cases/resume", &cmd)
	if cmd.Action != "resume" || cmd.Epoch != result.Epoch || cmd.Revision != result.Revision {
		t.Fatal(cmd)
	}
}
