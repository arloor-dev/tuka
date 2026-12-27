package harness

import (
	"cmp"
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"strings"

	"github.com/arloor/tuka/daemon/internal/asynctask"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/api"
	"github.com/arloor/tuka/daemon/internal/browseragent"
	"github.com/arloor/tuka/daemon/internal/channels/feishu"
	"github.com/arloor/tuka/daemon/internal/channels/weixin"
	"github.com/arloor/tuka/daemon/internal/codingagent"
	"github.com/arloor/tuka/daemon/internal/computeragent"
	"github.com/arloor/tuka/daemon/internal/contextcompact"
	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/localmedia"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	"github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/model/contextusage"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
	"github.com/arloor/tuka/daemon/internal/openaioauth"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/subagentrun"
	"github.com/arloor/tuka/daemon/internal/subagentvision"
	"github.com/arloor/tuka/daemon/internal/telemetry"
	webtools "github.com/arloor/tuka/daemon/internal/tools"
	"github.com/arloor/tuka/daemon/internal/turncontext"
	"github.com/arloor/tuka/daemon/internal/work"
	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/skilltoolset/skill"
	"google.golang.org/adk/v2/tuka/compactionbridge"
)

// A generation owns only model-scoped objects. Process resources (SQLite,
// brokers, HTTP clients, browser sessions and transports) outlive generations.
type generation struct {
	api.RuntimeSnapshot
	specs        map[string]ModelConfig
	stacks       map[string]configuredModelStack
	idleTargets  map[string]func(context.Context, session.Session) contextcompact.IdleModelTarget
	feishuModels map[string]feishu.ModelRuntime
	weixinModels map[string]weixin.ModelRuntime
	files        *webtools.FileService
	feishu       *feishu.Plugin
	channel      FeishuConfig
	idle         IdleCompactionConfig
	oauthAccount string
}

type subagentBinding struct {
	provider        string
	modelName       string
	bridge          *adkbridge.Bridge
	compaction      *compaction.Config
	maxOutputTokens int32
	enablePatch     bool
	overridden      bool
}

type runtimeBuilder struct {
	app                   *App
	cfg                   Config
	services              tukaruntime.Services
	media                 *localmedia.Store
	modelClient           *http.Client
	catalogs              *api.ModelCatalogs
	oauth                 *openaioauth.Manager
	questions             *hitl.Broker
	steer                 *hitl.SteerBroker
	images                *webtools.FetchService
	dataDir               string
	screenshots           []string
	builtin               skill.Source
	recordEarlyToolResult func(userID, sessionID, invocationID, callID, name string, result any)
}

// Bind inspection and budget checks to the same bridge as inference, including
// standalone tasks that explicitly select a different model.
func (b *runtimeBuilder) imageTools(workspaceDir string, bridge *adkbridge.Bridge, images *subagentvision.ImageBroker) (*subagentvision.ImageBroker, tool.Tool, error) {
	if !b.cfg.Tools.InspectImage {
		return nil, nil, nil
	}
	if images == nil {
		images = subagentvision.NewImageBroker()
		images.RunDirs = b.screenshots
		images.ModelName = func(ctx agent.Context, name string) string { return bridge.EffectiveModel(ctx, name) }
		images.Fits = func(ctx agent.Context, req *adkmodel.LLMRequest) bool {
			var output int64
			if req.Config != nil {
				output = int64(req.Config.MaxOutputTokens)
			}
			limit := bridge.SummaryLimit(ctx, output)
			if limit <= 0 {
				return true
			}
			used, err := bridge.EstimateBudget(ctx, req)
			return err != nil || int64(used) <= limit
		}
	}
	inspect, err := webtools.NewInspectImageTool(webtools.InspectImageConfig{
		Enqueue: images.Enqueue, Remote: b.images,
		Files:       webtools.FileServiceConfig{WorkingDirectory: workspaceDir},
		MediaReader: b.media.ReadByURI, RunDirs: b.screenshots,
	})
	if err != nil {
		return nil, nil, fmt.Errorf("configure inspect_image: %w", err)
	}
	return images, inspect, nil
}

