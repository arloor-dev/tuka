package asynctask

import (
	"bytes"
	"encoding/json"
	"io"
	"os"
	"strings"
	"testing"
)

func TestOutputFullAndBackwardPages(t *testing.T) {
	m := New(nil, nil, nil)
	m.LogRoot = t.TempDir()
	c := &Capture{}
	defer c.CloseLogs()
	job := &task{capture: c, record: record{View: View{ID: "task", Tool: "shell"}, Background: true}}
	m.tasks[job.ID] = job
	m.promoteLogs(job)
	w := c.Writer(false)
	text := strings.Repeat("0123456789\n", 1024)
	io.WriteString(w, text)
	out, err := m.Output(Owner{}, job.ID, "", nil, 262144)
	if err != nil || out["from"] != int64(0) || out["text"] != text {
		t.Fatal("11 KiB full output", err)
	}
	out, err = m.Output(Owner{}, job.ID, "", nil, 0)
	if err != nil || out["text"] != text[len(text)-4096:] {
		t.Fatal("legacy tail", err)
	}
	more := strings.Repeat("测试 line 0123456789\n", 15000)
	io.WriteString(w, more)
	text += more
	s, err := m.snapshotOutput(Owner{}, job.ID, "stdout")
	if err != nil {
		t.Fatal(err)
	}
	// Both the file size and the mutable ring must stay frozen for this reader.
	io.WriteString(w, strings.Repeat("z", 100000))
	for _, limit := range []int{262144, 16383} {
		end := int64(len(text))
		q := OutputQuery{AlignLine: true, Limit: limit}
		for end > 0 {
			page, err := s.page(q)
			if err != nil || page.Next != end || page.AvailableFrom != 0 || page.From >= end || page.Text != text[page.From:end] || page.From > 0 && text[page.From-1] != '\n' {
				t.Fatalf("end=%d from=%d next=%d err=%v", end, page.From, page.Next, err)
			}
			end = page.From
			q.Before = &end
		}
	}
	page, err := m.OutputPage(Owner{}, job.ID, "", OutputQuery{AlignLine: true, Limit: 65536})
	if err != nil || page["text"] != strings.Repeat("z", 65536) {
		t.Fatal("long line", err)
	}
}

func TestOutputDelayedPromotionAndMissingLog(t *testing.T) {
	m := New(nil, nil, nil)
	m.LogRoot = t.TempDir()
	c := &Capture{}
	job := &task{capture: c, record: record{View: View{ID: "task", Tool: "shell"}, Background: true}}
	m.tasks[job.ID] = job
	w := c.Writer(true)
	io.WriteString(w, strings.Repeat("x", 73))
	prefix := "\x00\x1b\t\r\n" + strings.Repeat("a", 65536-5)
	io.WriteString(w, prefix)
	m.promoteLogs(job)
	if job.LogStartOffset != [2]int64{0, 73} {
		t.Fatal(job.LogStartOffset)
	}
	io.WriteString(w, strings.Repeat("b", 80000))
	job.closeLogs(c)
	job.Saved = c.streams
	job.Finished = 1
	job.capture = nil
	data, err := json.Marshal(job.record)
	if err != nil {
		t.Fatal(err)
	}
	var saved record
	if err := json.Unmarshal(data, &saved); err != nil || saved.LogStartOffset[1] != 73 {
		t.Fatal(err)
	}
	job.record = saved
	var zero int64
	out, err := m.Output(Owner{}, job.ID, "stderr", &zero, 65536)
	if err != nil || out["availableFrom"] != int64(73) || out["from"] != int64(73) || out["gap"] != true || out["logTruncated"] != true || out["text"] != "�"+prefix[1:] {
		t.Fatal("promotion mapping", err)
	}
	for _, expired := range []bool{true, false} {
		job.LogsExpired = expired
		if !expired {
			if err := os.Remove(job.StderrPath); err != nil {
				t.Fatal(err)
			}
		}
		out, err = m.Output(Owner{}, job.ID, "stderr", &zero, 262144)
		if err != nil || out["availableFrom"] != int64(80073) || out["logsExpired"] != true || out["gap"] != true || out["text"] != strings.Repeat("b", 65536) {
			t.Fatal("ring fallback", err)
		}
	}
}

func TestOutputDiskLimitAndGap(t *testing.T) {
	c := &Capture{}
	defer c.CloseLogs()
	if _, _, err := c.PromoteLogs(t.TempDir(), "limit"); err != nil {
		t.Fatal(err)
	}
	w := c.Writer(false)
	block := bytes.Repeat([]byte("d"), rawBlock)
	for range maxLogFileBytes / rawBlock {
		w.Write(block)
	}
	io.WriteString(w, "lost")
	w.Write(bytes.Repeat([]byte("r"), rawBlock))
	job := &task{capture: c, record: record{View: View{Tool: "shell"}}}
	s, err := job.outputSnapshot("")
	if err != nil {
		t.Fatal(err)
	}
	pos := maxLogFileBytes - 7
	page, err := s.page(OutputQuery{Cursor: &pos})
	if err != nil || !page.Gap || !page.LogTruncated || page.Text != "ddddddd" || page.Next != maxLogFileBytes {
		t.Fatal(page, err)
	}
	pos = maxLogFileBytes
	page, err = s.page(OutputQuery{Cursor: &pos, Limit: 4})
	if err != nil || !page.Gap || page.From != pos+4 || page.Text != "rrrr" {
		t.Fatal(page, err)
	}
	before := page.From
	page, err = s.page(OutputQuery{Before: &before, Limit: 4})
	if err != nil || !page.Gap || page.Next != pos || page.Text != "dddd" {
		t.Fatal(page, err)
	}
}

