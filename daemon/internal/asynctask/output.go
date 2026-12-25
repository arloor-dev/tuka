package asynctask

import (
	"errors"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"unicode"
	"unicode/utf8"
)

const maxLogFileBytes int64 = 16 << 20
const logDiskBudget int64 = 256 << 20

type Buffer struct {
	Bytes []byte
	Total int64
	Head  int `json:",omitempty"` // Index of the oldest byte once the ring is full.
}

// Write only the incoming bytes, even when the process writes one byte at a time.
func (b *Buffer) write(p []byte, capacity int) {
	b.Total += int64(len(p))
	if len(p) >= capacity {
		b.Bytes = append(b.Bytes[:0], p[len(p)-capacity:]...)
		b.Head = 0
		return
	}
	if free := capacity - len(b.Bytes); free > 0 {
		n := min(free, len(p))
		b.Bytes = append(b.Bytes, p[:n]...)
		p = p[n:]
	}
	if len(p) != 0 {
		n := copy(b.Bytes[b.Head:], p)
		copy(b.Bytes, p[n:])
		b.Head = (b.Head + len(p)) % capacity
	}
}

// orderedBytes returns the ring buffer contents in chronological order.
func (b Buffer) orderedBytes() []byte {
	if len(b.Bytes) == 0 {
		return nil
	}
	if b.Head == 0 {
		return b.Bytes
	}
	return slices.Concat(b.Bytes[b.Head:], b.Bytes[:b.Head])
}

type Chunk struct {
	From          int64  `json:"from"`
	Next          int64  `json:"next"`
	AvailableFrom int64  `json:"availableFrom"`
	Total         int64  `json:"totalBytes"`
	Text          string `json:"text"`
	Gap           bool   `json:"gap"`
	Truncated     bool   `json:"truncated"`
}

func (b Buffer) read(cursor *int64, limit int, final bool) (Chunk, error) {
	if limit == 0 {
		limit = 4096
	}
	if limit < 4 || limit > 16384 {
		return Chunk{}, errors.New("limit must be 4..16384")
	}
	base := b.Total - int64(len(b.Bytes))
	from := max(base, b.Total-int64(limit))
	gap := false
	if cursor != nil {
		if *cursor < 0 || *cursor > b.Total {
			return Chunk{}, errors.New("invalid cursor")
		}
		from = max(base, *cursor)
		gap = from != *cursor
	}
	data := b.Bytes[from-base:]
	if b.Head != 0 && from < b.Total {
		start := (b.Head + int(from-base)) % len(b.Bytes)
		if start < b.Head {
			data = b.Bytes[start:b.Head]
		} else {
			data = slices.Concat(b.Bytes[start:], b.Bytes[:b.Head])
		}
	}
	if from > 0 {
		for len(data) > 0 && !utf8.RuneStart(data[0]) {
			data = data[1:]
			from++
			gap = true
		}
	}
	n := 0
	for n < len(data) && n < limit {
		if !final && !utf8.FullRune(data[n:]) {
			break
		}
		_, size := utf8.DecodeRune(data[n:])
		if n+size > limit {
			break
		}
		n += size
	}
	return Chunk{From: from, Next: from + int64(n), AvailableFrom: base, Total: b.Total, Gap: gap, Truncated: base > 0 || from+int64(n) < b.Total, Text: strings.Map(func(r rune) rune {
		if unicode.IsControl(r) && r != '\n' && r != '\r' && r != '\t' && r != '\x1b' {
			return '\uFFFD'
		}
		return r
	}, string(data[:n]))}, nil
}

// Capture never waits for the database, UI or model.
type Capture struct {
	evidence
	mu             sync.Mutex
	streams        [2]Buffer
	logFiles       [2]*os.File
	logPaths       [2]string
	logWritten     [2]int64
	logTruncated   [2]bool
	diskBytes      *atomic.Int64 // shared across all active and retained logs
	dirty, started bool
	step           int
	action         string
	signal         chan struct{}
	inlineDone     chan struct{}
	limit          int
}

