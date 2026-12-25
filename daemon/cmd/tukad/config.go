package main

import (
	"fmt"
	"log/slog"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/contextcompact"
	"github.com/arloor/tuka/daemon/internal/harness"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/provider/deepseek"
	"github.com/arloor/tuka/daemon/internal/model/provider/gemini"
	"github.com/arloor/tuka/daemon/internal/model/provider/grok"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
	"github.com/arloor/tuka/daemon/internal/openaioauth"
)

const appName = "tuka"

type launchOptions struct {
	DataDir          string
	WorkspaceDir     string
	BuiltinSkillsDir string
	Addr             string
	Token            string
	Headless         bool
}

func loadConfig(opts launchOptions, getenv func(string) string, logger *slog.Logger) (harness.Config, localsettings.FileConfig, error) {
	if getenv == nil {
		getenv = func(string) string { return "" }
	}
	dataDir := firstNonEmpty(opts.DataDir, getenv("TUKA_DATA_DIR"), defaultAppDataDir())
	absDataDir, err := filepath.Abs(dataDir)
	if err != nil {
		return harness.Config{}, localsettings.FileConfig{}, fmt.Errorf("resolve data dir: %w", err)
	}
	configPath := filepath.Join(absDataDir, "config.json")
	fileCfg, err := localsettings.LoadFile(configPath)
	if err != nil {
		return harness.Config{}, localsettings.FileConfig{}, err
	}

	resolve := func(file localsettings.FileConfig) (harness.Config, error) {
		return resolveConfig(opts, getenv, logger, absDataDir, configPath, file)
	}
	cfg, err := resolve(fileCfg)
	cfg.ResolveSettings = resolve
	return cfg, fileCfg, err
}

