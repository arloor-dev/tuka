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

var chineseWeekdays = [...]string{"星期日", "星期一", "星期二", "星期三", "星期四", "星期五", "星期六"}

// calendarContext is the day-stable suffix appended to the assembled system
// prompt. It includes the local calendar date and timezone but never the clock
// time, so same-day model calls keep a reusable DeepSeek prefix.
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
	return func(_ agent.Context, request *model.LLMRequest) (*model.LLMResponse, error) {
		appendCalendarContext(request, now())
		return nil, nil
	}
}

func appendCalendarContext(request *model.LLMRequest, now time.Time) {
	if request == nil {
		return
	}
	suffix := calendarContext(now)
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
