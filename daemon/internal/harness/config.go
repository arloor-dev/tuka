// Package harness assembles a local Tuka agent daemon from a product
// Config. It provides SQLite persistence, local media store, local skills, model stacks,
// tools, sandbox, loopback HTTP/SSE API, optional Feishu WebSocket channel,
// and scheduled task worker.
package harness

import (
	"context"
	"log/slog"
	"net/http"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/telemetry"
	"google.golang.org/adk/v2/agent"
)

const (
	ProviderThirdPartyResponses = tukamodel.ProviderThirdPartyResponses
	ProviderOpenCodeGo          = "opencode-go"
	ProviderOpenAI              = "openai"
	ProviderDeepSeek            = "deepseek"
	ProviderGrok                = "grok"
	ProviderGemini              = "gemini"

	defaultAddr            = "127.0.0.1:18789"
	defaultSSEWriteTimeout = 30 * time.Second
	defaultTitleTimeout    = 60 * time.Second
	defaultTitleMaxTokens  = int32(4096)
	defaultTriggerRatio    = 0.95
)

// Config is the product-neutral daemon assembly. Bootstrap does not read
// environment variables directly; cmd/tukad maps config.json/flags/env into this value.
type Config struct {
	// ResolveSettings maps a proposed file to effective options. Nil for static embedders.
	ResolveSettings      func(localsettings.FileConfig) (Config, error)
	EnvironmentOverrides []string
	WebSearch            localsettings.SearchView
	AppName              string
	AgentName            string
	Description          string
	Instruction          string
	Logger               *slog.Logger

	Isolation           IsolationConfig
	Models              []ModelConfig
	SubagentModels      localsettings.SubagentModelsConfig
	Tools               ToolsConfig
	Memory              MemoryConfig
	IdleCompaction      IdleCompactionConfig
	HTTP                HTTPConfig
	Feishu              FeishuConfig
	Limits              LimitsConfig
	ConfigPath          string
	DataDir             string
	Version             string
	Headless            bool
	DesktopManaged      bool
	PauseArtifactWrites bool

	Telemetry  *telemetry.Telemetry
	HTTPClient *http.Client
	NewAgent   func(agentapp.Config) (agent.Agent, error)
	// OnReady is invoked with the bound listener address once HTTP starts listening.
	OnReady       func(boundAddr string)
	RestartEngine func()
}

type IsolationConfig struct {
	DatabaseKey  []byte `json:"-"`
	KeyFile      string `json:"-"`
	DatabasePath string
	WorkspaceDir string
	MediaDir     string
}

// ModelConfig describes one locked conversation provider.
type ModelConfig struct {
	DisplayName            string
	ID                     string
	Provider               string
	Model                  string
	APIKey                 string
	APIKeyResolver         func(context.Context) (string, error)
	OnAuthRejected         func(ctx context.Context, rejectedKey string) (string, error)
	OpenAIOAuth            bool
	PromptCacheDiagnostics bool
	BaseURL                string
	CatalogURL             string // Optional third-party model catalog endpoint override.
	CatalogSendKey         bool
	GeminiAIStudio         bool
	Project                string
	Location               string
	CredentialsFile        string
	MaxOutputTokens        int32
	MaxInputTokens         int64
	InputLimitOverride     int64   // Explicit local input cap; MaxInputTokens also includes default budgets.
	TriggerRatio           float64 // Local compaction ratio; zero uses the common default.
	EnableLocalCompaction  bool
	Thinking               tukamodel.ThinkingRequest
	HostedTools            []tukamodel.HostedToolDefinition
	WebSearchModel         string
	DeepSeekNativeSearch   bool
	MediaReader            func(ctx context.Context, uri string) ([]byte, string, error)
}

type ToolsConfig struct {
	CurrentTime    bool
	WebFetch       bool
	Files          bool
	InspectImage   bool
	Shell          bool
	AskUser        bool
	BrowserAgent   bool
	Browser        BrowserToolsConfig
	ComputerAgent  bool
	Computer       ComputerToolsConfig
	SkillsDir      string
	RequiredSkills []string
}

type BrowserToolsConfig struct {
	PreferredBrowser string
	Profile          string
	ExecutablePath   string
	UserDataDir      string
	AgentBrowserBin  string
	RelayAddr        string
}

type ComputerToolsConfig struct {
	ControlBin string
}

type MemoryConfig struct {
	Enabled   bool
	Directory string
}

type IdleCompactionConfig struct {
	Enabled      bool
	IdleAfter    time.Duration
	MinTokens    int
	ScanInterval time.Duration
	MaxIdleAge   time.Duration
}

type HTTPConfig struct {
	Addr           string
	InternalAPIKey string
	DefaultUserID  string
	AllowedOrigins []string
	DefaultModel   string
	RemoteAccess   localsettings.RemoteAccessConfig
}

type FeishuConfig struct {
	AppID               string
	AppSecret           string
	AllowUnboundDM      bool
	AllowedGroupChatIDs []string
}

type LimitsConfig struct {
	SSEWriteTimeout    time.Duration
	MaxConcurrentRuns  int
	RunStartsPerMinute int
}

func (c *Config) applyDefaults() {
	if c.Logger == nil {
		c.Logger = slog.Default()
	}
	if c.AgentName == "" {
		c.AgentName = agentapp.Name
	}
	if c.Description == "" {
		if c.Headless {
			c.Description = agentapp.HeadlessDescription
		} else {
			c.Description = agentapp.DefaultDescription
		}
	}
	if c.Instruction == "" {
		c.Instruction = agentapp.BuildInstruction(agentapp.InstructionOptions{
			Headless:      c.Headless,
			BrowserAgent:  c.Tools.BrowserAgent,
			ComputerAgent: c.Tools.ComputerAgent,
			CodingAgent:   true,
		})
	}
	if c.HTTP.Addr == "" {
		c.HTTP.Addr = defaultAddr
	}
	if c.HTTP.DefaultUserID == "" {
		c.HTTP.DefaultUserID = "local"
	}
	if c.Limits.SSEWriteTimeout <= 0 {
		c.Limits.SSEWriteTimeout = defaultSSEWriteTimeout
	}
	if c.NewAgent == nil {
		c.NewAgent = agentapp.New
	}
}
