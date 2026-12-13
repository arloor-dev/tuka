package browseragent

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/subagentrun"
)

func readRunLog(t *testing.T, path string) []subagentrun.Event {
	t.Helper()
	f, err := os.Open(path)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = f.Close() }()
	decoder := json.NewDecoder(f)
	var events []subagentrun.Event
	for {
		var event subagentrun.Event
		if err := decoder.Decode(&event); errors.Is(err, io.EOF) {
			break
		} else if err != nil {
			t.Fatal(err)
		}
		if event.Version != 1 || event.Sequence != len(events)+1 || event.Timestamp.IsZero() {
			t.Fatalf("invalid event envelope: %+v", event)
		}
		events = append(events, event)
	}
	return events
}

func TestRunLogScreenshotsSurviveReuseAndExplicitPaths(t *testing.T) {
	root := t.TempDir()
	first, err := subagentrun.New(root, "alice", "../../session")
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = first.Close() }()
	second, err := subagentrun.New(root, "alice", "../../session")
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = second.Close() }()
	if first.ID == second.ID || !strings.HasPrefix(first.Path, root+string(os.PathSeparator)) {
		t.Fatal("run IDs must be unique and contained in the log root")
	}
	m := NewManager(ManagerConfig{runCLICommandFn: func(_ context.Context, _ string, args []string, _ string, _ []string) (cliExecResult, error) {
		path := args[len(args)-1]
		return cliExecResult{Stdout: "saved " + path}, os.WriteFile(path, []byte(path), 0o600)
	}})
	defer m.Close(context.Background())
	sess := &ManagedSession{ABSession: "reuse", ScreenshotDir: t.TempDir()}
	var paths []string
	for _, run := range []*subagentrun.Run{first, second} {
		ctx := context.WithValue(context.Background(), subagentrun.ContextKey{}, run)
		for i, args := range [][]string{{"screenshot"}, {"screenshot", "same.png"}, {"screenshot", "same.png"}, {"screenshot", filepath.Join(root, "outside.png")}} {
			out, err := m.executeCLI(ctx, sess, "fake", SubagentCLIInput{Args: args}, i+1)
			if err != nil || out.ExitCode != 0 {
				t.Fatalf("screenshot: %+v, %v", out, err)
			}
			if filepath.Dir(out.ScreenshotPath) != run.ScreenshotDir {
				t.Fatalf("escaped run directory: %s", out.ScreenshotPath)
			}
			paths = append(paths, out.ScreenshotPath)
		}
		// Journal is readable before completion; no in-memory-only buffering.
		if got := readRunLog(t, run.Path); len(got) != 8 {
			t.Fatalf("expected 4 command start/end pairs, got %d", len(got))
		}
	}
	seen := make(map[string]bool)
	for _, path := range paths {
		if seen[path] {
			t.Fatalf("screenshot reused: %s", path)
		}
		seen[path] = true
		content, err := os.ReadFile(path)
		if err != nil || string(content) != path {
			t.Fatalf("evidence overwritten: %s: %v", path, err)
		}
	}
	if _, err := os.Stat(filepath.Join(root, "outside.png")); !errors.Is(err, os.ErrNotExist) {
		t.Fatal("explicit screenshot path was allowed outside the run")
	}
}

func TestRunLogRecordsFailuresAndBoundsSensitiveOutput(t *testing.T) {
	run, err := subagentrun.New(t.TempDir(), "alice", "failure")
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = run.Close() }()
	m := NewManager(ManagerConfig{runCLICommandFn: func(_ context.Context, _ string, _ []string, _ string, _ []string) (cliExecResult, error) {
		return cliExecResult{ExitCode: 1, TimedOut: true, Stdout: "SECRET-CANARY", Stderr: "SECRET-CANARY"}, errors.New("SECRET-CANARY")
	}})
	defer m.Close(context.Background())
	ctx := context.WithValue(context.Background(), subagentrun.ContextKey{}, run)
	_, err = m.executeCLI(ctx, &ManagedSession{ABSession: "test"}, "fake", SubagentCLIInput{Args: []string{"fill", "@e1", "SECRET-CANARY"}}, 1)
	if err == nil {
		t.Fatal("expected failed command")
	}
	events := readRunLog(t, run.Path)
	if len(events) != 2 || events[1].Data["exit_code"] != float64(1) || events[1].Data["timed_out"] != true || events[1].Data["duration_ms"] == nil {
		t.Fatalf("missing command outcome: %+v", events)
	}
	raw, _ := os.ReadFile(run.Path)
	if strings.Contains(string(raw), "SECRET-CANARY") {
		t.Fatalf("sensitive input/output leaked: %s", raw)
	}
	for _, args := range [][]string{{"eval", "SECRET-CANARY"}, {"agent-browser", "cookies", "get"}, {"keyboard", "inserttext", "SECRET-CANARY"}, {"batch", "SECRET-CANARY"}} {
		input := map[string]any{"args": args, "stdin": "SECRET-CANARY"}
		record, _ := json.Marshal(map[string]any{
			"arguments": subagentrun.ToolArguments("agent_browser", input),
			"result":    subagentrun.ToolResult("agent_browser", input, map[string]any{"stdout": "SECRET-CANARY", "error": "SECRET-CANARY", "exit_code": 1}),
		})
		if strings.Contains(string(record), "SECRET-CANARY") {
			t.Fatalf("sensitive tool data leaked: %s", record)
		}
	}
	text := subagentrun.BoundedData(strings.Repeat("界", 10000)).(string)
	if !strings.HasSuffix(text, "<truncated>") || len(text) > (16<<10)+20 {
		t.Fatalf("page text was not bounded: %d bytes", len(text))
	}
}
