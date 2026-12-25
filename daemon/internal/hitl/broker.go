// Package hitl coordinates in-turn Human-in-the-Loop user questions across
// local desktop UI, Feishu chats, and non-interactive scheduled runs.
package hitl

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/google/uuid"
)

// Mode controls whether an agent run can pause to ask a human user.
type Mode string

const (
	// ModeInteractive allows tools such as ask_user to pause and wait for user input.
	ModeInteractive Mode = "interactive"
	// ModeNonInteractive forbids blocking for human input (e.g. unattended schedules).
	ModeNonInteractive Mode = "non_interactive"
)

const (
	StatusAnswered    = "answered"
	StatusDismissed   = "dismissed"
	StatusCancelled   = "cancelled"
	StatusUnavailable = "unavailable"
)

var (
	ErrNotFound       = errors.New("pending question not found")
	ErrInvalidAnswer  = errors.New("invalid question answer")
	ErrAlreadyPending = errors.New("session already has a pending question")
)

type modeContextKey struct{}

// WithMode attaches an interactive/non-interactive HITL mode to ctx.
func WithMode(ctx context.Context, mode Mode) context.Context {
	return context.WithValue(ctx, modeContextKey{}, mode)
}

// ModeFromContext returns the HITL mode carried by ctx, defaulting to ModeInteractive.
func ModeFromContext(ctx context.Context) Mode {
	if ctx == nil {
		return ModeInteractive
	}
	if mode, ok := ctx.Value(modeContextKey{}).(Mode); ok && mode != "" {
		return mode
	}
	return ModeInteractive
}

// QuestionOption is one selectable choice presented for a question.
type QuestionOption struct {
	Label       string `json:"label"`
	Description string `json:"description,omitempty"`
}

// QuestionItem is a single structured question posed by the LLM.
type QuestionItem struct {
	ID          string           `json:"id"`
	Header      string           `json:"header,omitempty"`
	Question    string           `json:"question"`
	Options     []QuestionOption `json:"options,omitempty"`
	MultiSelect bool             `json:"multiSelect,omitempty"`
	Placeholder string           `json:"placeholder,omitempty"`
}

// PendingQuestion represents an active, unanswered ask_user invocation.
type PendingQuestion struct {
	RequestID    string         `json:"requestId"`
	SessionID    string         `json:"sessionId"`
	UserID       string         `json:"userId,omitempty"`
	InvocationID string         `json:"invocationId,omitempty"`
	CallID       string         `json:"callId,omitempty"`
	Questions    []QuestionItem `json:"questions"`
	CreatedAt    string         `json:"createdAt"`
}

// QuestionAnswer is the user's reply to a single QuestionItem.
type QuestionAnswer struct {
	QuestionID string   `json:"questionId"`
	Question   string   `json:"question,omitempty"`
	Selected   []string `json:"selected,omitempty"`
	CustomText string   `json:"customText,omitempty"`
}

// Resolution is the final outcome delivered back to a blocked ask_user call.
type Resolution struct {
	Status  string           `json:"status"`
	Answers []QuestionAnswer `json:"answers,omitempty"`
	Reason  string           `json:"reason,omitempty"`
}

// Hooks observe pending question lifecycle transitions.
// Callbacks are always invoked without holding the broker lock.
type Hooks struct {
	OnRequested func(PendingQuestion)
	OnResolved  func(PendingQuestion, Resolution)
}

type sessionKey struct {
	userID    string
	sessionID string
}

type pendingEntry struct {
	question PendingQuestion
	ch       chan Resolution
}

// Broker coordinates active in-flight user questions across transports.
type Broker struct {
	Store *Store

	mu        sync.Mutex
	bySession map[sessionKey]*pendingEntry
	hooks     []Hooks
	now       func() time.Time
}

// NewBroker creates an empty HITL question broker.
func NewBroker() *Broker {
	return &Broker{
		bySession: make(map[sessionKey]*pendingEntry),
		now:       time.Now,
	}
}

