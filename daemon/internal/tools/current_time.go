package tools

import (
	"context"
	"time"

	"google.golang.org/adk/v2/agent"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
)

// CurrentTimeInput is intentionally empty: the tool reports the server's
// authoritative runtime clock and does not let model input select a timezone.
type CurrentTimeInput struct{}

// CurrentTimeOutput provides both local and UTC representations so the model
// can resolve relative dates without guessing the server's UTC offset.
type CurrentTimeOutput struct {
	LocalTime        string `json:"local_time"`
	UTC              string `json:"utc"`
	Date             string `json:"date"`
	Timezone         string `json:"timezone"`
	ZoneAbbreviation string `json:"zone_abbreviation"`
	UTCOffset        string `json:"utc_offset"`
	UnixSeconds      int64  `json:"unix_seconds"`
}

type currentTimeService struct {
	now func() time.Time
}

func newCurrentTimeService(now func() time.Time) *currentTimeService {
	if now == nil {
		now = time.Now
	}
	return &currentTimeService{now: now}
}

func (s *currentTimeService) CurrentTime(ctx context.Context) (CurrentTimeOutput, error) {
	if err := ctx.Err(); err != nil {
		return CurrentTimeOutput{}, contextToolError("current_time", err)
	}
	current := s.now()
	zone, _ := current.Zone()
	return CurrentTimeOutput{
		LocalTime:        current.Format(time.RFC3339),
		UTC:              current.UTC().Format(time.RFC3339),
		Date:             current.Format(time.DateOnly),
		Timezone:         current.Location().String(),
		ZoneAbbreviation: zone,
		UTCOffset:        current.Format("-07:00"),
		UnixSeconds:      current.Unix(),
	}, nil
}

// NewCurrentTimeTool returns a current_time tool ready for
// llmagent.Config.Tools. The clock is read only when the model invokes it.
func NewCurrentTimeTool() (adktool.Tool, error) {
	service := newCurrentTimeService(time.Now)
	return functiontool.New(functiontool.Config{
		Name: "current_time",
		Description: "Get the server's current date, time, timezone, UTC offset, and Unix timestamp. " +
			"The system prompt already includes today's calendar date and timezone. " +
			"Use this tool only when the request depends on the exact current time of day.",
	}, func(ctx agent.Context, _ CurrentTimeInput) (CurrentTimeOutput, error) {
		return service.CurrentTime(ctx)
	})
}
