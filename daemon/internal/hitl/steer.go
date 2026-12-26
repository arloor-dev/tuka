package hitl

import (
	"context"
	"errors"
	"fmt"
	"maps"
	"strings"
	"sync"
	"time"
	"unicode/utf8"

	"github.com/google/uuid"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/genai"
)

const (
	maxSteerMessageRunes = 4000
	maxQueuedSteers      = 16
)

var (
	ErrInvalidSteer = errors.New("invalid steer message")
	ErrSteerFull    = errors.New("too many queued steer messages")
	// ErrSteerInterrupted is used as a context cancel cause when a mid-run user
	// steering message interrupts the active turn (running tools or in-flight LLM
	// call) so the session can immediately persist the steering message and
	// resume with the user's new direction.
	ErrSteerInterrupted = errors.New("interrupted by user steering")
)

type turnInterruptSteerKey struct{}

type questionReservationKey struct{}

// WithQuestionReservation lets the desktop run serialize new durable questions
// with steering admission. Other channels and confirmation replies don't reserve.
func WithQuestionReservation(ctx context.Context, reserve func() (func(), error)) context.Context {
	return context.WithValue(ctx, questionReservationKey{}, reserve)
}

// ReserveQuestion returns a rollback for failures before RequestConfirmation.
// On success the reservation lasts until the current run unregisters.
func ReserveQuestion(ctx context.Context) (rollback func(), err error) {
	if reserve, ok := ctx.Value(questionReservationKey{}).(func() (func(), error)); ok {
		return reserve()
	}
	return func() {}, nil
}

type turnToolResults struct {
	mu      sync.Mutex
	results map[string]map[string]any
}

// WithTurnInterruptSteer marks ctx as owned by a turn-level steer-interrupt loop
// (such as api.Server.runSSE). When set, intermediate model/subagent callbacks
// leave queued steers in the broker so the turn loop can interrupt active tools,
// persist the steering message as a visible user event, and start the next turn.
// It also attaches a per-turn tool-result cache so completed parallel tool calls,
// partial shell output, or subagent progress survive ADK's cancelled emit path.
func WithTurnInterruptSteer(ctx context.Context) context.Context {
	if ctx == nil {
		ctx = context.Background()
	}
	return context.WithValue(ctx, turnInterruptSteerKey{}, &turnToolResults{})
}

// TurnInterruptSteer reports whether ctx belongs to a turn-level steer-interrupt loop.
func TurnInterruptSteer(ctx context.Context) bool {
	if ctx == nil {
		return false
	}
	store, _ := ctx.Value(turnInterruptSteerKey{}).(*turnToolResults)
	return store != nil
}

// RecordTurnToolResult stores a tool's structured result for callID on the
// current steer-interruptible turn so turn-end repair can persist rich tool
// output (e.g., subagent partial steps/screenshots, completed parallel sibling
// calls, or captured shell output) if ADK's cancelled workflow skips emitting
// the merged FunctionResponse event.
func RecordTurnToolResult(ctx context.Context, callID string, result map[string]any) {
	if ctx == nil || len(result) == 0 {
		return
	}
	callID = strings.TrimSpace(callID)
	if callID == "" {
		return
	}
	store, _ := ctx.Value(turnInterruptSteerKey{}).(*turnToolResults)
	if store == nil {
		return
	}
	cloned := make(map[string]any, len(result))
	for k, v := range result {
		cloned[k] = v
	}
	store.mu.Lock()
	if store.results == nil {
		store.results = make(map[string]map[string]any)
	}
	store.results[callID] = cloned
	store.mu.Unlock()
}

// TurnToolResult returns a shallow copy of the recorded result for callID.
func TurnToolResult(ctx context.Context, callID string) map[string]any {
	if ctx == nil {
		return nil
	}
	store, _ := ctx.Value(turnInterruptSteerKey{}).(*turnToolResults)
	if store == nil {
		return nil
	}
	store.mu.Lock()
	defer store.mu.Unlock()
	return maps.Clone(store.results[strings.TrimSpace(callID)])
}

// TakeTurnToolResults returns a snapshot of all recorded tool results for the
// current steer-interruptible turn.
func TakeTurnToolResults(ctx context.Context) map[string]map[string]any {
	if ctx == nil {
		return nil
	}
	store, _ := ctx.Value(turnInterruptSteerKey{}).(*turnToolResults)
	if store == nil {
		return nil
	}
	store.mu.Lock()
	defer store.mu.Unlock()
	if len(store.results) == 0 {
		return nil
	}
	out := make(map[string]map[string]any, len(store.results))
	for k, v := range store.results {
		out[k] = v
	}
	return out
}

// SteerMessage is a mid-run user guidance note queued for an active session.
type SteerMessage struct {
	ID        string `json:"id"`
	SessionID string `json:"sessionId"`
	UserID    string `json:"userId,omitempty"`
	Text      string `json:"text"`
	CreatedAt string `json:"createdAt"`
}

