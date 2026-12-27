package scheduletask

import (
	"context"
	"log/slog"
	"strings"
	"time"

	"github.com/arloor/tuka/daemon/internal/feishubind"
)

type taskStore interface {
	List(ctx context.Context, userID string) ([]Task, error)
	Get(ctx context.Context, userID string, id int64) (Task, error)
	CountByUser(ctx context.Context, userID string) (int, error)
	Create(ctx context.Context, task Task) (Task, error)
	Update(ctx context.Context, task Task) error
	Delete(ctx context.Context, userID string, id int64) error
	ClaimDue(ctx context.Context, now time.Time, limit int) ([]Task, error)
	ClaimManual(ctx context.Context, userID string, id int64, now time.Time) (Task, error)
	finish(ctx context.Context, userID string, id int64, occurrence, status, lastError, sessionID string, finishedAt time.Time) (bool, error)
}

type binder interface {
	Status(ctx context.Context, userID string) (feishubind.Status, error)
}

// Service validates and persists scheduled tasks.
type Service struct {
	store     taskStore
	binder    binder
	now       func() time.Time
	logger    *slog.Logger
	scheduler *Scheduler
}

// NewService wires SQLite persistence and optional Feishu binding lookup.
func NewService(store *Store, binder *feishubind.Service, logger *slog.Logger) *Service {
	return newService(store, binder, logger)
}

func newService(store taskStore, binder binder, logger *slog.Logger) *Service {
	if logger == nil {
		logger = slog.Default()
	}
	return &Service{store: store, binder: binder, now: func() time.Time { return time.Now().UTC() }, logger: logger}
}

// List returns the user's tasks, newest first.
func (s *Service) List(ctx context.Context, userID string) ([]Task, error) {
	return s.store.List(ctx, strings.TrimSpace(userID))
}

// Get returns one task or ErrNotFound.
func (s *Service) Get(ctx context.Context, userID string, id int64) (Task, error) {
	return s.store.Get(ctx, strings.TrimSpace(userID), id)
}

// Create validates the draft and computes the first next_run_at.
// On desktop Tuka, scheduled tasks may run locally even before Feishu is bound.
func (s *Service) Create(ctx context.Context, userID string, draft Draft) (Task, error) {
	userID = strings.TrimSpace(userID)
	draft, err := normalizeDraft(draft)
	if err != nil {
		return Task{}, err
	}
	count, err := s.store.CountByUser(ctx, userID)
	if err != nil {
		return Task{}, err
	}
	if count >= MaxTasksPerUser {
		return Task{}, validationErrorf("每个用户最多创建 %d 个定时任务", MaxTasksPerUser)
	}
	now := s.now()
	next, err := NextRunAt(draft.Kind, draft.TimeOfDay, draft.Weekday, draft.Timezone, now)
	if err != nil {
		return Task{}, err
	}
	return s.store.Create(ctx, Task{
		UserID:    userID,
		Name:      draft.Name,
		Prompt:    draft.Prompt,
		Kind:      draft.Kind,
		TimeOfDay: draft.TimeOfDay,
		Weekday:   draft.Weekday,
		Timezone:  draft.Timezone,
		Enabled:   draft.Enabled,
		NextRunAt: &next,
		CreatedAt: now,
		UpdatedAt: now,
	})
}

// Update replaces the user-editable fields and recomputes next_run_at.
func (s *Service) Update(ctx context.Context, userID string, id int64, draft Draft) (Task, error) {
	userID = strings.TrimSpace(userID)
	draft, err := normalizeDraft(draft)
	if err != nil {
		return Task{}, err
	}
	current, err := s.store.Get(ctx, userID, id)
	if err != nil {
		return Task{}, err
	}
	now := s.now()
	next, err := NextRunAt(draft.Kind, draft.TimeOfDay, draft.Weekday, draft.Timezone, now)
	if err != nil {
		return Task{}, err
	}
	current.Name = draft.Name
	current.Prompt = draft.Prompt
	current.Kind = draft.Kind
	current.TimeOfDay = draft.TimeOfDay
	current.Weekday = draft.Weekday
	current.Timezone = draft.Timezone
	current.Enabled = draft.Enabled
	current.NextRunAt = &next
	current.UpdatedAt = now
	if err := s.store.Update(ctx, current); err != nil {
		return Task{}, err
	}
	return s.store.Get(ctx, userID, id)
}

// Delete removes one task.
func (s *Service) Delete(ctx context.Context, userID string, id int64) error {
	return s.store.Delete(ctx, strings.TrimSpace(userID), id)
}

// BindScheduler attaches the in-process worker so HTTP clients can trigger a manual run.
func (s *Service) BindScheduler(scheduler *Scheduler) {
	s.scheduler = scheduler
}

// RunNow claims the task immediately and executes it in the background.
func (s *Service) RunNow(ctx context.Context, userID string, id int64) (Task, error) {
	if s.scheduler == nil {
		return Task{}, ErrFeishuUnavailable
	}
	return s.scheduler.RunNow(ctx, userID, id)
}

func (s *Service) lookupOpenID(ctx context.Context, userID string) string {
	if s.binder == nil {
		return ""
	}
	status, err := s.binder.Status(ctx, userID)
	if err != nil || !status.Bound {
		return ""
	}
	return strings.TrimSpace(status.OpenID)
}
