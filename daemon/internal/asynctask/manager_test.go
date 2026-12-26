package asynctask

import (
	"bytes"
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync/atomic"
	"testing"
	"testing/synctest"
	"time"
	"unicode/utf8"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/google/uuid"
	_ "github.com/mattn/go-sqlite3"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func TestAsyncOutputCursorsAndSanitization(t *testing.T) {
	c := &Capture{}
	out := c.Writer(false)
	out.Write(bytes.Repeat([]byte{'q'}, 1<<20))
	for _, b := range []byte("已就绪") {
		out.Write([]byte{b})
	}
	b := c.streams[0]
	var cursor int64
	chunk, err := b.read(&cursor, 4096, true)
	if err != nil || !chunk.Gap || len(b.Bytes) != 64<<10 || chunk.Next-chunk.From != 4096 {
		t.Fatal("lost eviction boundary")
	}
	cursor = b.Total - 9
	chunk, err = b.read(&cursor, 4, false)
	if err != nil || chunk.Text != "已" || !utf8.ValidString(chunk.Text) || chunk.Next != cursor+3 {
		t.Fatal(chunk, err)
	}
	cursor = b.Total + 1
	if _, err = b.read(&cursor, 4, true); err == nil {
		t.Fatal("accepted future cursor")
	}

	var colored Buffer
	colored.write([]byte("\x1b[31;1merror\x1b[0m\r\nok\x00\x07\t\n"), 256)
	var zero int64
	chunk, err = colored.read(&zero, 256, true)
	if err != nil {
		t.Fatalf("colored read: %v", err)
	}
	want := "\x1b[31;1merror\x1b[0m\r\nok\uFFFD\uFFFD\t\n"
	if chunk.Text != want {
		t.Fatalf("colored chunk text = %q, want %q", chunk.Text, want)
	}
}

func TestAsyncOutputRingRecovery(t *testing.T) {
	var b Buffer
	var written string
	for _, part := range []string{"abc", "defghi", "jklm", "nopq", "rstuvwxyz", "1234567890"} {
		b.write([]byte(part), 9)
		written += part
		raw, err := json.Marshal(b)
		if err != nil {
			t.Fatal(err)
		}
		var saved Buffer
		if err := json.Unmarshal(raw, &saved); err != nil {
			t.Fatal(err)
		}
		for pos := int64(0); pos <= int64(len(written)); pos++ {
			chunk, err := saved.read(&pos, 4, true)
			from := max(int(pos), len(written)-9)
			end := min(from+4, len(written))
			if err != nil || chunk.Text != written[from:end] || chunk.Next != int64(end) || chunk.Gap != (int(pos) < from) {
				t.Fatalf("written=%q cursor=%d: %+v %v", written, pos, chunk, err)
			}
		}
	}
}

func TestAsyncLiveTailDuringRollover(t *testing.T) {
	c := &Capture{}
	writer := c.Writer(false)
	block := bytes.Repeat([]byte("a"), 64<<10)
	writer.Write(block)
	job := &task{record: record{View: View{Tool: "shell", Stdout: int64(len(block))}}, capture: c}
	done := make(chan struct{})
	go func() {
		defer close(done)
		for range 128 {
			writer.Write(block)
		}
	}()
	for range 128 {
		if text, _, truncated := job.tailText(0, 1024); len(text) != 1024 || !truncated {
			t.Fatalf("bad tail: size=%d truncated=%v", len(text), truncated)
		}
	}
	<-done
}

func TestAsyncPromotionAfterRolloverKeepsAppending(t *testing.T) {
	c := &Capture{}
	w := c.Writer(false)
	w.Write(bytes.Repeat([]byte("a"), 64<<10))
	io.WriteString(w, "FIRST")
	path, _, err := c.PromoteLogs(t.TempDir(), "test")
	if err != nil {
		t.Fatal(err)
	}
	job := &task{record: record{View: View{Tool: "shell"}, StdoutPath: path}, capture: c}
	if job.receipt("background_requested")["stdout_log_truncated"] != true {
		t.Error("receipt did not flag the missing prefix")
	}
	io.WriteString(w, "AFTER")
	if truncated := c.CloseLogs(); !truncated[0] || truncated[1] {
		t.Fatalf("truncation flags: %v", truncated)
	}
	data, err := os.ReadFile(path)
	if err != nil || len(data) != (64<<10)+5 || !bytes.HasSuffix(data, []byte("FIRSTAFTER")) {
		t.Fatalf("lost data after promotion: len=%d err=%v", len(data), err)
	}
}

func TestAsyncLogDiskBudget(t *testing.T) {
	m := New(nil, nil, nil)
	m.LogRoot = t.TempDir()
	// Simulate other active logs without allocating hundreds of MiB.
	m.diskBytes.Store(logDiskBudget - 5)
	c := &Capture{diskBytes: &m.diskBytes}
	path, stderr, err := c.PromoteLogs(m.LogRoot, "test")
	if err != nil {
		t.Fatal(err)
	}
	io.WriteString(c.Writer(false), "123456")
	io.WriteString(c.Writer(true), "stderr")
	if m.diskBytes.Load() != logDiskBudget {
		t.Fatal("active log budget not enforced")
	}
	m.diskBytes.Add(-10)
	io.WriteString(c.Writer(false), "end")
	job := &task{record: record{
		View:       View{ID: "test", Tool: "shell", Finished: time.Now().UnixMilli(), Stdout: 9},
		Background: true, StdoutPath: path, StderrPath: stderr, Saved: c.streams,
	}}
	job.closeLogs(c)
	if data, err := os.ReadFile(path); err != nil || string(data) != "12345end" || !job.StdoutLogTruncated || !job.StderrLogTruncated {
		t.Fatalf("budget rollover: data=%q err=%v", data, err)
	}
	m.tasks[job.ID] = job
	m.prune()
	row := job.modelPayload(5, 1024)
	if row["logs_expired"] != true || row["stdout_path"] != nil || row["stdout_tail"] != "56end" || job.Expired {
		t.Fatalf("disk pressure must retain the UI/model tail: %v", row)
	}
	if _, err := os.Stat(path); !errors.Is(err, os.ErrNotExist) || m.diskBytes.Load() != logDiskBudget-15 {
		t.Fatalf("disk budget not released: %v, %d", err, m.diskBytes.Load())
	}
}

func TestAsyncLogWriteFailureReleasesReservation(t *testing.T) {
	m := New(nil, nil, nil)
	c := &Capture{diskBytes: &m.diskBytes}
	if _, _, err := c.PromoteLogs(t.TempDir(), "test"); err != nil {
		t.Fatal(err)
	}
	defer c.CloseLogs()
	c.logFiles[0].Close()
	io.WriteString(c.Writer(false), "failed")
	if !c.logTruncated[0] || c.logWritten[0] != 0 || m.diskBytes.Load() != 0 {
		t.Fatal("failed write silently lost or charged")
	}
}

func TestAsyncSingleOwnerMultipleWaitersAndCancel(t *testing.T) {
	ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()
	m := New(nil, nil, nil)
	m.LogRoot = t.TempDir()
	if err := m.Recover(ctx); err != nil {
		t.Fatal(err)
	}
	defer m.Close(ctx)
	o := Owner{"app", "u", "s", "a", "", ""}
	_, run := m.Bind(ctx, o, Origin{}, true, false)
	var count atomic.Int32
	gate := make(chan struct{})
	rec := record{View: View{ID: uuid.NewString(), Tool: "shell", Status: "reserved", InvocationID: "inv", CallID: "call"}, Owner: o, Anchor: "anchor", UserEvent: "user", Background: true}
	exec := func(ctx context.Context, c *Capture) (Result, error) {
		count.Add(1)
		c.Started()
		io.WriteString(c.Writer(false), "ready\n")
		select {
		case <-gate:
			code := 0
			return Result{Exit: &code}, nil
		case <-ctx.Done():
			return Result{}, ctx.Err()
		}
	}
	receipt, err := m.start(ctx, rec, true, exec)
	if err != nil || !IsReceipt(receipt) || receipt["reason"] != "background_requested" || receipt["completed"] != false {
		t.Fatalf("receipt=%v err=%v", receipt, err)
	}
	if p, _ := receipt["stdout_path"].(string); p == "" {
		t.Fatalf("missing stdout_path in receipt: %v", receipt)
	}
	other, err := m.start(ctx, rec, true, exec)
	if err != nil || other["task_id"] != rec.ID {
		t.Fatal("bad duplicate")
	}
	rec.Fingerprint = "different"
	if _, err = m.start(ctx, rec, true, exec); err == nil {
		t.Fatal("allowed collision")
	}
	for _, foreign := range []Owner{{"x", "u", "s", "a", "", ""}, {"app", "v", "s", "a", "", ""}, {"app", "u", "child", "a", "", ""}, {"app", "u", "s", "b", "", ""}, {"app", "u", "s", "a", "branch", ""}, {"app", "u", "s", "a", "", "secret"}} {
		if _, err = m.Cancel(foreign, rec.ID); !errors.Is(err, ErrMissing) || len(m.Snapshot(foreign)) != 0 {
			t.Fatal("owner leak")
		}
		if _, err = m.Output(foreign, rec.ID, "", nil, 0); !errors.Is(err, ErrMissing) {
			t.Fatal("output leak")
		}
	}
	replies := make(chan map[string]any, 4)
	errs := make(chan error, 4)
	for range 4 {
		go func() {
			r, err := run.Wait(ctx, []string{rec.ID}, true, 4*time.Second)
			if err != nil {
				errs <- err
				return
			}
			replies <- r
		}()
	}
	close(gate)
	for range 4 {
		select {
		case err := <-errs:
			t.Fatal(err)
		case r := <-replies:
			if r["timed_out"] == true {
				t.Fatal("lost wake")
			}
			tasks := r["tasks"].([]map[string]any)
			if len(tasks) != 1 || tasks[0]["stdout"] != "ready\n" || tasks[0]["stdout_path"] != nil || tasks[0]["truncated"] != false || tasks[0]["exit_code"] != 0 {
				t.Fatalf("expected inline terminal payload: %+v", tasks)
			}
		}
	}
	if count.Load() != 1 {
		t.Fatal("executed twice")
	}
	if v, err := m.Cancel(o, rec.ID); err != nil || v.Status != "succeeded" {
		t.Fatal(v, err)
	}
}

func TestAsyncInlineSteerPreservesPartialResult(t *testing.T) {
	parent, interrupt := context.WithCancelCause(hitl.WithTurnInterruptSteer(t.Context()))
	defer interrupt(nil)
	m := New(nil, nil, nil)
	m.LogRoot = t.TempDir()
	if err := m.Recover(parent); err != nil {
		t.Fatal(err)
	}
	defer m.Close(t.Context())
	rec := record{View: View{ID: "child", CallID: "call", Tool: "browser_agent"}}
	_, err := m.start(parent, rec, false, func(ctx context.Context, c *Capture) (Result, error) {
		interrupt(hitl.ErrSteerInterrupted)
		<-ctx.Done()
		select {
		case <-c.InlineDone():
		default:
			t.Error("cancelled worker still attached")
		}
		return Result{Export: map[string]any{"partial": true, "steps": 2}}, nil
	})
	if !errors.Is(err, context.Canceled) || hitl.TurnToolResult(parent, "call")["steps"] != 2 {
		t.Fatalf("partial result lost: %v, %v", err, hitl.TurnToolResult(parent, "call"))
	}
}

func TestLongSyncStaysInline(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		m := New(nil, nil, nil)
		m.ready = true
		rec := record{View: View{ID: "long", Tool: "shell", Status: "reserved"}}
		out, err := m.start(t.Context(), rec, false, func(_ context.Context, c *Capture) (Result, error) {
			time.Sleep(31 * time.Second)
			select {
			case <-c.InlineDone():
				t.Error("sync task detached")
			default:
			}
			return Result{Export: map[string]any{"stdout": "done"}}, nil
		})
		if err != nil || out["stdout"] != "done" || len(m.tasks) != 0 {
			t.Fatalf("out=%v err=%v", out, err)
		}
	})
}

