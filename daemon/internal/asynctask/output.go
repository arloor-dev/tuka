package asynctask

import (
	"bytes"
	"errors"
	"io"
	"regexp"
	"slices"
	"strings"
	"sync"
	"unicode"
	"unicode/utf8"
)

type Subscription struct {
	Matches []string `json:"output_matches" jsonschema:"One to eight literal strings. Notify once per string on either stdout or stderr."`
}

func (s *Subscription) Validate() error {
	if s == nil {
		return nil
	}
	seen := map[string]bool{}
	if len(s.Matches) == 0 || len(s.Matches) > 8 {
		return errors.New("expected 1..8 output matches")
	}
	for _, p := range s.Matches {
		if len(p) == 0 || len(p) > 128 || !utf8.ValidString(p) || seen[p] {
			return errors.New("output matches must be distinct nonempty UTF-8 literals of at most 128 bytes")
		}
		seen[p] = true
	}
	return nil
}

type Hit struct {
	Rule    int    `json:"rule"`
	Stream  string `json:"stream"`
	Offset  int64  `json:"offset"`
	Preview string `json:"preview,omitempty"`
}

// Don't copy credential-looking lines into the model transcript. This is a
// best-effort filter for previews, not a replacement for shell access control.
var sensitiveLine = regexp.MustCompile(`(?i)authorization|bearer\s|cookie|token|secret|passw(or)?d|api[_-]?key|private key|://[^/\s]+@|[A-Za-z0-9_+/=-]{32,}`)

func matchPreview(block []byte, start, size int) string {
	left := block[max(0, start-128):start]
	left = left[bytes.LastIndexByte(left, '\n')+1:]
	right := block[start+size : min(len(block), start+size+64)]
	if i := bytes.IndexByte(right, '\n'); i >= 0 {
		right = right[:i]
	}
	if sensitiveLine.Match(block[start-len(left) : start+size+len(right)]) {
		return "[redacted]"
	}
	raw := block[start-min(48, len(left)) : start+size+min(48, len(right))]
	if !utf8.Valid(raw) {
		raw = bytes.ToValidUTF8(raw, []byte(" "))
	}
	return strings.TrimSpace(strings.Map(func(r rune) rune {
		if !unicode.IsPrint(r) {
			return ' '
		}
		return r
	}, string(raw)))
}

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
			return '�'
		}
		return r
	}, string(data[:n]))}, nil
}

// Capture never waits for the database, UI or model. Rules share a first-hit
// bitmap but not stream overlap. A hit remains available even after eviction.
type Capture struct {
	evidence
	mu             sync.Mutex
	streams        [2]Buffer
	patterns       []string
	overlap        [2][]byte
	hits           []Hit
	dirty, started bool
	step           int
	action         string
	signal         chan struct{}
	limit          int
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
	b := &c.streams[i]
	if len(c.patterns) > 0 {
		block := append(c.overlap[i], p...)
		prefix := len(c.overlap[i])
		keep := 0
		for j, pat := range c.patterns {
			if pat == "" {
				continue
			}
			begin := max(0, prefix-len(pat)+1)
			if k := bytes.Index(block[begin:], []byte(pat)); k >= 0 {
				k += begin
				name := "stdout"
				if i == 1 {
					name = "stderr"
				}
				c.hits = append(c.hits, Hit{j, name, b.Total - int64(prefix) + int64(k), matchPreview(block, k, len(pat))})
				c.patterns[j] = ""
				select {
				case c.signal <- struct{}{}:
				default:
				}
			} else {
				keep = max(keep, 128+len(pat)-1)
			}
		}
		if keep == 0 {
			c.patterns = nil
			c.overlap = [2][]byte{}
		} else {
			c.overlap[i] = append(c.overlap[i][:0], block[max(0, len(block)-keep):]...)
		}
	}
	capBytes := c.limit
	if capBytes <= 0 {
		capBytes = 64 << 10
	}
	b.write(p, capBytes)
	c.dirty = true
	return len(p), nil
}
func (c *Capture) Progress(step int, action string) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.step = step
	c.action = clip(publicText(action, c.dir), 256)
	c.dirty = true
}
func clip(s string, n int) string { return strings.ToValidUTF8(s[:min(len(s), n)], "�") }

func (c *Capture) Started() {
	c.mu.Lock()
	c.started = true
	c.mu.Unlock()
	select {
	case c.signal <- struct{}{}:
	default:
	}
}
