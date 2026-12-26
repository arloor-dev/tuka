package asynctask

import (
	"bufio"
	"errors"
	"io"
)

const rawBlock = 64 << 10

type RawOutput struct {
	TotalBytes, FromBytes     int64
	LogTruncated, LogsExpired bool
	source                    *outputSource
	stripAnsi                 bool
}

func (r *RawOutput) Close() error { return r.source.Close() }

// Open before sending response headers so even a missing file is reflected
// in the metadata. The caller owns the returned snapshot until Close.
func (m *Manager) OpenOutputRaw(o Owner, id, stream string, stripAnsi bool, maxBytes int64) (*RawOutput, error) {
	s, err := m.snapshotOutput(o, id, stream)
	if err != nil {
		return nil, err
	}
	if s.view.Tool != "shell" || maxBytes < 0 || maxBytes > 32<<20 {
		return nil, errors.New("invalid raw output request")
	}
	src := s.open()
	if maxBytes > 0 {
		for i := range src.spans {
			span := &src.spans[i]
			span.end = min(span.end, span.from+maxBytes)
			maxBytes -= span.end - span.from
			if maxBytes == 0 {
				src.spans = src.spans[:i+1]
				break
			}
		}
	}
	return &RawOutput{TotalBytes: s.ring.Total, FromBytes: src.spans[0].from, LogTruncated: s.truncated, LogsExpired: s.expired, source: src, stripAnsi: stripAnsi}, nil
}

func (m *Manager) StreamOutputRaw(w io.Writer, r *RawOutput) error {
	buf := make([]byte, rawBlock)
	for _, span := range r.source.spans {
		if r.stripAnsi {
			if err := r.source.writePlain(w, span, buf); err != nil {
				return err
			}
			continue
		}
		for pos := span.from; pos < span.end; {
			block := buf[:min(rawBlock, span.end-pos)]
			if err := r.source.readAt(span, block, pos); err != nil {
				return err
			}
			n, err := w.Write(block)
			if err != nil {
				return err
			}
			if n != len(block) {
				return io.ErrShortWrite
			}
			pos += int64(n)
		}
	}
	return nil
}

type ansiState byte

const (
	plain ansiState = iota
	escape
	csi
	osc
	oscEscape
)

func (s *ansiState) visible(b byte) bool {
	switch *s {
	case plain:
		if b != 0x1b {
			return true
		}
		*s = escape
	case escape:
		switch b {
		case '[':
			*s = csi
		case ']':
			*s = osc
		default:
			*s = plain
		}
	case csi:
		if b >= 0x40 && b <= 0x7e {
			*s = plain
		}
	case osc, oscEscape:
		switch {
		case b == 7 || *s == oscEscape && b == '\\':
			*s = plain
		case b == 0x1b:
			*s = oscEscape
		default:
			*s = osc
		}
	}
	return false
}

// Keep one pending line for CR overwrites. For an unusually long line,
// replay only its surviving part from the immutable snapshot at commit.
func (r *outputSource) writePlain(w io.Writer, span outputSpan, buf []byte) error {
	out := bufio.NewWriterSize(w, rawBlock)
	line := make([]byte, 0, rawBlock)
	var replay []byte
	start := span.from
	long, pendingCR := false, false
	var state ansiState
	commit := func(end int64) error {
		if !long {
			_, err := out.Write(line)
			return err
		}
		if replay == nil {
			replay = make([]byte, rawBlock)
		}
		var ansi ansiState
		for pos := start; pos < end; {
			block := replay[:min(rawBlock, end-pos)]
			if err := r.readAt(span, block, pos); err != nil {
				return err
			}
			for _, b := range block {
				if ansi.visible(b) && b != '\r' {
					if err := out.WriteByte(b); err != nil {
						return err
					}
				}
			}
			pos += int64(len(block))
		}
		return nil
	}
	for pos := span.from; pos < span.end; {
		block := buf[:min(rawBlock, span.end-pos)]
		if err := r.readAt(span, block, pos); err != nil {
			return err
		}
		for i, b := range block {
			if !state.visible(b) {
				continue
			}
			at := pos + int64(i)
			if b == '\r' {
				pendingCR = true
				continue
			}
			if b == '\n' {
				if err := commit(at); err != nil {
					return err
				}
				if err := out.WriteByte('\n'); err != nil {
					return err
				}
				start, line, long, pendingCR = at+1, line[:0], false, false
				continue
			}
			if pendingCR {
				start, line, long, pendingCR = at, line[:0], false, false
			}
			if len(line) < rawBlock {
				line = append(line, b)
			} else {
				long = true
			}
		}
		pos += int64(len(block))
	}
	if err := commit(span.end); err != nil {
		return err
	}
	return out.Flush()
}