func (b *runtimeBuilder) build(ctx context.Context, old *generation, options Config, candidate localsettings.Candidate) (*generation, error) {
	cfg := b.cfg
	workspaceDir := options.Isolation.WorkspaceDir
	if old != nil && workspaceDir != old.WorkspaceDir {
		if _, err := workspace.NormalizeRoots([]string{workspaceDir}, nil); err != nil {
			return nil, err
		}
		if err := ValidateWorkspaceIsolation(cfg.Isolation.DatabasePath, workspaceDir); err != nil {
			return nil, err
		}
	}
	app, logger := b.app, b.cfg.Logger
	services, mediaStore := b.services, b.media
	modelClient, catalogs, openAIOAuthMgr := b.modelClient, b.catalogs, b.oauth
	next := &generation{specs: make(map[string]ModelConfig), channel: options.Feishu, idle: options.IdleCompaction}
	next.WorkspaceDir = workspaceDir
	next.WebSearch = options.WebSearch
	next.DefaultModel = options.HTTP.DefaultModel
	next.SubagentModels = options.SubagentModels
	if candidate.SubagentModels != nil {
		next.SubagentModels = *candidate.SubagentModels
	}
	next.Models = make([]string, 0, len(options.Models))
	for _, modelCfg := range options.Models {
		choiceSource := modelCfg.Provider
		if choiceSource == ProviderThirdPartyResponses {
			choiceSource = modelCfg.ID
		}
		if modelCfg.Provider == ProviderOpenAI && modelCfg.OpenAIOAuth {
			choiceSource = "openaiOAuth"
			if openAIOAuthMgr != nil {
				next.oauthAccount = openAIOAuthMgr.Status().ActiveAccountID
			}
		} else if modelCfg.Provider == ProviderGemini && modelCfg.GeminiAIStudio {
			choiceSource = "googleAiStudio"
		}
		if choice, ok := candidate.Choices[choiceSource]; ok {
			if choiceSource != ProviderDeepSeek && strings.TrimSpace(choice.Model) != "" {
				modelCfg.Model = strings.TrimSpace(choice.Model)
			}
			if choice.ThinkingLevel != "" {
				modelCfg.Thinking.Level = choice.ThinkingLevel
			} else if modelCfg.Provider == ProviderThirdPartyResponses {
				modelCfg.Thinking.Level = model.ThinkingAuto
			}
		}

		id := cmp.Or(modelCfg.ID, modelCfg.Provider)
		next.Models = append(next.Models, id)
		next.specs[id] = modelCfg
		next.OpenAIOAuthActive = next.OpenAIOAuthActive || modelCfg.OpenAIOAuth
	}
	if _, ok := next.specs[candidate.Default]; ok {
		next.DefaultModel = candidate.Default
	} else if candidate.RequireDefault && (candidate.Default != "" || len(next.Models) > 0) {
		return nil, localsettings.ErrInvalidDefaultModel
	}
	if old != nil && model.IsResponsesConnection(old.DefaultModel) && !candidate.RequireDefault && len(next.Models) > 0 {
		if _, ok := next.specs[old.DefaultModel]; !ok {
			return nil, localsettings.ErrInvalidDefaultModel
		}
	}
	if next.DefaultModel == "" && len(next.Models) > 0 {
		next.DefaultModel = next.Models[0]
	}
	sameWorkspace := old != nil && old.WorkspaceDir == workspaceDir
	if sameWorkspace && old.oauthAccount == next.oauthAccount && reflect.DeepEqual(old.specs, next.specs) && slices.Equal(old.Models, next.Models) && old.SubagentModels == next.SubagentModels {
		// Preference, idle scheduling and ACL-only edits leave every runner intact.
		if old.DefaultModel == next.DefaultModel && reflect.DeepEqual(old.channel, next.channel) && old.idle == next.idle && reflect.DeepEqual(old.WebSearch, next.WebSearch) {
			return old, nil
		}
		reused := *old
		reused.WebSearch = next.WebSearch
		reused.DefaultModel, reused.channel, reused.idle = next.DefaultModel, next.channel, next.idle
		if _, ok := reused.stacks[reused.SubagentModels.Browser.Provider]; !ok {
			reused.DefaultBrowserTasks = reused.BrowserTasks[reused.DefaultModel]
		}
		if _, ok := reused.stacks[reused.SubagentModels.Computer.Provider]; !ok {
			reused.DefaultComputerTasks = reused.ComputerTasks[reused.DefaultModel]
		}
		return &reused, nil
	}
	if sameWorkspace {
		next.files = old.files
	} else {
		files, err := webtools.NewFileService(webtools.FileServiceConfig{WorkingDirectory: workspaceDir})
		if err != nil {
			return nil, err
		}
		next.files = files
	}
	providers := next.Models
	modelStacks := make(map[string]configuredModelStack, len(providers))
	modelRuntimes := make(map[string]api.ModelRuntime, len(providers))
	changed := make(map[string]bool)
	for _, id := range providers {
		modelCfg := next.specs[id]
		if sameWorkspace && (!modelCfg.OpenAIOAuth || old.oauthAccount == next.oauthAccount) && reflect.DeepEqual(old.specs[id], modelCfg) {
			modelStacks[id], modelRuntimes[id] = old.stacks[id], old.Runtimes[id]
			continue
		}
		changed[id] = true
		modelCfg.MediaReader = mediaStore.ReadByURI
		if modelCfg.Provider == ProviderOpenAI && modelCfg.OpenAIOAuth {
			if openAIOAuthMgr == nil {
				return nil, fmt.Errorf("openai oauth is unavailable in headless mode")
			}
			modelCfg.BaseURL = openairesponses.DefaultBaseURL
			modelCfg.APIKeyResolver, modelCfg.OnAuthRejected = openAIOAuthMgr.AccountCredentials(next.oauthAccount)
		}
		stack, stackErr := buildModelStack(ctx, modelCfg, modelClient, cfg.Telemetry, logger)
		if stackErr != nil {
			return nil, stackErr
		}
		modelStacks[id] = stack
		source := modelCfg.Provider
		if source == ProviderThirdPartyResponses {
			source = id
		}
		if modelCfg.GeminiAIStudio && source == ProviderGemini {
			source = "googleAiStudio"
		}
		profile := api.NewCatalogProfile(source, modelCfg.APIKey, modelCfg.BaseURL, modelCfg.Project, modelCfg.Location, modelCfg.CredentialsFile).WithCatalogURL(modelCfg.CatalogURL, modelCfg.CatalogSendKey)
		resolveProfile := func() api.CatalogProfile { return profile }
		if modelCfg.OpenAIOAuth && source == ProviderOpenAI {
			accountID := next.oauthAccount
			resolveProfile = func() api.CatalogProfile {
				st := openAIOAuthMgr.Status()
				if st.ActiveAccountID != accountID {
					return api.OAuthCatalogProfile(openaioauth.Status{})
				}
				return api.OAuthCatalogProfile(st)
			}
		} else if source == ProviderOpenAI && modelCfg.APIKeyResolver != nil {
			resolveProfile = nil // An embedding-supplied resolver has no comparable static credential.
		}
		modelRuntimes[id] = api.ModelRuntime{DisplayName: modelCfg.DisplayName, MainLLM: stack.LLM, ModelSystem: id, CatalogProfile: resolveProfile}
		rt := modelRuntimes[id]
		stack.LLM.ResolveBudget = func(ctx context.Context, name string) adkbridge.TurnBudget {
			return catalogs.RuntimeBudget(ctx, rt, name)
		}
		stack.SubagentLLM.ResolveBudget = stack.LLM.ResolveBudget
		stack.CodingSubagentLLM.ResolveBudget = stack.LLM.ResolveBudget
	}
	home, _ := os.UserHomeDir()
	workspaceLoader := workspace.Loader{Home: home, Fallback: workspaceDir}
	var runnerPlugins []*plugin.Plugin
	workspacePlugin, wsPluginErr := workspaceLoader.Plugin(services.Sessions)
	if wsPluginErr != nil {
		return nil, fmt.Errorf("configure workspace snapshot plugin: %w", wsPluginErr)
	}
	workPlugin, err := plugin.New(plugin.Config{
		Name:                  "tuka_work_restore",
		OnUserMessageCallback: turncontext.MarkInput,
		BeforeRunCallback:     work.BeforeRun,
	})
	if err != nil {
		return nil, fmt.Errorf("configure work restore plugin: %w", err)
	}
	runnerPlugins = append(runnerPlugins, workPlugin)
	if app.memories != nil {
		memoryPlugin, err := app.memories.Plugin()
		if err != nil {
			return nil, err
		}
		runnerPlugins = append(runnerPlugins, memoryPlugin)
	}
	// Built-in skills are a startup resource. Reloading a model must not
	// rescan skill directories or change their set in existing sessions.
	if old != nil {
		cfg.Tools.SkillsDir = ""
	}
	agentTools, builtinSkills, err := assembleTools(ctx, cfg, workspaceDir, b.questions, logger, next.OpenAIOAuthActive)
	if err != nil {
		return nil, err
	}
	if old == nil {
		b.builtin = builtinSkills
	}
	skillSource := workspaceLoader.SkillSource(b.builtin)

	if app.memories != nil {
		memoryTools, memToolErr := app.memories.Tools()
		if memToolErr != nil {
			return nil, memToolErr
		}
		agentTools = append(agentTools, memoryTools...)
	}

	mcpTools, err := app.mcp.Tools()
	if err != nil {
		return nil, err
	}
	agentTools = append(agentTools, mcpTools...)
	mcpPlugin, err := app.mcp.Plugin(services.Sessions)
	if err != nil {
		return nil, err
	}
	sideChatPlugin, err := agentapp.SideChatPlugin(services.Sessions)
	if err != nil {
		return nil, fmt.Errorf("configure side chat plugin: %w", err)
	}
	runnerPlugins = append(runnerPlugins, mcpPlugin, workspacePlugin, sideChatPlugin)
	controlRuns, eventHub, steerBroker, dataDir := app.controlRuns, app.eventHub, b.steer, b.dataDir
	browserTasks := make(map[string]*browseragent.TaskRunner)
	computerTasks := make(map[string]*computeragent.TaskRunner)
	idleTargets := make(map[string]func(context.Context, session.Session) contextcompact.IdleModelTarget, len(modelStacks))
	// A removed provider has no entry in changed. Compare the actual dependencies
	// so disappearance, restoration and credential rotation all invalidate runners.
	subagentChanged := old == nil || old.SubagentModels != next.SubagentModels
	if !subagentChanged {
		for _, spec := range []localsettings.SubagentModelSpec{next.SubagentModels.Coding, next.SubagentModels.Browser, next.SubagentModels.Computer} {
			if spec.Provider != "" && old.stacks[spec.Provider].LLM != modelStacks[spec.Provider].LLM {
				subagentChanged = true
				break
			}
		}
	}

	resolveSubagentBinding := func(role, hostProvider string, spec localsettings.SubagentModelSpec) (subagentBinding, error) {
		hostStack := modelStacks[hostProvider]
		defaultBinding := func() subagentBinding {
			if role == "coding" {
				return subagentBinding{
					provider:        hostProvider,
					modelName:       hostStack.ModelName,
					bridge:          hostStack.CodingSubagentLLM,
					compaction:      hostStack.SubagentCompaction,
					maxOutputTokens: hostStack.CodingSubagentMaxOutputTokens,
					enablePatch:     hostStack.EnableApplyPatch,
				}
			}
			return subagentBinding{
				provider:        hostProvider,
				modelName:       hostStack.ModelName,
				bridge:          hostStack.SubagentLLM,
				compaction:      hostStack.SubagentCompaction,
				maxOutputTokens: hostStack.MaxOutputTokens,
			}
		}
		if spec.Provider == "" {
			return defaultBinding(), nil
		}
		targetStack, ok := modelStacks[spec.Provider]
		if !ok {
			if logger != nil {
				logger.Warn("subagent model provider unavailable; falling back to conversation model",
					"role", role, "configured_provider", spec.Provider, "fallback_provider", hostProvider)
			}
			return defaultBinding(), nil
		}
		base := targetStack.SubagentLLM
		maxOutput := targetStack.MaxOutputTokens
		if role == "coding" {
			base = targetStack.CodingSubagentLLM
			maxOutput = targetStack.CodingSubagentMaxOutputTokens
		}
		effectiveModel, thinking := spec.Resolve(base.Defaults())

		var compactionBridge *adkbridge.Bridge
		var subCompaction *compaction.Config
		if baseComp, ok := targetStack.CompactionLLM.(*adkbridge.Bridge); ok && baseComp != nil {
			_, compThinking := baseComp.Defaults()
			if role == "coding" && spec.ThinkingLevel != "" && spec.Provider != ProviderOpenCodeGo && !model.IsResponsesConnection(spec.Provider) {
				compThinking.Level = thinking.Level
			}
			compactionBridge = &adkbridge.Bridge{
				Backend:            baseComp.Backend,
				DefaultModel:       effectiveModel,
				Observer:           baseComp.Observer,
				Enricher:           baseComp.Enricher,
				Thinking:           compThinking,
				RequestTimeout:     baseComp.RequestTimeout,
				ContextEstimator:   &contextusage.Estimator{PDFPages: mediaStore.PDFPages},
				InputLimitOverride: baseComp.InputLimitOverride,
				Logger:             baseComp.Logger,
				Role:               baseComp.Role,
			}
			if targetStack.SubagentCompaction != nil {
				summarizer, err := contextcompact.NewSummarizer(contextcompact.Config{
					Model: compactionBridge, Logger: logger, PromptTemplate: contextcompact.CacheSafeForkSubagentPromptTemplate,
				})
				if err != nil {
					return subagentBinding{}, err
				}
				copied := *targetStack.SubagentCompaction
				copied.Summarizer = summarizer
				subCompaction = &copied
			}
		}
		overrideBridge := &adkbridge.Bridge{
			Backend:                base.Backend,
			DefaultModel:           effectiveModel,
			Observer:               base.Observer,
			Enricher:               base.Enricher,
			Thinking:               thinking,
			Logger:                 base.Logger,
			Role:                   base.Role,
			ExplicitWorkerThinking: spec.ThinkingLevel != "",
			Summary:                compactionBridge,
			ContextEstimator:       &contextusage.Estimator{PDFPages: mediaStore.PDFPages},
			InputLimitOverride:     base.InputLimitOverride,
			CompactionRatio:        base.CompactionRatio,
			CompactionThreshold:    base.CompactionThreshold,
			FallbackInput:          base.FallbackInput,
			ResolveBudget:          base.ResolveBudget,
		}
		if role == "coding" {
			overrideBridge.AfterCompaction = agentapp.AfterCompaction(workspaceLoader, services.Sessions, nil)
		}
		return subagentBinding{
			provider:        spec.Provider,
			modelName:       effectiveModel,
			bridge:          overrideBridge,
			compaction:      subCompaction,
			maxOutputTokens: maxOutput,
			enablePatch:     targetStack.EnableApplyPatch,
			overridden:      true,
		}, nil
	}

	// Ensure newly created stacks have PDFPages & AfterCompaction wired before
	// any cross-provider subagent binding clones them.
	for _, provider := range providers {
		if changed[provider] {
			st := modelStacks[provider]
			st.SubagentLLM.ContextEstimator.PDFPages = mediaStore.PDFPages
			st.CodingSubagentLLM.ContextEstimator.PDFPages = mediaStore.PDFPages
			st.CodingSubagentLLM.AfterCompaction = agentapp.AfterCompaction(workspaceLoader, services.Sessions, nil)
		}
	}

	for _, provider := range providers {
		stack := modelStacks[provider]

		// Search borrows a second provider's credentials; changing or removing
		// that provider also invalidates the borrower's tool binding.
		borrowed := stack.WebSearchModel
		if stack.DeepSeekNativeSearch {
			borrowed = ProviderDeepSeek
		}
		if !changed[provider] && !subagentChanged && (borrowed == "" || old.stacks[borrowed].LLM == modelStacks[borrowed].LLM) {
			if provider == next.SubagentModels.Browser.Provider {
				next.DefaultBrowserTasks = old.DefaultBrowserTasks
			}
			if task := old.BrowserTasks[provider]; task != nil {
				browserTasks[provider] = task
			}
			if provider == next.SubagentModels.Computer.Provider {
				next.DefaultComputerTasks = old.DefaultComputerTasks
			}
			if task := old.ComputerTasks[provider]; task != nil {
				computerTasks[provider] = task
			}
			if target := old.idleTargets[provider]; target != nil {
				idleTargets[provider] = target
			}
			continue
		}
		browserBinding, err := resolveSubagentBinding("browser", provider, next.SubagentModels.Browser)
		if err != nil {
			return nil, fmt.Errorf("resolve browser subagent model: %w", err)
		}
		computerBinding, err := resolveSubagentBinding("computer", provider, next.SubagentModels.Computer)
		if err != nil {
			return nil, fmt.Errorf("resolve computer subagent model: %w", err)
		}
		codingBinding, err := resolveSubagentBinding("coding", provider, next.SubagentModels.Coding)
		if err != nil {
			return nil, fmt.Errorf("resolve coding subagent model: %w", err)
		}
		workTools, workErr := work.NewToolset()
		if workErr != nil {
			return nil, workErr
		}
		providerTools := make([]tool.Tool, 0, len(agentTools))
		for _, candidate := range agentTools {
			if candidate.Name() != webtools.ApplyPatchToolName || stack.EnableApplyPatch {
				providerTools = append(providerTools, candidate)
			}
		}
		// A borrowed search service must use its own endpoint and credentials,
		// never the calling model's (in particular, not the OpenCode Go key).
		// Connections with server-side hosted web_search skip the local function
		// tool so both declarations never coexist under the same name.
		var searchTool tool.Tool
		var searchErr error
		hasHostedWebSearch := stack.LLM != nil && slices.ContainsFunc(stack.LLM.HostedTools, func(t model.HostedToolDefinition) bool {
			return t.Type == model.HostedToolWebSearch
		})
		if !hasHostedWebSearch {
			if stack.DeepSeekNativeSearch {
				if ds, ok := modelStacks[ProviderDeepSeek]; ok {
					searchTool, searchErr = webtools.NewDeepSeekSearchTool(webtools.DeepSeekSearchConfig{
						HTTPClient: modelClient, BaseURL: ds.BaseURL, APIKey: ds.APIKey,
					})
				}
			} else if searchStack, ok := modelStacks[stack.WebSearchModel]; stack.WebSearchModel != "" && ok {
				searchTool, searchErr = webtools.NewModelSearchTool(searchStack.SearchLLM)
			}
			if searchErr == nil && searchTool == nil && (provider == ProviderOpenCodeGo || provider == ProviderDeepSeek || model.IsResponsesConnection(provider)) {
				searchTool, searchErr = webtools.NewUnavailableSearchTool()
			}
		}
		if searchErr != nil {
			return nil, searchErr
		}
		if searchTool != nil {
			providerTools = append(providerTools, searchTool)
		}
		images, inspectTool, err := b.imageTools(workspaceDir, stack.LLM, stack.mainImages)
		if err != nil {
			return nil, err
		}
		if images != nil {
			if changed[provider] {
				// Published bridges and their pending image queues belong together.
				stack.LLM.AttachScreenshots = images.AttachScreenshots
				stack.mainImages = images
				modelStacks[provider] = stack
			}
			providerTools = append(providerTools, inspectTool)
		}
		if app.browserSessions != nil {
			images, inspectTool, err := b.imageTools(workspaceDir, browserBinding.bridge, nil)
			if err != nil {
				return nil, err
			}
			browserConfig := browseragent.ToolConfig{
				ControlRuns:    controlRuns,
				SessionService: services.Sessions,
				Manager:        app.browserSessions,
				OnProgress: func(userID, sessionID, invocationID, callID string, step int, action string) {
					eventHub.PublishForUser(userID, "browser_agent_progress", map[string]any{"sessionId": sessionID, "invocationId": invocationID, "callId": callID, "step": step, "action": action})
				},
				OnScreenshot: func(userID, sessionID, invocationID, callID string, step int, action, screenshotPath string) {
					eventHub.PublishForUser(userID, "browser_agent_progress", map[string]any{
						"sessionId":      sessionID,
						"invocationId":   invocationID,
						"callId":         callID,
						"step":           step,
						"action":         action,
						"screenshotPath": screenshotPath,
					})
				},
				OnUsage: func(userID, sessionID, invocationID, callID string, usage subagentrun.UsageSummary) {
					eventHub.PublishForUser(userID, "browser_agent_usage", map[string]any{
						"sessionId":    sessionID,
						"invocationId": invocationID,
						"callId":       callID,
						"usage":        usage,
					})
				},
				OnCompaction: func(userID, sessionID, invocationID, callID string, info subagentrun.CompactionSummary) {
					eventHub.PublishForUser(userID, "browser_agent_compaction", map[string]any{
						"sessionId": sessionID, "invocationId": invocationID, "callId": callID, "compaction": info,
					})
				},
				Compaction:       browserBinding.compaction,
				EstimateBudget:   browserBinding.bridge.EstimateBudget,
				Model:            browserBinding.bridge,
				ModelName:        browserBinding.modelName,
				InspectImageTool: inspectTool,
				Images:           images,
				Steer:            steerBroker,
				RunLogDir:        filepath.Join(dataDir, "browser-runs"),
				Logger:           logger,
			}
			browserTool, browserErr := browseragent.NewTool(browserConfig)
			if browserErr != nil {
				return nil, fmt.Errorf("configure browser_agent: %w", browserErr)
			}
			providerTools = append(providerTools, browserTool)
			explicitBrowserConfig := browserConfig
			if browserBinding.overridden {
				// Without an explicit model, standalone tasks use the same complete
				// binding as the tool, without publishing parent-conversation events.
				if provider == browserBinding.provider {
					standalone := browserConfig
					standalone.OnProgress, standalone.OnScreenshot = nil, nil
					standalone.OnUsage, standalone.OnCompaction = nil, nil
					next.DefaultBrowserTasks, err = browseragent.NewTaskRunner(standalone)
					if err != nil {
						return nil, fmt.Errorf("configure default browser tasks: %w", err)
					}
				}
				explicitBrowserConfig.Compaction = stack.SubagentCompaction
				explicitBrowserConfig.EstimateBudget = stack.SubagentLLM.EstimateBudget
				explicitBrowserConfig.Model = stack.SubagentLLM
				explicitBrowserConfig.ModelName = stack.ModelName
				explicitBrowserConfig.Images, explicitBrowserConfig.InspectImageTool, err = b.imageTools(workspaceDir, stack.SubagentLLM, nil)
				if err != nil {
					return nil, err
				}
			}
			taskRunner, err := browseragent.NewTaskRunner(explicitBrowserConfig)
			if err != nil {
				return nil, fmt.Errorf("configure external browser tasks: %w", err)
			}
			browserTasks[provider] = taskRunner
		}
		if app.computerCtl != nil {
			images, inspectTool, err := b.imageTools(workspaceDir, computerBinding.bridge, nil)
			if err != nil {
				return nil, err
			}
			computerConfig := computeragent.ToolConfig{
				ControlRuns:    controlRuns,
				SessionService: services.Sessions,
				RunLogDir:      filepath.Join(dataDir, "computer-runs"),
				Manager:        app.computerCtl,
				OnProgress: func(userID, sessionID, invocationID, callID string, step int, action string) {
					eventHub.PublishForUser(userID, "computer_agent_progress", map[string]any{"sessionId": sessionID, "invocationId": invocationID, "callId": callID, "step": step, "action": action})
				},
				OnScreenshot: func(userID, sessionID, invocationID, callID string, step int, action, screenshotPath string) {
					eventHub.PublishForUser(userID, "computer_agent_progress", map[string]any{
						"sessionId":      sessionID,
						"invocationId":   invocationID,
						"callId":         callID,
						"step":           step,
						"action":         action,
						"screenshotPath": screenshotPath,
					})
				},
				OnUsage: func(userID, sessionID, invocationID, callID string, usage subagentrun.UsageSummary) {
					eventHub.PublishForUser(userID, "computer_agent_usage", map[string]any{
						"sessionId":    sessionID,
						"invocationId": invocationID,
						"callId":       callID,
						"usage":        usage,
					})
				},
				OnCompaction: func(userID, sessionID, invocationID, callID string, info subagentrun.CompactionSummary) {
					eventHub.PublishForUser(userID, "computer_agent_compaction", map[string]any{
						"sessionId": sessionID, "invocationId": invocationID, "callId": callID, "compaction": info,
					})
				},
				Compaction:       computerBinding.compaction,
				EstimateBudget:   computerBinding.bridge.EstimateBudget,
				Model:            computerBinding.bridge,
				ModelName:        computerBinding.modelName,
				InspectImageTool: inspectTool,
				Images:           images,
				Steer:            steerBroker,
				Logger:           logger,
			}
			computerTool, computerErr := computeragent.NewTool(computerConfig)
			if computerErr != nil {
				return nil, fmt.Errorf("configure computer_agent: %w", computerErr)
			}
			providerTools = append(providerTools, computerTool)
			explicitComputerConfig := computerConfig
			if computerBinding.overridden {
				// Without an explicit model, standalone tasks use the same complete
				// binding as the tool, without publishing parent-conversation events.
				if provider == computerBinding.provider {
					standalone := computerConfig
					standalone.OnProgress, standalone.OnScreenshot = nil, nil
					standalone.OnUsage, standalone.OnCompaction = nil, nil
					next.DefaultComputerTasks, err = computeragent.NewTaskRunner(standalone)
					if err != nil {
						return nil, fmt.Errorf("configure default computer tasks: %w", err)
					}
				}
				explicitComputerConfig.Compaction = stack.SubagentCompaction
				explicitComputerConfig.EstimateBudget = stack.SubagentLLM.EstimateBudget
				explicitComputerConfig.Model = stack.SubagentLLM
				explicitComputerConfig.ModelName = stack.ModelName
				explicitComputerConfig.Images, explicitComputerConfig.InspectImageTool, err = b.imageTools(workspaceDir, stack.SubagentLLM, nil)
				if err != nil {
					return nil, err
				}
			}
			taskRunner, err := computeragent.NewTaskRunner(explicitComputerConfig)
			if err != nil {
				return nil, err
			}
			computerTasks[provider] = taskRunner
		}
		var codingTools []tool.Tool
		for _, t := range agentTools {
			switch t.Name() {
			case "Read", "Write", "Edit", "Glob", "Grep", "shell":
				codingTools = append(codingTools, t)
			case webtools.ApplyPatchToolName:
				if codingBinding.enablePatch {
					codingTools = append(codingTools, t)
				}
			}
		}
		publishCoding := func(p codingagent.Parent, kind string, data map[string]any) {
			data["sessionId"] = p.Session
			data["invocationId"] = p.Invocation
			data["callId"] = p.Call
			data["subagentSessionId"] = p.Child
			eventHub.PublishForUser(p.User, "coding_agent_"+kind, data)
		}
		codingTool, codingErr := codingagent.NewTool(codingagent.ToolConfig{
			Sessions: services.Sessions, Workspace: workspaceLoader, Tools: codingTools, Model: codingBinding.bridge,
			MaxOutputTokens: codingBinding.maxOutputTokens, Compaction: codingBinding.compaction, Steer: steerBroker,
			RunLogDir: filepath.Join(dataDir, "coding-runs"),
			NewEventStream: func(p codingagent.Parent) func(*session.Event) {
				project := api.NewLiveEventProjector(mediaStore)
				return func(ev *session.Event) {
					if view, ok := project(ev); ok {
						publishCoding(p, "event", map[string]any{"event": view})
					}
				}
			},
			OnProgress: func(p codingagent.Parent, step int, action string) {
				publishCoding(p, "progress", map[string]any{"step": step, "action": action})
			},
			OnUsage: func(p codingagent.Parent, u subagentrun.UsageSummary) {
				publishCoding(p, "usage", map[string]any{"usage": u})
			},
			OnCompaction: func(p codingagent.Parent, c subagentrun.CompactionSummary) {
				publishCoding(p, "compaction", map[string]any{"compaction": c})
			},
		})
		if codingErr != nil {
			return nil, fmt.Errorf("configure coding_agent: %w", codingErr)
		}
		// Shared runners also serve channels and schedules. The work toolset is
		// present for every interactive turn (including Plan) and only those turns.
		workTools = append(workTools, codingTool)
		agentSkillToolset, skillErr := newSkillToolset(ctx, skillSource)
		if skillErr != nil {
			return nil, skillErr
		}
		skillToolsets := []tool.Toolset{agentSkillToolset, workTools}
		if changed[provider] {
			stack.LLM.AfterCompaction = agentapp.AfterCompaction(workspaceLoader, services.Sessions, agentSkillToolset)
			stack.LLM.Steering = steerBroker
			stack.LLM.ContextEstimator.PDFPages = mediaStore.PDFPages
		}
		afterMainToolPublish := func(ctx agent.Context, t tool.Tool, _ map[string]any, result map[string]any, toolErr error) (map[string]any, error) {
			// A successful Save is only a reservation until the merged response
			// commits its ArtifactDelta. Neither early events nor interrupt repair
			// may turn a provisional receipt into a plan card.
			if ctx == nil || (t != nil && t.Name() == "ask_user" && b.questions != nil && b.questions.Store != nil) || (t != nil && t.Name() == "write_artifact") {
				return nil, nil
			}
			callID := strings.TrimSpace(ctx.FunctionCallID())
			if callID != "" && toolErr == nil && len(result) > 0 {
				hitl.RecordTurnToolResult(ctx, callID, result)
				if asynctask.IsReceipt(result) {
					return nil, nil
				}
			}
			sessionID := strings.TrimSpace(ctx.SessionID())
			if callID == "" || sessionID == "" {
				return nil, nil
			}
			invocationID := strings.TrimSpace(ctx.InvocationID())
			var toolName string
			if t != nil {
				toolName = t.Name()
			}
			var resultPayload any
			if toolErr != nil {
				resultPayload = map[string]any{"error": toolErr.Error()}
			} else if result != nil {
				if raw, err := json.Marshal(result); err == nil && len(raw) <= 64<<10 {
					resultPayload = result
				}
			}
			if b.recordEarlyToolResult != nil {
				b.recordEarlyToolResult(strings.TrimSpace(ctx.UserID()), sessionID, invocationID, callID, toolName, resultPayload)
			}
			if eventHub != nil {
				payload := map[string]any{
					"sessionId": sessionID, "invocationId": invocationID, "callId": callID,
				}
				if t != nil {
					payload["name"] = toolName
				}
				if resultPayload != nil {
					payload["result"] = resultPayload
				}
				eventHub.Publish("tool_completed", payload)
			}
			return nil, nil
		}
		var mainModel adkmodel.LLM = stack.LLM
		beforeModelCallbacks := []llmagent.BeforeModelCallback{workspaceLoader.BeforeModel, work.BeforeModel}
		if images != nil {
			beforeModelCallbacks = append(beforeModelCallbacks, images.BeforeModel)
			mainModel = &subagentvision.FallbackModel{
				Inner:  stack.LLM,
				Images: images,
			}
		}
		agentCfg := agentapp.Config{
			ModelContinuation: model.IsResponsesConnection(provider),
			Name:              cfg.AgentName, Description: cfg.Description, Instruction: cfg.Instruction,
			Model: mainModel, Tools: providerTools, Toolsets: skillToolsets,
			MaxOutputTokens:      stack.MaxOutputTokens,
			BeforeModelCallbacks: beforeModelCallbacks,
			BeforeToolCallbacks:  []llmagent.BeforeToolCallback{workspaceLoader.BeforeTool},
			AfterToolCallbacks:   []llmagent.AfterToolCallback{afterMainToolPublish},
			OnToolErrorCallbacks: []llmagent.OnToolErrorCallback{webtools.RecoverToolError},
		}
		if images != nil {
			agentCfg.AfterAgentCallbacks = []agent.AfterAgentCallback{images.AfterAgent}
		}
		if cfg.Telemetry != nil {
			toolTracker := telemetry.NewToolTracker(cfg.Telemetry.Metrics)
			agentCfg.BeforeToolCallbacks = append(agentCfg.BeforeToolCallbacks, toolTracker.BeforeTool)
			agentCfg.AfterToolCallbacks = append(agentCfg.AfterToolCallbacks, toolTracker.AfterTool)
		}
		rootAgent, agentErr := cfg.NewAgent(agentCfg)
		if agentErr != nil {
			return nil, agentErr
		}
		adkRunner, runnerErr := runner.New(runner.Config{
			AppName: cfg.AppName, Agent: rootAgent,
			SessionService: services.Sessions, ArtifactService: services.Artifacts, MemoryService: services.Memory,
			AutoCreateSession: true,
			Compaction:        compactionbridge.RunnerConfig(stack.Compaction),
			PluginConfig:      runner.PluginConfig{Plugins: runnerPlugins},
		})
		if runnerErr != nil {
			return nil, fmt.Errorf("create %s ADK runner: %w", provider, runnerErr)
		}
		modelRuntime := modelRuntimes[provider]
		modelRuntime.Runner = adkRunner
		modelRuntime.TitleGenerator = &api.TitleGenerator{
			Model: stack.AuxiliaryLLM, ModelName: stack.ModelName,
			MaxOutputTokens: defaultTitleMaxTokens, Timeout: defaultTitleTimeout,
		}
		modelRuntimes[provider] = modelRuntime
		if stack.Compaction != nil && stack.Compaction.Summarizer != nil && stack.LLM != nil {
			toolDecls := buildIdleToolDeclarations(append(providerTools, workTools...))
			idleTargets[provider] = func(ctx context.Context, sess session.Session) contextcompact.IdleModelTarget {
				choice := api.SessionChatModel(sess)
				modelName := choice.ID
				thinkingLevel := choice.ThinkingLevel
				if modelName == "" {
					defaultModel, defaultThinking := stack.LLM.Defaults()
					modelName = cmp.Or(defaultModel, stack.ModelName)
					thinkingLevel = defaultThinking.Level
				}
				budget := catalogs.RuntimeBudget(ctx, modelRuntime, modelName)
				return contextcompact.IdleModelTarget{
					Provider: provider,
					BindSummary: func(ctx context.Context) context.Context {
						if modelName != "" {
							ctx = stack.LLM.WithTurnModel(ctx, modelName, thinkingLevel)
						}
						return stack.LLM.WithTurnBudget(ctx, budget)
					},
					Summarizer:    stack.Compaction.Summarizer,
					HardThreshold: stack.LLM.CompactionThresholdFor(budget.Limits),
					Estimate: func(estCtx context.Context, events []*session.Event) (int, error) {
						if modelName != "" {
							estCtx = stack.LLM.WithTurnModel(estCtx, modelName, thinkingLevel)
						}
						return stack.LLM.EstimateBudget(estCtx, buildIdleEstimateRequest(modelName, cfg.Instruction, toolDecls, events))
					},
				}
			}
		}
	}

	next.Runtimes, next.stacks = modelRuntimes, modelStacks
	next.BrowserTasks, next.ComputerTasks = browserTasks, computerTasks
	if next.DefaultBrowserTasks == nil {
		next.DefaultBrowserTasks = browserTasks[next.DefaultModel]
	}
	if next.DefaultComputerTasks == nil {
		next.DefaultComputerTasks = computerTasks[next.DefaultModel]
	}
	next.idleTargets = idleTargets
	next.feishuModels = make(map[string]feishu.ModelRuntime, len(providers))
	next.weixinModels = make(map[string]weixin.ModelRuntime, len(providers))
	for name, rt := range modelRuntimes {
		next.feishuModels[name] = feishu.ModelRuntime{Runner: rt.Runner, ModelSystem: rt.ModelSystem, BindBudget: rt.MainLLM.BindDefault, TitleGenerator: rt.TitleGenerator}
		next.weixinModels[name] = weixin.ModelRuntime{Runner: rt.Runner, ModelSystem: rt.ModelSystem, BindBudget: rt.MainLLM.BindDefault, TitleGenerator: rt.TitleGenerator}
	}
	return next, nil
}