// SteerHooks observe mid-run steering lifecycle transitions.
// Callbacks are always invoked without holding the broker lock.
type SteerHooks struct {
	OnQueued    func(SteerMessage)
	OnDelivered func(userID, sessionID, target string, messages []SteerMessage)
}

type invocationKey struct {
	userID       string
	sessionID    string
	invocationID string
}

// SteerBroker coordinates live mid-run steering instructions between HTTP/UI
// clients and active main-agent or subagent execution loops.
type SteerBroker struct {
	mu      sync.Mutex
	queued  map[sessionKey][]SteerMessage
	applied map[invocationKey][]SteerMessage
	hooks   []SteerHooks
	now     func() time.Time
}

// NewSteerBroker constructs an empty steering broker.
func NewSteerBroker() *SteerBroker {
	return &SteerBroker{
		queued:  make(map[sessionKey][]SteerMessage),
		applied: make(map[invocationKey][]SteerMessage),
		now:     time.Now,
	}
}

// AddHooks registers lifecycle callbacks invoked when steers are queued or delivered.
func (b *SteerBroker) AddHooks(h SteerHooks) {
	if b == nil || (h.OnQueued == nil && h.OnDelivered == nil) {
		return
	}
	b.mu.Lock()
	b.hooks = append(b.hooks, h)
	b.mu.Unlock()
}

// Enqueue appends a user steering instruction for an active session.
func (b *SteerBroker) Enqueue(userID, sessionID, text string) (SteerMessage, error) {
	msg, notify, err := b.EnqueueDeferred(userID, sessionID, text)
	if err == nil {
		notify()
	}
	return msg, err
}

// EnqueueDeferred lets the caller atomically check the active run and enqueue
// a message. On success call notify exactly once after releasing the run lock.
func (b *SteerBroker) EnqueueDeferred(userID, sessionID, text string) (SteerMessage, func(), error) {
	if b == nil {
		return SteerMessage{}, nil, ErrInvalidSteer
	}
	uid := strings.TrimSpace(userID)
	sid := strings.TrimSpace(sessionID)
	clean := strings.TrimSpace(text)
	if uid == "" || sid == "" || clean == "" || !utf8.ValidString(clean) {
		return SteerMessage{}, nil, fmt.Errorf("%w: userId, sessionId, and valid UTF-8 message are required", ErrInvalidSteer)
	}
	if utf8.RuneCountInString(clean) > maxSteerMessageRunes {
		return SteerMessage{}, nil, fmt.Errorf("%w: steer message exceeds %d characters", ErrInvalidSteer, maxSteerMessageRunes)
	}

	msg := SteerMessage{
		ID:        uuid.NewString(),
		SessionID: sid,
		UserID:    uid,
		Text:      clean,
		CreatedAt: b.now().UTC().Format(time.RFC3339Nano),
	}

	key := sessionKey{userID: uid, sessionID: sid}
	b.mu.Lock()
	if len(b.queued[key]) >= maxQueuedSteers {
		b.mu.Unlock()
		return SteerMessage{}, nil, ErrSteerFull
	}
	b.queued[key] = append(b.queued[key], msg)
	hooks := append([]SteerHooks(nil), b.hooks...)
	b.mu.Unlock()

	return msg, func() {
		for _, h := range hooks {
			if h.OnQueued != nil {
				h.OnQueued(msg)
			}
		}
	}, nil
}

// Pending returns a snapshot of queued (not yet delivered) steering messages for one session.
func (b *SteerBroker) Pending(userID, sessionID string) []SteerMessage {
	if b == nil {
		return nil
	}
	key := sessionKey{userID: strings.TrimSpace(userID), sessionID: strings.TrimSpace(sessionID)}
	b.mu.Lock()
	defer b.mu.Unlock()
	list := b.queued[key]
	if len(list) == 0 {
		return nil
	}
	return append([]SteerMessage(nil), list...)
}

// ForInvocation previews both sticky and queued steering without delivering it.
// Main-agent prompt accounting can use this before a potentially slow summary.
func (b *SteerBroker) ForInvocation(userID, sessionID, invocationID string) []SteerMessage {
	if b == nil {
		return nil
	}
	uid, sid, inv := strings.TrimSpace(userID), strings.TrimSpace(sessionID), strings.TrimSpace(invocationID)
	b.mu.Lock()
	defer b.mu.Unlock()
	return append(append([]SteerMessage(nil), b.applied[invocationKey{uid, sid, inv}]...), b.queued[sessionKey{uid, sid}]...)
}

// Drain atomically pops all queued steering messages for (userID, sessionID).
func (b *SteerBroker) Drain(userID, sessionID, target string) []SteerMessage {
	if b == nil {
		return nil
	}
	uid := strings.TrimSpace(userID)
	sid := strings.TrimSpace(sessionID)
	key := sessionKey{userID: uid, sessionID: sid}
	b.mu.Lock()
	list := b.queued[key]
	if len(list) == 0 {
		b.mu.Unlock()
		return nil
	}
	delete(b.queued, key)
	hooks := append([]SteerHooks(nil), b.hooks...)
	b.mu.Unlock()

	for _, h := range hooks {
		if h.OnDelivered != nil {
			h.OnDelivered(uid, sid, target, append([]SteerMessage(nil), list...))
		}
	}
	return list
}