// InlineDone closes before a background receipt is issued or the parent
// stops waiting. A synchronous-only caller has no capture and never detaches.
func (c *Capture) InlineDone() <-chan struct{} {
	if c == nil {
		return nil
	}
	return c.inlineDone
}

func (c *Capture) Limit(n int) { c.mu.Lock(); defer c.mu.Unlock(); c.limit = min(n, 64<<10) }
func (c *Capture) Writer(stderr bool) io.Writer {
	i := 0
	if stderr {
		i = 1
	}
	return streamWriter{c, i}
}

type streamWriter struct {
	c *Capture
	i int
}

func (w streamWriter) Write(p []byte) (int, error) {
	c, i := w.c, w.i
	c.mu.Lock()
	defer c.mu.Unlock()
	capBytes := c.limit
	if capBytes <= 0 {
		capBytes = 64 << 10
	}
	c.streams[i].write(p, capBytes)
	c.writeLogLocked(i, p)
	c.dirty = true
	return len(p), nil
}

func (c *Capture) writeLogLocked(i int, p []byte) {
	f := c.logFiles[i]
	if f == nil || len(p) == 0 {
		return
	}
	// A missed prefix (ring rollover) is not a reason to stop appending.
	size := min(int64(len(p)), maxLogFileBytes-c.logWritten[i])
	if c.diskBytes != nil {
		for {
			used := c.diskBytes.Load()
			allowed := min(size, max(0, logDiskBudget-used))
			if allowed == 0 || c.diskBytes.CompareAndSwap(used, used+allowed) {
				size = allowed
				break
			}
		}
	}
	if size < int64(len(p)) {
		c.logTruncated[i] = true
	}
	if size == 0 {
		return
	}
	n, err := f.Write(p[:size])
	c.logWritten[i] += int64(n)
	if err != nil || int64(n) != size {
		c.logTruncated[i] = true
		if c.diskBytes != nil {
			c.diskBytes.Add(int64(n) - size)
		}
	}
}

// PromoteLogs opens real-time log files for stdout and stderr, flushes any
// bytes already captured during the initial sync window, and enables dual-write.
func (c *Capture) PromoteLogs(dir, taskID string) (string, string, error) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.logPaths[0] != "" || c.logPaths[1] != "" {
		return c.logPaths[0], c.logPaths[1], nil
	}
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return "", "", err
	}
	names := [2]string{
		filepath.Join(dir, taskID+".stdout.log"),
		filepath.Join(dir, taskID+".stderr.log"),
	}
	for i, path := range names {
		f, err := os.OpenFile(path, os.O_CREATE|os.O_WRONLY|os.O_TRUNC, 0o600)
		if err != nil {
			for j := 0; j < i; j++ {
				if c.logFiles[j] != nil {
					_ = c.logFiles[j].Close()
					c.logFiles[j] = nil
				}
				_ = os.Remove(c.logPaths[j])
				c.logPaths[j] = ""
			}
			return "", "", err
		}
		c.logFiles[i] = f
		c.logPaths[i] = path
	}
	// Open both streams before charging any bytes to the shared budget.
	for i := range c.streams {
		if c.streams[i].Total > int64(len(c.streams[i].Bytes)) {
			c.logTruncated[i] = true
		}
		c.writeLogLocked(i, c.streams[i].orderedBytes())
	}
	return c.logPaths[0], c.logPaths[1], nil
}

func (c *Capture) CloseLogs() [2]bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	for i := range c.logFiles {
		if c.logFiles[i] != nil {
			if err := c.logFiles[i].Close(); err != nil {
				c.logTruncated[i] = true
			}
			c.logFiles[i] = nil
		}
	}
	return c.logTruncated
}

func (c *Capture) Progress(step int, action string) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.step = step
	c.action = clip(publicText(action, c.dir), 256)
	c.recordStepLocked(step, c.action, "")
	c.dirty = true
}
func clip(s string, n int) string { return strings.ToValidUTF8(s[:min(len(s), n)], "\uFFFD") }

func (c *Capture) Started() {
	c.mu.Lock()
	c.started = true
	c.mu.Unlock()
	select {
	case c.signal <- struct{}{}:
	default:
	}
}
