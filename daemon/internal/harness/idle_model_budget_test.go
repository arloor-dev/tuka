package harness

import (
	"encoding/json"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contextcompact"
	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"google.golang.org/genai"
)

type idleModelTransport http.HandlerFunc

func (f idleModelTransport) RoundTrip(req *http.Request) (*http.Response, error) {
	w := httptest.NewRecorder()
	f(w, req)
	res := w.Result()
	res.Request = req
	return res, nil
}

func TestIdleCompactionUsesSwitchedModelAndSharedCatalog(t *testing.T) {
	for _, tt := range []struct {
		mode            contextcompact.Mode
		retention, want int
	}{{contextcompact.ModeLegacy, 0, 4}, {contextcompact.ModeLegacy, 2, 2}, {contextcompact.ModeLegacy, 10, 4}, {contextcompact.ModeCacheSafeFork, 0, 0}, {contextcompact.ModeCacheSafeFork, 10, 0}} {
		t.Run(fmt.Sprintf("%s_retention_%d", tt.mode, tt.retention), func(t *testing.T) {
			testIdleCompactionWithRetention(t, tt.mode, tt.retention, tt.want)
		})
	}
}

func testIdleCompactionWithRetention(t *testing.T, mode contextcompact.Mode, retention, wantRetained int) {
	t.Helper()
	ctx := t.Context()
	var catalogCalls, summaryCalls, chatCalls atomic.Int32
	const upstream = "https://idle-model.test"
	transport := idleModelTransport(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/v1/models":
			catalogCalls.Add(1)
			_, _ = fmt.Fprint(w, `{"data":[{"id":"gpt-large","context_window":100000},{"id":"gpt-small","context_window":15000}]}`)
		case "/v1/responses":
			var req struct {
				Model string
			}
			if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
				t.Error(err)
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			switch req.Model {
			case "gpt-small":
				if chatCalls.Load() == 0 {
					chatCalls.Add(1)
				} else {
					summaryCalls.Add(1)
				}
			default:
				t.Errorf("unexpected model: %s", req.Model)
			}
			body := fmt.Sprintf(`{"id":"resp-test","model":%q,"status":"completed","output":[{"type":"message","id":"msg-test","role":"assistant","status":"completed","content":[{"type":"output_text","text":"Short response."}]}]}`, req.Model)
			w.Header().Set("Content-Type", "text/event-stream")
			_, _ = fmt.Fprint(w, "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"item_id\":\"msg-test\",\"delta\":\"Short response.\"}\n\n")
			_, _ = fmt.Fprint(w, "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":"+body+"}\n\n")
		default:
			t.Errorf("unexpected provider path: %s", r.URL.Path)
			w.WriteHeader(http.StatusNotFound)
		}
	})

	root := t.TempDir()
	t.Setenv("HOME", root)
	t.Setenv("USERPROFILE", root)
	dataDir := filepath.Join(root, "data")
	dbPath := filepath.Join(dataDir, "tuka.db")
	configPath := filepath.Join(dataDir, "config.json")
	token := strings.Repeat("t", 64)
	if err := os.Mkdir(dataDir, 0700); err != nil {
		t.Fatal(err)
	}
	services, err := tukaruntime.NewPersistentServices(ctx, dbPath)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()
	created, err := services.Sessions.Create(ctx, &session.CreateRequest{
		AppName: "tuka", UserID: "local", SessionID: "chat",
		State: map[string]any{"modelProvider": "openai"},
	})
	if err != nil {
		t.Fatal(err)
	}
	idleAt := time.Now().Add(-25 * time.Minute)
	for i := range 6 {
		role, author := genai.Role(genai.RoleUser), "user"
		if i%2 == 1 {
			role, author = genai.RoleModel, "tuka_general_agent"
		}
		text := "Short tail."
		if i < 2 {
			text = strings.Repeat(" historical detail", 2450)
		}
		ev := session.NewEvent(ctx, fmt.Sprintf("inv-%d", i/2))
		ev.Author, ev.Timestamp, ev.Content = author, idleAt.Add(time.Duration(i)*time.Second), genai.NewContentFromText(text, role)
		if err := services.Sessions.AppendEvent(ctx, created.Session, ev); err != nil {
			t.Fatal(err)
		}
	}

	t.Setenv("OPENAI_API_KEY", "")
	t.Setenv("OPENAI_BASE_URL", "")
	if err := localsettings.SaveFile(configPath, localsettings.FileConfig{
		OpenAI: localsettings.ProviderConfig{APIKey: "fixture", BaseURL: upstream + "/v1/"},
	}); err != nil {
		t.Fatal(err)
	}
	app, err := Bootstrap(ctx, Config{
		AppName: "tuka", AgentName: "tuka_general_agent", Instruction: "Answer briefly.",
		Logger: slog.New(slog.NewTextHandler(io.Discard, nil)), DataDir: dataDir, ConfigPath: configPath,
		Isolation:  IsolationConfig{DatabasePath: dbPath, WorkspaceDir: filepath.Join(root, "workspace")},
		HTTPClient: &http.Client{Transport: transport},
		Models: []ModelConfig{{
			Provider: ProviderOpenAI, Model: "gpt-large", BaseURL: upstream + "/v1", APIKey: "fixture",
			MaxInputTokens: 100000, MaxOutputTokens: 2000, EnableLocalCompaction: true,
			CompactionMode: mode, EventRetentionSize: &retention,
		}},
		IdleCompaction: IdleCompactionConfig{Enabled: true, IdleAfter: 20 * time.Minute, MinTokens: 50000},
		HTTP:           HTTPConfig{InternalAPIKey: token, DefaultUserID: "local", DefaultModel: ProviderOpenAI},
	})
	if err != nil {
		t.Fatal(err)
	}
	defer app.Close(ctx)

	request := func(path, jsonBody string) string {
		t.Helper()
		req := httptest.NewRequest(http.MethodPost, path, strings.NewReader(jsonBody))
		req.Header.Set("Authorization", "Bearer "+token)
		rec := httptest.NewRecorder()
		app.Handler.ServeHTTP(rec, req)
		if rec.Code != http.StatusOK || strings.Contains(rec.Body.String(), "event: error") {
			t.Fatalf("%s: status=%d, body=%s", path, rec.Code, rec.Body.String())
		}
		return rec.Body.String()
	}
	if got := app.idleCompactor.RunOnce(ctx); got != 0 {
		t.Fatalf("before switch: compacted %d sessions, want 0", got)
	}
	if body := request("/api/chat/settings/models", `{"provider":"openai","preferCache":true}`); !strings.Contains(body, `"contextWindow":15000`) {
		t.Fatalf("picker did not expose model limits: %s", body)
	}
	request("/api/chat/run_sse", `{"sessionId":"chat","message":"hello","chatModel":{"id":"gpt-small","thinkingLevel":"low"}}`)
	if chatCalls.Load() != 1 || summaryCalls.Load() != 0 {
		t.Fatalf("switch should fit and send without foreground compaction: chat=%d summary=%d", chatCalls.Load(), summaryCalls.Load())
	}

	// Simulate the switched conversation becoming idle, without sleeping.
	req := &session.GetRequest{AppName: "tuka", UserID: "local", SessionID: "chat"}
	stored, err := services.Sessions.Get(ctx, req)
	if err != nil {
		t.Fatal(err)
	}
	markIdle := session.NewEvent(ctx, "metadata-test-idle")
	markIdle.Author = "system"
	markIdle.Actions.StateDelta = map[string]any{sessioncatalog.ActivityTimeStateKey: idleAt.Add(time.Minute).UnixMilli()}
	if err := services.Sessions.AppendEvent(ctx, stored.Session, markIdle); err != nil {
		t.Fatal(err)
	}
	if got := app.idleCompactor.RunOnce(ctx); got != 1 || summaryCalls.Load() != 1 {
		t.Fatalf("after switch: compacted=%d summary=%d, want one idle compaction", got, summaryCalls.Load())
	}
	stored, err = services.Sessions.Get(ctx, req)
	if err != nil {
		t.Fatal(err)
	}
	found := false
	for i := range stored.Session.Events().Len() {
		ev := stored.Session.Events().At(i)
		if record, ok := ev.CustomMetadata[contracts.CompactionRecordMetadataKey].(map[string]any); ok && record["trigger"] == contracts.CompactionTriggerIdle {
			found = true
		}
	}
	if !found || catalogCalls.Load() != 1 {
		t.Fatalf("want persisted idle compaction and one shared catalog fetch: found=%v catalog calls=%d", found, catalogCalls.Load())
	}
	retained := 0
	for _, ev := range compactionbridge.EffectiveEvents(stored.Session) {
		if ev != nil && ev.Actions.Compaction == nil {
			retained++
		}
	}
	manual := contextcompact.NewManualCompactor(contextcompact.ManualCompactorConfig{Sessions: services.Sessions})
	if manual.HasCompactableHistory(stored.Session) != (wantRetained > 0) {
		t.Fatalf("manual compaction availability disagrees with %d retained raw events", wantRetained)
	}
	if retained != wantRetained {
		t.Fatalf("retention %d left %d raw events, want %d", retention, retained, wantRetained)
	}
}