// AddHooks registers lifecycle callbacks invoked on question request/resolution.
func (b *Broker) AddHooks(h Hooks) {
	if b == nil || (h.OnRequested == nil && h.OnResolved == nil) {
		return
	}
	b.mu.Lock()
	b.hooks = append(b.hooks, h)
	b.mu.Unlock()
}

// Ask registers req as the active pending question for (req.UserID, req.SessionID)
// and blocks until a user responds via Answer or ctx is cancelled.
func (b *Broker) Ask(ctx context.Context, req PendingQuestion) (Resolution, error) {
	if ModeFromContext(ctx) == ModeNonInteractive {
		return Resolution{
			Status: StatusUnavailable,
			Reason: "current run is non-interactive (for example, an automated scheduled task); proceed with reasonable defaults and note any assumptions clearly",
		}, nil
	}
	if err := ctx.Err(); err != nil {
		return Resolution{Status: StatusCancelled, Reason: "run cancelled"}, err
	}
	if strings.TrimSpace(req.UserID) == "" || strings.TrimSpace(req.SessionID) == "" {
		return Resolution{}, fmt.Errorf("%w: userId and sessionId are required", ErrInvalidAnswer)
	}
	if len(req.Questions) == 0 {
		return Resolution{}, fmt.Errorf("%w: at least one question is required", ErrInvalidAnswer)
	}

	req = clonePendingQuestion(req)
	if strings.TrimSpace(req.RequestID) == "" {
		req.RequestID = uuid.NewString()
	}
	if strings.TrimSpace(req.CreatedAt) == "" {
		req.CreatedAt = b.now().UTC().Format(time.RFC3339Nano)
	}

	key := sessionKey{userID: req.UserID, sessionID: req.SessionID}
	entry := &pendingEntry{
		question: req,
		ch:       make(chan Resolution, 1),
	}

	b.mu.Lock()
	if _, exists := b.bySession[key]; exists {
		b.mu.Unlock()
		return Resolution{}, ErrAlreadyPending
	}
	b.bySession[key] = entry
	hooks := append([]Hooks(nil), b.hooks...)
	b.mu.Unlock()

	for _, h := range hooks {
		if h.OnRequested != nil {
			h.OnRequested(clonePendingQuestion(req))
		}
	}

	select {
	case res := <-entry.ch:
		return cloneResolution(res), nil
	case <-ctx.Done():
		removed := false
		b.mu.Lock()
		if b.bySession[key] == entry {
			delete(b.bySession, key)
			removed = true
		}
		hooks := append([]Hooks(nil), b.hooks...)
		b.mu.Unlock()

		// If Answer raced right before ctx.Done(), drain it and return it.
		if !removed {
			select {
			case res := <-entry.ch:
				return cloneResolution(res), nil
			default:
			}
		}

		cancelled := Resolution{Status: StatusCancelled, Reason: "run cancelled before user answered"}
		if removed {
			for _, h := range hooks {
				if h.OnResolved != nil {
					h.OnResolved(clonePendingQuestion(req), cancelled)
				}
			}
		}
		return cancelled, ctx.Err()
	}
}