// Startup and live edits must agree on profile selection, environment overrides,
// search dependencies and compaction defaults. Never re-read a half-saved file.
func resolveConfig(opts launchOptions, getenv func(string) string, logger *slog.Logger, absDataDir, configPath string, fileCfg localsettings.FileConfig) (harness.Config, error) {
	workspaceDir := firstNonEmpty(opts.WorkspaceDir, getenv("TUKA_WORKSPACE_DIR"), fileCfg.WorkspaceDir, defaultWorkspaceDir())
	absWorkspaceDir, err := filepath.Abs(workspaceDir)
	if err != nil {
		return harness.Config{}, fmt.Errorf("resolve workspace dir: %w", err)
	}

	builtinSkillsDir := firstNonEmpty(opts.BuiltinSkillsDir, getenv("TUKA_BUILTIN_SKILLS_DIR"), detectBuiltinSkillsDir())
	addr := firstNonEmpty(opts.Addr, getenv("TUKA_ADDR"), "127.0.0.1:18789")

	triggerRatio := fileCfg.Context.TriggerRatio
	if triggerRatio <= 0 || triggerRatio > 0.95 {
		triggerRatio = 0 // Let the compaction mode choose its own default.
	}
	fork := fileCfg.Context.UseCacheSafeFork()
	if parsed, err := strconv.ParseBool(strings.TrimSpace(getenv("TUKA_COMPACTION_CACHE_SAFE_FORK"))); err == nil {
		fork = parsed
	}
	compactionMode := contextcompact.ModeLegacy
	if fork {
		compactionMode = contextcompact.ModeCacheSafeFork
	}
	var retentionOverride *int
	if retention := fileCfg.Context.EventRetentionSize; retention > 0 {
		retentionOverride = &retention
	}

	pauseWrites := false
	if raw := strings.TrimSpace(getenv("TUKA_PAUSE_ARTIFACT_WRITES")); raw != "" {
		pauseWrites, err = strconv.ParseBool(raw)
		if err != nil {
			return harness.Config{}, fmt.Errorf("TUKA_PAUSE_ARTIFACT_WRITES must be a boolean")
		}
	}
	headless := opts.Headless
	if !headless {
		if raw := strings.TrimSpace(getenv("TUKA_HEADLESS")); raw != "" {
			if parsed, parseErr := strconv.ParseBool(raw); parseErr == nil {
				headless = parsed
			}
		}
	}

	// Merge model provider credentials (env overrides config.json for dev convenience).
	dsKey := firstNonEmpty(getenv("DEEPSEEK_API_KEY"), fileCfg.DeepSeek.APIKey)
	oaAuthMode := localsettings.NormalizeOpenAIAuthMode(fileCfg.OpenAI.AuthMode)
	oaKey := firstNonEmpty(getenv("OPENAI_API_KEY"), fileCfg.OpenAI.APIKey)
	oaOAuthEnabled := false
	if oaAuthMode == localsettings.OpenAIAuthModeChatGPTOAuth {
		oaKey = ""
		if !headless {
			if oauthRec, oauthErr := openaioauth.LoadRecord(openaioauth.DefaultStorePath(absDataDir)); oauthErr == nil {
				if oauthRec.HasPlanUsageAccount() {
					oaOAuthEnabled = true
				}
			}
		}
	}
	grKey := firstNonEmpty(getenv("GROK_API_KEY"), fileCfg.Grok.APIKey)
	gmKey := firstNonEmpty(getenv("VERTEX_API_KEY"), getenv("GEMINI_API_KEY"), getenv("GOOGLE_API_KEY"), fileCfg.Gemini.APIKey)
	gmProject := firstNonEmpty(getenv("GOOGLE_CLOUD_PROJECT"), getenv("GCP_PROJECT"), fileCfg.Gemini.Project)
	gmLocation := firstNonEmpty(getenv("GOOGLE_CLOUD_LOCATION"), getenv("GOOGLE_CLOUD_REGION"), fileCfg.Gemini.Location, gemini.DefaultLocation)
	gmCredsFile := firstNonEmpty(getenv("GOOGLE_APPLICATION_CREDENTIALS"), fileCfg.Gemini.CredentialsFile)
	gmBaseURL := firstNonEmpty(getenv("GOOGLE_VERTEX_BASE_URL"), getenv("GEMINI_BASE_URL"), fileCfg.Gemini.BaseURL)
	gmEnabled := gmKey != "" || gmProject != "" || gmCredsFile != "" || gmBaseURL != ""
	gmConfig := fileCfg.Gemini
	gmModel := firstNonEmpty(getenv("GEMINI_MODEL"), gmConfig.Model, gemini.DefaultModel)
	if fileCfg.UseGoogleAIStudio {
		gmConfig = fileCfg.GoogleAIStudio
		gmModel = firstNonEmpty(gmConfig.Model, gemini.DefaultModel)
		gmKey = strings.TrimSpace(gmConfig.APIKey)
		gmEnabled = gmKey != ""
		gmBaseURL, gmProject, gmLocation, gmCredsFile = "", "", "", ""
	}

	search := fileCfg.SearchSettings(getenv)
	var available []string
	if dsKey != "" {
		available = append(available, localsettings.DeepSeekWebSearchModeNative)
	}
	if oaOAuthEnabled || oaKey != "" {
		available = append(available, harness.ProviderOpenAI)
	}
	if gmEnabled {
		available = append(available, harness.ProviderGemini)
	}
	if grKey != "" {
		available = append(available, harness.ProviderGrok)
	}
	configureSearch := func(cfg *harness.ModelConfig) {
		source := search.For(cfg.ID).First(available)
		if source == localsettings.DeepSeekWebSearchModeNative {
			cfg.DeepSeekNativeSearch = true
		} else {
			cfg.WebSearchModel = source
		}
	}
	var models []harness.ModelConfig
	if dsKey != "" {
		maxInput := fileCfg.DeepSeek.MaxInputTokens
		if maxInput <= 0 {
			maxInput = deepseek.DefaultMaxContextTokens
		}
		dsCfg := harness.ModelConfig{
			ID:                    harness.ProviderDeepSeek,
			Provider:              harness.ProviderDeepSeek,
			Model:                 deepseek.DefaultModel,
			APIKey:                dsKey,
			BaseURL:               firstNonEmpty(getenv("DEEPSEEK_BASE_URL"), fileCfg.DeepSeek.BaseURL, deepseek.DefaultBaseURL),
			MaxOutputTokens:       positiveOrDefault32(fileCfg.DeepSeek.MaxOutputTokens, agentapp.DefaultMaxOutputTokens),
			MaxInputTokens:        maxInput,
			InputLimitOverride:    fileCfg.DeepSeek.MaxInputTokens,
			TriggerRatio:          triggerRatio,
			CompactionMode:        compactionMode,
			EventRetentionSize:    retentionOverride,
			EnableLocalCompaction: true,
			Thinking:              tukamodel.ThinkingRequest{Level: fileCfg.DeepSeek.MainThinking(), PreserveItems: true},
		}
		configureSearch(&dsCfg)
		models = append(models, dsCfg)
	}
	if oaOAuthEnabled || oaKey != "" {
		maxInput := fileCfg.OpenAI.MaxInputTokens
		if maxInput <= 0 {
			maxInput = openairesponses.DefaultMaxContextTokens
		}
		oaModel := firstNonEmpty(getenv("OPENAI_MODEL"), fileCfg.OpenAI.Model, openairesponses.DefaultModel)
		oaBaseURL := firstNonEmpty(getenv("OPENAI_BASE_URL"), fileCfg.OpenAI.BaseURL, openairesponses.DefaultBaseURL)
		oaThinking := fileCfg.OpenAI.MainThinking()
		if oaOAuthEnabled {
			oaModel, oaThinking = fileCfg.OpenAI.OAuthSettings()
			// Never send ChatGPT OAuth tokens to a third-party proxy BaseURL.
			oaBaseURL = openairesponses.DefaultBaseURL
		}
		var promptCacheDiagnostics bool
		if override, err := strconv.ParseBool(getenv("OPENAI_PROMPT_CACHE_DIAGNOSTICS")); err == nil {
			promptCacheDiagnostics = override
		}
		models = append(models, harness.ModelConfig{
			ID:                     harness.ProviderOpenAI,
			Provider:               harness.ProviderOpenAI,
			Model:                  oaModel,
			APIKey:                 oaKey,
			OpenAIOAuth:            oaOAuthEnabled,
			PromptCacheDiagnostics: promptCacheDiagnostics,
			BaseURL:                oaBaseURL,
			MaxOutputTokens:        positiveOrDefault32(fileCfg.OpenAI.MaxOutputTokens, agentapp.DefaultMaxOutputTokens),
			MaxInputTokens:         maxInput,
			InputLimitOverride:     fileCfg.OpenAI.MaxInputTokens,
			TriggerRatio:           triggerRatio,
			CompactionMode:         compactionMode,
			EventRetentionSize:     retentionOverride,
			EnableLocalCompaction:  true,
			Thinking:               tukamodel.ThinkingRequest{Level: oaThinking, PreserveItems: true, Summary: true},
			HostedTools:            []tukamodel.HostedToolDefinition{{Type: tukamodel.HostedToolWebSearch}},
		})
	}
	if grKey != "" {
		maxInput := fileCfg.Grok.MaxInputTokens
		if maxInput <= 0 {
			maxInput = grok.DefaultMaxContextTokens
		}
		models = append(models, harness.ModelConfig{
			ID:                    harness.ProviderGrok,
			Provider:              harness.ProviderGrok,
			Model:                 firstNonEmpty(getenv("GROK_MODEL"), fileCfg.Grok.Model, grok.DefaultModel),
			APIKey:                grKey,
			BaseURL:               firstNonEmpty(getenv("GROK_BASE_URL"), fileCfg.Grok.BaseURL, grok.DefaultBaseURL),
			MaxOutputTokens:       positiveOrDefault32(fileCfg.Grok.MaxOutputTokens, grok.DefaultMaxOutputTokens),
			MaxInputTokens:        maxInput,
			InputLimitOverride:    fileCfg.Grok.MaxInputTokens,
			TriggerRatio:          triggerRatio,
			CompactionMode:        compactionMode,
			EventRetentionSize:    retentionOverride,
			EnableLocalCompaction: true,
			Thinking:              tukamodel.ThinkingRequest{Level: fileCfg.Grok.MainThinking(), PreserveItems: true, Summary: true},
			HostedTools: []tukamodel.HostedToolDefinition{
				{Type: tukamodel.HostedToolWebSearch, EnableImageUnderstanding: true, EnableImageSearch: true},
				{Type: tukamodel.HostedToolXSearch, EnableImageUnderstanding: true, EnableVideoUnderstanding: true},
				{Type: tukamodel.HostedToolCode},
			},
		})
	}
	if gmEnabled {
		maxInput := gmConfig.MaxInputTokens
		if maxInput <= 0 {
			maxInput = gemini.DefaultMaxContextTokens
		}
		models = append(models, harness.ModelConfig{
			ID:                    harness.ProviderGemini,
			Provider:              harness.ProviderGemini,
			Model:                 gmModel,
			APIKey:                gmKey,
			BaseURL:               gmBaseURL,
			GeminiAIStudio:        fileCfg.UseGoogleAIStudio,
			Project:               gmProject,
			Location:              gmLocation,
			CredentialsFile:       gmCredsFile,
			MaxOutputTokens:       positiveOrDefault32(gmConfig.MaxOutputTokens, gemini.DefaultMaxOutputTokens),
			MaxInputTokens:        maxInput,
			InputLimitOverride:    gmConfig.MaxInputTokens,
			TriggerRatio:          triggerRatio,
			CompactionMode:        compactionMode,
			EventRetentionSize:    retentionOverride,
			EnableLocalCompaction: true,
			Thinking:              tukamodel.ThinkingRequest{Level: gmConfig.MainThinking(), PreserveItems: true, Summary: true},
			WebSearchModel:        harness.ProviderGemini,
		})
	}

	oc := fileCfg.OpenCodeGo
	if oc.ThinkingLevel == "" {
		oc.ThinkingLevel = tukamodel.ThinkingAuto
	}
	if key := firstNonEmpty(getenv("OPENCODE_API_KEY"), oc.APIKey); key != "" {
		maxInput := oc.MaxInputTokens
		if maxInput <= 0 {
			maxInput = openairesponses.DefaultMaxContextTokens
		}
		cfg := harness.ModelConfig{
			ID:                    harness.ProviderOpenCodeGo,
			Provider:              harness.ProviderOpenCodeGo,
			Model:                 firstNonEmpty(getenv("OPENCODE_MODEL"), oc.Model, openairesponses.OpenCodeGoModel),
			APIKey:                key,
			BaseURL:               openairesponses.OpenCodeGoBaseURL,
			MaxOutputTokens:       positiveOrDefault32(oc.MaxOutputTokens, agentapp.DefaultMaxOutputTokens),
			MaxInputTokens:        maxInput,
			InputLimitOverride:    oc.MaxInputTokens,
			TriggerRatio:          triggerRatio,
			CompactionMode:        compactionMode,
			EventRetentionSize:    retentionOverride,
			EnableLocalCompaction: true,
			Thinking:              tukamodel.ThinkingRequest{Level: oc.MainThinking(), PreserveItems: true, Summary: true},
		}
		configureSearch(&cfg)
		models = append(models, cfg)
	}

	for _, c := range fileCfg.ThirdPartyResponses {
		if c.APIKey == "" {
			continue
		}
		maxInput := c.MaxInputTokens
		if maxInput <= 0 {
			maxInput = openairesponses.DefaultMaxContextTokens
		}
		var hostedTools []tukamodel.HostedToolDefinition
		hasHostedWebSearch := false
		if normalizedTools, ok := tukamodel.NormalizeThirdPartyHostedTools(c.HostedTools); ok {
			for _, toolType := range normalizedTools {
				hostedTools = append(hostedTools, tukamodel.HostedToolDefinition{Type: toolType})
				if toolType == tukamodel.HostedToolWebSearch {
					hasHostedWebSearch = true
				}
			}
		}
		cfg := harness.ModelConfig{
			ID: c.ID, Provider: harness.ProviderThirdPartyResponses, DisplayName: c.Name,
			BaseURL: c.BaseURL, Model: c.Model, APIKey: c.APIKey,
			MaxOutputTokens: positiveOrDefault32(c.MaxOutputTokens, agentapp.DefaultMaxOutputTokens),
			MaxInputTokens:  maxInput, InputLimitOverride: c.MaxInputTokens,
			TriggerRatio: triggerRatio, CompactionMode: compactionMode,
			EventRetentionSize: retentionOverride, EnableLocalCompaction: true,
			Thinking:    tukamodel.ThinkingRequest{Level: c.ThinkingLevel, PreserveItems: true, Summary: true},
			HostedTools: hostedTools,
		}
		if cfg.Thinking.Level == "" {
			cfg.Thinking.Level = tukamodel.ThinkingAuto
		}
		if !hasHostedWebSearch {
			configureSearch(&cfg)
		}
		models = append(models, cfg)
	}
	models = presentationModels(models)

	// Persisted config.json defaultModel takes precedence over TUKA_DEFAULT_MODEL,
	// which serves as the initial/fallback default (e.g. on first cloud startup).
	defaultModel := ""
	for _, candidate := range []string{fileCfg.DefaultModel, getenv("TUKA_DEFAULT_MODEL")} {
		normalized := strings.ToLower(strings.TrimSpace(candidate))
		if normalized == "" {
			continue
		}
		for _, m := range models {
			if m.ID == normalized {
				defaultModel = normalized
				break
			}
		}
		if defaultModel != "" {
			break
		}
	}
	if defaultModel == "" && len(models) > 0 {
		defaultModel = models[0].ID
	}

	memoryEnabled := fileCfg.Memory.Enabled
	if raw := strings.TrimSpace(getenv("TUKA_MEMORY_ENABLED")); raw != "" {
		if parsed, parseErr := strconv.ParseBool(raw); parseErr == nil {
			memoryEnabled = parsed
		}
	}

	idleCompactionEnabled := fileCfg.Context.IdleCompactionEnabled
	if raw := strings.TrimSpace(getenv("TUKA_IDLE_COMPACTION_ENABLED")); raw != "" {
		if parsed, parseErr := strconv.ParseBool(raw); parseErr == nil {
			idleCompactionEnabled = parsed
		}
	}
	idleCompactionMinutes := localsettings.NormalizeIdleCompactionMinutes(fileCfg.Context.IdleCompactionMinutes)
	if raw := strings.TrimSpace(getenv("TUKA_IDLE_COMPACTION_MINUTES")); raw != "" {
		if parsed, parseErr := strconv.Atoi(raw); parseErr == nil && parsed > 0 {
			idleCompactionMinutes = localsettings.NormalizeIdleCompactionMinutes(parsed)
		}
	}
	idleCompactionMinTokens := localsettings.NormalizeIdleCompactionMinTokens(fileCfg.Context.IdleCompactionMinTokens)
	if raw := strings.TrimSpace(getenv("TUKA_IDLE_COMPACTION_MIN_TOKENS")); raw != "" {
		if parsed, parseErr := strconv.Atoi(raw); parseErr == nil && parsed > 0 {
			idleCompactionMinTokens = localsettings.NormalizeIdleCompactionMinTokens(parsed)
		}
	}

	feishuAppID := firstNonEmpty(getenv("FEISHU_APP_ID"), fileCfg.Feishu.AppID)
	feishuAppSecret := firstNonEmpty(getenv("FEISHU_APP_SECRET"), fileCfg.Feishu.AppSecret)
	var feishuCfg harness.FeishuConfig
	if feishuAppID != "" && feishuAppSecret != "" {
		feishuCfg = harness.FeishuConfig{
			AppID:               feishuAppID,
			AppSecret:           feishuAppSecret,
			AllowUnboundDM:      fileCfg.Feishu.AllowUnboundDM,
			AllowedGroupChatIDs: fileCfg.Feishu.AllowedGroupChatIDs,
		}
	}

	var allowedOrigins []string
	if raw := strings.TrimSpace(getenv("TUKA_ALLOWED_ORIGINS")); raw != "" {
		for _, item := range strings.Split(raw, ",") {
			if cleaned := strings.TrimRight(strings.TrimSpace(item), "/"); cleaned != "" {
				allowedOrigins = append(allowedOrigins, cleaned)
			}
		}
	}
	if headless {
		// Desktop mode keeps persisted remote origins dynamic so removing an
		// origin from settings revokes it immediately without a restart.
		allowedOrigins = append(allowedOrigins, fileCfg.RemoteAccess.AllowedOrigins...)
	}

	description := agentapp.DefaultDescription
	if headless {
		description = agentapp.HeadlessDescription
	}
	instruction := agentapp.BuildInstruction(agentapp.InstructionOptions{
		Headless:      headless,
		BrowserAgent:  !headless,
		ComputerAgent: !headless,
	})

	var overridden []string
	for _, name := range []string{
		"TUKA_WORKSPACE_DIR",
		"DEEPSEEK_API_KEY",
		"DEEPSEEK_BASE_URL",
		"DEEPSEEK_WEB_SEARCH_MODE",
		"DEEPSEEK_WEB_SEARCH_PRIORITY",
		"OPENAI_API_KEY",
		"OPENAI_BASE_URL",
		"OPENAI_MODEL",
		"GROK_API_KEY",
		"GROK_BASE_URL",
		"GROK_MODEL",
		"OPENCODE_API_KEY",
		"OPENCODE_MODEL",
		"VERTEX_API_KEY",
		"GOOGLE_APPLICATION_CREDENTIALS",
		"GEMINI_API_KEY",
		"GOOGLE_API_KEY",
		"GOOGLE_VERTEX_BASE_URL",
		"GEMINI_BASE_URL",
		"GOOGLE_CLOUD_PROJECT",
		"GCP_PROJECT",
		"GOOGLE_CLOUD_LOCATION",
		"GOOGLE_CLOUD_REGION",
		"GEMINI_MODEL",
		"FEISHU_APP_ID",
		"FEISHU_APP_SECRET",
		"TUKA_MEMORY_ENABLED",
		"TUKA_COMPACTION_CACHE_SAFE_FORK",
		"TUKA_IDLE_COMPACTION_ENABLED",
		"TUKA_IDLE_COMPACTION_MINUTES",
		"TUKA_IDLE_COMPACTION_MIN_TOKENS",
	} {
		if strings.TrimSpace(getenv(name)) != "" {
			overridden = append(overridden, name)
		}
	}
	cfg := harness.Config{
		EnvironmentOverrides: overridden,
		WebSearch:            search,
		AppName:              appName,
		AgentName:            "tuka_general_agent",
		Description:          description,
		Instruction:          instruction,
		Logger:               logger,
		DataDir:              absDataDir,
		ConfigPath:           configPath,
		Version:              "0.2.0",
		Headless:             headless,
		PauseArtifactWrites:  pauseWrites,
		Isolation: harness.IsolationConfig{
			DatabasePath:   filepath.Join(absDataDir, "sessions", "tuka.db"),
			WorkspaceDir:   absWorkspaceDir,
			MediaDir:       filepath.Join(absDataDir, "media"),
			EnableLandlock: true,
		},
		Models: models,
		Memory: harness.MemoryConfig{
			Enabled:   memoryEnabled,
			Directory: filepath.Join(absDataDir, "sessions", "memory"),
		},
		IdleCompaction: harness.IdleCompactionConfig{
			Enabled:   idleCompactionEnabled,
			IdleAfter: time.Duration(idleCompactionMinutes) * time.Minute,
			MinTokens: idleCompactionMinTokens,
		},
		Tools: harness.ToolsConfig{
			CurrentTime:  true,
			WebFetch:     true,
			Files:        true,
			InspectImage: true,
			Shell:        true,
			AskUser:      true,
			BrowserAgent: !headless,
			Browser: harness.BrowserToolsConfig{
				PreferredBrowser: getenv("TUKA_BROWSER"),
				Profile:          getenv("TUKA_BROWSER_PROFILE"),
				ExecutablePath:   getenv("TUKA_BROWSER_EXECUTABLE"),
				UserDataDir:      getenv("TUKA_BROWSER_USER_DATA_DIR"),
				AgentBrowserBin:  getenv("TUKA_AGENT_BROWSER_BIN"),
				RelayAddr:        getenv("TUKA_BROWSER_RELAY_ADDR"),
			},
			ComputerAgent: !headless,
			Computer: harness.ComputerToolsConfig{
				ControlBin: getenv("TUKA_COMPUTER_CTL_BIN"),
			},
			SkillsDir: builtinSkillsDir,
		},
		HTTP: harness.HTTPConfig{
			Addr:           addr,
			InternalAPIKey: opts.Token,
			DefaultUserID:  "local",
			AllowedOrigins: allowedOrigins,
			DefaultModel:   defaultModel,
			RemoteAccess:   fileCfg.RemoteAccess,
		},
		Feishu: feishuCfg,
		Limits: harness.LimitsConfig{
			SSEWriteTimeout:    30 * time.Second,
			MaxConcurrentRuns:  8,
			RunStartsPerMinute: 30,
		},
	}
	return cfg, nil
}

