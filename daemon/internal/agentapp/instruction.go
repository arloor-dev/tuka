package agentapp

import (
	"fmt"
	"strings"
	"time"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/genai"
)

const calendarContextStateKey = "_tukeCalendarContextV1"

var chineseWeekdays = [...]string{"星期日", "星期一", "星期二", "星期三", "星期四", "星期五", "星期六"}

// calendarContext formats the calendar date and timezone suffix appended to the
// assembled system prompt. It omits the clock time and is frozen into session
// state on the first model call so a session crossing midnight never mutates
// its SystemInstruction and invalidates Prompt Cache.
func calendarContext(now time.Time) string {
	if now.Location() == nil {
		now = now.UTC()
	}
	return fmt.Sprintf("当前日期：%s（%s）；时区：%s", now.Format(time.DateOnly), chineseWeekdays[now.Weekday()], formatTimezone(now))
}

func formatTimezone(now time.Time) string {
	locName := now.Location().String()
	abbrev, _ := now.Zone()
	offset := "UTC" + now.Format("-07:00")
	switch {
	case locName != "" && locName != "Local" && locName != abbrev:
		if abbrev != "" && abbrev != locName {
			return locName + "（" + abbrev + "，" + offset + "）"
		}
		return locName + "（" + offset + "）"
	case abbrev != "":
		return abbrev + "（" + offset + "）"
	default:
		return offset
	}
}

func newCalendarBeforeModelCallback(now func() time.Time) llmagent.BeforeModelCallback {
	if now == nil {
		now = time.Now
	}
	return func(ctx agent.Context, request *model.LLMRequest) (*model.LLMResponse, error) {
		appendCalendarSuffix(request, sessionCalendarContext(ctx, now))
		return nil, nil
	}
}

func sessionCalendarContext(ctx agent.Context, now func() time.Time) string {
	if ctx != nil {
		if state := ctx.State(); state != nil {
			if raw, err := state.Get(calendarContextStateKey); err == nil {
				if frozen, ok := raw.(string); ok && frozen != "" {
					return frozen
				}
			}
			suffix := calendarContext(now())
			_ = state.Set(calendarContextStateKey, suffix)
			return suffix
		}
		if state := ctx.ReadonlyState(); state != nil {
			if raw, err := state.Get(calendarContextStateKey); err == nil {
				if frozen, ok := raw.(string); ok && frozen != "" {
					return frozen
				}
			}
		}
	}
	return calendarContext(now())
}

func appendCalendarContext(request *model.LLMRequest, now time.Time) {
	appendCalendarSuffix(request, calendarContext(now))
}

func appendCalendarSuffix(request *model.LLMRequest, suffix string) {
	if request == nil || suffix == "" {
		return
	}
	if request.Config == nil {
		request.Config = &genai.GenerateContentConfig{}
	}
	if request.Config.SystemInstruction == nil {
		request.Config.SystemInstruction = genai.NewContentFromText(suffix, genai.RoleUser)
		return
	}
	parts := request.Config.SystemInstruction.Parts
	if len(parts) == 0 {
		request.Config.SystemInstruction.Parts = []*genai.Part{genai.NewPartFromText(suffix)}
		return
	}
	last := parts[len(parts)-1]
	if last == nil {
		parts[len(parts)-1] = genai.NewPartFromText(suffix)
		return
	}
	if strings.Contains(last.Text, suffix) {
		return
	}
	last.Text = strings.TrimRight(last.Text, "\n") + "\n\n" + suffix
}