// Answer resolves a pending question for (userID, sessionID). When requestID is
// non-empty it must match the currently pending requestId.
func (b *Broker) Answer(userID, sessionID, requestID string, res Resolution) error {
	if b == nil {
		return ErrNotFound
	}
	if b.Store != nil && requestID != "" {
		if _, err := b.Store.Lookup(context.Background(), userID, sessionID, requestID); err == nil {
			return b.Accept(context.Background(), userID, sessionID, requestID, res, "", "")
		} else if !errors.Is(err, sql.ErrNoRows) {
			return err
		}
	}
	key := sessionKey{userID: strings.TrimSpace(userID), sessionID: strings.TrimSpace(sessionID)}
	reqID := strings.TrimSpace(requestID)

	b.mu.Lock()
	entry, ok := b.bySession[key]
	if !ok || (reqID != "" && entry.question.RequestID != reqID) {
		b.mu.Unlock()
		return ErrNotFound
	}
	normalized, err := normalizeResolution(entry.question, res)
	if err != nil {
		b.mu.Unlock()
		return err
	}
	delete(b.bySession, key)
	questionSnapshot := clonePendingQuestion(entry.question)
	hooks := append([]Hooks(nil), b.hooks...)
	b.mu.Unlock()

	entry.ch <- normalized

	for _, h := range hooks {
		if h.OnResolved != nil {
			h.OnResolved(clonePendingQuestion(questionSnapshot), cloneResolution(normalized))
		}
	}
	return nil
}

// AnswerByText parses a plain-text user reply (such as from a Feishu chat) and
// resolves the active pending question for (userID, sessionID).
func (b *Broker) AnswerByText(userID, sessionID, text string) (PendingQuestion, Resolution, error) {
	if b == nil {
		return PendingQuestion{}, Resolution{}, ErrNotFound
	}
	pending := b.PendingForSession(userID, sessionID)
	if pending == nil {
		return PendingQuestion{}, Resolution{}, ErrNotFound
	}
	res, err := parseTextReply(*pending, text)
	if err != nil {
		return PendingQuestion{}, Resolution{}, err
	}
	if err := b.Answer(userID, sessionID, pending.RequestID, res); err != nil {
		return PendingQuestion{}, Resolution{}, err
	}
	return *pending, res, nil
}

// PendingForSession returns a copy of the active pending question for one session, or nil.
func (b *Broker) PendingForSession(userID, sessionID string) *PendingQuestion {
	if b == nil || strings.TrimSpace(userID) == "" || strings.TrimSpace(sessionID) == "" {
		return nil
	}
	if b.Store != nil {
		rows, _ := b.Store.Records(context.Background(), userID, sessionID)
		for _, r := range rows {
			if r.Visible && r.Phase == Collecting {
				return &r.PendingQuestion
			}
		}
	}
	key := sessionKey{userID: strings.TrimSpace(userID), sessionID: strings.TrimSpace(sessionID)}
	b.mu.Lock()
	entry := b.bySession[key]
	var out *PendingQuestion
	if entry != nil {
		cp := clonePendingQuestion(entry.question)
		out = &cp
	}
	b.mu.Unlock()
	return out
}

// PendingForUser returns all active pending questions for userID sorted by CreatedAt.
func (b *Broker) PendingForUser(userID string) []PendingQuestion {
	if b == nil {
		return nil
	}
	uid := strings.TrimSpace(userID)
	if uid == "" {
		return nil
	}
	out := make([]PendingQuestion, 0)
	if b.Store != nil {
		rows, _ := b.Store.Records(context.Background(), uid, "")
		for _, r := range rows {
			if r.Visible && r.Phase == Collecting {
				out = append(out, r.PendingQuestion)
			}
		}
	}
	b.mu.Lock()
	for key, entry := range b.bySession {
		if key.userID == uid && entry != nil {
			out = append(out, clonePendingQuestion(entry.question))
		}
	}
	b.mu.Unlock()
	sort.Slice(out, func(i, j int) bool {
		if out[i].CreatedAt != out[j].CreatedAt {
			return out[i].CreatedAt < out[j].CreatedAt
		}
		return out[i].RequestID < out[j].RequestID
	})
	return out
}