func detectBuiltinSkillsDir() string {
	candidates := []string{}
	if exe, err := os.Executable(); err == nil {
		exeDir := filepath.Dir(exe)
		candidates = append(candidates,
			filepath.Join(exeDir, "..", "Resources", "builtin-skills"),
			filepath.Join(exeDir, "builtin-skills"),
		)
	}
	candidates = append(candidates, "builtin-skills", filepath.Join("..", "builtin-skills"))
	for _, c := range candidates {
		if info, err := os.Stat(c); err == nil && info.IsDir() {
			if abs, err := filepath.Abs(c); err == nil {
				return abs
			}
			return c
		}
	}
	return ""
}

func presentationModels(models []harness.ModelConfig) []harness.ModelConfig {
	order := []string{
		harness.ProviderOpenAI,
		harness.ProviderDeepSeek,
		harness.ProviderOpenCodeGo,
		harness.ProviderGemini,
		harness.ProviderGrok,
	}
	ordered := make([]harness.ModelConfig, 0, len(models))
	seen := make(map[string]bool, len(models))
	for _, id := range order {
		for _, m := range models {
			if m.ID == id {
				ordered = append(ordered, m)
				seen[id] = true
			}
		}
	}
	for _, m := range models {
		if !seen[m.ID] {
			ordered = append(ordered, m)
		}
	}
	return ordered
}

func firstNonEmpty(values ...string) string {
	for _, v := range values {
		if trimmed := strings.TrimSpace(v); trimmed != "" {
			return trimmed
		}
	}
	return ""
}

func positiveOrDefault32(v, fallback int32) int32 {
	if v > 0 {
		return v
	}
	return fallback
}
