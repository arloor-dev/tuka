package agentapp

import (
	"strings"
	"testing"
	"time"
	_ "time/tzdata"

	"google.golang.org/adk/v2/model"
	"google.golang.org/genai"
)

func TestCalendarContextUsesDateAndTimezoneWithoutClockTime(t *testing.T) {
	location, err := time.LoadLocation("Asia/Shanghai")
	if err != nil {
		t.Fatal(err)
	}
	now := time.Date(2026, 8, 23, 23, 1, 9, 0, location)
	got := calendarContext(now)
	want := "当前日期：2026-08-23（星期日）；时区：Asia/Shanghai（CST，UTC+08:00）"
	if got != want {
		t.Fatalf("calendarContext = %q, want %q", got, want)
	}
	if strings.Contains(got, "23:01") || strings.Contains(got, "T23:") {
		t.Fatalf("clock time leaked into calendar context: %q", got)
	}
}

func TestCalendarContextIsStableWithinTheSameDay(t *testing.T) {
	location := time.FixedZone("CST", 8*60*60)
	morning := time.Date(2026, 8, 23, 0, 0, 1, 0, location)
	night := time.Date(2026, 8, 23, 23, 59, 59, 0, location)
	if calendarContext(morning) != calendarContext(night) {
		t.Fatalf("same-day calendar context changed: %q vs %q", calendarContext(morning), calendarContext(night))
	}
	nextDay := time.Date(2026, 8, 24, 0, 0, 1, 0, location)
	if calendarContext(morning) == calendarContext(nextDay) {
		t.Fatalf("next-day calendar context did not change: %q", calendarContext(morning))
	}
}

func TestAppendCalendarContextIsIdempotentAndSuffixOnly(t *testing.T) {
	location := time.FixedZone("CST", 8*60*60)
	now := time.Date(2026, 8, 23, 11, 22, 33, 0, location)
	request := &model.LLMRequest{
		Config: &genai.GenerateContentConfig{
			SystemInstruction: genai.NewContentFromText("stable prefix", genai.RoleUser),
		},
	}
	appendCalendarContext(request, now)
	appendCalendarContext(request, now)
	got := request.Config.SystemInstruction.Parts[0].Text
	want := "stable prefix\n\n" + calendarContext(now)
	if got != want {
		t.Fatalf("system instruction = %q, want %q", got, want)
	}
}
