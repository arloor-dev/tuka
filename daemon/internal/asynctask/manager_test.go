package asynctask

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"slices"
	"strings"
	"sync/atomic"
	"testing"
	"time"
	"unicode/utf8"

	"github.com/google/uuid"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func TestAsyncMatchesAndCursors(t *testing.T) {
	for _, patterns := range [][]string{nil, {""}, {"a", "a"}, {strings.Repeat("x", 129)}, {"\xff"}} {
		if (&Subscription{patterns}).Validate() == nil {
			t.Fatal("accepted invalid pattern")
		}
	}
	c := &Capture{patterns: []string{"已就绪", "XY", "!"}}
	out, stderr := c.Writer(false), c.Writer(true)
	out.Write(bytes.Repeat([]byte{'q'}, 1<<20))
	io.WriteString(out, "X")
	io.WriteString(stderr, "Y")
	for _, b := range []byte("已就绪") {
		out.Write([]byte{b})
	}
	io.WriteString(stderr, "!已就绪!")
	if !slices.EqualFunc(c.hits, []Hit{{Rule: 0, Stream: "stdout", Offset: (1 << 20) + 1}, {Rule: 2, Stream: "stderr", Offset: 1}}, func(a, b Hit) bool { a.Preview = ""; return a == b }) {
		t.Fatalf("hits: %+v", c.hits)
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

func TestAsyncSingleOwnerMultipleWaitersAndCancel(t *testing.T) {
	ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()
	m := New(nil, nil, nil)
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
		select {
		case <-gate:
			io.WriteString(c.Writer(false), "ready")
		case <-ctx.Done():
		}
		<-ctx.Done()
		return Result{}, ctx.Err()
	}
	receipt, err := m.start(ctx, rec, 0, &Subscription{[]string{"ready"}}, exec)
	if err != nil || !IsReceipt(receipt) {
		t.Fatal(err)
	}
	other, err := m.start(ctx, rec, 0, nil, exec)
	if err != nil || other["task_id"] != rec.ID {
		t.Fatal("bad duplicate")
	}
	rec.Fingerprint = "different"
	if _, err = m.start(ctx, rec, 0, nil, exec); err == nil {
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
	replies := make(chan error, 8)
	for range 8 {
		go func() {
			r, err := run.Wait(ctx, []string{rec.ID}, false, 4*time.Second)
			if err == nil && r["timed_out"] == true {
				err = errors.New("lost wake")
			}
			replies <- err
		}()
	}
	close(gate)
	for range 8 {
		if err := <-replies; err != nil {
			t.Fatal(err)
		}
	}
	if count.Load() != 1 {
		t.Fatal("executed twice")
	}
	m.mu.Lock()
	task := m.tasks[rec.ID]
	task.wakeAt = time.Time{}
	m.mu.Unlock()
	if len(m.Due()) != 0 {
		t.Fatal("notification before receipt commit")
	}
	e := session.NewEvent(ctx, "inv")
	e.Author = o.Agent
	e.Content = &genai.Content{Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{ID: "call", Name: "shell", Response: receipt}}}}
	m.mu.Lock()
	m.stored(o, e, false)
	m.mu.Unlock()
	if len(m.Due()) != 1 {
		t.Fatal("lost committed match")
	}
	if _, err = m.Cancel(o, rec.ID); err != nil {
		t.Fatal(err)
	}
	if _, err = run.Wait(ctx, []string{rec.ID}, true, time.Second); err != nil {
		t.Fatal(err)
	}
	if v, err := m.Cancel(o, rec.ID); err != nil || v.Status != "cancelled" || len(m.Due()) != 0 {
		t.Fatal(v, err)
	}
}
func TestAsyncInline(t *testing.T) {
	m := New(nil, nil, nil)
	ctx := t.Context()
	_ = m.Recover(ctx)
	defer m.Close(ctx)
	o := Owner{Session: "s"}
	rec := record{View: View{ID: "id", Tool: "shell", Status: "reserved"}, Owner: o, Anchor: "a"}
	out, err := m.start(ctx, rec, time.Second, nil, func(context.Context, *Capture) (Result, error) {
		return Result{Export: map[string]any{"exit_code": 1}, Status: "failed"}, nil
	})
	if err != nil || out["exit_code"] != 1 || len(m.Snapshot(o)) != 0 || len(m.Due()) != 0 {
		t.Fatal(out, err)
	}
}

