package scheduletask

import (
	"testing"
	"time"
)

func TestNextRunAtDaily(t *testing.T) {
	loc, err := time.LoadLocation(DefaultTimezone)
	if err != nil {
		t.Fatal(err)
	}
	after := time.Date(2026, 8, 27, 8, 0, 0, 0, loc)
	next, err := NextRunAt(KindDaily, "08:30", nil, DefaultTimezone, after)
	if err != nil {
		t.Fatal(err)
	}
	got := next.In(loc)
	if got.Hour() != 8 || got.Minute() != 30 || got.Day() != 27 {
		t.Fatalf("next = %s", got)
	}

	afterSame := time.Date(2026, 8, 27, 8, 30, 0, 0, loc)
	next, err = NextRunAt(KindDaily, "08:30", nil, DefaultTimezone, afterSame)
	if err != nil {
		t.Fatal(err)
	}
	got = next.In(loc)
	if got.Day() != 28 {
		t.Fatalf("same-instant next = %s", got)
	}
}

func TestNextRunAtWeekdaysSkipsWeekend(t *testing.T) {
	loc, err := time.LoadLocation(DefaultTimezone)
	if err != nil {
		t.Fatal(err)
	}
	// 2026-08-28 is Friday.
	after := time.Date(2026, 8, 28, 16, 0, 0, 0, loc)
	next, err := NextRunAt(KindWeekdays, "08:30", nil, DefaultTimezone, after)
	if err != nil {
		t.Fatal(err)
	}
	got := next.In(loc)
	if got.Weekday() != time.Monday || got.Day() != 31 {
		t.Fatalf("weekday next = %s (%s)", got, got.Weekday())
	}
}

func TestNextRunAtWeekly(t *testing.T) {
	loc, err := time.LoadLocation(DefaultTimezone)
	if err != nil {
		t.Fatal(err)
	}
	wednesday := 3
	after := time.Date(2026, 8, 27, 9, 0, 0, 0, loc) // Thursday
	next, err := NextRunAt(KindWeekly, "09:00", &wednesday, DefaultTimezone, after)
	if err != nil {
		t.Fatal(err)
	}
	got := next.In(loc)
	if got.Weekday() != time.Wednesday || got.Day() != 2 || got.Month() != time.September {
		t.Fatalf("weekly next = %s (%s)", got, got.Weekday())
	}
}

func TestNormalizeDraft(t *testing.T) {
	weekday := 1
	draft, err := normalizeDraft(Draft{
		Name: "  早报  ", Prompt: "总结行情", Kind: KindWeekly,
		TimeOfDay: "08:30", Weekday: &weekday,
	})
	if err != nil {
		t.Fatal(err)
	}
	if draft.Name != "早报" || draft.Timezone != DefaultTimezone || draft.Weekday == nil || *draft.Weekday != 1 {
		t.Fatalf("draft = %#v", draft)
	}
	if _, err := normalizeDraft(Draft{Name: "早报", Prompt: "x", Kind: KindDaily, TimeOfDay: "25:00"}); err == nil {
		t.Fatal("invalid time accepted")
	}
	if _, err := normalizeDraft(Draft{Name: "早报", Prompt: "x", Kind: KindWeekly, TimeOfDay: "08:30"}); err == nil {
		t.Fatal("weekly without weekday accepted")
	}
}

func TestScheduleLabel(t *testing.T) {
	weekday := 1
	if got := ScheduleLabel(KindWeekdays, "08:30", nil); got != "每个工作日 08:30" {
		t.Fatalf("weekdays = %q", got)
	}
	if got := ScheduleLabel(KindWeekly, "09:00", &weekday); got != "每周一 09:00" {
		t.Fatalf("weekly = %q", got)
	}
	if got := ScheduleLabel(KindDaily, "07:00", nil); got != "每天 07:00" {
		t.Fatalf("daily = %q", got)
	}
}

func TestSessionTitle(t *testing.T) {
	at := time.Date(2026, 12, 15, 1, 30, 0, 0, time.UTC)
	if got := sessionTitle("早报", at, DefaultTimezone); got != "早报 12-15 09" {
		t.Fatalf("title = %q", got)
	}
	if got := sessionTitle("早报", at, "UTC"); got != "早报 12-15 01" {
		t.Fatalf("utc title = %q", got)
	}
	if got := sessionTitle("早报", at, ""); got != "早报 12-15 09" {
		t.Fatalf("default timezone title = %q", got)
	}
}