func TestAsyncExplicitBackgroundAndZeroDBForSync(t *testing.T) {
	ctx := t.Context()
	db, err := sql.Open("sqlite3", filepath.Join(t.TempDir(), "tasks.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	if err := Migrate(ctx, db); err != nil {
		t.Fatal(err)
	}
	logRoot := t.TempDir()
	m := New(db, nil, nil)
	m.LogRoot = logRoot
	if err := m.Recover(ctx); err != nil {
		t.Fatal(err)
	}
	defer m.Close(ctx)
	o := Owner{App: "tuka", User: "u", Session: "s", Agent: "main"}

	// Synchronous task: zero SQLite rows, zero log files.
	fastRec := record{View: View{ID: "fast", Tool: "shell", Status: "reserved", CallID: "c1"}, Owner: o, Anchor: "a1"}
	out, err := m.start(ctx, fastRec, false, func(_ context.Context, c *Capture) (Result, error) {
		io.WriteString(c.Writer(false), "quick")
		code := 0
		return Result{Export: map[string]any{"exit_code": 0, "stdout": "quick"}, Exit: &code}, nil
	})
	if err != nil || out["stdout"] != "quick" || len(m.Snapshot(o)) != 0 {
		t.Fatalf("fast inline failed: out=%v err=%v snap=%v", out, err, m.Snapshot(o))
	}
	var rowCount int
	if err := db.QueryRow(`SELECT COUNT(*) FROM tuka_async_tasks`).Scan(&rowCount); err != nil || rowCount != 0 {
		t.Fatalf("fast inline wrote to SQLite: rows=%d err=%v", rowCount, err)
	}
	if entries, _ := os.ReadDir(logRoot); len(entries) != 0 {
		t.Fatalf("fast inline created log files: %v", entries)
	}

	gate := make(chan struct{})
	slowRec := record{View: View{ID: "slow", Tool: "shell", Status: "reserved", CallID: "c2", InvocationID: "inv"}, Owner: o, Anchor: "a2", UserEvent: "u1"}
	receipt, err := m.start(ctx, slowRec, true, func(bg context.Context, c *Capture) (Result, error) {
		select {
		case <-c.InlineDone():
		default:
			t.Error("background worker still attached")
		}
		c.Started()
		select {
		case <-gate:
			io.WriteString(c.Writer(false), "background\n")
			code := 0
			return Result{Exit: &code}, nil
		case <-bg.Done():
			return Result{}, bg.Err()
		}
	})
	if err != nil || !IsReceipt(receipt) || receipt["reason"] != "background_requested" {
		t.Fatalf("background start failed: receipt=%v err=%v", receipt, err)
	}
	stdoutPath, _ := receipt["stdout_path"].(string)
	if stdoutPath == "" {
		t.Fatalf("missing stdout_path: %v", receipt)
	}
	close(gate)
	_, run := m.Bind(ctx, o, Origin{}, true, false)
	waited, err := run.Wait(ctx, []string{"slow"}, true, 3*time.Second)
	if err != nil || waited["timed_out"] == true {
		t.Fatalf("wait failed: %v %v", waited, err)
	}
	logBytes, err := os.ReadFile(stdoutPath)
	if err != nil || string(logBytes) != "background\n" {
		t.Fatalf("log file mismatch: %q err=%v", string(logBytes), err)
	}
	m.Close(ctx)
	restarted := New(db, nil, nil)
	restarted.LogRoot = logRoot
	if err := restarted.Recover(ctx); err != nil {
		t.Fatal(err)
	}
	if restarted.diskBytes.Load() != int64(len(logBytes)) {
		t.Fatalf("incorrect disk usage after restart: %d", restarted.diskBytes.Load())
	}
	if err := restarted.Retire(ctx, o, nil, true); err != nil {
		t.Fatal(err)
	}
	if restarted.diskBytes.Load() != 0 {
		t.Fatal("retained log quota not released")
	}
	if _, err := os.Stat(stdoutPath); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("expected log file removed on retire, err=%v", err)
	}
}