func TestOutputResumedBudget(t *testing.T) {
	m := New(nil, nil, nil)
	m.LogRoot = t.TempDir()
	c := &Capture{diskBytes: &m.diskBytes}
	c.Limit(4)
	defer c.CloseLogs()
	job := &task{capture: c, record: record{View: View{ID: "task", Tool: "shell"}, Background: true}}
	m.tasks[job.ID] = job
	m.promoteLogs(job)
	m.diskBytes.Store(logDiskBudget - 5)
	io.WriteString(c.Writer(false), "12345lost")
	m.diskBytes.Store(5)
	io.WriteString(c.Writer(false), "abcdefghi")
	pos := int64(5)
	page, err := m.Output(Owner{}, job.ID, "", &pos, 16)
	if err != nil || page["gap"] != true || page["from"] != int64(9) || page["text"] != "abcdefghi" {
		t.Fatal(page, err)
	}
	raw, err := m.OpenOutputRaw(Owner{}, job.ID, "", false, 0)
	if err != nil {
		t.Fatal(err)
	}
	defer raw.Close()
	var got bytes.Buffer
	if err := m.StreamOutputRaw(&got, raw); err != nil || got.String() != "12345abcdefghi" || !raw.LogTruncated {
		t.Fatal(err, got.String())
	}
}

type blockWriter struct {
	bytes.Buffer
	largest int
}

func (w *blockWriter) Write(p []byte) (int, error) {
	w.largest = max(w.largest, len(p))
	return w.Buffer.Write(p)
}

func TestOutputRawBoundaries(t *testing.T) {
	m := New(nil, nil, nil)
	m.LogRoot = t.TempDir()
	c := &Capture{}
	defer c.CloseLogs()
	job := &task{capture: c, record: record{View: View{ID: "task", Tool: "shell"}, Background: true}}
	m.tasks[job.ID] = job
	m.promoteLogs(job)
	var input, want strings.Builder
	for _, pair := range [][2]string{{"\x1b[31mred\x1b[0m\n", "red\n"}, {"\x1b]8;;url\x1b\\link\x1b]8;;\a\n", "link\n"}, {"\rnew\n", "new\n"}, {"\r\n", "\n"}} {
		pad := strings.Repeat("p", rawBlock-input.Len()%rawBlock-1)
		input.WriteString(pad + pair[0])
		if pair[0] != "\rnew\n" {
			want.WriteString(pad)
		}
		want.WriteString(pair[1])
	}
	long := strings.Repeat("x", rawBlock*2)
	input.WriteString(long + "\x1b[0m\n" + long + "\rfinal")
	want.WriteString(long + "\nfinal")
	io.WriteString(c.Writer(false), input.String())
	for _, strip := range []bool{false, true} {
		raw, err := m.OpenOutputRaw(Owner{}, job.ID, "stdout", strip, 0)
		if err != nil {
			t.Fatal(err)
		}
		var got blockWriter
		err = m.StreamOutputRaw(&got, raw)
		raw.Close()
		expected := input.String()
		if strip {
			expected = want.String()
		}
		if err != nil || got.largest > rawBlock || got.String() != expected {
			t.Fatalf("strip=%v max=%d got=%d want=%d err=%v", strip, got.largest, got.Len(), len(expected), err)
		}
	}
}

func TestRawSlowReaderDoesNotBlockCapture(t *testing.T) {
	m := New(nil, nil, nil)
	m.LogRoot = t.TempDir()
	c := &Capture{}
	defer c.CloseLogs()
	job := &task{capture: c, record: record{View: View{ID: "task", Tool: "shell"}, Background: true}}
	m.tasks[job.ID] = job
	m.promoteLogs(job)
	original := strings.Repeat("a", 3*rawBlock)
	io.WriteString(c.Writer(false), original)
	raw, err := m.OpenOutputRaw(Owner{}, job.ID, "", false, 0)
	if err != nil {
		t.Fatal(err)
	}
	defer raw.Close()
	reader, writer := io.Pipe()
	defer reader.Close()
	go func() { writer.CloseWithError(m.StreamOutputRaw(writer, raw)) }()
	var first [1]byte
	if _, err := io.ReadFull(reader, first[:]); err != nil {
		t.Fatal(err)
	}
	// The first Write cannot complete until we drain the pipe.
	if !m.mu.TryLock() {
		t.Fatal("manager locked during export")
	}
	m.mu.Unlock()
	if !c.mu.TryLock() {
		t.Fatal("capture locked during export")
	}
	c.mu.Unlock()
	io.WriteString(c.Writer(false), strings.Repeat("b", rawBlock))
	if len(m.Snapshot(Owner{})) != 1 {
		t.Fatal("missing task")
	}
	rest, err := io.ReadAll(reader)
	if err != nil || string(first[:])+string(rest) != original {
		t.Fatal("snapshot changed during export", err)
	}
}
