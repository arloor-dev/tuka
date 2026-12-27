package api

import (
	"errors"
	"net/http"
	"strconv"
	"time"

	"github.com/arloor/tuka/daemon/internal/scheduletask"
)

type scheduleRequest struct {
	Name         string `json:"name"`
	Prompt       string `json:"prompt"`
	ScheduleKind string `json:"scheduleKind"`
	TimeOfDay    string `json:"timeOfDay"`
	Weekday      *int   `json:"weekday"`
	Timezone     string `json:"timezone"`
	Enabled      *bool  `json:"enabled"`
}

// ScheduleView is the client projection of one scheduled task.
type ScheduleView struct {
	Pending       []scheduletask.PendingOccurrence `json:"pendingOccurrences,omitempty"`
	ID            int64                            `json:"id"`
	Name          string                           `json:"name"`
	Prompt        string                           `json:"prompt"`
	ScheduleKind  string                           `json:"scheduleKind"`
	TimeOfDay     string                           `json:"timeOfDay"`
	Weekday       *int                             `json:"weekday,omitempty"`
	Timezone      string                           `json:"timezone"`
	Enabled       bool                             `json:"enabled"`
	ScheduleLabel string                           `json:"scheduleLabel"`
	LastRunAt     string                           `json:"lastRunAt,omitempty"`
	NextRunAt     string                           `json:"nextRunAt,omitempty"`
	LastStatus    string                           `json:"lastStatus,omitempty"`
	LastError     string                           `json:"lastError,omitempty"`
	LastSessionID string                           `json:"lastSessionId,omitempty"`
	CreatedAt     string                           `json:"createdAt"`
	UpdatedAt     string                           `json:"updatedAt"`
}

func scheduleView(task scheduletask.Task) ScheduleView {
	view := ScheduleView{
		Pending:       task.Pending,
		ID:            task.ID,
		Name:          task.Name,
		Prompt:        task.Prompt,
		ScheduleKind:  task.Kind,
		TimeOfDay:     task.TimeOfDay,
		Weekday:       task.Weekday,
		Timezone:      task.Timezone,
		Enabled:       task.Enabled,
		ScheduleLabel: scheduletask.ScheduleLabel(task.Kind, task.TimeOfDay, task.Weekday),
		LastStatus:    task.LastStatus,
		LastError:     task.LastError,
		LastSessionID: task.LastSession,
		CreatedAt:     task.CreatedAt.UTC().Format(time.RFC3339Nano),
		UpdatedAt:     task.UpdatedAt.UTC().Format(time.RFC3339Nano),
	}
	if task.LastRunAt != nil {
		view.LastRunAt = task.LastRunAt.UTC().Format(time.RFC3339Nano)
	}
	if task.NextRunAt != nil {
		view.NextRunAt = task.NextRunAt.UTC().Format(time.RFC3339Nano)
	}
	return view
}

func (s *Server) schedulesEnabled(w http.ResponseWriter) bool {
	if s.cfg.Schedules == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "定时任务功能未启用")
		return false
	}
	return true
}

func (s *Server) scheduleID(w http.ResponseWriter, request *http.Request) (int64, bool) {
	id, err := strconv.ParseInt(request.PathValue("id"), 10, 64)
	if err != nil || id < 1 {
		writeError(w, http.StatusNotFound, "not_found", "定时任务不存在")
		return 0, false
	}
	return id, true
}

func (s *Server) listSchedules(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok || !s.schedulesEnabled(w) {
		return
	}
	records, err := s.cfg.Schedules.List(request.Context(), userID)
	if err != nil {
		s.internalError(w, "list scheduled tasks", err)
		return
	}
	views := make([]ScheduleView, 0, len(records))
	for _, record := range records {
		views = append(views, scheduleView(record))
	}
	writeJSON(w, http.StatusOK, map[string]any{"schedules": views})
}

func (s *Server) getSchedule(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok || !s.schedulesEnabled(w) {
		return
	}
	id, ok := s.scheduleID(w, request)
	if !ok {
		return
	}
	record, err := s.cfg.Schedules.Get(request.Context(), userID, id)
	if err != nil {
		s.writeScheduleError(w, "get scheduled task", err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"schedule": scheduleView(record)})
}

func (s *Server) createSchedule(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok || !s.schedulesEnabled(w) {
		return
	}
	draft, ok := s.parseScheduleDraft(w, request, true)
	if !ok {
		return
	}
	record, err := s.cfg.Schedules.Create(request.Context(), userID, draft)
	if err != nil {
		s.writeScheduleError(w, "create scheduled task", err)
		return
	}
	writeJSON(w, http.StatusCreated, map[string]any{"schedule": scheduleView(record)})
}

func (s *Server) updateSchedule(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok || !s.schedulesEnabled(w) {
		return
	}
	id, ok := s.scheduleID(w, request)
	if !ok {
		return
	}
	draft, ok := s.parseScheduleDraft(w, request, false)
	if !ok {
		return
	}
	record, err := s.cfg.Schedules.Update(request.Context(), userID, id, draft)
	if err != nil {
		s.writeScheduleError(w, "update scheduled task", err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"schedule": scheduleView(record)})
}

func (s *Server) deleteSchedule(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok || !s.schedulesEnabled(w) {
		return
	}
	id, ok := s.scheduleID(w, request)
	if !ok {
		return
	}
	if err := s.cfg.Schedules.Delete(request.Context(), userID, id); err != nil {
		s.writeScheduleError(w, "delete scheduled task", err)
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func (s *Server) runSchedule(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok || !s.schedulesEnabled(w) {
		return
	}
	id, ok := s.scheduleID(w, request)
	if !ok {
		return
	}
	record, err := s.cfg.Schedules.RunNow(request.Context(), userID, id)
	if err != nil {
		s.writeScheduleError(w, "run scheduled task", err)
		return
	}
	writeJSON(w, http.StatusAccepted, map[string]any{"schedule": scheduleView(record)})
}

func (s *Server) parseScheduleDraft(w http.ResponseWriter, request *http.Request, creating bool) (scheduletask.Draft, bool) {
	var body scheduleRequest
	if err := decodeJSON(request.Body, 16<<10, &body); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_argument", "请求必须是包含任务字段的 JSON")
		return scheduletask.Draft{}, false
	}
	enabled := creating
	if body.Enabled != nil {
		enabled = *body.Enabled
	}
	return scheduletask.Draft{
		Name:      body.Name,
		Prompt:    body.Prompt,
		Kind:      body.ScheduleKind,
		TimeOfDay: body.TimeOfDay,
		Weekday:   body.Weekday,
		Timezone:  body.Timezone,
		Enabled:   enabled,
	}, true
}

func (s *Server) writeScheduleError(w http.ResponseWriter, operation string, err error) {
	switch {
	case scheduletask.IsValidationError(err):
		writeError(w, http.StatusBadRequest, "invalid_argument", err.Error())
	case errors.Is(err, scheduletask.ErrNotFound):
		writeError(w, http.StatusNotFound, "not_found", "定时任务不存在")
	case errors.Is(err, scheduletask.ErrNotBound):
		writeError(w, http.StatusConflict, "feishu_unbound", "请先绑定飞书，定时任务的运行结果会发送到飞书私聊")
	case errors.Is(err, scheduletask.ErrAlreadyRunning):
		writeError(w, http.StatusConflict, "already_running", "任务正在执行，请稍后再试")
	case errors.Is(err, scheduletask.ErrFeishuUnavailable):
		writeError(w, http.StatusServiceUnavailable, "unavailable", "飞书通道未启用，无法投递结果")
	default:
		s.internalError(w, operation, err)
	}
}