func TestAsyncNoConcurrencyQuotaLimit(t *testing.T) {
	ctx := t.Context()
	m := New(nil, nil, nil)
	m.LogRoot = t.TempDir()
	if err := m.Recover(ctx); err != nil {
		t.Fatal(err)
	}
	defer m.Close(ctx)
	o := Owner{App: "tuka", User: "u", Session: "s", Agent: "main"}
	gate := make(chan struct{})
	defer close(gate)
	for i := range 6 {
		rec := record{
			View:      View{ID: uuid.NewString(), Tool: "shell", Status: "reserved", CallID: uuid.NewString()},
			Owner:     o,
			Anchor:    "anchor",
			UserEvent: "u1",
		}
		receipt, err := m.start(ctx, rec, true, func(bg context.Context, _ *Capture) (Result, error) {
			select {
			case <-gate:
				return Result{}, nil
			case <-bg.Done():
				return Result{}, bg.Err()
			}
		})
		if err != nil || !IsReceipt(receipt) {
			t.Fatalf("task %d rejected unexpectedly: receipt=%v err=%v", i, receipt, err)
		}
	}
	if got := len(m.Snapshot(o)); got != 6 {
		t.Fatalf("expected 6 active background tasks without quota cap, got %d", got)
	}
}

func TestAsyncOutputBudgetAndLogCleanup(t *testing.T) {
	m := New(nil, nil, nil)
	logRoot := t.TempDir()
	m.LogRoot = logRoot
	now := time.Now().UnixMilli()
	buf := make([]byte, 64<<10)
	var oldestLog string
	for i := range userOutputBudget/len(buf) + 1 {
		id := uuid.NewString()
		lp := filepath.Join(logRoot, "s", id+".stdout.log")
		if i == userOutputBudget/len(buf) {
			_ = os.MkdirAll(filepath.Dir(lp), 0o700)
			_ = os.WriteFile(lp, []byte("log"), 0o600)
			oldestLog = lp
		}
		m.tasks[id] = &task{record: record{
			View:       View{ID: id, Finished: now - int64(i)},
			Owner:      Owner{User: "one"},
			Background: true,
			Notices:    []Notice{{Ack: true}},
			Saved:      [2]Buffer{{Bytes: buf}},
			StdoutPath: lp,
		}}
	}
	for _, task := range m.tasks {
		if task.Finished == now-userOutputBudget/int64(len(buf)) {
			task.Notices[0] = Notice{Delivery: "appended"}
		}
	}
	m.prune()
	expired := 0
	for _, task := range m.tasks {
		if task.Expired {
			expired++
			if !task.Notices[0].Ack || len(task.Saved[0].Bytes) > 0 || task.StdoutPath != "" {
				t.Fatal("unread detail evicted or bytes/log retained")
			}
		}
	}
	if expired != 1 {
		t.Fatal(expired)
	}
	// The unread task was protected from eviction, so its log should still exist.
	if _, err := os.Stat(oldestLog); err != nil {
		t.Fatalf("protected unread log was removed: %v", err)
	}
}

