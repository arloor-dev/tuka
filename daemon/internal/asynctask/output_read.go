package asynctask

import (
	"bytes"
	"errors"
	"io"
	"os"
	"slices"
	"strings"
	"unicode"
	"unicode/utf8"
)

type OutputQuery struct {
	Cursor, Before *int64
	Limit          int
	AlignLine      bool
}

type outputSnapshot struct {
	view                      View
	result                    map[string]any
	final, truncated, expired bool
	ring                      Buffer
	path                      string
	start, written            int64
	resumes                   []logResume
}

func (m *Manager) snapshotOutput(o Owner, id, stream string) (outputSnapshot, error) {
	m.lock("Output")
	defer m.mu.Unlock()
	t := m.tasks[id]
	if t == nil || t.Owner != o || !t.Background {
		return outputSnapshot{}, ErrMissing
	}
	return t.outputSnapshot(stream)
}

// Called under m.mu. Only the live ring can still be overwritten.
func (t *task) outputSnapshot(stream string) (outputSnapshot, error) {
	if t == nil {
		return outputSnapshot{}, ErrMissing
	}
	s := outputSnapshot{view: t.public(), final: !t.active(), expired: t.LogsExpired}
	if t.Expired {
		return s, ErrOutputExpired
	}
	i := 0
	if stream == "stderr" && t.Tool == "shell" {
		i = 1
	} else if stream != "" && stream != "stdout" {
		return s, errors.New("invalid stream")
	}
	if t.Tool != "shell" {
		s.result = t.subagentResult()
		return s, nil
	}
	if c := t.capture; c != nil {
		c.mu.Lock()
		defer c.mu.Unlock()
		s.ring = c.streams[i]
		s.ring.Bytes = slices.Clone(s.ring.Bytes)
		s.path, s.start, s.written = c.logPaths[i], c.logStartOffset[i], c.logWritten[i]
		s.truncated, s.resumes = c.logTruncated[i], c.logResumes[i]
	} else {
		s.ring = t.Saved[i]
		s.path = [2]string{t.StdoutPath, t.StderrPath}[i]
		s.start, s.written = t.LogStartOffset[i], t.logBytes[i]
		s.truncated, s.resumes = [2]bool{t.StdoutLogTruncated, t.StderrLogTruncated}[i], t.LogResumes[i]
	}
	return s, nil
}

func (m *Manager) OutputPage(o Owner, id, stream string, q OutputQuery) (map[string]any, error) {
	s, err := m.snapshotOutput(o, id, stream)
	if err != nil {
		return nil, err
	}
	return s.output(q)
}

func (s *outputSnapshot) output(q OutputQuery) (map[string]any, error) {
	out := map[string]any{"task": s.view}
	if s.view.Tool != "shell" {
		if q != (OutputQuery{}) {
			return nil, errors.New("stream options are only available for shell")
		}
		out["result"] = s.result
		return out, nil
	}
	c, err := s.page(q)
	if err != nil {
		return nil, err
	}
	out["from"], out["next"], out["availableFrom"], out["totalBytes"] = c.From, c.Next, c.AvailableFrom, c.Total
	out["text"], out["gap"], out["truncated"] = c.Text, c.Gap, c.Truncated
	if c.LogTruncated {
		out["logTruncated"] = true
	}
	if c.LogsExpired {
		out["logsExpired"] = true
	}
	return out, nil
}

// Each span is contiguous in stream coordinates. The last may straddle
// the disk/ring boundary. Overlapping bytes always come from the ring.
type outputSpan struct {
	from, end, fileOffset int64
}
type outputSource struct {
	file  *os.File
	ring  Buffer
	base  int64
	spans []outputSpan
}

func (s *outputSnapshot) open() *outputSource {
	r := &outputSource{ring: s.ring, base: s.ring.Total - int64(len(s.ring.Bytes))}
	if s.path != "" && !s.expired {
		f, err := os.Open(s.path)
		if err != nil {
			s.expired = true
		} else {
			r.file = f
			prev := logResume{Stream: s.start}
			for i := 0; i <= len(s.resumes); i++ {
				next := logResume{File: s.written}
				if i < len(s.resumes) {
					next = s.resumes[i]
				}
				end := min(r.base, prev.Stream+min(next.File, s.written)-prev.File)
				if end > prev.Stream {
					r.spans = append(r.spans, outputSpan{prev.Stream, end, prev.File})
				}
				if end >= r.base || next.File >= s.written {
					break
				}
				prev = next
			}
		}
	}
	if n := len(r.spans); n > 0 && r.spans[n-1].end == r.base {
		r.spans[n-1].end = s.ring.Total
	} else {
		r.spans = append(r.spans, outputSpan{from: r.base, end: s.ring.Total})
	}
	return r
}

