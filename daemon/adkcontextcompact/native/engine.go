// Package native is the private binding to tuka-harness. It transports only
// control facts and opaque identifiers, never prompts, tool data or secrets.
package native

/*
#cgo darwin,arm64 LDFLAGS: ${SRCDIR}/../../../crates/tuka-harness/target/aarch64-apple-darwin/release/libtuka_harness_ffi.a -framework Security -framework CoreFoundation
#cgo linux,amd64 LDFLAGS: ${SRCDIR}/../../../crates/tuka-harness/target/x86_64-unknown-linux-gnu/release/libtuka_harness_ffi.a -ldl -lpthread -lm
#cgo linux,arm64 LDFLAGS: ${SRCDIR}/../../../crates/tuka-harness/target/aarch64-unknown-linux-gnu/release/libtuka_harness_ffi.a -ldl -lpthread -lm
#cgo windows,amd64 LDFLAGS: ${SRCDIR}/../../../crates/tuka-harness/target/x86_64-pc-windows-gnu/release/libtuka_harness_ffi.a -lws2_32 -luserenv -lbcrypt -lntdll -ladvapi32 -lkernel32 -lapi-ms-win-core-synch-l1-2-0 -lunwind
#include <stdint.h>
#include <stdbool.h>
typedef struct TukaHandle TukaHandle;
typedef struct {const uint8_t *data; size_t len;} TukaBuffer;
extern TukaHandle *tuka_engine_new(const uint8_t*,size_t,uint64_t,uint64_t);
extern TukaBuffer tuka_engine_step(TukaHandle*,uint64_t,uint32_t,const uint8_t*,size_t);
extern bool tuka_engine_preview(const TukaHandle*,uint64_t,uint32_t);
extern void tuka_engine_close(TukaHandle*);
extern bool tuka_window_matches(const uint8_t*,size_t);
extern uint8_t tuka_compaction_next(uint8_t,uint8_t);
extern bool tuka_should_compact(uint64_t,uint64_t);
typedef struct {int64_t input; int64_t output; int64_t threshold;} TukaModelBudget;
extern TukaModelBudget tuka_resolve_budget(int64_t,int64_t,int64_t,int64_t,int64_t,double,int64_t);
extern size_t tuka_cache_key(const uint8_t*,size_t,uint8_t*,size_t);
extern uint8_t tuka_recover_question(const uint8_t*,size_t);
*/
import "C"

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"sync"
	"unsafe"
)

type Call struct {
	ID       string `json:"id"`
	Parallel bool   `json:"parallel"`
}
type Usage struct {
	Input     int32 `json:"input,omitempty"`
	Output    int32 `json:"output,omitempty"`
	Total     int32 `json:"total,omitempty"`
	Reasoning int32 `json:"reasoning,omitempty"`
	CacheRead int32 `json:"cache_read,omitempty"`
}
type Completion struct {
	Usage  *Usage `json:"usage,omitempty"`
	Calls  []Call `json:"calls,omitempty"`
	Finish string `json:"finish,omitempty"`
}
type Receipt struct {
	ID      string `json:"id"`
	Outcome string `json:"outcome"`
}
type Input struct {
	Receipts   []Receipt   `json:"receipts,omitempty"`
	Kind       string      `json:"kind"`
	Calls      []Call      `json:"calls,omitempty"`
	Completion *Completion `json:"completion,omitempty"`
	Revision   uint64      `json:"revision,omitempty"`
	ID         string      `json:"id,omitempty"`
	Outcome    string      `json:"outcome,omitempty"`
}
type Action struct {
	Kind    string `json:"kind"`
	Write   string `json:"write"`
	Indices []int  `json:"indices"`
	Error   string `json:"error"`
}
type transition struct {
	Ticket struct {
		Effect  uint64 `json:"effect"`
		Attempt uint32 `json:"attempt"`
	} `json:"ticket"`
	Revision uint64 `json:"revision"`
	Action   Action `json:"action"`
}