func TestAsyncSubagentDeliveryIgnoresShellBudget(t *testing.T) {
	job := &task{record: record{
		View:   View{ID: uuid.NewString(), SessionID: strings.Repeat("s", 160), Tool: "computer_agent", Status: "succeeded", Finished: 1},
		Export: map[string]any{"summary": "done"},
	}}
	dir := filepath.Join(t.TempDir(), strings.Repeat("x", 220))
	for range 32 {
		job.Shots = append(job.Shots, shot{Path: filepath.Join(dir, uuid.NewString(), "screenshots", "shot-1.png")})
	}
	job.notice("terminal")
	// The references alone exceed 8000 bytes, even without a summary.
	shellRows := []map[string]any{{"stdout_tail": strings.Repeat("x", 7900)}}
	for _, limit := range []int{8, 2} {
		row := fitBatchRow(shellRows, job, job.Notices, limit, false)
		result, _ := row["result"].(map[string]any)
		shots, _ := result["screenshot_details"].([]any)
		if row["notices"] == nil || result["summary"] != "done" || len(shots) != len(job.Shots) {
			t.Fatalf("limit=%d: lost terminal data, got %d screenshots", limit, len(shots))
		}
	}
}

func TestAsyncSubagentWaitPayloadIncludesResultAndShots(t *testing.T) {
	ctx := t.Context()
	m := New(nil, nil, nil)
	if err := m.Recover(ctx); err != nil {
		t.Fatal(err)
	}
	defer m.Close(ctx)
	o := Owner{App: "tuka", User: "u", Session: "s", Agent: "main"}
	rec := record{View: View{ID: "sub-1", SessionID: "s", Tool: "browser_agent", Status: "reserved", CallID: "c1"}, Owner: o, Anchor: "a1", UserEvent: "u1"}
	runDir := filepath.Join(t.TempDir(), "Application Support", "browser-runs", "session", "run")
	shotDir := filepath.Join(runDir, "screenshots")
	shotPath := filepath.Join(shotDir, "shot-20.png")
	summary := "done browsing " + shotPath + " " + filepath.Join(runDir, "events.jsonl")
	if _, err := m.start(ctx, rec, true, func(_ context.Context, c *Capture) (Result, error) {
		c.BindJournal(shotDir)
		c.Progress(2, "clicking")
		c.Screenshot("s", "inv", "c1", 2, "snap", shotPath)
		c.Usage("s", "inv", "c1", contracts.SubagentUsage{TotalTokens: 42})
		return Result{
			Status:  "succeeded",
			Summary: summary,
			Public:  map[string]any{"summary": summary, "steps": 2},
			Export: map[string]any{"screenshot_details": []any{
				map[string]any{"path": filepath.Join(runDir, "other.png")},
				map[string]any{"path": shotPath, "step": 2},
			}},
		}, nil
	}); err != nil {
		t.Fatal(err)
	}
	_, run := m.Bind(ctx, o, Origin{}, true, false)
	waited, err := run.Wait(ctx, []string{"sub-1"}, true, 2*time.Second)
	if err != nil || waited["timed_out"] == true {
		t.Fatalf("wait: %v %v", waited, err)
	}
	rows := waited["tasks"].([]map[string]any)
	res, _ := rows[0]["result"].(map[string]any)
	details, _ := res["screenshot_details"].([]any)
	wantSummary := "done browsing " + shotPath + " " + filepath.Join("[subagent]", "events.jsonl")
	if res["summary"] != wantSummary || res["screenshots"] != nil || res["usage"] != nil || res["steps"] != nil ||
		len(details) != 1 || details[0].(map[string]any)["path"] != shotPath {
		t.Fatalf("unexpected subagent wait result: %+v", rows[0])
	}
	// Stored receipt/notice wiring sanity check
	e := session.NewEvent(ctx, "inv")
	e.Author = o.Agent
	e.Content = &genai.Content{Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{ID: "c2", Name: "await_task", Response: waited}}}}
	m.mu.Lock()
	m.stored(o, e)
	delivered := m.tasks["sub-1"].Notices[0].Delivery
	m.mu.Unlock()
	if delivered != e.ID {
		t.Fatalf("await_task did not mark notice delivered: %q", delivered)
	}
}

