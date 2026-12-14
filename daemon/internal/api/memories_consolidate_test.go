package api

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"iter"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/localsettings"
	"github.com/arloor/tuka/daemon/internal/usermemory"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

type apiConsolidationModel func(*model.LLMRequest) (string, error)

func (apiConsolidationModel) Name() string { return "api-test-memory" }

func (m apiConsolidationModel) GenerateContent(_ context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		out, err := m(req)
		if err != nil {
			yield(nil, err)
			return
		}
		yield(&model.LLMResponse{Content: genai.NewContentFromText(out, genai.RoleModel)}, nil)
	}
}

func TestMemoryConsolidationHTTPRoutesAndSettingsToggle(t *testing.T) {
	dir := t.TempDir()
	store, err := localsettings.New(t.Context(), dir, filepath.Join(dir, "config.json"), nil)
	if err != nil {
		t.Fatal(err)
	}
	var noteBRev string
	llm := apiConsolidationModel(func(req *model.LLMRequest) (string, error) {
		if req.Config != nil && req.Config.SystemInstruction != nil && len(req.Config.SystemInstruction.Parts) > 0 &&
			strings.Contains(req.Config.SystemInstruction.Parts[0].Text, "consolidation planner") {
			return `{"tasks":[{"kind":"prune","paths":["notes/tmp.md"],"reason":"临时记录"}]}`, nil
		}
		return fmt.Sprintf(`{"writes":[],"archives":[{"path":"notes/tmp.md","expected_revision":"%s","reason":"临时记录"}],"summary":"归档临时记录"}`, noteBRev), nil
	})
	memory, err := usermemory.New(usermemory.Config{
		Directory: filepath.Join(dir, "memory"),
		AppName:   "tuka",
		AgentName: "tuka",
		Sessions:  session.InMemoryService(),
		Model:     llm,
	})
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = memory.Close() }()

	const apiKey = "0123456789abcdef0123456789abcdef"
	srv, err := NewServer(Config{
		AppName:        "tuka",
		Sessions:       session.InMemoryService(),
		InternalAPIKey: apiKey,
		DefaultUserID:  "local",
		WorkspaceDir:   dir,
		Settings:       store,
		Memories:       memory,
	})
	if err != nil {
		t.Fatal(err)
	}

	// 1. Live toggle autoConsolidate without restart.
	putReq := httptest.NewRequest(http.MethodPut, "/api/chat/settings", bytes.NewReader([]byte(`{"memory":{"autoConsolidate":false}}`)))
	putReq.Header.Set("Authorization", "Bearer "+apiKey)
	putReq.Header.Set("Content-Type", "application/json")
	putRec := httptest.NewRecorder()
	srv.ServeHTTP(putRec, putReq)
	if putRec.Code != http.StatusOK {
		t.Fatalf("settings update failed: status=%d body=%s", putRec.Code, putRec.Body.String())
	}
	var settingsResp struct {
		RestartRequired bool                     `json:"restartRequired"`
		Settings        localsettings.PublicView `json:"settings"`
	}
	if err := json.Unmarshal(putRec.Body.Bytes(), &settingsResp); err != nil {
		t.Fatal(err)
	}
	if settingsResp.RestartRequired || settingsResp.Settings.Memory.UseAutoConsolidate() || memory.AutoConsolidate() {
		t.Fatalf("expected live autoConsolidate=false without restart, got %+v runtime=%v", settingsResp, memory.AutoConsolidate())
	}

	// 2. Triggering with < 2 notes returns 400.
	trig0 := httptest.NewRequest(http.MethodPost, "/api/chat/memories/consolidate", nil)
	trig0.Header.Set("Authorization", "Bearer "+apiKey)
	rec0 := httptest.NewRecorder()
	srv.ServeHTTP(rec0, trig0)
	if rec0.Code != http.StatusBadRequest {
		t.Fatalf("expected 400 with <2 notes, got %d body=%s", rec0.Code, rec0.Body.String())
	}

	// 3. Seed 2 notes and trigger consolidation (202 Accepted).
	_, err = memory.Write(t.Context(), "local", "notes/keep.md",
		"---\nname: 长期偏好\nsummary: 偏好简洁回复。\ncategory: preference\nscope: global\n---\n\n偏好简洁。\n", "", nil)
	if err != nil {
		t.Fatal(err)
	}
	noteB, err := memory.Write(t.Context(), "local", "notes/tmp.md",
		"---\nname: 临时排查\nsummary: 某次临时排查记录。\ncategory: project\nscope: tuka\n---\n\n临时排查。\n", "", nil)
	if err != nil {
		t.Fatal(err)
	}
	noteBRev = noteB.Revision

	trig1 := httptest.NewRequest(http.MethodPost, "/api/chat/memories/consolidate", nil)
	trig1.Header.Set("Authorization", "Bearer "+apiKey)
	rec1 := httptest.NewRecorder()
	srv.ServeHTTP(rec1, trig1)
	if rec1.Code != http.StatusAccepted {
		t.Fatalf("expected 202 Accepted, got %d body=%s", rec1.Code, rec1.Body.String())
	}

	// 4. Poll GET /api/chat/memories/consolidations until done.
	var completedRunID string
	deadline := time.Now().Add(3 * time.Second)
	for time.Now().Before(deadline) {
		getReq := httptest.NewRequest(http.MethodGet, "/api/chat/memories/consolidations", nil)
		getReq.Header.Set("Authorization", "Bearer "+apiKey)
		getRec := httptest.NewRecorder()
		srv.ServeHTTP(getRec, getReq)
		if getRec.Code != http.StatusOK {
			t.Fatalf("consolidations status=%d body=%s", getRec.Code, getRec.Body.String())
		}
		var overview usermemory.ConsolidationOverview
		if err := json.Unmarshal(getRec.Body.Bytes(), &overview); err != nil {
			t.Fatal(err)
		}
		if !overview.Running && len(overview.Runs) > 0 {
			if overview.Runs[0].Status != "completed" || !overview.Runs[0].CanRollback {
				t.Fatalf("unexpected run: %+v", overview.Runs[0])
			}
			completedRunID = overview.Runs[0].ID
			break
		}
		time.Sleep(20 * time.Millisecond)
	}
	if completedRunID == "" {
		t.Fatal("timed out waiting for consolidation run")
	}

	// 5. Rollback via POST /api/chat/memories/consolidations/{id}/rollback.
	rbReq := httptest.NewRequest(http.MethodPost, "/api/chat/memories/consolidations/"+completedRunID+"/rollback", bytes.NewReader([]byte(`{}`)))
	rbReq.Header.Set("Authorization", "Bearer "+apiKey)
	rbReq.Header.Set("Content-Type", "application/json")
	rbRec := httptest.NewRecorder()
	srv.ServeHTTP(rbRec, rbReq)
	if rbRec.Code != http.StatusOK {
		t.Fatalf("rollback status=%d body=%s", rbRec.Code, rbRec.Body.String())
	}
	notes, err := memory.List(t.Context(), "local")
	if err != nil || len(notes) != 2 {
		t.Fatalf("expected 2 restored notes after rollback, got %d err=%v", len(notes), err)
	}
}
