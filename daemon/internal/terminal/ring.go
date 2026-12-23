package terminal

import "bytes"

const (
	bufferSize = 8 << 20
	frameSize  = 64 << 10
)

// Blocks are allocated on demand. Only the reader cursor may lag: the PTY
// always has somewhere to write, even before the first HTTP attachment.
type ring struct {
	blocks          [bufferSize / frameSize][]byte
	baseSeq, endSeq uint64
	// State immediately before baseSeq. A dropped prefix may end inside
	// a UTF-8 character, an escape string, or a multi-packet Kitty transfer.
	base boundary
}

func (r *ring) append(data []byte) {
	for len(data) > 0 {
		i, off := r.endSeq/frameSize%uint64(len(r.blocks)), r.endSeq%frameSize
		if r.blocks[i] == nil {
			r.blocks[i] = make([]byte, frameSize)
		}
		dest := r.blocks[i][off:]
		n := min(len(data), len(dest))
		if r.endSeq >= bufferSize {
			r.base.consume(dest[:n])
			r.baseSeq += uint64(n)
		}
		copy(dest, data[:n])
		data = data[n:]
		r.endSeq += uint64(n)
	}
}

func (r *ring) chunk(seq uint64) []byte {
	if seq >= r.endSeq {
		return nil
	}
	b := r.blocks[seq/frameSize%uint64(len(r.blocks))][seq%frameSize:]
	return b[:min(uint64(len(b)), r.endSeq-seq)]
}

func (r *ring) after(seq uint64) Frame {
	data := r.chunk(seq)
	return Frame{Output, seq + uint64(len(data)), bytes.Clone(data)}
}

// This scanner only recognizes restart boundaries. It never decodes images
// or interprets commands. Keep bounded header state even for invalid strings.
type boundary struct {
	state  byte
	utf8   int
	more   bool
	header [256]byte
	n      int
}

func (b *boundary) safe() bool { return b.state == 0 && b.utf8 == 0 && !b.more }
func (b *boundary) consume(data []byte) {
	for _, ch := range data {
		b.advance(ch)
	}
}

func (b *boundary) advance(ch byte) {
	if ch == 0x18 || ch == 0x1a {
		*b = boundary{}
		return
	}
	if ch == 0x1b {
		b.state = 'E'
		b.utf8 = 0
		return
	}
	switch b.state {
	case 0:
		switch {
		case ch < 0x80:
			b.utf8 = 0
		case ch < 0xc0:
			b.utf8 = max(0, b.utf8-1)
		case ch < 0xe0:
			b.utf8 = 1
		case ch < 0xf0:
			b.utf8 = 2
		default:
			b.utf8 = 3
		}
	case 'E':
		switch ch {
		case '[':
			b.state = 'C'
		case ']':
			b.state = 'O'
		case 'P', 'X', '^':
			b.state = 'S'
		case '_':
			b.state = 'A'
		default:
			if ch >= 0x30 && ch <= 0x7e {
				b.state = 0
			}
		}
	case 'C':
		if ch >= 0x40 && ch <= 0x7e {
			b.state = 0
		}
	case 'O':
		if ch == 7 {
			b.state = 0
		}
	case 'A':
		b.state = 'S'
		if ch == 'G' {
			b.state = 'G'
			b.n = 0
		}
	case 'G':
		if ch == ';' {
			b.more = false
			for field := range bytes.SplitSeq(b.header[:b.n], []byte(",")) {
				if bytes.Equal(field, []byte("m=1")) {
					b.more = true
				}
			}
			b.state = 'S'
		} else if b.n < len(b.header) {
			b.header[b.n] = ch
			b.n++
		} else {
			b.more = true
			b.state = 'S'
		}
	}
}