// Engine belongs exclusively to the driving goroutine. Tool workers never
// touch the handle. Always close the engine when leaving an invocation.
type Engine struct {
	handle *C.TukaHandle
	last   transition
}

func New(invocation string, limit int) (*Engine, error) {
	h := C.tuka_engine_new((*C.uint8_t)(unsafe.Pointer(unsafe.StringData(invocation))), C.size_t(len(invocation)), 0, C.uint64_t(max(0, limit)))
	if h == nil {
		return nil, errors.New("tuka-harness: invalid invocation")
	}
	e := &Engine{handle: h}
	e.last.Ticket.Attempt = 1
	return e, nil
}
func (e *Engine) Close() {
	C.tuka_engine_close(e.handle)
	e.handle = nil
}

// Preview has no payload and cannot change the ticket. Avoid a JSON round
// trip for each streamed fragment, but still check the active generation.
func (e *Engine) Preview() error {
	if !bool(C.tuka_engine_preview(e.handle, C.uint64_t(e.last.Ticket.Effect), C.uint32_t(e.last.Ticket.Attempt))) {
		return errors.New("tuka-harness: stale or unexpected preview")
	}
	return nil
}

func (e *Engine) Advance(in Input) (Action, error) {
	if e.handle == nil {
		return Action{}, errors.New("tuka-harness: closed")
	}
	raw, err := json.Marshal(in)
	if err != nil {
		return Action{}, err
	}
	buf := C.tuka_engine_step(e.handle, C.uint64_t(e.last.Ticket.Effect), C.uint32_t(e.last.Ticket.Attempt), (*C.uint8_t)(unsafe.Pointer(unsafe.SliceData(raw))), C.size_t(len(raw)))
	if buf.data == nil || buf.len == 0 || buf.len > 1<<30 {
		return Action{}, errors.New("tuka-harness: invalid transition response")
	}
	response := unsafe.Slice((*byte)(unsafe.Pointer(buf.data)), int(buf.len))
	if response[0] == '"' {
		var code string
		if json.Unmarshal(response, &code) == nil {
			return Action{}, fmt.Errorf("tuka-harness: %s rejected: %s", in.Kind, code)
		}
	}
	var t transition
	if err := json.Unmarshal(response, &t); err != nil {
		return Action{}, err
	}
	e.last = t
	return t.Action, nil
}

// Committed is only called after the session appender has returned success.
// The revision is local to this invocation, not the session-run FIFO revision.
func (e *Engine) Committed() (Action, error) {
	return e.Advance(Input{Kind: "committed", Revision: e.last.Revision + 1})
}
func ShouldCompact(measured, threshold int) bool {
	return bool(C.tuka_should_compact(C.uint64_t(max(0, measured)), C.uint64_t(max(0, threshold))))
}

// Evidence contains references to already validated events, never the text
// of a question, a user answer or an external result.
type Evidence struct {
	Confirmation  string `json:"confirmation,omitempty"`
	Input         string `json:"input,omitempty"`
	Result        string `json:"result,omitempty"`
	Unfinished    bool   `json:"unfinished"`
	Advanced      bool   `json:"advanced"`
	Final         bool   `json:"final_answer"`
	UnknownEffect bool   `json:"unknown_effect"`
}

type Recovery uint8

const (
	Review Recovery = iota
	AppendInput
	ResumeInput
	Completed
)

// RecoverQuestion is used after the session writer has been acquired.
// Anything other than an explicit execution permit leaves the run parked.
func RecoverQuestion(call string, answered bool, evidence Evidence) Recovery {
	data, err := json.Marshal([3]any{call, answered, evidence})
	if err != nil {
		return Review
	}
	return Recovery(C.tuka_recover_question((*C.uint8_t)(unsafe.Pointer(unsafe.SliceData(data))), C.size_t(len(data))))
}