func TestAsyncSubagentKeepsAllScreenshots(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "screenshots")
	c := &Capture{}
	c.BindJournal(dir)
	var paths []string
	var details []any
	for i := 1; i <= 64; i++ {
		path := filepath.Join(dir, fmt.Sprintf("shot-%d.png", i))
		c.Screenshot("", "", "", i, "shot", path)
		paths = append(paths, path)
		details = append(details, map[string]any{"path": path, "step": i})
	}
	c.Screenshot("", "", "", 1, "shot", paths[0])
	slices.Reverse(details)
	job := &task{record: record{Shots: c.shots, UIResult: map[string]any{
		"screenshots": paths, "selected_screenshots": []any{paths[0], filepath.Join(dir, "shot-foreign.png")},
		"screenshot_details": details,
	}}}
	result := job.subagentResult()
	got, _ := result["screenshots"].([]string)
	records, _ := result["screenshot_details"].([]any)
	if !slices.Equal(got, paths) || len(records) != len(paths) || !slices.Equal(SelectedScreenshots(result), paths[:1]) {
		t.Fatalf("lost or reordered evidence: %v", result)
	}
	for i, record := range records {
		if record.(map[string]any)["path"] != paths[i] {
			t.Fatalf("mismatched screenshot at %d: %v", i, record)
		}
	}
}

