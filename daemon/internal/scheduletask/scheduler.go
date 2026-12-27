package scheduletask

import (
	"context"
	"encoding/json"
	"errors"
	"log/slog"
	"os"
	"reflect"
	"strings"
	"time"

	"github.com/arloor/tuka/daemon/internal/sessionrun"
)

const (
	defaultTickInterval = 15 * time.Second
	defaultClaimLimit   = 2
)

// Runner executes one due task. When openID is non-empty, implementations
// also push the streamed output to Feishu; when openID is empty, the run
// persists a local session with source=schedule for Desktop viewing.
type Runner interface {
	RunScheduled(ctx context.Context, occurrenceID, ownerUserID, openID, taskName, sessionTitle, prompt string) (sessionID string, err error)
}

// Scheduler claims due tasks and executes them in the background.
type Scheduler struct {
	Runs       *sessionrun.Controller
	App        string
	service    *Service
	runner     Runner
	logger     *slog.Logger
	interval   time.Duration
	limit      int
	onFinished func(task Task, status, sessionID, lastError string)
}

// NewScheduler builds the in-process scheduled task worker.
func NewScheduler(service *Service, runner Runner, logger *slog.Logger) *Scheduler {
	if logger == nil {
		logger = slog.Default()
	}
	return &Scheduler{
		service:  service,
		runner:   runner,
		logger:   logger,
		interval: defaultTickInterval,
		limit:    defaultClaimLimit,
	}
}

// SetOnFinished registers an optional callback notified after each scheduled run completes.
func (s *Scheduler) SetOnFinished(fn func(task Task, status, sessionID, lastError string)) {
	if s != nil {
		s.onFinished = fn
	}
}

// Start ticks until ctx is cancelled.
func (s *Scheduler) Start(ctx context.Context) error {
	if s == nil || s.service == nil {
		return nil
	}
	s.logger.Info("scheduled task worker started", "interval", s.interval)
	s.tick(ctx)
	ticker := time.NewTicker(s.interval)
	defer ticker.Stop()
	for {
		select {
		case <-ctx.Done():
			return nil
		case <-ticker.C:
			s.tick(ctx)
		}
	}
}

// RunNow executes one task immediately without consuming the next scheduled slot.
func (s *Scheduler) RunNow(ctx context.Context, userID string, id int64) (Task, error) {
	if s == nil || s.service == nil || !usableRunner(s.runner) {
		return Task{}, ErrFeishuUnavailable
	}
	task, err := s.service.store.ClaimManual(ctx, strings.TrimSpace(userID), id, s.service.now())
	if err != nil {
		return Task{}, err
	}
	s.logger.Info("manual scheduled task claimed",
		"task_id", task.ID, "user_id", task.UserID, "name", task.Name, "instance", schedulerInstance())
	go s.runOne(context.WithoutCancel(ctx), task)
	return task, nil
}

func (s *Scheduler) tick(ctx context.Context) {
	if ctx.Err() != nil {
		return
	}
	now := s.service.now()
	claimed, err := s.service.store.ClaimDue(ctx, now, s.limit)
	if err != nil {
		s.logger.Warn("claim due scheduled tasks", "error", err)
		return
	}
	for _, task := range claimed {
		s.logger.Info("claimed scheduled task",
			"task_id", task.ID, "user_id", task.UserID, "name", task.Name, "instance", schedulerInstance())
		s.runOne(ctx, task)
	}
}

func (s *Scheduler) runOne(ctx context.Context, task Task) {
	if s.Runs != nil {
		s.Runs.Notify()
		return
	}
	status, lastError, sessionID := s.execute(ctx, task)
	s.settle(ctx, task, status, lastError, sessionID)
}
func (s *Scheduler) ExecuteQueued(ctx context.Context, a sessionrun.Attempt) error {
	var task Task
	if json.Unmarshal(a.Item.Payload, &task) != nil || task.UserID != a.User {
		return sessionrun.Conflict("forbidden")
	}
	if _, e := s.service.Get(ctx, a.User, task.ID); e != nil {
		return e
	}
	status, message, sid := s.execute(ctx, task)
	if status == "deferred" {
		return sessionrun.Conflict("session_busy")
	}
	if sid != "" && sid != a.Session {
		return sessionrun.Conflict("needs_review")
	}
	sid = a.Session
	if e := s.settle(context.WithoutCancel(ctx), task, status, message, sid); e != nil {
		return e
	}
	if status != StatusSuccess {
		return sessionrun.Conflict("schedule_failed")
	}
	return nil
}
func (s *Scheduler) settle(ctx context.Context, task Task, status, lastError, sessionID string) error {
	finishedAt := s.service.now()
	committed, err := s.service.store.finish(ctx, task.UserID, task.ID, task.OccurrenceID, status, lastError, sessionID, finishedAt)
	if err != nil {
		if !errors.Is(err, ErrNotFound) {
			s.logger.Warn("finish scheduled task", "task_id", task.ID, "user_id", task.UserID, "error", err)
			return err
		}
		if !committed {
			return nil
		}
		s.logger.Info("late scheduled occurrence finished without updating the task", "task_id", task.ID)
	}
	if s.onFinished != nil {
		s.onFinished(task, status, sessionID, lastError)
	}
	return nil
}

func (s *Scheduler) execute(ctx context.Context, task Task) (status, lastError, sessionID string) {
	if !usableRunner(s.runner) {
		return StatusError, "定时任务执行器未就绪", ""
	}
	openID := s.service.lookupOpenID(ctx, task.UserID)
	title := sessionTitle(task.Name, s.service.now(), task.Timezone)
	sessionID, err := s.runner.RunScheduled(ctx, task.OccurrenceID, task.UserID, openID, task.Name, title, task.Prompt)
	if err != nil {
		if errors.Is(err, sessionrun.Conflict("session_busy")) && s.Runs != nil {
			return "deferred", "", ""
		}
		if errors.Is(err, context.Canceled) {
			return StatusError, "任务已取消", sessionID
		}
		s.logger.Warn("run scheduled task", "task_id", task.ID, "user_id", task.UserID, "error", err)
		return StatusError, userFacingRunError(err), sessionID
	}
	return StatusSuccess, "", sessionID
}

func userFacingRunError(err error) string {
	if err == nil {
		return ""
	}
	message := strings.TrimSpace(err.Error())
	if message == "" {
		return "定时任务执行失败"
	}
	return message
}

func usableRunner(runner Runner) bool {
	if runner == nil {
		return false
	}
	value := reflect.ValueOf(runner)
	switch value.Kind() {
	case reflect.Chan, reflect.Func, reflect.Interface, reflect.Map, reflect.Pointer, reflect.Slice:
		return !value.IsNil()
	default:
		return true
	}
}

func schedulerInstance() string {
	host, err := os.Hostname()
	if err != nil || strings.TrimSpace(host) == "" {
		return "unknown"
	}
	return host
}
