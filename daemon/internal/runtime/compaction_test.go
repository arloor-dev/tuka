package runtime

import (
	"testing"

	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge"
)

// PrepareCommit runs after the final read and before SQLite takes writeMu.
// The event must remain visible even if its timestamp and invocation collide
// with a covered record. A later uncontended attempt may safely summarize it.
func TestCompactionRechecksEventIDsAtSQLiteCommit(t *testing.T) {
	f := newInterruptedFixture(t)
	f.append("first", "user", userText("q1"), nil)
	f.append("first", interruptedTestAgent, modelText("a1"), nil)
	f.append("second", "user", userText("q2"), nil)
	f.append("second", interruptedTestAgent, modelText("a2"), nil)
	sum := &probeSummarizer{}
	r := compactionbridge.CompactIdle(f.ctx, compactionbridge.IdleOptions{
		Sessions: f.services.Sessions, Session: f.session(), Summarizer: sum,
		PrepareCommit: func(latest session.Session, _ *session.Event, _ []*session.Event) (map[string]any, bool) {
			f.append("first", interruptedTestAgent, modelText("late"), func(e *session.Event) {
				e.Timestamp = latest.Events().At(1).Timestamp
			})
			return nil, true
		},
	})
	stored := f.session()
	if r.Err != nil || r.Compacted || !r.Raced || len(sum.windows) != 1 || stored.Events().Len() != 5 || compactionbridge.LatestCompactionEvent(stored) != nil {
		t.Fatalf("stale summary landed: %+v events=%d", r, stored.Events().Len())
	}
	r = compactionbridge.CompactIdle(f.ctx, compactionbridge.IdleOptions{Sessions: f.services.Sessions, Session: stored, Summarizer: sum})
	if r.Err != nil || !r.Compacted || r.Raced || len(sum.windows) != 2 || len(sum.windows[1]) != 5 || f.session().Events().Len() != 6 {
		t.Fatalf("uncontended attempt: %+v", r)
	}
}
