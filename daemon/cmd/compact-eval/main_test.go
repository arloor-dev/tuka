package main

import (
	"database/sql"
	"encoding/json"
	"io"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contextcompact"
	"github.com/arloor/tuka/daemon/internal/localdb"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
	"gorm.io/driver/sqlite"
)

type stubSession struct {
	id     string
	events []*session.Event
}

func (s stubSession) ID() string                { return s.id }
func (s stubSession) AppName() string           { return "tuka" }
func (s stubSession) UserID() string            { return "local" }
func (s stubSession) State() session.State      { return nil }
func (s stubSession) Events() session.Events    { return sliceEvents(s.events) }
func (s stubSession) LastUpdateTime() time.Time { return time.Time{} }

func textEvent(id, author, text string, ts time.Time) *session.Event {
	var role genai.Role = genai.RoleUser
	if author != "user" {
		role = genai.RoleModel
	}
	return &session.Event{
		ID:          id,
		Author:      author,
		Timestamp:   ts,
		LLMResponse: model.LLMResponse{Content: genai.NewContentFromText(text, role)},
	}
}

func compactionEvent(id string, start, end, ts time.Time, summary string) *session.Event {
	return &session.Event{
		ID:        id,
		Author:    "user",
		Timestamp: ts,
		Actions: session.EventActions{
			Compaction: &session.EventCompaction{
				StartTimestamp:   start,
				EndTimestamp:     end,
				CompactedContent: genai.NewContentFromText(summary, genai.RoleUser),
			},
		},
	}
}

func TestBuildEventSliceModesAndCompactionIndex(t *testing.T) {
	t0 := time.Date(2026, 12, 13, 1, 0, 0, 0, time.UTC)
	events := []*session.Event{
		textEvent("e1", "user", "turn 1", t0),
		textEvent("e2", "assistant", "reply 1", t0.Add(time.Minute)),
		compactionEvent("c1", t0, t0.Add(time.Minute), t0.Add(2*time.Minute), "summary 1"),
		textEvent("e3", "user", "turn 2", t0.Add(3*time.Minute)),
		textEvent("e4", "assistant", "reply 2", t0.Add(4*time.Minute)),
		compactionEvent("c2", t0, t0.Add(4*time.Minute), t0.Add(5*time.Minute), "summary 2"),
	}
	sess := stubSession{id: "s1", events: events}

	// First compaction cutoff reproduces e1, e2 and captures c1 as baseline.
	got1, err := buildEventSlice(sess, "", 1, "effective", 0)
	if err != nil {
		t.Fatalf("compaction-index=1: %v", err)
	}
	if got1.CutoffEventID != "c1" || got1.BaselineText != "summary 1" || len(got1.Events) != 2 {
		t.Fatalf("got1 = %+v, want cutoff=c1 baseline='summary 1' len=2", got1)
	}

	// Second compaction in effective mode keeps [c1, e3, e4] (anchored incremental merge).
	got2Eff, err := buildEventSlice(sess, "", 2, "effective", 0)
	if err != nil {
		t.Fatalf("compaction-index=2 effective: %v", err)
	}
	if got2Eff.CutoffEventID != "c2" || got2Eff.BaselineText != "summary 2" || len(got2Eff.Events) != 3 {
		t.Fatalf("got2Eff = %+v, want cutoff=c2 baseline='summary 2' len=3", got2Eff)
	}
	if got2Eff.Events[0].ID != "c1" || got2Eff.Events[1].ID != "e3" || got2Eff.Events[2].ID != "e4" {
		t.Fatalf("effective order = [%s, %s, %s], want [c1, e3, e4]",
			got2Eff.Events[0].ID, got2Eff.Events[1].ID, got2Eff.Events[2].ID)
	}

	// Second compaction in raw mode skips c1 and keeps [e1, e2, e3, e4].
	got2Raw, err := buildEventSlice(sess, "c2", 0, "raw", 3)
	if err != nil {
		t.Fatalf("before-event=c2 raw max=3: %v", err)
	}
	if len(got2Raw.Events) != 3 || got2Raw.Events[0].ID != "e1" || got2Raw.Events[2].ID != "e3" {
		t.Fatalf("raw capped slice = %+v, want [e1, e2, e3]", got2Raw.Events)
	}
}

