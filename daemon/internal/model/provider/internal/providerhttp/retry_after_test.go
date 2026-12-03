package providerhttp

import (
	"net/http"
	"testing"
	"time"
)

func TestParseRetryAfter(t *testing.T) {
	now := time.Date(2026, time.August, 9, 10, 0, 0, 0, time.UTC)
	tests := []struct {
		name string
		raw  string
		want time.Duration
	}{
		{name: "seconds", raw: "7", want: 7 * time.Second},
		{name: "date", raw: now.Add(12 * time.Second).Format(http.TimeFormat), want: 12 * time.Second},
		{name: "expired", raw: now.Add(-time.Second).Format(http.TimeFormat), want: 0},
		{name: "invalid", raw: "later", want: 0},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			if got := ParseRetryAfter(test.raw, now); got != test.want {
				t.Fatalf("ParseRetryAfter(%q)=%v, want %v", test.raw, got, test.want)
			}
		})
	}
}
