// Package scheduletask stores per-user scheduled agent jobs and fires them
// through the bound Feishu private channel.
package scheduletask

import (
	"errors"
	"fmt"
	"strings"
	"time"
	"unicode/utf8"
)

const (
	KindDaily    = "daily"
	KindWeekdays = "weekdays"
	KindWeekly   = "weekly"

	StatusIdle    = ""
	StatusRunning = "running"
	StatusSuccess = "success"
	StatusError   = "error"
	StatusSkipped = "skipped"

	DefaultTimezone   = "Asia/Shanghai"
	MaxTasksPerUser   = 20
	MaxNameRunes      = 40
	MaxPromptRunes    = 8000
	runningLeaseAfter = 20 * time.Minute
)

var (
	// ErrNotFound reports that the task does not belong to this user.
	ErrNotFound = errors.New("scheduled task not found")
	// ErrNotBound reports that the product user has no Feishu binding.
	ErrNotBound = errors.New("feishu account is not bound")
	// ErrFeishuUnavailable reports that the process has no Feishu channel.
	ErrFeishuUnavailable = errors.New("feishu channel is not configured")
	// ErrAlreadyRunning reports that the task is already executing.
	ErrAlreadyRunning = errors.New("scheduled task is already running")
)

// ValidationError is a user-correctable problem; the API maps it to HTTP 400.
type ValidationError struct{ Message string }

func (e *ValidationError) Error() string { return e.Message }

func validationErrorf(format string, args ...any) error {
	return &ValidationError{Message: fmt.Sprintf(format, args...)}
}

// IsValidationError reports whether err is a ValidationError.
func IsValidationError(err error) bool {
	var target *ValidationError
	return errors.As(err, &target)
}

type PendingOccurrence struct {
	ID      string `json:"occurrenceId"`
	Session string `json:"sessionId"`
	State   string `json:"state"`
	Pause   string `json:"pauseReason,omitempty"`
}

// Task is one scheduled agent job owned by a product user.
type Task struct {
	Pending      []PendingOccurrence `json:"-"`
	OccurrenceID string              `json:"occurrenceId,omitempty"`
	ID           int64
	UserID       string
	Name         string
	Prompt       string
	Kind         string
	TimeOfDay    string
	Weekday      *int
	Timezone     string
	Enabled      bool
	LastRunAt    *time.Time
	NextRunAt    *time.Time
	LastStatus   string
	LastError    string
	LastSession  string
	CreatedAt    time.Time
	UpdatedAt    time.Time
}

// Draft is the user-submitted create/update payload.
type Draft struct {
	Name      string
	Prompt    string
	Kind      string
	TimeOfDay string
	Weekday   *int
	Timezone  string
	Enabled   bool
}

func normalizeDraft(draft Draft) (Draft, error) {
	draft.Name = strings.TrimSpace(draft.Name)
	draft.Prompt = strings.TrimSpace(draft.Prompt)
	draft.Kind = strings.TrimSpace(draft.Kind)
	draft.TimeOfDay = strings.TrimSpace(draft.TimeOfDay)
	draft.Timezone = strings.TrimSpace(draft.Timezone)
	if draft.Name == "" {
		return Draft{}, validationErrorf("请填写任务名称")
	}
	if utf8.RuneCountInString(draft.Name) > MaxNameRunes {
		return Draft{}, validationErrorf("任务名称不能超过 %d 个字符", MaxNameRunes)
	}
	if draft.Prompt == "" {
		return Draft{}, validationErrorf("请填写任务指令")
	}
	if utf8.RuneCountInString(draft.Prompt) > MaxPromptRunes {
		return Draft{}, validationErrorf("任务指令不能超过 %d 个字符", MaxPromptRunes)
	}
	switch draft.Kind {
	case KindDaily, KindWeekdays, KindWeekly:
	default:
		return Draft{}, validationErrorf("调度类型必须是 daily、weekdays 或 weekly")
	}
	if _, _, err := parseTimeOfDay(draft.TimeOfDay); err != nil {
		return Draft{}, err
	}
	if draft.Kind == KindWeekly {
		if draft.Weekday == nil {
			return Draft{}, validationErrorf("每周任务需要选择星期")
		}
		if *draft.Weekday < 0 || *draft.Weekday > 6 {
			return Draft{}, validationErrorf("星期必须是 0（周日）到 6（周六）")
		}
	} else {
		draft.Weekday = nil
	}
	if draft.Timezone == "" {
		draft.Timezone = DefaultTimezone
	}
	if _, err := time.LoadLocation(draft.Timezone); err != nil {
		return Draft{}, validationErrorf("时区无效")
	}
	return draft, nil
}

func parseTimeOfDay(value string) (hour, minute int, err error) {
	parsed, parseErr := time.Parse("15:04", value)
	if parseErr != nil {
		return 0, 0, validationErrorf("时间必须是 HH:MM")
	}
	return parsed.Hour(), parsed.Minute(), nil
}

// NextRunAt returns the first occurrence strictly after `after` in the task timezone.
func NextRunAt(kind, timeOfDay string, weekday *int, timezone string, after time.Time) (time.Time, error) {
	if timezone == "" {
		timezone = DefaultTimezone
	}
	location, err := time.LoadLocation(timezone)
	if err != nil {
		return time.Time{}, validationErrorf("时区无效")
	}
	hour, minute, err := parseTimeOfDay(timeOfDay)
	if err != nil {
		return time.Time{}, err
	}
	local := after.In(location)
	candidate := time.Date(local.Year(), local.Month(), local.Day(), hour, minute, 0, 0, location)
	if !candidate.After(local) {
		candidate = candidate.AddDate(0, 0, 1)
	}
	for i := 0; i < 8; i++ {
		if matchesKind(kind, weekday, candidate) {
			return candidate.UTC(), nil
		}
		candidate = candidate.AddDate(0, 0, 1)
	}
	return time.Time{}, validationErrorf("无法计算下次运行时间")
}

func matchesKind(kind string, weekday *int, at time.Time) bool {
	switch kind {
	case KindDaily:
		return true
	case KindWeekdays:
		wd := at.Weekday()
		return wd >= time.Monday && wd <= time.Friday
	case KindWeekly:
		if weekday == nil {
			return false
		}
		return int(at.Weekday()) == *weekday
	default:
		return false
	}
}

// ScheduleLabel is the Chinese summary shown in clients.
func ScheduleLabel(kind, timeOfDay string, weekday *int) string {
	switch kind {
	case KindWeekdays:
		return "每个工作日 " + timeOfDay
	case KindWeekly:
		return weeklyLabel(weekday) + " " + timeOfDay
	default:
		return "每天 " + timeOfDay
	}
}

// sessionTitle appends a month-day hour stamp to the task name so each run's
// session stays distinguishable in session lists.
func sessionTitle(taskName string, at time.Time, timezone string) string {
	name := strings.TrimSpace(taskName)
	location, err := time.LoadLocation(strings.TrimSpace(timezone))
	if err != nil || strings.TrimSpace(timezone) == "" {
		location, err = time.LoadLocation(DefaultTimezone)
		if err != nil {
			location = time.UTC
		}
	}
	stamp := at.In(location).Format("01-02 15")
	if name == "" {
		return stamp
	}
	return name + " " + stamp
}

func weeklyLabel(weekday *int) string {
	if weekday == nil {
		return "每周"
	}
	names := []string{"每周日", "每周一", "每周二", "每周三", "每周四", "每周五", "每周六"}
	if *weekday < 0 || *weekday >= len(names) {
		return "每周"
	}
	return names[*weekday]
}
