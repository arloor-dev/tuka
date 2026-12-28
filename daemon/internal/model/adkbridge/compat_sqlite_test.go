package adkbridge

import (
	"database/sql"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/contextusage"
	"google.golang.org/adk/v2/agent"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/adk/v2/session/database"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
	"gorm.io/driver/sqlite"
)

func openCompatSQLite(t *testing.T, path string) (*sql.DB, session.Service) {
	t.Helper()
	db, err := sql.Open(sqlite.DriverName, path)
	if err != nil {
		t.Fatal(err)
	}
	store, err := database.NewSessionService(sqlite.Dialector{Conn: db})
	if err != nil {
		_ = db.Close()
		t.Fatal(err)
	}
	if err := database.AutoMigrate(store); err != nil {
		_ = db.Close()
		t.Fatal(err)
	}
	return db, store
}

// TestSQLiteBidirectionalFixture creates or verifies/continues synthetic SQLite
// session fixtures across ADK/GenAI upgrades when TUKA_COMPAT_DB and
// TUKA_COMPAT_MODE (write|verify_continue|rollback) are set. When unset it validates
// round-trip in a temp directory.
func TestSQLiteBidirectionalFixture(t *testing.T) {
	dbPath := os.Getenv("TUKA_COMPAT_DB")
	mode := os.Getenv("TUKA_COMPAT_MODE")
	if dbPath == "" {
		dbPath = filepath.Join(t.TempDir(), "compat.db")
		runWriteCompatFixture(t, dbPath, "self")
		runVerifyCompatFixture(t, dbPath, "self-check")
		return
	}
	switch mode {
	case "write":
		runWriteCompatFixture(t, dbPath, "writer")
	case "verify_continue":
		runVerifyCompatFixture(t, dbPath, "continuation")
	case "rollback":
		runVerifyCompatFixture(t, dbPath, "verifier")
	default:
		t.Fatalf("unknown TUKA_COMPAT_MODE=%q", mode)
	}
}