func (r *outputSource) Close() error {
	if r.file != nil {
		return r.file.Close()
	}
	return nil
}

func (r *outputSource) readAt(span outputSpan, p []byte, from int64) error {
	if from < r.base {
		n := min(int64(len(p)), r.base-from)
		if _, err := r.file.ReadAt(p[:n], span.fileOffset+from-span.from); err != nil {
			return err
		}
		from += n
		p = p[n:]
	}
	if len(p) > 0 {
		if from < r.base || int64(len(p)) > r.ring.Total-from {
			return io.ErrUnexpectedEOF
		}
		start := (r.ring.Head + int(from-r.base)) % len(r.ring.Bytes)
		n := copy(p, r.ring.Bytes[start:])
		copy(p[n:], r.ring.Bytes[:start])
	}
	return nil
}

func (s *outputSnapshot) page(q OutputQuery) (Chunk, error) {
	limit := int64(q.Limit)
	if limit == 0 {
		limit = 4096
	}
	if limit < 4 || limit > 262144 {
		return Chunk{}, errors.New("limit must be 4..262144")
	}
	total := s.ring.Total
	if q.Cursor != nil && (q.Before != nil || *q.Cursor < 0 || *q.Cursor > total) {
		return Chunk{}, errors.New("invalid cursor")
	}
	if q.Before != nil && (*q.Before <= 0 || *q.Before > total) {
		return Chunk{}, errors.New("invalid before")
	}
	r := s.open()
	defer r.Close()
	base := r.spans[0].from
	span := r.spans[len(r.spans)-1]
	end := total
	gap := false
	if q.Cursor != nil {
		for _, v := range r.spans {
			if *q.Cursor < v.end {
				span = v
				break
			}
		}
	} else if q.Before != nil {
		if *q.Before <= base {
			return Chunk{}, errors.New("before outside retained output")
		}
		for _, v := range r.spans {
			if v.from >= *q.Before {
				break
			}
			span = v
		}
		end = min(*q.Before, span.end)
		gap = end != *q.Before
	}
	from := max(span.from, end-limit)
	if q.Cursor != nil {
		from = max(span.from, *q.Cursor)
		gap = from != *q.Cursor || span.end < total && span.end-from < limit
		end = from + min(limit, span.end-from)
	} else if span.from > base && end-span.from < limit {
		gap = true
	}
	// Peek past a forward page boundary to avoid splitting a UTF-8 rune.
	data := make([]byte, min(span.end-end, int64(utf8.UTFMax-1))+end-from)
	if err := r.readAt(span, data, from); err != nil {
		return Chunk{}, err
	}
	if q.AlignLine && from > base {
		if n := bytes.IndexByte(data[:min(4096, limit/4, end-from)], '\n') + 1; n > 0 && int64(n) < end-from {
			data = data[n:]
			from += int64(n)
		}
	}
	if from > 0 {
		for from < end && !utf8.RuneStart(data[0]) {
			data = data[1:]
			from++
			gap = true
		}
	}
	n := 0
	for int64(n) < end-from {
		if !s.final && span.end == total && !utf8.FullRune(data[n:]) {
			break
		}
		_, size := utf8.DecodeRune(data[n:])
		if int64(n+size) > end-from {
			break
		}
		n += size
	}
	next := from + int64(n)
	if q.Before != nil && (next != end || n == 0) {
		return Chunk{}, errors.New("invalid before boundary")
	}
	text := strings.Map(func(r rune) rune {
		if unicode.IsControl(r) && r != '\n' && r != '\r' && r != '\t' && r != '\x1b' {
			return '\uFFFD'
		}
		return r
	}, string(data[:n]))
	return Chunk{
		From: from, Next: next, AvailableFrom: base, Total: total,
		Text: text, Gap: gap, Truncated: base > 0 || next < total || len(r.spans) > 1,
		LogTruncated: s.truncated, LogsExpired: s.expired,
	}, nil
}
