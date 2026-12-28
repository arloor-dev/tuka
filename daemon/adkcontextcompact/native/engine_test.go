package native

import (
	"crypto/sha256"
	"fmt"
	"runtime"
	"slices"
	"strings"
	"sync"
	"testing"
)

func TestMalformedInputOnlyPoisonsItsOwnEngine(t *testing.T) {
	for _, id := range []string{"", "\xff"} {
		if e, err := New(id, 0); err == nil || e != nil {
			t.Fatal("accepted invalid invocation")
		}
	}
	bad, err := New("invalid", 1)
	if err != nil {
		t.Fatal(err)
	}
	defer bad.Close()
	good, err := New("independent", 1)
	if err != nil {
		t.Fatal(err)
	}
	defer good.Close()
	for _, e := range []*Engine{bad, good} {
		if _, err := e.Advance(Input{Kind: "start"}); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := bad.Advance(Input{Kind: "unknown_input"}); err == nil || bad.Preview() == nil {
		t.Fatal("malformed input left a usable handle")
	}
	if _, err := bad.Advance(Input{Kind: "cancel"}); err == nil {
		t.Fatal("advanced a poisoned engine")
	}
	if err := good.Preview(); err != nil {
		t.Fatal(err)
	}
	if a, err := good.Advance(Input{Kind: "model", Completion: &Completion{}}); err != nil || a.Write != "model" {
		t.Fatal(a, err)
	}
	if a, err := good.Committed(); err != nil || a.Kind != "finished" {
		t.Fatal(a, err)
	}
}

func TestParallelEnginesOwnTheirReceipts(t *testing.T) {
	const width = 257
	for i := range 16 {
		t.Run(fmt.Sprint(i), func(t *testing.T) {
			t.Parallel()
			e, err := New(fmt.Sprintf("invocation-%d", i), 2)
			if err != nil {
				t.Fatal(err)
			}
			defer e.Close()
			calls := make([]Call, width)
			receipts := make([]Receipt, width)
			for j := range calls {
				id := fmt.Sprintf("shared-id-%d", j)
				calls[j] = Call{ID: id, Parallel: true}
				receipts[width-1-j] = Receipt{ID: id, Outcome: "continue"}
			}
			if _, err := e.Advance(Input{Kind: "start"}); err != nil {
				t.Fatal(err)
			}
			if a, err := e.Advance(Input{Kind: "model", Completion: &Completion{Calls: calls}}); err != nil || a.Write != "model" {
				t.Fatal(a, err)
			}
			clear(calls)
			if i == 0 {
				runtime.GC()
			}
			dispatch, err := e.Committed()
			if err != nil || dispatch.Kind != "dispatch" || len(dispatch.Indices) != width {
				t.Fatalf("dispatch: %s (%v)", dispatch.Kind, err)
			}
			// The host joins arbitrary completion order into a batch in
			// declaration order. Reject a reversed batch before the join.
			if _, err := e.Advance(Input{Kind: "returned_batch", Receipts: receipts}); err == nil {
				t.Fatal("accepted out-of-order batch")
			}
			slices.Reverse(receipts)
			// One unknown receipt must not consume any earlier slots.
			saved := receipts[width-1]
			receipts[width-1].ID = "not-dispatched"
			if _, err := e.Advance(Input{Kind: "returned_batch", Receipts: receipts}); err == nil {
				t.Fatal("accepted foreign receipt")
			}
			receipts[width-1] = saved
			if a, err := e.Advance(Input{Kind: "returned_batch", Receipts: receipts}); err != nil || a.Write != "results" {
				t.Fatal(a, err)
			}
			if a, err := e.Committed(); err != nil || a.Kind != "generate" {
				t.Fatal(a, err)
			}
			e.Close()
			// Go owns the decoded result even after Rust reuses and frees
			// its output buffer on later transitions.
			for index, value := range dispatch.Indices {
				if index != value {
					t.Fatal("lost copied dispatch index")
				}
			}
		})
	}
}

func TestEngineBarrier(t *testing.T) {
	e, err := New("test", 2)
	if err != nil {
		t.Fatal(err)
	}
	defer e.Close()
	if _, err = e.Committed(); err == nil {
		t.Fatal("accepted stale commit")
	}
	if a, err := e.Advance(Input{Kind: "start"}); err != nil || a.Kind != "generate" {
		t.Fatal(a, err)
	}
	if a, err := e.Advance(Input{Kind: "model", Completion: &Completion{Calls: []Call{{ID: "x"}}}}); err != nil || a.Write != "model" {
		t.Fatal(a, err)
	}
	if a, err := e.Committed(); err != nil || a.Kind != "dispatch" || len(a.Indices) != 1 {
		t.Fatal(a, err)
	}
	if a, err := e.Advance(Input{Kind: "returned", ID: "x", Outcome: "continue"}); err != nil || a.Write != "results" {
		t.Fatal(a, err)
	}
	if a, err := e.Committed(); err != nil || a.Kind != "generate" {
		t.Fatal(a, err)
	}
	if a, err := e.Advance(Input{Kind: "model", Completion: &Completion{}}); err != nil || a.Write != "model" {
		t.Fatal(a, err)
	}
	if a, err := e.Committed(); err != nil || a.Kind != "finished" {
		t.Fatal(a, err)
	}
	if !ShouldCompact(100, 100) || ShouldCompact(120, 0) {
		t.Fatal("budget policy")
	}
}

func TestPreviewIsReadOnlyAndBoundToAttempt(t *testing.T) {
	e, err := New("stream", 1)
	if err != nil {
		t.Fatal(err)
	}
	defer e.Close()
	if e.Preview() == nil {
		t.Fatal("preview before start")
	}
	if _, err = e.Advance(Input{Kind: "start"}); err != nil {
		t.Fatal(err)
	}
	first := e.last.Ticket
	for range 1024 {
		if err = e.Preview(); err != nil {
			t.Fatal(err)
		}
	}
	if e.last.Ticket != first {
		t.Fatal("preview changed ticket")
	}
	if _, err = e.Advance(Input{Kind: "retry"}); err != nil {
		t.Fatal(err)
	}
	current := e.last.Ticket
	e.last.Ticket = first
	if e.Preview() == nil {
		t.Fatal("old attempt")
	}
	e.last.Ticket = current
	if err = e.Preview(); err != nil {
		t.Fatal(err)
	}
	if _, err = e.Advance(Input{Kind: "model", Completion: &Completion{}}); err != nil {
		t.Fatal(err)
	}
	if e.Preview() == nil {
		t.Fatal("preview during commit")
	}
	e.Close()
	if e.Preview() == nil {
		t.Fatal("preview after close")
	}
}

func TestRecoveryNeedsCommittedEvidence(t *testing.T) {
	for _, tc := range []struct {
		caseName string
		answered bool
		evidence Evidence
		want     Recovery
	}{
		{"absent", true, Evidence{}, Review},
		{"same_call", true, Evidence{Confirmation: "ask"}, Review},
		{"unanswered", false, Evidence{Confirmation: "q"}, Review},
		{"ready", true, Evidence{Confirmation: "q"}, AppendInput},
		{"persisted", true, Evidence{Confirmation: "q", Input: "input"}, ResumeInput},
		{"advanced", true, Evidence{Confirmation: "q", Input: "input", Advanced: true}, Review},
		{"unfinished", true, Evidence{Confirmation: "q", Input: "input", Unfinished: true}, Review},
		{"result", true, Evidence{Confirmation: "q", Input: "input", Result: "result"}, Review},
		{"completed", true, Evidence{Confirmation: "q", Input: "input", Result: "result", Final: true, Advanced: true}, Completed},
		{"unknown", true, Evidence{Confirmation: "q", Input: "input", Result: "result", Final: true, UnknownEffect: true}, Review},
	} {
		t.Run(tc.caseName, func(t *testing.T) {
			if got := RecoverQuestion("ask", tc.answered, tc.evidence); got != tc.want {
				t.Fatalf("got %d, want %d", got, tc.want)
			}
		})
	}
}

// Historical routing is part of persisted prompt-cache continuity. Compare
// byte for byte, including non-ASCII names and optional empty app/user.
func TestLegacyCacheIdentity(t *testing.T) {
	for i := range 512 {
		for _, dims := range [][5]string{
			{"app", "user", fmt.Sprint(i), "模型", "agent"},
			{"app", "user", fmt.Sprint(i), "模型", "worker"},
			{"", "", fmt.Sprintf("子会话-%d", i), "custom/v2", "worker"},
			{"app", "user", fmt.Sprintf("s%d", i), "\"model\"", "a\nb"},
		} {
			digest := sha256.Sum256([]byte(strings.Join(dims[:], "\x00")))
			expected := fmt.Sprintf("tuke-session-v2:%x", digest[:16])
			if CacheKey(dims[0], dims[1], dims[2], dims[3], dims[4]) != expected {
				t.Fatal("legacy cache key changed")
			}
		}
	}
	if CacheKey("app", "u", "", "m", "a") != "" || CacheKey("app", "u", "bad\x00id", "m", "a") != "" {
		t.Fatal("ambiguous identity")
	}
}

// These are the pre-cutover Go rules, deliberately independent of Rust.
func TestLegacyBudgetMatrix(t *testing.T) {
	for _, context := range []int64{-1, 0, 1024, 1048576} {
		for _, input := range []int64{-1, 0, 19, 8192} {
			for _, output := range []int64{-1, 0, 16, 2048} {
				for _, override := range []int64{-1, 0, 512, 8193} {
					for _, requested := range []int64{-1, 0, 204, 163840} {
						for _, ratio := range []float64{0, 0.00001, 0.9, 1} {
							for _, fallback := range []int{-1, 0, 32768} {
								wantIn := int64(0)
								for _, v := range []int64{context, input, override} {
									if v > 0 && (wantIn == 0 || v < wantIn) {
										wantIn = v
									}
								}
								wantOut := requested
								if output > 0 {
									wantOut = min(wantOut, output)
								}
								wantThreshold := fallback
								if wantIn > 0 && ratio > 0 && fallback > 0 {
									wantThreshold = max(1, int(float64(wantIn)*ratio))
								}
								in, out, threshold := ResolveBudget(context, input, output, override, requested, ratio, fallback)
								if in != wantIn || out != wantOut || threshold != wantThreshold {
									t.Fatalf("got %d/%d/%d, want %d/%d/%d", in, out, threshold, wantIn, wantOut, wantThreshold)
								}
							}
						}
					}
				}
			}
		}
	}
}

func TestCompactionDomainAndAttemptIsolation(t *testing.T) {
	ctx := WithCompactions(t.Context())
	var wg sync.WaitGroup
	winners := make(chan *Compaction, 32)
	for range 32 {
		wg.Go(func() {
			if c := BeginCompaction(ctx, "a", "b", "s", 100, 100); c != nil {
				winners <- c
			}
		})
	}
	wg.Wait()
	close(winners)
	if len(winners) != 1 {
		t.Fatalf("simultaneous attempts = %d", len(winners))
	}
	first := <-winners
	if !first.Validated() || first.Validated() {
		t.Fatal("duplicate permission")
	}
	first.Committed()
	if BeginCompaction(ctx, "a", "b", "s", 101, 100) != nil {
		t.Fatal("retry before recovery")
	}
	BeginCompaction(ctx, "a", "b", "s", 99, 100)
	second := BeginCompaction(ctx, "a", "b", "s", 101, 100)
	first.Discard()
	if second == nil || first.Validated() || !second.Validated() {
		t.Fatal("stale handle affected the current attempt")
	}
	second.Discard()
	BeginCompaction(ctx, "a", "b", "s", 10, 100)
	if BeginCompaction(ctx, "a", "b", "s", 101, 100) != nil {
		t.Fatal("discarded attempt rearmed")
	}
	for _, key := range [][3]string{{"other", "b", "s"}, {"a", "other", "s"}, {"a", "b", "other"}} {
		c := BeginCompaction(ctx, key[0], key[1], key[2], 101, 100)
		if c == nil {
			t.Fatal("suppression leaked to a different domain")
		}
		c.NoWindow()
		if BeginCompaction(ctx, key[0], key[1], key[2], 101, 100) == nil {
			t.Fatal("empty window suppressed future attempts")
		}
	}
}

func TestHistoryPositionsAndOneBasedReceiptSource(t *testing.T) {
	if dirty, err := AlignHistory(nil, true); dirty || err != nil {
		t.Fatal(dirty, err)
	}
	for _, invalid := range []HistoryPart{
		{ID: 1, Width: 1, Kind: 7},
		{ID: 0, Width: 1, Kind: HistoryCall},
		{ID: 1, Width: 1, Part: 1, Kind: HistoryResult},
	} {
		batch := []HistoryPart{{ID: 2, Width: 1, Kind: HistoryCall}, invalid}
		if dirty, err := AlignHistory(batch, false); err == nil || dirty || batch[0].Flags != 0 {
			t.Fatal("invalid history changed a prior edit", batch)
		}
	}
	batch := []HistoryPart{
		{ID: 1, Width: 2, Kind: HistoryCall},
		{ID: 2, Part: 1, Width: 2, Kind: HistoryCall},
		{ID: 2, Message: 1, Width: 1, Kind: HistoryResult},
		{ID: 3, Message: 2, Width: 1, Kind: HistoryResult},
	}
	for _, signed := range []bool{true, false} {
		orphan := HistoryRecover
		if signed {
			orphan |= HistoryRemove
		}
		if dirty, err := AlignHistory(batch, signed); !dirty || err != nil ||
			batch[0].Flags != HistoryAppend || batch[0].Source != 0 ||
			batch[1].Flags != HistoryAppend || batch[1].Source != 3 ||
			batch[2].Flags != HistoryRemove || batch[3].Flags != orphan {
			t.Fatal(batch, err)
		}
	}
}