func runWriteCompatFixture(t *testing.T, dbPath, label string) {
	t.Helper()
	ctx := t.Context()
	db, store := openCompatSQLite(t, dbPath)
	defer func() { _ = db.Close() }()
	base := time.Date(2026, 12, 1, 10, 0, 0, 0, time.UTC)

	appendEv := func(sess session.Session, ev *session.Event) {
		if err := store.AppendEvent(ctx, sess, ev); err != nil {
			t.Fatalf("append %s: %v", ev.ID, err)
		}
	}

	// 1. Uncompacted session with tool call + signature + response.
	c1, err := store.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "u", SessionID: "uncompacted"})
	if err != nil {
		t.Fatal(err)
	}
	appendEv(c1.Session, &session.Event{ID: "u1", InvocationID: "inv1", Author: "user", Timestamp: base, LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText("UNCOMPACTED_U1", genai.RoleUser)}})
	appendEv(c1.Session, &session.Event{ID: "fc1", InvocationID: "inv1", Author: "agent", Timestamp: base.Add(time.Second), LLMResponse: adkmodel.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{ID: "call-1", Name: "lookup", Args: map[string]any{"q": "x"}}, ThoughtSignature: []byte("sig-1")}}}}})
	appendEv(c1.Session, &session.Event{ID: "fr1", InvocationID: "inv1", Author: "agent", Timestamp: base.Add(2 * time.Second), LLMResponse: adkmodel.LLMResponse{Content: &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{ID: "call-1", Name: "lookup", Response: map[string]any{"res": "ok"}}}}}}})
	appendEv(c1.Session, &session.Event{ID: "a1", InvocationID: "inv1", Author: "agent", Timestamp: base.Add(3 * time.Second), LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText("UNCOMPACTED_A1", genai.RoleModel)}})

	// 2. Compacted session with ExcludedEvents (EventRef) and post-range event.
	c2, err := store.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "u", SessionID: "compacted-excluded"})
	if err != nil {
		t.Fatal(err)
	}
	appendEv(c2.Session, &session.Event{ID: "cu1", InvocationID: "cinv1", Author: "user", Timestamp: base, LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText("COVERED_U1", genai.RoleUser)}})
	appendEv(c2.Session, &session.Event{ID: "cx", InvocationID: "cinv1", Author: "agent", Timestamp: base.Add(time.Second), LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText("EXCLUDED_X_MARKER", genai.RoleModel)}})
	appendEv(c2.Session, &session.Event{ID: "ca1", InvocationID: "cinv1", Author: "agent", Timestamp: base.Add(2 * time.Second), LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText("COVERED_A1", genai.RoleModel)}})
	appendEv(c2.Session, &session.Event{ID: "cn", InvocationID: "cinv2", Author: "user", Timestamp: base.Add(5 * time.Second), LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText("OUTSIDE_N_MARKER", genai.RoleUser)}})
	cp := &session.Event{
		ID: "cp-1", InvocationID: "comp-1", Author: "agent", Timestamp: base.Add(2 * time.Second),
		Actions: session.EventActions{
			Compaction: &session.EventCompaction{
				StartTimestamp:   base,
				EndTimestamp:     base.Add(2 * time.Second),
				ExcludedEvents:   []session.EventRef{{InvocationID: "cinv1", Timestamp: base.Add(time.Second)}},
				CompactedContent: genai.NewContentFromText("COMPAT_SUMMARY_S1_"+label, genai.RoleUser),
			},
		},
	}
	appendEv(c2.Session, cp)

	// 3. Interrupted tool call session (paired with synthetic error response).
	c3, err := store.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "u", SessionID: "interrupted"})
	if err != nil {
		t.Fatal(err)
	}
	appendEv(c3.Session, &session.Event{ID: "iu1", InvocationID: "iinv1", Author: "user", Timestamp: base, LLMResponse: adkmodel.LLMResponse{Content: genai.NewContentFromText("INTERRUPTED_U1", genai.RoleUser)}})
	appendEv(c3.Session, &session.Event{ID: "ifc1", InvocationID: "iinv1", Author: "agent", Timestamp: base.Add(time.Second), LLMResponse: adkmodel.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{ID: "int-1", Name: "shell", Args: map[string]any{"cmd": "sleep"}}}}}}})
	appendEv(c3.Session, &session.Event{ID: "ifr1", InvocationID: "iinv1", Author: "agent", Timestamp: base.Add(2 * time.Second), LLMResponse: adkmodel.LLMResponse{Content: &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{ID: "int-1", Name: "shell", Response: map[string]any{"error": "interrupted"}}}}}}})
	t.Logf("wrote compat fixture db=%s label=%s", dbPath, label)
}