// ConsumeForInvocation drains any queued steers into the invocation's sticky list
// and returns all steers accumulated for that invocation so far, plus the newly
// drained messages from this call.
func (b *SteerBroker) ConsumeForInvocation(userID, sessionID, invocationID, target string) (all []SteerMessage, newlyDelivered []SteerMessage) {
	return b.ConsumeForInvocationUntil(userID, sessionID, invocationID, target, nil)
}

// ConsumeForInvocationUntil checks detachment under the queue lock so a
// promoted worker cannot drain guidance enqueued for the next turn.
func (b *SteerBroker) ConsumeForInvocationUntil(userID, sessionID, invocationID, target string, detached <-chan struct{}) (all []SteerMessage, newlyDelivered []SteerMessage) {
	if b == nil {
		return nil, nil
	}
	uid := strings.TrimSpace(userID)
	sid := strings.TrimSpace(sessionID)
	inv := strings.TrimSpace(invocationID)
	if uid == "" || sid == "" {
		return nil, nil
	}
	sKey := sessionKey{userID: uid, sessionID: sid}
	iKey := invocationKey{userID: uid, sessionID: sid, invocationID: inv}

	b.mu.Lock()
	select {
	case <-detached:
		b.mu.Unlock()
		return nil, nil
	default:
	}
	queued := b.queued[sKey]
	if len(queued) > 0 {
		delete(b.queued, sKey)
		if inv != "" {
			b.applied[iKey] = append(b.applied[iKey], queued...)
		}
	}
	if inv != "" && len(b.applied[iKey]) > 0 {
		all = append([]SteerMessage(nil), b.applied[iKey]...)
	} else if len(queued) > 0 {
		all = append([]SteerMessage(nil), queued...)
	}
	newlyDelivered = append([]SteerMessage(nil), queued...)
	hooks := append([]SteerHooks(nil), b.hooks...)
	b.mu.Unlock()

	if len(newlyDelivered) > 0 {
		for _, h := range hooks {
			if h.OnDelivered != nil {
				h.OnDelivered(uid, sid, target, append([]SteerMessage(nil), newlyDelivered...))
			}
		}
	}
	return all, newlyDelivered
}

// ClearSession removes all queued and invocation-scoped steering messages for one session.
func (b *SteerBroker) ClearSession(userID, sessionID string) {
	if b == nil {
		return
	}
	uid := strings.TrimSpace(userID)
	sid := strings.TrimSpace(sessionID)
	sKey := sessionKey{userID: uid, sessionID: sid}
	b.mu.Lock()
	delete(b.queued, sKey)
	for k := range b.applied {
		if k.userID == uid && k.sessionID == sid {
			delete(b.applied, k)
		}
	}
	b.mu.Unlock()
}

// FormatSteeringPrompt formats accumulated mid-run user guidance messages into a
// clear instruction block that preserves order and prioritizes latest user input.
func FormatSteeringPrompt(messages []SteerMessage) string {
	if len(messages) == 0 {
		return ""
	}
	var b strings.Builder
	b.WriteString("[用户实时补充引导 — 请立即优先按以下最新指示调整当前操作与后续步骤，不要重复此前已被纠正的做法]\n")
	for i, msg := range messages {
		if len(messages) == 1 {
			b.WriteString(msg.Text)
		} else {
			fmt.Fprintf(&b, "%d. %s", i+1, msg.Text)
		}
		if i < len(messages)-1 {
			b.WriteByte('\n')
		}
	}
	return b.String()
}

// InjectSteeringIntoRequest appends a formatted steering guidance block into req.Contents
// in a provider-compatible way (merging into a trailing RoleUser content so alternating
// role constraints such as Gemini's remain satisfied, while OpenAI/Grok/DeepSeek split
// tool responses followed by user text cleanly).
func InjectSteeringIntoRequest(req *adkmodel.LLMRequest, messages []SteerMessage) {
	if req == nil || len(messages) == 0 {
		return
	}
	text := FormatSteeringPrompt(messages)
	if text == "" {
		return
	}
	if n := len(req.Contents); n > 0 && req.Contents[n-1] != nil && req.Contents[n-1].Role == genai.RoleUser {
		cloned := *req.Contents[n-1]
		parts := make([]*genai.Part, len(cloned.Parts), len(cloned.Parts)+1)
		copy(parts, cloned.Parts)
		parts = append(parts, genai.NewPartFromText(text))
		cloned.Parts = parts
		req.Contents[n-1] = &cloned
		return
	}
	req.Contents = append(req.Contents, genai.NewContentFromText(text, genai.RoleUser))
}