func TestAsyncShellModelLogVisibility(t *testing.T) {
	m := New(nil, nil, nil)
	job := &task{record: record{View: View{ID: "id", Tool: "shell", Status: "failed", Finished: 1}, Background: true, StdoutPath: "out.log", StderrPath: "err.log", StdoutLogTruncated: true}}
	m.tasks[job.ID] = job
	run := &Run{M: m}
	for _, tc := range []struct{ out, err int }{{0, 0}, {8192, 8192}, {8193, 10}, {0, 8193}, {9000, 9000}} {
		job.Stdout, job.Stderr = int64(tc.out), int64(tc.err)
		job.Saved = [2]Buffer{}
		job.Saved[0].write(bytes.Repeat([]byte("o"), tc.out), 64<<10)
		job.Saved[1].write(bytes.Repeat([]byte("e"), tc.err), 64<<10)
		result, err := run.Wait(t.Context(), []string{job.ID}, true, time.Second)
		if err != nil {
			t.Fatal(err)
		}
		row := result["tasks"].([]map[string]any)[0]
		if row["truncated"] != (tc.out > 8192 || tc.err > 8192) {
			t.Fatalf("wrong truncation for %+v", tc)
		}
		for name, n := range map[string]int{"stdout": tc.out, "stderr": tc.err} {
			if n <= 8192 {
				if text, ok := row[name].(string); !ok || len(text) != n || row[name+"_tail"] != nil || row[name+"_path"] != nil || row[name+"_log_truncated"] != nil {
					t.Fatalf("%s: expected complete stream for %+v", name, tc)
				}
			} else if tail, ok := row[name+"_tail"].(string); !ok || len(tail) != 8192 || row[name] != nil || row[name+"_path"] == nil || row[name+"_truncated"] != true {
				t.Fatalf("%s: missing truncation fallback for %+v", name, tc)
			}
		}
	}
	job.Saved = [2]Buffer{{Bytes: []byte("done"), Total: 4}}
	job.Stdout, job.Stderr = 4, 0
	full := fitBatchRow(nil, job, nil, 8, false)
	if full["stdout"] != "done" || full["stderr"] != "" || full["stdout_path"] != nil || full["stderr_path"] != nil {
		t.Fatalf("full injection: %v", full)
	}
	reduced := fitBatchRow(nil, job, nil, 2, false)
	if reduced["stdout_truncated"] != true || reduced["stdout_path"] != "out.log" || reduced["stdout_log_truncated"] != true || reduced["stderr_path"] != nil {
		t.Fatalf("zero preview: %v", reduced)
	}
	job.Finished, job.Status = 0, "running"
	live := job.modelPayload(1024, 1024)
	if live["stdout_tail"] != "done" || live["stdout_path"] != nil || live["stderr_path"] != nil || live["stdout"] != nil {
		t.Fatalf("live wait: %v", live)
	}
	for _, restore := range []bool{false, true} {
		row := fitBatchRow(nil, job, nil, 8, restore)
		if (row["stdout_path"] != nil) != restore || (row["stderr_path"] != nil) != restore || row["stdout_tail"] != nil {
			t.Fatalf("restore=%v: %v", restore, row)
		}
	}
}