func TestAsyncMatchPreviewAndQuota(t *testing.T) {
	c := &Capture{patterns: []string{"就绪", "error"}, limit: 8}
	out := c.Writer(false)
	for _, part := range []string{"old line\n服务 ", "就", "绪 :8080\n", "password=fixture ", "error\n", strings.Repeat("x", 1024)} {
		io.WriteString(out, part)
	}
	if len(c.hits) != 2 || c.hits[0].Preview != "服务 就绪 :8080" || c.hits[1].Preview != "[redacted]" {
		t.Fatal(c.hits)
	}
	m := New(nil, nil, nil)
	now := time.Now().UnixMilli()
	buf := make([]byte, 64<<10)
	for i := range userOutputBudget/len(buf) + 1 {
		id := uuid.NewString()
		m.tasks[id] = &task{record: record{View: View{ID: id, Finished: now - int64(i)}, Owner: Owner{User: "one"}, Background: true, Notices: []Notice{{Ack: true}}, Saved: [2]Buffer{{Bytes: buf}}}}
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
			if !task.Notices[0].Ack || len(task.Saved[0].Bytes) > 0 {
				t.Fatal("unread detail evicted or bytes retained")
			}
		}
	}
	if expired != 1 {
		t.Fatal(expired)
	}
}

// A full unread backlog can evict a newly completed inline result. The
// original caller must still receive it; retrying must never re-execute it.
func TestAsyncInlineReturnWithFullOutputBudget(t *testing.T) {
	m := New(nil, nil, nil)
	ctx := t.Context()
	if err := m.Recover(ctx); err != nil {
		t.Fatal(err)
	}
	defer m.Close(ctx)
	o := Owner{User: "u", Session: "chat"}
	buf := make([]byte, 64<<10)
	for range userOutputBudget / len(buf) {
		id := uuid.NewString()
		m.tasks[id] = &task{record: record{View: View{ID: id, Finished: time.Now().UnixMilli()}, Owner: o, Background: true, Notices: []Notice{{Kind: "terminal"}}, Saved: [2]Buffer{{Bytes: buf}}}}
	}
	rec := record{View: View{ID: "inline", Tool: "shell", Status: "reserved", CallID: "one"}, Owner: o, Anchor: "anchor"}
	var calls atomic.Int32
	exec := func(context.Context, *Capture) (Result, error) {
		calls.Add(1)
		return Result{Export: map[string]any{"stdout": "original"}}, nil
	}
	out, err := m.start(ctx, rec, time.Second, nil, exec)
	if err != nil || out["stdout"] != "original" {
		t.Fatalf("original result: %v, %v", out, err)
	}
	if !m.tasks[rec.ID].Expired {
		t.Fatal("dedup payload still retained over quota")
	}
	if _, err = m.start(ctx, rec, time.Second, nil, exec); err == nil || calls.Load() != 1 {
		t.Fatalf("duplicate after eviction: calls=%d, err=%v", calls.Load(), err)
	}
}

func TestAsyncInlineDedupPreservesErrorAndClearsMatchedPatterns(t *testing.T) {
	m := New(nil, nil, nil)
	ctx := t.Context()
	if err := m.Recover(ctx); err != nil {
		t.Fatal(err)
	}
	defer m.Close(ctx)
	o := Owner{User: "u", Session: "chat"}
	rec := record{View: View{ID: "inline-err", Tool: "shell", Status: "reserved", CallID: "err-call"}, Owner: o, Anchor: "anchor"}
	boom := errors.New("inline boom")
	var calls atomic.Int32
	exec := func(context.Context, *Capture) (Result, error) {
		calls.Add(1)
		return Result{Export: map[string]any{"exit_code": 0}}, boom
	}
	if _, err := m.start(ctx, rec, time.Second, nil, exec); !errors.Is(err, boom) {
		t.Fatalf("first inline error: %v", err)
	}
	if _, err := m.start(ctx, rec, time.Second, nil, exec); !errors.Is(err, boom) || calls.Load() != 1 {
		t.Fatalf("dedup inline error: calls=%d, err=%v", calls.Load(), err)
	}

	c := &Capture{patterns: []string{"READY"}, signal: make(chan struct{}, 1)}
	if _, err := c.Writer(false).Write([]byte("READY\n")); err != nil {
		t.Fatal(err)
	}
	if c.patterns != nil || len(c.overlap[0]) != 0 || len(c.hits) != 1 {
		t.Fatalf("expected patterns and overlap cleared after final match: patterns=%v overlap=%d hits=%d", c.patterns, len(c.overlap[0]), len(c.hits))
	}
}
