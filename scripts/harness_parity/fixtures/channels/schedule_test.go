package harness

import (
	"path/filepath"
	"testing"

	"github.com/arloor/tuka/daemon/internal/api"
	"github.com/arloor/tuka/daemon/internal/channeltest"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"google.golang.org/adk/v2/session"
)

func TestHarnessLocalSchedule(t *testing.T) {
	ctx := t.Context()
	sv, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "test.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer sv.Close()
	turn := channeltest.New(t, sv.Sessions, "local-scheduled-input", "local-scheduled-answer")
	r := &hybridScheduleRunner{appName: "tuka", sessions: sv.Sessions, defaultModel: "deepseek", runtimes: map[string]api.ModelRuntime{"deepseek": {Runner: turn.Runner}}}
	id, err := r.RunScheduled(ctx, "occurrence-1", "owner", "", "morning", "scheduled", "local-scheduled-input")
	if err != nil {
		t.Fatal(err)
	}
	s, err := sv.Sessions.Get(ctx, &session.GetRequest{AppName: "tuka", UserID: "owner", SessionID: id})
	if err != nil {
		t.Fatal(err)
	}
	for key, value := range map[string]string{"scheduleOccurrence": "occurrence-1", "source": "schedule", "modelProvider": "deepseek"} {
		if got, err := s.Session.State().Get(key); err != nil || got != value {
			t.Fatal("scheduled session lost", key)
		}
	}
	turn.Check(t, "owner", id, 0)
}
