package harness

import (
	"io"
	"log/slog"
	"path/filepath"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	webtools "github.com/arloor/tuka/daemon/internal/tools"
	"google.golang.org/adk/v2/agent"
)

func TestBootstrapApplyPatchOnlyForChatGPTOAuthWithFileTools(t *testing.T) {
	for _, enabled := range []bool{true, false} {
		name := "files-disabled"
		if enabled {
			name = "files-enabled"
		}
		t.Run(name, func(t *testing.T) {
			root := t.TempDir()
			var patched []bool
			app, err := Bootstrap(t.Context(), Config{
				AppName: "patch-test", Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
				Isolation: IsolationConfig{DatabasePath: filepath.Join(root, "sessions", "test.db"), WorkspaceDir: filepath.Join(root, "workspace")},
				HTTP:      HTTPConfig{InternalAPIKey: strings.Repeat("k", 32)},
				Models: []ModelConfig{
					{ID: "oauth-alias", Provider: ProviderOpenAI, OpenAIOAuth: true},
					{ID: "openai-key", Provider: ProviderOpenAI, APIKey: "fixture"},
					{ID: "openai", Provider: ProviderGrok, APIKey: "fixture"},
				},
				Tools: ToolsConfig{Files: enabled},
				NewAgent: func(cfg agentapp.Config) (agent.Agent, error) {
					found := false
					for _, tool := range cfg.Tools {
						found = found || tool.Name() == webtools.ApplyPatchToolName
					}
					patched = append(patched, found)
					return agentapp.New(cfg)
				},
			})
			if err != nil {
				t.Fatal(err)
			}
			defer app.Close(t.Context())
			if len(patched) != 3 || patched[0] != enabled || patched[1] || patched[2] {
				t.Fatalf("apply_patch registered for models = %v; want [%v false false]", patched, enabled)
			}
		})
	}
}