// ResolveBudget applies the catalog, operator override and configured
// compaction ratio to a single request.
func ResolveBudget(window, input, output, override, requested int64, ratio float64, fallback int) (int64, int64, int) {
	b := C.tuka_resolve_budget(C.int64_t(window), C.int64_t(input), C.int64_t(output), C.int64_t(override), C.int64_t(requested), C.double(ratio), C.int64_t(fallback))
	return int64(b.input), int64(b.output), int(b.threshold)
}

// CacheKey is stable across the transition from ADK. The caller must use
// the child session and agent for worker calls and their summaries.
func CacheKey(app, user, session, model, agent string) string {
	preimage := app + "\x00" + user + "\x00" + session + "\x00" + model + "\x00" + agent
	var output [64]byte
	n := C.tuka_cache_key((*C.uint8_t)(unsafe.Pointer(unsafe.StringData(preimage))), C.size_t(len(preimage)),
		(*C.uint8_t)(unsafe.Pointer(&output[0])), C.size_t(len(output)))
	if n == 0 || n > C.size_t(len(output)) {
		return ""
	}
	return string(output[:n])
}

type compactionKey struct{}

// The runner owns this map for a single invocation. No lock is held while
// assembling requests, waiting on the model, or touching the session store.
func WithCompactions(ctx context.Context) context.Context {
	return context.WithValue(ctx, compactionKey{}, new(sync.Map))
}

type compactionScope struct {
	mu      sync.Mutex
	state   uint8
	current *Compaction
}

// Each handle is a single attempt. A late refresh or repair from an earlier
// summary must never cancel or authorize a newly admitted attempt.
type Compaction struct{ scope *compactionScope }

const (
	aboveThreshold uint8 = iota + 1
	belowThreshold
	noWindow
	validated
	committed
	discarded
)

func (s *compactionScope) advance(signal uint8) bool {
	next := uint8(C.tuka_compaction_next(C.uint8_t(s.state), C.uint8_t(signal)))
	if next == 255 {
		return false
	}
	s.state = next
	return true
}

func BeginCompaction(ctx context.Context, agent, branch, isolation string, budget, threshold int) *Compaction {
	domains, _ := ctx.Value(compactionKey{}).(*sync.Map)
	if domains == nil {
		return nil
	}
	key := [3]string{agent, branch, isolation}
	trigger := ShouldCompact(budget, threshold)
	value, ok := domains.Load(key)
	if !ok {
		if !trigger {
			return nil
		}
		value, _ = domains.LoadOrStore(key, new(compactionScope))
	}
	scope := value.(*compactionScope)
	scope.mu.Lock()
	defer scope.mu.Unlock()
	if !trigger {
		scope.advance(belowThreshold)
		return nil
	}
	if !scope.advance(aboveThreshold) {
		return nil
	}
	scope.current = &Compaction{scope: scope}
	return scope.current
}

func (c *Compaction) observe(signal uint8) bool {
	c.scope.mu.Lock()
	defer c.scope.mu.Unlock()
	return c.scope.current == c && c.scope.advance(signal)
}

func (c *Compaction) NoWindow()       { c.observe(noWindow) }
func (c *Compaction) Validated() bool { return c.observe(validated) }
func (c *Compaction) Committed()      { c.observe(committed) }
func (c *Compaction) Discard()        { c.observe(discarded) }

type StoredRef struct {
	ID         string `json:"id"`
	Invocation string `json:"invocation"`
	Branch     string `json:"branch"`
	Isolation  string `json:"isolation"`
	Micros     int64  `json:"micros"`
}

func WindowMatches(before, after []StoredRef, start, end int64, idle bool) bool {
	raw, err := json.Marshal([5]any{before, after, start, end, idle})
	if err != nil {
		return false
	}
	return bool(C.tuka_window_matches((*C.uint8_t)(unsafe.Pointer(unsafe.SliceData(raw))), C.size_t(len(raw))))
}