func TestSubagentToolResultPreservesLegacyExportAndShots(t *testing.T) {
	m := New(nil, nil, nil)
	o := Owner{App: "tuka", User: "owner", Session: "sess-legacy", Agent: "main"}
	longSummary := strings.Repeat("测速结果详情", 200) // > 512 bytes
	shots := make([]shot, 0, 7)
	for i := range 7 {
		shots = append(shots, shot{
			ID:   uuid.NewString() + ".png",
			Path: filepath.Join("/tmp/browser-runs/u/r/screenshots", "shot-"+string(rune('1'+i))+".png"),
		})
	}
	m.tasks["legacy-1"] = &task{
		record: record{
			Owner:      o,
			Background: true,
			Shots:      shots,
			View: View{
				ID:        "legacy-1",
				SessionID: "sess-legacy",
				Tool:      "browser_agent",
				Status:    "succeeded",
				Step:      31,
				Summary:   clip(longSummary, 512),
				Finished:  time.Now().UnixMilli(),
				Usage:     &contracts.SubagentUsage{InputTokens: 100, OutputTokens: 20, TotalTokens: 120},
			},
			Export: map[string]any{
				"summary":             longSummary,
				"steps":               31,
				"partial":             false,
				"subagent_session_id": "sub-legacy",
			},
		},
	}
	res, ok := m.SubagentToolResult(o, "legacy-1")
	if !ok {
		t.Fatal("expected legacy subagent task projection")
	}
	if res["summary"] != longSummary {
		t.Fatalf("legacy summary truncated: got len=%d want len=%d", len(res["summary"].(string)), len(longSummary))
	}
	gotShots, _ := res["screenshots"].([]string)
	if len(gotShots) != 7 {
		t.Fatalf("expected 7 legacy screenshots, got %d (%v)", len(gotShots), res["screenshots"])
	}
	for i, ref := range gotShots {
		if ref != shots[i].Path {
			t.Fatalf("unexpected screenshot ref: %q", ref)
		}
	}
	if res["completed"] != true || res["status"] != "succeeded" {
		t.Fatalf("unexpected legacy terminal fields: %+v", res)
	}
}