func runVerifyCompatFixture(t *testing.T, dbPath, label string) {
	t.Helper()
	ctx := t.Context()
	db, store := openCompatSQLite(t, dbPath)
	defer func() { _ = db.Close() }()

	// 1. Verify uncompacted session can be read, preserves tool signature, and can continue + compact.
	g1, err := store.Get(ctx, &session.GetRequest{AppName: "app", UserID: "u", SessionID: "uncompacted"})
	if err != nil {
		t.Fatalf("get uncompacted: %v", err)
	}
	sawSig := false
	for ev := range g1.Session.Events().All() {
		if ev.Content != nil {
			for _, p := range ev.Content.Parts {
				if p.FunctionCall != nil && p.FunctionCall.ID == "call-1" && string(p.ThoughtSignature) == "sig-1" {
					sawSig = true
				}
			}
		}
	}
	if !sawSig {
		t.Fatal("uncompacted session lost ThoughtSignature across SQLite reopen")
	}

	// 2. Verify compacted-excluded session preserves summary + excluded-X + outside-N without leaking covered raw turns.
	g2, err := store.Get(ctx, &session.GetRequest{AppName: "app", UserID: "u", SessionID: "compacted-excluded"})
	if err != nil {
		t.Fatalf("get compacted-excluded: %v", err)
	}
	eff := compactionbridge.EffectiveEvents(g2.Session)
	var effJoined strings.Builder
	for _, ev := range eff {
		if ev.Content != nil {
			for _, p := range ev.Content.Parts {
				effJoined.WriteString(p.Text)
				effJoined.WriteByte('\n')
			}
		}
	}
	effStr := effJoined.String()
	for _, want := range []string{"COMPAT_SUMMARY_S1_", "EXCLUDED_X_MARKER", "OUTSIDE_N_MARKER"} {
		if strings.Count(effStr, want) != 1 {
			t.Fatalf("compacted-excluded effective history missing %q: %s", want, effStr)
		}
	}
	for _, dropped := range []string{"COVERED_U1", "COVERED_A1"} {
		if strings.Contains(effStr, dropped) {
			t.Fatalf("compacted-excluded leaked covered event %q: %s", dropped, effStr)
		}
	}

	// 3. Verify interrupted session can continue via Runner without re-executing tools.
	reply := []tukamodel.StreamEvent{
		{Type: tukamodel.EventTextStart},
		{Type: tukamodel.EventTextDelta, Delta: "continued-" + label},
		{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}},
	}
	backend := &recordingBackend{events: reply}
	b := &Bridge{Backend: backend, DefaultModel: "fixture", ContextEstimator: &contextusage.Estimator{}, CompactionThreshold: 100_000}
	root, err := agentapp.New(agentapp.Config{Name: "agent", Model: b, Instruction: "sys"})
	if err != nil {
		t.Fatal(err)
	}
	run, err := runner.New(runner.Config{
		AppName: "app", Agent: root, SessionService: store,
		Compaction: compactionbridge.RunnerConfig(&compaction.Config{TokenThreshold: 100_000, Summarizer: &recordingSummarizer{}}),
	})
	if err != nil {
		t.Fatal(err)
	}
	for _, err := range run.Run(ctx, "u", "compacted-excluded", genai.NewContentFromText("follow-"+label, genai.RoleUser), agent.RunConfig{}) {
		if err != nil {
			t.Fatalf("continue compacted-excluded: %v", err)
		}
	}
	var outgoing strings.Builder
	for _, m := range backend.request.Messages {
		outgoing.WriteString(m.Content)
	}
	for _, marker := range []string{"COMPAT_SUMMARY_S1_", "EXCLUDED_X_MARKER", "OUTSIDE_N_MARKER", "follow-" + label} {
		if strings.Count(outgoing.String(), marker) != 1 {
			t.Fatalf("resumed request must contain %q exactly once: %s", marker, outgoing.String())
		}
	}
	if strings.Contains(outgoing.String(), "COVERED_") {
		t.Fatal("resumed request leaked a covered raw turn")
	}
	for _, err := range run.Run(ctx, "u", "interrupted", genai.NewContentFromText("resume-"+label, genai.RoleUser), agent.RunConfig{}) {
		if err != nil {
			t.Fatalf("continue interrupted: %v", err)
		}
	}
	calls, responses := 0, 0
	for _, m := range backend.request.Messages {
		for _, call := range m.ToolCalls {
			if call.ID == "int-1" && call.Name == "shell" {
				calls++
			}
		}
		if m.ToolCallID == "int-1" && strings.Contains(m.Content, "interrupted") {
			responses++
		}
	}
	if calls != 1 || responses != 1 {
		t.Fatalf("interrupted tool replay: calls=%d responses=%d", calls, responses)
	}
	// When rolling back, the other version has already written a checkpoint.
	if latest := compactionbridge.LatestCompactionEvent(g1.Session); latest != nil {
		effective := compactionbridge.EffectiveEvents(g1.Session)
		if len(effective) != 1 || effective[0].Content == nil || len(effective[0].Content.Parts) != 1 || effective[0].Content.Parts[0].Text != "compacted history" {
			t.Fatal("failed to replay the checkpoint written by the other version")
		}
		return
	}
	// Also append a new checkpoint on uncompacted session using CompactIdle.
	if res := compactionbridge.CompactIdle(ctx, compactionbridge.IdleOptions{
		Sessions: store, Session: g1.Session, Summarizer: &recordingSummarizer{},
	}); !res.Compacted {
		t.Fatalf("compact uncompacted session failed: %+v", res)
	}
	t.Logf("verified and continued compat fixture db=%s label=%s", dbPath, label)
}