func normalizeResolution(pending PendingQuestion, res Resolution) (Resolution, error) {
	status := strings.ToLower(strings.TrimSpace(res.Status))
	if status == "" {
		status = StatusAnswered
	}
	switch status {
	case StatusDismissed:
		reason := strings.TrimSpace(res.Reason)
		if reason == "" {
			reason = "user skipped answering and asked the agent to decide or proceed"
		}
		return Resolution{Status: StatusDismissed, Reason: reason}, nil
	case StatusAnswered:
	default:
		return Resolution{}, fmt.Errorf("%w: unsupported status %q", ErrInvalidAnswer, res.Status)
	}

	byID := make(map[string]QuestionItem, len(pending.Questions))
	for _, q := range pending.Questions {
		byID[q.ID] = q
	}

	answersByID := make(map[string]QuestionAnswer, len(res.Answers))
	for _, ans := range res.Answers {
		qid := strings.TrimSpace(ans.QuestionID)
		if qid == "" && len(pending.Questions) == 1 {
			qid = pending.Questions[0].ID
		}
		q, ok := byID[qid]
		if !ok {
			return Resolution{}, fmt.Errorf("%w: unknown questionId %q", ErrInvalidAnswer, ans.QuestionID)
		}
		cleanedSelected := make([]string, 0, len(ans.Selected))
		seen := make(map[string]struct{}, len(ans.Selected))
		for _, sel := range ans.Selected {
			trimmed := strings.TrimSpace(sel)
			if trimmed == "" {
				continue
			}
			if _, dup := seen[trimmed]; dup {
				continue
			}
			seen[trimmed] = struct{}{}
			cleanedSelected = append(cleanedSelected, trimmed)
		}
		if !q.MultiSelect && len(cleanedSelected) > 1 {
			cleanedSelected = cleanedSelected[:1]
		}
		customText := strings.TrimSpace(ans.CustomText)
		if len(cleanedSelected) == 0 && customText == "" {
			continue
		}
		answersByID[qid] = QuestionAnswer{
			QuestionID: qid,
			Question:   q.Question,
			Selected:   cleanedSelected,
			CustomText: customText,
		}
	}

	ordered := make([]QuestionAnswer, 0, len(answersByID))
	for _, q := range pending.Questions {
		if ans, ok := answersByID[q.ID]; ok {
			ordered = append(ordered, ans)
		}
	}
	if len(ordered) == 0 {
		return Resolution{}, fmt.Errorf("%w: at least one answer is required", ErrInvalidAnswer)
	}
	return Resolution{
		Status:  StatusAnswered,
		Answers: ordered,
		Reason:  strings.TrimSpace(res.Reason),
	}, nil
}

var numberedLinePattern = regexp.MustCompile(`^\s*(\d+)\s*[:：.、)）]\s*(.+)$`)

func parseTextReply(pending PendingQuestion, raw string) (Resolution, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return Resolution{}, fmt.Errorf("%w: reply cannot be empty", ErrInvalidAnswer)
	}
	lower := strings.ToLower(trimmed)
	if lower == "/skip" || lower == "skip" || trimmed == "跳过" || trimmed == "暂不回答" {
		return Resolution{Status: StatusDismissed}, nil
	}
	if len(pending.Questions) == 1 {
		ans := parseSingleQuestionText(pending.Questions[0], trimmed)
		return Resolution{Status: StatusAnswered, Answers: []QuestionAnswer{ans}}, nil
	}

	// Multiple questions: try matching "1: ...", "2: ..." lines first.
	perQuestion := make(map[int]string, len(pending.Questions))
	matchedLines := 0
	for _, line := range strings.Split(trimmed, "\n") {
		line = strings.TrimSpace(line)
		if line == "" {
			continue
		}
		m := numberedLinePattern.FindStringSubmatch(line)
		if len(m) != 3 {
			continue
		}
		idx, err := strconv.Atoi(m[1])
		if err != nil || idx < 1 || idx > len(pending.Questions) {
			continue
		}
		if existing, exists := perQuestion[idx-1]; exists {
			perQuestion[idx-1] = existing + "\n" + strings.TrimSpace(m[2])
		} else {
			perQuestion[idx-1] = strings.TrimSpace(m[2])
		}
		matchedLines++
	}
	if matchedLines > 0 {
		answers := make([]QuestionAnswer, 0, len(perQuestion))
		for i, q := range pending.Questions {
			if reply, ok := perQuestion[i]; ok && strings.TrimSpace(reply) != "" {
				answers = append(answers, parseSingleQuestionText(q, reply))
			}
		}
		if len(answers) > 0 {
			return Resolution{Status: StatusAnswered, Answers: answers}, nil
		}
	}

	// Fallback: attach the full reply as custom text on the first question so the
	// LLM receives the user's complete message verbatim.
	return Resolution{
		Status: StatusAnswered,
		Answers: []QuestionAnswer{
			{
				QuestionID: pending.Questions[0].ID,
				Question:   pending.Questions[0].Question,
				CustomText: trimmed,
			},
		},
	}, nil
}

