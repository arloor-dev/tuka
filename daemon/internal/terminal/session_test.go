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
			f := r.after(uint64(cursor))
			want := Output
			if cursor < base {
				want = Reset
			}
			if f.Type != want || f.Seq != r.endSeq || !bytes.Equal(f.Payload, all[max(base, cursor):]) {
				t.Fatalf("bad replay after %d, base %d, end %d", cursor, base, r.endSeq)
			}
		}
	}
}
