package localsettings

import (
	"database/sql"
	"path/filepath"
	"testing"

	"github.com/arloor/tuka/daemon/internal/model"
	"gorm.io/driver/sqlite"
)

func TestNormalizeSubagentModelSpec(t *testing.T) {
	// Empty provider clears model and thinking level.
	got, err := NormalizeSubagentModelSpec(SubagentModelSpec{Provider: "  ", Model: "gpt-5", ThinkingLevel: model.ThinkingHigh})
	if err != nil || got != (SubagentModelSpec{}) {
		t.Fatalf("empty provider got (%+v, %v), want zero", got, err)
	}

	// DeepSeek strips model ID and validates thinking level.
	got, err = NormalizeSubagentModelSpec(SubagentModelSpec{Provider: "DeepSeek", Model: "ignored", ThinkingLevel: model.ThinkingHigh})
	if err != nil || got.Provider != "deepseek" || got.Model != "" || got.ThinkingLevel != model.ThinkingHigh {
		t.Fatalf("deepseek got (%+v, %v)", got, err)
	}
	if _, err := NormalizeSubagentModelSpec(SubagentModelSpec{Provider: "deepseek", ThinkingLevel: model.ThinkingMedium}); err != ErrInvalidThinking {
		t.Fatalf("deepseek invalid thinking err = %v, want ErrInvalidThinking", err)
	}

	// OpenAI & third-party Responses valid specs.
	got, err = NormalizeSubagentModelSpec(SubagentModelSpec{Provider: "openai", Model: "gpt-6.3-astra", ThinkingLevel: model.ThinkingXHigh})
	if err != nil || got.Provider != "openai" || got.Model != "gpt-6.3-astra" || got.ThinkingLevel != model.ThinkingXHigh {
		t.Fatalf("openai got (%+v, %v)", got, err)
	}

	// Unknown provider fails.
	if _, err := NormalizeSubagentModelSpec(SubagentModelSpec{Provider: "unknown"}); err != ErrInvalidSubagentModel {
		t.Fatalf("unknown provider err = %v, want ErrInvalidSubagentModel", err)
	}

	// Invalid responses model ID fails.
	if _, err := NormalizeSubagentModelSpec(SubagentModelSpec{Provider: "responses-0123456789abcdef0123456789abcdef", Model: "bad model id"}); err != ErrInvalidSubagentModel {
		t.Fatalf("invalid responses model err = %v, want ErrInvalidSubagentModel", err)
	}
}

func TestStoreSubagentModelsLifecycle(t *testing.T) {
	dir := t.TempDir()
	db, err := sql.Open(sqlite.DriverName, "file:"+filepath.ToSlash(filepath.Join(dir, "tuka.db")))
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	store, err := New(t.Context(), dir, filepath.Join(dir, "config.json"), db)
	if err != nil {
		t.Fatal(err)
	}

	// Create a third-party Responses connection first so the store assigns its ID.
	_, err = store.Update(t.Context(), UpdateRequest{
		ThirdPartyResponses: &ConnectionEdits{
			Create: []ResponsesConnection{{
				ConnectionFields: ConnectionFields{
					Name: "Relay", BaseURL: "https://example.com/v1", Model: "claude-sonnet",
				},
				APIKey: "sk-test-123456",
			}},
		},
	})
	if err != nil {
		t.Fatalf("create third party connection: %v", err)
	}
	pub, err := store.Public(t.Context(), dir, "openai")
	if err != nil || len(pub.ThirdPartyResponses) != 1 {
		t.Fatalf("public after create: %+v, err=%v", pub.ThirdPartyResponses, err)
	}
	connID := pub.ThirdPartyResponses[0].ID

	// Assign coding + browser subagent models.
	codingProv := connID
	codingModel := "claude-sonnet"
	codingThink := model.ThinkingHigh
	browserProv := "gemini"
	browserThink := model.ThinkingLow
	_, err = store.Update(t.Context(), UpdateRequest{
		SubagentModels: &SubagentModelsUpdateRequest{
			Coding:  &SubagentModelUpdateRequest{Provider: &codingProv, Model: &codingModel, ThinkingLevel: &codingThink},
			Browser: &SubagentModelUpdateRequest{Provider: &browserProv, ThinkingLevel: &browserThink},
		},
	})
	if err != nil {
		t.Fatalf("update subagent models: %v", err)
	}

	pub, err = store.Public(t.Context(), dir, "openai")
	if err != nil {
		t.Fatal(err)
	}
	if pub.SubagentModels.Coding != (SubagentModelSpec{Provider: connID, Model: "claude-sonnet", ThinkingLevel: model.ThinkingHigh}) {
		t.Fatalf("coding spec = %+v", pub.SubagentModels.Coding)
	}
	if pub.SubagentModels.Browser != (SubagentModelSpec{Provider: "gemini", ThinkingLevel: model.ThinkingLow}) {
		t.Fatalf("browser spec = %+v", pub.SubagentModels.Browser)
	}
	if pub.SubagentModels.Computer != (SubagentModelSpec{}) {
		t.Fatalf("computer spec = %+v, want empty", pub.SubagentModels.Computer)
	}

	// Switching browser provider without sending model/thinking clears old thinking level.
	nextProv := "openai"
	if _, err := store.Update(t.Context(), UpdateRequest{SubagentModels: &SubagentModelsUpdateRequest{
		Browser: &SubagentModelUpdateRequest{Provider: &nextProv},
	}}); err != nil {
		t.Fatalf("select subagent models: %v", err)
	}
	pub, err = store.Public(t.Context(), dir, "openai")
	if err != nil {
		t.Fatal(err)
	}
	if pub.SubagentModels.Browser != (SubagentModelSpec{Provider: "openai"}) {
		t.Fatalf("browser after provider switch = %+v", pub.SubagentModels.Browser)
	}

	// Deleting the third-party connection automatically clears the coding subagent binding.
	if _, err := store.Update(t.Context(), UpdateRequest{
		ThirdPartyResponses: &ConnectionEdits{Remove: []string{connID}},
		SubagentModels: &SubagentModelsUpdateRequest{
			Coding:   &SubagentModelUpdateRequest{Provider: &connID, Model: &codingModel},
			Browser:  &SubagentModelUpdateRequest{Provider: &browserProv},
			Computer: &SubagentModelUpdateRequest{},
		},
	}); err != nil {
		t.Fatalf("remove third party: %v", err)
	}
	pub, err = store.Public(t.Context(), dir, "openai")
	if err != nil {
		t.Fatal(err)
	}
	if pub.SubagentModels.Browser.Provider != browserProv {
		t.Fatal("lost concurrent browser reassignment")
	}
	if pub.SubagentModels.Coding != (SubagentModelSpec{}) {
		t.Fatalf("coding after removing connection = %+v, want empty", pub.SubagentModels.Coding)
	}
}
