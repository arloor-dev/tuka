package terminal

import (
	"bytes"
	"testing"
)

func TestOutputRing(t *testing.T) {
	var r ring
	var all []byte
	for _, n := range []int{10, bufferSize - 10, 1, 7239, bufferSize + 41, 97} {
		b := make([]byte, n)
		for i := range b {
			b[i] = byte(i % 251)
		}
		all = append(all, b...)
		r.append(b)
		base := max(0, len(all)-bufferSize)
		if r.endSeq != uint64(len(all)) || r.baseSeq != uint64(base) {
			t.Fatal("wrong offsets")
		}
		for _, cursor := range []int{0, base, base + 1, len(all) - 1, len(all)} {
			seq := uint64(max(base, cursor))
			for seq < r.endSeq {
				f := r.after(seq)
				if f.Type != Output || len(f.Payload) > frameSize || f.Seq <= seq || !bytes.Equal(f.Payload, all[seq:f.Seq]) {
					t.Fatalf("bad replay at %d", seq)
				}
				seq = f.Seq
			}
		}
	}
}

func TestResumeSkipsPartialImage(t *testing.T) {
	for _, prefix := range []string{"\x1b_Ga=T,m=1;AA\x1b\\\x1b_Gm=0;", "\x1b]title;", "\x1bP"} {
		s := &Session{writeSlot: make(chan struct{}, 1)}
		s.output.append([]byte(prefix))
		s.output.append(append(bytes.Repeat([]byte("x"), bufferSize-7), []byte("\x1b\\READY")...))
		a, err := s.Attach(0)
		if err != nil {
			t.Fatal(err)
		}
		f, _ := a.Next()
		if f.Type != Reset || len(f.Payload) != 16 {
			t.Fatal("missing reset")
		}
		for i := 0; i <= bufferSize/frameSize+2; i++ {
			f, _ = a.Next()
			if f.Type != Reset {
				break
			}
		}
		var resumed []byte
		for f.Type == Output {
			resumed = append(resumed, f.Payload...)
			f, _ = a.Next()
		}
		if string(resumed) != "READY" {
			t.Fatalf("split escape leaked %d bytes", len(f.Payload))
		}
	}
}

func TestRestartBoundariesAcrossBlocks(t *testing.T) {
	for _, tc := range []struct{ name, prefix, suffix string }{
		{"utf8", "\xe4", "\xb8\xad"},
		{"csi", "\x1b[?200", "4h"},
		{"osc", "\x1b]0;title", "\x07"},
		{"dcs", "\x1bPpayload\x1b", "\\"},
		{"apc", "\x1b_Ga=T,m=1;AAAA\x1b\\", "\x1b_Gm=0;BB==\x1b\\"},
		{"cancel", "\x1b_Gm=1;", "\x18"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			var b boundary
			b.consume([]byte(tc.prefix))
			if b.safe() {
				t.Fatal("restart inside sequence")
			}
			for _, ch := range []byte(tc.suffix) {
				b.advance(ch)
			}
			if !b.safe() {
				t.Fatal("lost restart boundary")
			}
		})
	}
}