// Store serializes candidate creation and publication, including OAuth and the
// narrow model-choice endpoint. Reads on the request path are lock-free.
func (b *runtimeBuilder) prepare(ctx context.Context, candidate localsettings.Candidate) (func(), error) {
	if b.app.closed.Load() {
		return nil, context.Canceled
	}
	old := b.app.live.Load()
	var options Config
	if candidate.PreferenceOnly {
		options.Isolation.WorkspaceDir = old.WorkspaceDir
		options.HTTP.DefaultModel = old.DefaultModel
		options.SubagentModels = old.SubagentModels
		options.WebSearch = old.WebSearch
		options.Feishu, options.IdleCompaction = old.channel, old.idle
		for _, id := range old.Models {
			options.Models = append(options.Models, old.specs[id])
		}
	} else {
		var err error
		options, err = b.cfg.ResolveSettings(candidate.File)
		if err != nil {
			return nil, localsettings.ErrRuntimeConfig
		}
	}
	next, err := b.build(ctx, old, options, candidate)
	if err == localsettings.ErrInvalidDefaultModel {
		return nil, err
	}
	if err != nil {
		return nil, localsettings.ErrRuntimeConfig
	}
	if next == old {
		return func() {}, nil
	}
	if err = b.app.feishu.prepare(old, next); err != nil {
		return nil, localsettings.ErrRuntimeConfig
	}
	idle := options.IdleCompaction
	invalidate := old.DefaultModel != next.DefaultModel || old.oauthAccount != next.oauthAccount ||
		old.WorkspaceDir != next.WorkspaceDir || !reflect.DeepEqual(old.specs, next.specs)
	return func() {
		b.catalogs.Activate(next.Runtimes)
		b.app.live.Store(next)
		if old.feishu != next.feishu {
			b.app.feishu.changed()
		}
		if w := b.app.idleCompactor; w != nil {
			w.ApplyRuntime(idle.Enabled, idle.IdleAfter, idle.MinTokens, invalidate)
		}
	}, nil
}