func parseSingleQuestionText(q QuestionItem, text string) QuestionAnswer {
	ans := QuestionAnswer{
		QuestionID: q.ID,
		Question:   q.Question,
	}
	if len(q.Options) == 0 {
		ans.CustomText = text
		return ans
	}
	// Exact label match
	for _, opt := range q.Options {
		if strings.EqualFold(strings.TrimSpace(opt.Label), text) {
			ans.Selected = []string{opt.Label}
			return ans
		}
	}
	// Option index match ("1" or multi-select "1, 3" / "1、2" / "1 2")
	tokens := strings.FieldsFunc(text, func(r rune) bool {
		return r == ',' || r == '，' || r == '、' || r == ';' || r == '；' || r == ' ' || r == '\t'
	})
	if len(tokens) > 0 && (q.MultiSelect || len(tokens) == 1) {
		selected := make([]string, 0, len(tokens))
		seen := make(map[int]struct{}, len(tokens))
		allValid := true
		for _, tok := range tokens {
			n, err := strconv.Atoi(tok)
			if err != nil || n < 1 || n > len(q.Options) {
				allValid = false
				break
			}
			if _, dup := seen[n]; dup {
				continue
			}
			seen[n] = struct{}{}
			selected = append(selected, q.Options[n-1].Label)
		}
		if allValid && len(selected) > 0 {
			ans.Selected = selected
			return ans
		}
	}
	ans.CustomText = text
	return ans
}

func clonePendingQuestion(q PendingQuestion) PendingQuestion {
	cp := q
	if q.Questions != nil {
		cp.Questions = make([]QuestionItem, len(q.Questions))
		for i, item := range q.Questions {
			itemCopy := item
			if item.Options != nil {
				itemCopy.Options = append([]QuestionOption(nil), item.Options...)
			}
			cp.Questions[i] = itemCopy
		}
	}
	return cp
}

func cloneResolution(r Resolution) Resolution {
	cp := r
	if r.Answers != nil {
		cp.Answers = make([]QuestionAnswer, len(r.Answers))
		for i, ans := range r.Answers {
			ansCopy := ans
			if ans.Selected != nil {
				ansCopy.Selected = append([]string(nil), ans.Selected...)
			}
			cp.Answers[i] = ansCopy
		}
	}
	return cp
}

func (b *Broker) NotifyRequested(q PendingQuestion) {
	b.mu.Lock()
	hooks := append([]Hooks(nil), b.hooks...)
	b.mu.Unlock()
	for _, h := range hooks {
		if h.OnRequested != nil {
			h.OnRequested(q)
		}
	}
}
func (b *Broker) Accept(ctx context.Context, user, sid, id string, res Resolution, source, msg string) error {
	r, changed, err := b.Store.accept(ctx, user, sid, id, res, source, msg)
	if err != nil || !changed {
		return err
	}
	b.mu.Lock()
	hooks := append([]Hooks(nil), b.hooks...)
	b.mu.Unlock()
	for _, h := range hooks {
		if h.OnResolved != nil {
			h.OnResolved(r.PendingQuestion, r.Resolution)
		}
	}
	return nil
}