func TestSubagentModelCompletionFields(t *testing.T) {
	raw := map[string]any{
		"summary": "done", "partial": false, "stop_reason": "completed",
		"blockers": []any{}, "changed_files": []string{},
	}
	job := &task{record: record{
		View:   View{Tool: "coding_agent", Status: "succeeded", Finished: 1, StopReason: "completed"},
		Export: raw,
	}}
	row := job.modelPayload(0, 0)
	result := row["result"].(map[string]any)
	if row["stop_reason"] != nil || len(result) != 1 || result["summary"] != "done" || len(raw) != 5 {
		t.Fatal(row, raw)
	}
	job.Status, job.StopReason = "timed_out", "timeout"
	raw["partial"], raw["stop_reason"], raw["blockers"] = true, "timeout", []any{"test unfinished"}
	row = job.modelPayload(0, 0)
	result = row["result"].(map[string]any)
	if result["partial"] != true || result["stop_reason"] != "timeout" || result["blockers"] == nil {
		t.Fatal(row)
	}
	job.Finished, job.Status, job.StopReason, job.Step, job.Action = 0, "running", "", 2, "checking"
	if progress := job.modelPayload(0, 0); progress["step"] != 2 || progress["action"] != "checking" {
		t.Fatal(progress)
	}
}

func TestCodingTaskFirstUpdateAndDelivery(t *testing.T) {
	ctx := t.Context()
	m := New(nil, nil, nil)
	if err := m.Recover(ctx); err != nil {
		t.Fatal(err)
	}
	defer m.Close(ctx)
	o := Owner{App: "a", User: "u", Session: "s", Agent: "main"}
	events := make(chan map[string]any, 8)
	m.OnSubagentTask = func(user string, p map[string]any) { events <- p }
	rec := record{View: View{ID: "task", SessionID: "s", Tool: "coding_agent", Status: "reserved", CallID: "call"}, Owner: o, Anchor: "origin", SubagentSessionID: "child"}
	gate := make(chan struct{})
	receipt, err := m.start(ctx, rec, true, func(bg context.Context, c *Capture) (Result, error) {
		select {
		case <-gate:
		case <-bg.Done():
			return Result{}, bg.Err()
		}
		out := map[string]any{"subagent_session_id": "child", "changed_files": []string{"main.go"}}
		return Result{Export: out, Public: out}, nil
	})
	if err != nil || receipt["subagent_session_id"] != "child" {
		t.Fatal(receipt, err)
	}
	first := <-events
	if first["subagentSessionId"] != "child" || first["result"].(map[string]any)["subagent_session_id"] != "child" {
		t.Fatal(first)
	}
	active, ok := m.SubagentToolResult(o, "task")
	if !ok || active["subagent_session_id"] != "child" {
		t.Fatal(active)
	}
	close(gate)
	_, run := m.Bind(ctx, o, Origin{}, true, false)
	waited, err := run.Wait(ctx, []string{"task"}, true, 2*time.Second)
	if err != nil || waited["timed_out"] == true {
		t.Fatal(waited, err)
	}
	row := waited["tasks"].([]map[string]any)[0]
	projected, _ := m.SubagentToolResult(o, "task")
	m.mu.Lock()
	injected := fitBatchRow(nil, m.tasks["task"], nil, 8, false)
	m.mu.Unlock()
	if projected["changed_files"] == nil || projected["subagent_session_id"] != "child" {
		t.Fatal(projected)
	}
	for _, result := range []map[string]any{row["result"].(map[string]any), injected["result"].(map[string]any)} {
		if result["changed_files"] == nil || result["subagent_session_id"] != nil {
			t.Fatal(result)
		}
	}
}
