package harness

import (
	"context"
	"io"
	"log/slog"
	"path/filepath"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	tukemodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"google.golang.org/adk/v2/agent"
)

func TestBootstrapSearchToolsAreProviderIsolated(t *testing.T) {
	root := t.TempDir()
	var configs []agentapp.Config
	app, err := Bootstrap(context.Background(), Config{
		AppName: "search-test", Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
		Isolation: IsolationConfig{DatabasePath: filepath.Join(root, "sessions", "test.db"), WorkspaceDir: filepath.Join(root, "workspace")},
		HTTP:      HTTPConfig{InternalAPIKey: strings.Repeat("k", 32)},
		Models: []ModelConfig{
			{ID: "borrower", Provider: ProviderGrok, APIKey: "fixture", Model: "grok-4.6", WebSearchModel: "grok"},
			{ID: "grok", Provider: ProviderGrok, APIKey: "fixture", Model: "grok-4.6", HostedTools: []tukemodel.HostedToolDefinition{{Type: tukemodel.HostedToolWebSearch}}},
		},
		Tools: ToolsConfig{CurrentTime: true},
		NewAgent: func(cfg agentapp.Config) (agent.Agent, error) {
			configs = append(configs, cfg)
			return agentapp.New(cfg)
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	defer app.Close(context.Background())
	if len(configs) != 2 || len(configs[0].Tools) != 2 || configs[0].Tools[1].Name() != "web_search" || len(configs[1].Tools) != 1 {
		t.Fatalf("search tool leaked between providers: %+v", configs)
	}
	if len(configs[0].Model.(*adkbridge.Bridge).HostedTools) != 0 {
		t.Fatal("local search changed borrower hosted tools")
	}
	if got := configs[1].Model.(*adkbridge.Bridge).HostedTools; len(got) != 1 || got[0].Type != tukemodel.HostedToolWebSearch {
		t.Fatalf("expected provider hosted tools preserved on main LLM, got %+v", got)
	}
}

func TestBootstrapDeepSeekNativeSearchUsesStandaloneToolNotHostedTool(t *testing.T) {
	root := t.TempDir()
	var configs []agentapp.Config
	app, err := Bootstrap(context.Background(), Config{
		AppName: "ds-native-search-test", Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
		Isolation: IsolationConfig{DatabasePath: filepath.Join(root, "sessions", "test.db"), WorkspaceDir: filepath.Join(root, "workspace")},
		HTTP:      HTTPConfig{InternalAPIKey: strings.Repeat("k", 32)},
		Models: []ModelConfig{
			{ID: ProviderDeepSeek, Provider: ProviderDeepSeek, APIKey: "sk-ds-fixture", BaseURL: "https://api.deepseek.com", DeepSeekNativeSearch: true},
			{ID: ProviderGrok, Provider: ProviderGrok, APIKey: "fixture", Model: "grok-4.6", HostedTools: []tukemodel.HostedToolDefinition{{Type: tukemodel.HostedToolWebSearch}}},
		},
		Tools: ToolsConfig{CurrentTime: true},
		NewAgent: func(cfg agentapp.Config) (agent.Agent, error) {
			configs = append(configs, cfg)
			return agentapp.New(cfg)
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	defer app.Close(context.Background())
	if len(configs) != 2 {
		t.Fatalf("configs = %d, want 2", len(configs))
	}
	if len(configs[0].Tools) != 2 || configs[0].Tools[1].Name() != "web_search" {
		t.Fatalf("expected standalone web_search tool on DeepSeek, got %+v", configs[0].Tools)
	}
	if len(configs[0].Model.(*adkbridge.Bridge).HostedTools) != 0 {
		t.Fatalf("expected no hosted tools on DeepSeek main LLM, got %+v", configs[0].Model.(*adkbridge.Bridge).HostedTools)
	}
	if len(configs[1].Tools) != 1 {
		t.Fatalf("DeepSeek native search tool leaked to Grok: %+v", configs[1].Tools)
	}
}