func TestSnapshotSQLiteWAL(t *testing.T) {
	dir := t.TempDir()
	src := filepath.Join(dir, "live.db")
	dst := filepath.Join(dir, "snap.db")

	db, err := sql.Open(sqlite.DriverName, "file:"+filepath.ToSlash(src)+"?_journal_mode=WAL")
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = db.Close() }()
	if _, err := db.Exec(`CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT); INSERT INTO items VALUES (1, 'hello');`); err != nil {
		t.Fatal(err)
	}

	if err := localdb.Snapshot(t.Context(), src, dst, nil, nil); err != nil {
		t.Fatalf("snapshotSQLite: %v", err)
	}

	snapDB, err := sql.Open(sqlite.DriverName, "file:"+filepath.ToSlash(dst)+"?mode=ro")
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = snapDB.Close() }()
	var name string
	if err := snapDB.QueryRow(`SELECT name FROM items WHERE id = 1`).Scan(&name); err != nil || name != "hello" {
		t.Fatalf("snapshot query = %q, err=%v; want hello", name, err)
	}
}

func TestBuildModelConfigsFilter(t *testing.T) {
	cfg := localsettings.FileConfig{
		UseGoogleAIStudio: true,
		GoogleAIStudio:    localsettings.ProviderConfig{APIKey: "gm-key"},
		Grok:              localsettings.ProviderConfig{APIKey: "gr-key", Model: "grok-4.7-build-fast"},
		DeepSeek:          localsettings.ProviderConfig{APIKey: "ds-key"},
	}
	got, err := buildModelConfigs(cfg, nil, nil, "grok,gemini")
	if err != nil {
		t.Fatalf("buildModelConfigs: %v", err)
	}
	if len(got) != 2 || got[0].ID != "grok" || got[1].ID != "gemini" {
		t.Fatalf("filtered models = %+v, want [grok, gemini]", got)
	}
	if _, err := buildModelConfigs(cfg, nil, nil, "openai"); err == nil {
		t.Fatal("expected error for unconfigured provider")
	}
}

func TestRenderMarkdownReportFencing(t *testing.T) {
	md := renderMarkdownReport(evalReport{
		GeneratedAt:     "2026-12-13T09:20:00+08:00",
		SessionID:       "sess-1",
		CutoffEventID:   "c1",
		CompactionIndex: 1,
		SliceMode:       "effective",
		PromptKind:      "default",
		InputEventCount: 150,
		BaselineSummary: "baseline text",
		BaselineChars:   13,
		Results: []evalResult{
			{ID: "openai", Model: "gpt-6.3-astra", Thinking: "medium", DurationMs: 12500, PromptTokens: 100000, OutputTokens: 1500, SummaryChars: 20, SummaryText: "has ```` inside"},
			{ID: "deepseek", Model: "deepseek-flash", Thinking: "high", DurationMs: 2, Error: "invalid | item"},
		},
	})
	if !strings.Contains(md, "`````markdown\nhas ```` inside\n`````") {
		t.Fatalf("expected 5-backtick fence around inner 4-backtick summary:\n%s", md)
	}
	if !strings.Contains(md, `error: invalid \| item`) {
		t.Fatalf("expected pipe in error table cell to be escaped:\n%s", md)
	}
	if !strings.Contains(md, "## Baseline (Stored Compaction)") {
		t.Fatalf("missing baseline section:\n%s", md)
	}
}

func TestCompactionModePromptsAndReports(t *testing.T) {
	for sub, want := range map[bool]string{false: contextcompact.CacheSafeForkPromptTemplate, true: contextcompact.CacheSafeForkSubagentPromptTemplate} {
		prompt, _, err := resolvePromptTemplate(cliOptions{subagent: sub})
		if err != nil || prompt != want {
			t.Fatalf("subagent=%v err=%v", sub, err)
		}
	}
	const mode = contextcompact.ModeCacheSafeFork
	report := evalReport{Mode: mode}
	raw, err := json.Marshal(report)
	if err != nil || !strings.Contains(string(raw), `"mode":"`+mode+`"`) || !strings.Contains(renderMarkdownReport(report), mode) {
		t.Errorf("missing report mode %s", mode)
	}
	if err := run(t.Context(), []string{"--mode", "legacy", "--session", "test"}, io.Discard, io.Discard); err == nil || !strings.Contains(err.Error(), "flag provided but not defined: -mode") {
		t.Fatalf("expected retired --mode flag to be rejected, got %v", err)
	}
}
