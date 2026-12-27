package harness

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"log/slog"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/arloor/tuka/daemon/internal/asynctask"
	"github.com/arloor/tuka/daemon/internal/sessionrun"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/api"
	"github.com/arloor/tuka/daemon/internal/browseragent"
	"github.com/arloor/tuka/daemon/internal/channels/feishu"
	"github.com/arloor/tuka/daemon/internal/channels/weixin"
	"github.com/arloor/tuka/daemon/internal/computeragent"
	"github.com/arloor/tuka/daemon/internal/contextcompact"
	"github.com/arloor/tuka/daemon/internal/controlrun"
	"github.com/arloor/tuka/daemon/internal/feishubind"
	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/localmedia"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	"github.com/arloor/tuka/daemon/internal/mcpclient"
	"github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/openaioauth"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/scheduletask"
	"github.com/arloor/tuka/daemon/internal/terminal"
	webtools "github.com/arloor/tuka/daemon/internal/tools"
	"github.com/arloor/tuka/daemon/internal/usermemory"
	"github.com/arloor/tuka/daemon/internal/work"
	"github.com/arloor/tuka/daemon/internal/workspace"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/skilltoolset/skill"
	"google.golang.org/genai"
)

// App is a running local Tuka daemon: loopback HTTP/SSE handler, Feishu
// long-connection worker, and scheduled task worker.
type App struct {
	questionDBPath string
	questionServer *api.Server
	controlRuns    *controlrun.Registry
	terminals      *terminal.Manager
	Handler        http.Handler
	Addr           string
	AppName        string
	DefaultModel   string
	Providers      []string

	logger          *slog.Logger
	feishu          *feishuManager
	live            atomic.Pointer[generation]
	weixin          *weixin.Plugin
	scheduler       *scheduletask.Scheduler
	mcp             *mcpclient.Manager
	memories        *usermemory.Service
	idleCompactor   *contextcompact.IdleWorker
	httpServer      *http.Server
	remoteManager   *RemoteListenerManager
	remoteInitCfg   localsettings.RemoteAccessConfig
	headless        bool
	eventHub        *api.EventHub
	cancelAPIRuns   context.CancelFunc
	browserSessions *browseragent.Manager
	computerCtl     *computeragent.Manager
	onReady         func(string)
	closers         []func(context.Context)
	closed          atomic.Bool
	closeMu         sync.Mutex
}

// Bootstrap constructs all local services, runners, channels, and the HTTP API.
func Bootstrap(ctx context.Context, cfg Config) (*App, error) {
	app, err := bootstrap(ctx, cfg)
	if err != nil {
		if app != nil {
			closeCtx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
			app.Close(closeCtx)
			cancel()
		}
		return nil, err
	}
	return app, nil
}

func bootstrap(ctx context.Context, cfg Config) (*App, error) {
	cfg.applyDefaults()
	if err := validateConfig(cfg); err != nil {
		return nil, err
	}
	logger := cfg.Logger
	app := &App{
		Addr:         cfg.HTTP.Addr,
		AppName:      cfg.AppName,
		DefaultModel: cfg.HTTP.DefaultModel,
		logger:       logger,
		onReady:      cfg.OnReady,
	}

	databasePath := cfg.Isolation.DatabasePath
	dataDir := cfg.DataDir
	if strings.TrimSpace(dataDir) == "" {
		dataDir = filepath.Dir(databasePath)
	}
	workDataDir, err := filepath.Abs(dataDir)
	if err != nil {
		return app, err
	}
	workspaceDir := cfg.Isolation.WorkspaceDir
	mediaDir := strings.TrimSpace(cfg.Isolation.MediaDir)
	if mediaDir == "" {
		mediaDir = filepath.Join(dataDir, "media")
	}
	for _, dir := range []string{filepath.Dir(databasePath), workspaceDir, mediaDir} {
		if err := os.MkdirAll(dir, 0o700); err != nil {
			return app, fmt.Errorf("create directory %q: %w", dir, err)
		}
	}
	if err := ValidateWorkspaceIsolation(databasePath, workspaceDir); err != nil {
		return app, err
	}

	runScreenshotDirs := []string{filepath.Join(dataDir, "browser-runs"), filepath.Join(dataDir, "computer-runs")}
	if keyFile := cfg.Isolation.KeyFile; keyFile != "" {
		if err := ValidateWorkspaceIsolation(keyFile, workspaceDir); err != nil {
			return app, fmt.Errorf("keep database key in a dedicated directory outside the workspace: %w", err)
		}
	}

	services, err := tukaruntime.OpenPersistentServices(ctx, databasePath, cfg.Isolation.DatabaseKey, true)
	cfg.Isolation.DatabaseKey = nil
	if err != nil {
		return app, err
	}
	app.addCloser(func(context.Context) { _ = services.Close() })
	_ = os.Chmod(databasePath, 0o600)

	plans, err := work.NewArtifactService(ctx, workDataDir, services.DB(), services.ReadDB(), services.Artifacts, cfg.PauseArtifactWrites)
	if err != nil {
		return app, fmt.Errorf("configure artifact storage: %w", err)
	}
	services.Artifacts = plans
	mediaStore, err := localmedia.NewWithReader(ctx, mediaDir, services.DB(), services.ReadDB())
	if err != nil {
		return app, fmt.Errorf("configure local media store: %w", err)
	}
	settingsStore, err := localsettings.New(ctx, dataDir, cfg.ConfigPath, services.DB())
	if err != nil {
		return app, fmt.Errorf("configure local settings: %w", err)
	}
	if !cfg.Headless {
		if err := settingsStore.InitTunnelIdentity(); err != nil {
			logger.Warn("initialize relay device identity failed", "error", err)
		}
	}
	bindStore, err := feishubind.NewStore(ctx, services.DB())
	if err != nil {
		return app, fmt.Errorf("configure feishu bind store: %w", err)
	}
	feishuBinder, err := feishubind.NewService(bindStore)
	if err != nil {
		return app, fmt.Errorf("configure feishu bind service: %w", err)
	}
	scheduleStore, err := scheduletask.NewStore(ctx, services.DB())
	if err != nil {
		return app, fmt.Errorf("configure scheduled tasks store: %w", err)
	}

	projectStore, err := workspace.NewStoreWithReader(ctx, services.DB(), services.ReadDB(), nil)
	if err != nil {
		return app, fmt.Errorf("configure projects: %w", err)
	}
	home, _ := os.UserHomeDir()
	workspaceLoader := workspace.Loader{Home: home, Fallback: workspaceDir}
	eventHub := api.NewEventHub()
	app.eventHub = eventHub
	controlRuns := controlrun.New()
	app.controlRuns = controlRuns
	controller := sessionrun.New(services.DB(), services.ReadDB(), "")
	questionBroker := hitl.NewBroker()
	questionBroker.Store = hitl.NewStore(services.DB(), services.ReadDB(), cfg.AppName, services.Sessions)
	questionBroker.AddHooks(hitl.Hooks{
		OnRequested: func(q hitl.PendingQuestion) {
			payload := map[string]any{
				"sessionId": q.SessionID,
				"requestId": q.RequestID,
				"question":  q,
			}
			controller.AddRouting(sessionrun.Key{App: cfg.AppName, User: q.UserID, Session: q.SessionID}, payload)
			eventHub.PublishForUser(q.UserID, "user_question_requested", payload)
		},
		OnResolved: func(q hitl.PendingQuestion, res hitl.Resolution) {
			if res.Status == hitl.StatusAnswered || res.Status == hitl.StatusDismissed {
				eventHub.PublishForUser(q.UserID, "tool_completed", map[string]any{"sessionId": q.SessionID, "invocationId": q.InvocationID, "callId": q.CallID, "name": "ask_user", "result": webtools.QuestionOutput(res)})
			}
			payload := map[string]any{
				"sessionId": q.SessionID,
				"requestId": q.RequestID,
				"status":    res.Status,
			}
			controller.AddRouting(sessionrun.Key{App: cfg.AppName, User: q.UserID, Session: q.SessionID}, payload)
			eventHub.PublishForUser(q.UserID, "user_question_resolved", payload)
		},
	})
	steerBroker := hitl.NewSteerBroker()
	steerBroker.AddHooks(hitl.SteerHooks{
		OnQueued: func(msg hitl.SteerMessage) {
			eventHub.Publish("run_steered", map[string]any{
				"sessionId": msg.SessionID,
				"steer":     msg,
			})
		},
		OnDelivered: func(_ string, sessionID, target string, messages []hitl.SteerMessage) {
			ids := make([]string, 0, len(messages))
			for _, m := range messages {
				ids = append(ids, m.ID)
			}
			eventHub.Publish("run_steer_delivered", map[string]any{
				"sessionId": sessionID,
				"target":    target,
				"ids":       ids,
				"messages":  messages,
			})
		},
	})

	modelClient := cfg.HTTPClient
	if modelClient == nil {
		modelClient, err = newModelHTTPClient()
		if err != nil {
			return app, err
		}
	}

	var server atomic.Pointer[api.Server]
	var (
		openAIOAuthMgr    *openaioauth.Manager
		openAIOAuthActive bool
	)
	for _, m := range cfg.Models {
		if m.Provider == ProviderOpenAI && m.OpenAIOAuth {
			openAIOAuthActive = true
			break
		}
	}
	dynamic := cfg.ResolveSettings != nil
	if !cfg.Headless {
		mgr, oauthErr := openaioauth.NewManager(openaioauth.Config{
			DataDir:                   dataDir,
			AppName:                   "Tuka",
			Logger:                    logger,
			BackgroundRefreshInterval: openaioauth.DefaultBackgroundRefreshInterval,
			ApplyAccount: func(st openaioauth.Status, activate bool) error {
				if srv := server.Load(); dynamic && srv != nil {
					return srv.ApplyOAuthAccount(st, activate)
				}
				return nil
			},
			OnChange: func(st openaioauth.Status) {
				if dynamic {
					if !st.RemoteCallback {
						eventHub.PublishLocalAdmin("openai_oauth_updated", map[string]any{"status": st, "restartRequired": false})
					}
					return
				}
				if !st.Silent {
					if st.Connected && st.PlanUsageGranted {
						if _, setErr := settingsStore.SetOpenAIAuthMode(context.Background(), localsettings.OpenAIAuthModeChatGPTOAuth); setErr != nil {
							logger.Warn("persist openai chatgpt_oauth mode failed", "error", setErr)
						}
						if !openAIOAuthActive {
							st.RestartRequired = true
						}
					} else if !st.Connected && openAIOAuthActive {
						st.RestartRequired = true
					}
				}
				// The initiating remote desktop owns the restart confirmation.
				if st.RemoteCallback {
					eventHub.Publish("instance_settings_changed", nil)
					return
				}
				eventHub.PublishLocalAdmin("openai_oauth_updated", map[string]any{
					"status":          st,
					"restartRequired": st.RestartRequired,
				})
			},
		})
		if oauthErr != nil {
			return app, fmt.Errorf("configure openai oauth manager: %w", oauthErr)
		}
		openAIOAuthMgr = mgr
		app.addCloser(func(context.Context) { mgr.Close() })
	}

	catalogs := api.NewModelCatalogs(settingsStore.ConfigPath())
	if cfg.Memory.Enabled {
		directory := cfg.Memory.Directory
		if directory == "" {
			directory = filepath.Join(filepath.Dir(databasePath), "memory")
		}
		if err := ValidateMemoryIsolation(databasePath, directory); err != nil {
			return app, err
		}
		memories, memErr := usermemory.NewWithContext(ctx, usermemory.Config{
			Directory: directory, AppName: cfg.AppName, AgentName: cfg.AgentName,
			Sessions: services.Sessions, SessionLookup: services.Catalog, Logger: logger,
			LockWaitTimeout: 5 * time.Second,
		})
		if memErr != nil {
			return app, fmt.Errorf("configure memory: %w", memErr)
		}
		app.memories = memories
		app.addCloser(func(context.Context) { _ = memories.Close() })
		services.Memory = memories
		cfg.Instruction += usermemory.Instruction
	}

	if cfg.Tools.BrowserAgent {
		app.browserSessions = browseragent.NewManager(browseragent.ManagerConfig{
			OnTakeover:       controlRuns.HandoverBrowser,
			PreferredBrowser: cfg.Tools.Browser.PreferredBrowser,
			ExecutablePath:   cfg.Tools.Browser.ExecutablePath,
			UserDataDir:      cfg.Tools.Browser.UserDataDir,
			DefaultProfile:   cfg.Tools.Browser.Profile,
			AgentBrowserBin:  cfg.Tools.Browser.AgentBrowserBin,
			EnableRelay:      true,
			RelayAddr:        cfg.Tools.Browser.RelayAddr,
			DataDir:          cfg.DataDir,
			Logger:           logger,
		})
		app.addCloser(func(closeCtx context.Context) {
			app.browserSessions.Close(closeCtx)
		})
		if spec, detectErr := app.browserSessions.DetectBrowser(browseragent.SessionRequest{}); detectErr == nil {
			logger.Info("browser subagent ready", "browser", spec.Kind, "profile", spec.ProfileDir, "executable", spec.ExecutablePath)
		} else {
			logger.Warn("browser subagent browser detection deferred", "error", detectErr)
		}
		if abBin, abErr := app.browserSessions.ResolveAgentBrowserBin(); abErr == nil {
			logger.Info("agent-browser CLI ready", "binary", abBin)
		} else {
			logger.Warn("agent-browser CLI detection deferred", "error", abErr)
		}
	}

	if cfg.Tools.ComputerAgent {
		app.computerCtl = computeragent.NewManager(computeragent.ManagerConfig{
			ControlBin: cfg.Tools.Computer.ControlBin,
			Logger:     logger,
		})
		if bin, detectErr := app.computerCtl.ResolveBinary(); detectErr == nil {
			logger.Info("computer subagent ready", "platform", app.computerCtl.Platform(), "binary", bin)
		} else {
			logger.Warn("computer subagent binary detection deferred", "error", detectErr)
		}
	}

	remoteImageFetcher, err := webtools.NewImageFetchService(webtools.FetchServiceConfig{})
	if err != nil {
		return app, fmt.Errorf("configure image proxy: %w", err)
	}

	if cfg.DesktopManaged && !cfg.Headless {
		app.mcp = mcpclient.New(workDataDir)
		app.addCloser(app.mcp.Close)
	}
	builder := &runtimeBuilder{
		app: app, cfg: cfg, services: services, media: mediaStore, modelClient: modelClient,
		catalogs: catalogs, oauth: openAIOAuthMgr, questions: questionBroker, steer: steerBroker,
		images:  remoteImageFetcher,
		dataDir: dataDir, screenshots: runScreenshotDirs,
	}
	// Do not keep the initial keys and model objects alive via the factory.
	builder.cfg.Models = nil
	builder.cfg.Feishu = FeishuConfig{}
	initial, err := settingsStore.Candidate(ctx)
	if err != nil {
		return app, err
	}
	if initial.Default == "" {
		initial.Default = initial.File.DefaultModel
	}
	first, err := builder.build(ctx, nil, cfg, initial)
	if err != nil {
		return app, err
	}
	cfg.Models, cfg.Feishu = nil, FeishuConfig{}
	app.DefaultModel, app.Providers = first.DefaultModel, first.Models
	imageFetcher := &compositeImageFetcher{local: mediaStore, remote: remoteImageFetcher}
	if mediaStore != nil {
		imageFetcher.remote = localmedia.NewRemoteImageCache(mediaStore, remoteImageFetcher.FetchImage)
	}

	// Channels are constructed before the API, but start only after bootstrap.
	var productAPI *api.Server
	var shared *sessionrun.Controller
	if flag := os.Getenv("TUKA_SESSION_RUNS_V1"); flag == "" || flag == "1" {
		shared = controller
	}
	updateDefaultModel := func(ctx context.Context, provider string) error {
		return productAPI.UpdateDefaultModel(ctx, provider)
	}

	channelImages := &channelImageFetcher{compositeImageFetcher: imageFetcher, currentFiles: func() *webtools.FileService { return app.live.Load().files }, runDirs: runScreenshotDirs}
	feishuCfg := feishu.Config{SessionRuns: shared,
		AppName: cfg.AppName,
		LiveRuntime: func() feishu.RuntimeSnapshot {
			g := app.live.Load()
			return feishu.RuntimeSnapshot{Models: g.feishuModels, DefaultModel: g.DefaultModel, WorkspaceDir: g.WorkspaceDir}
		},
		Sessions:          services.Sessions,
		Logger:            logger,
		SessionCatalog:    services.Catalog,
		SessionSelections: services.FeishuSelections,
		MaxConcurrentRuns: cfg.Limits.MaxConcurrentRuns,
		AgentName:         cfg.AgentName,
		Binder:            feishuBinder,
		ModelResolver:     settingsStore,
		SetDefaultModel:   updateDefaultModel,
		Images:            channelImages,
		Media:             mediaStore,
		StrictAccess:      true,

		OnStatus: func(state, errMsg string) {
			eventHub.Publish("feishu_status", map[string]any{"state": state, "error": errMsg})
		},
		OnBindRequest: func(openID, code string) {
			eventHub.Publish("feishu_bind_request", map[string]any{"openId": openID, "code": code})
		},
		OnTitleUpdated: func(sessionID, title string) {
			eventHub.Publish("session_title_updated", map[string]any{"sessionId": sessionID, "title": title})
		},
		Questions: questionBroker,
	}
	if app.memories != nil {
		feishuCfg.Memories = app.memories
	}

	app.feishu = &feishuManager{cfg: feishuCfg, live: &app.live}
	if err := app.feishu.prepare(nil, first); err != nil {
		return app, err
	}
	catalogs.Activate(first.Runtimes)
	app.live.Store(first)
	questionBroker.AddHooks(hitl.Hooks{OnRequested: func(q hitl.PendingQuestion) {
		if ch := app.live.Load().feishu; ch != nil {
			ch.OnQuestionRequested(q)
		}
	}})
	app.addCloser(app.feishu.close)
	if !cfg.Headless && services.WeixinState != nil {
		weixinCfg := weixin.Config{SessionRuns: shared,
			AppName:   cfg.AppName,
			AgentName: cfg.AgentName,
			BotAgent:  fmt.Sprintf("Tuka/%s", cmp.Or(strings.TrimSpace(cfg.Version), "0.0.0")),
			LiveRuntime: func() weixin.RuntimeSnapshot {
				g := app.live.Load()
				return weixin.RuntimeSnapshot{Models: g.weixinModels, DefaultModel: g.DefaultModel, WorkspaceDir: g.WorkspaceDir}
			},
			DefaultModel:      app.DefaultModel,
			Sessions:          services.Sessions,
			SessionCatalog:    services.Catalog,
			State:             services.WeixinState,
			ModelResolver:     settingsStore,
			SetDefaultModel:   updateDefaultModel,
			Media:             mediaStore,
			Images:            channelImages,
			MaxConcurrentRuns: cfg.Limits.MaxConcurrentRuns,
			Questions:         questionBroker,
			Logger:            logger,
			OnStatus: func(st weixin.StatusSnapshot) {
				eventHub.PublishLocalAdmin("weixin_status", map[string]any{"status": st})
			},
			OnLoginUpdated: func(st weixin.LoginState) {
				eventHub.PublishLocalAdmin("weixin_login_updated", map[string]any{"login": st})
			},
			OnTitleUpdated: func(sessionID, title string) {
				eventHub.Publish("session_title_updated", map[string]any{"sessionId": sessionID, "title": title})
			},
		}
		if app.memories != nil {
			weixinCfg.Memories = app.memories
		}
		weixinPlugin, weixinErr := weixin.New(weixinCfg)
		if weixinErr != nil {
			return app, fmt.Errorf("configure Weixin bot: %w", weixinErr)
		}
		app.weixin = weixinPlugin
		app.addCloser(func(context.Context) {
			stopCtx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
			defer cancel()
			if stopErr := weixinPlugin.Stop(stopCtx); stopErr != nil {
				logger.Warn("stop Weixin bot", "error", stopErr)
			}
		})
	}

	scheduleService := scheduletask.NewService(scheduleStore, feishuBinder, logger)
	schedRunner := &hybridScheduleRunner{
		appName:      cfg.AppName,
		sessions:     services.Sessions,
		live:         &app.live,
		defaultModel: app.DefaultModel,
		settings:     settingsStore,
		weixin:       app.weixin,
	}
	app.scheduler = scheduletask.NewScheduler(scheduleService, schedRunner, logger)
	scheduleStore.App = cfg.AppName
	scheduleStore.Runs = shared
	app.scheduler.Runs = shared
	app.scheduler.SetOnFinished(func(task scheduletask.Task, status, sessionID, lastError string) {
		eventHub.Publish("schedule_finished", map[string]any{
			"taskId":    task.ID,
			"name":      task.Name,
			"status":    status,
			"sessionId": sessionID,
			"error":     lastError,
		})
	})
	scheduleService.BindScheduler(app.scheduler)

	apiContext, cancelAPIRuns := context.WithCancel(context.Background())
	app.cancelAPIRuns = cancelAPIRuns

	resolveCompactionTarget := func(ctx context.Context, sess session.Session) (contextcompact.IdleModelTarget, bool) {
		live := app.live.Load()
		id := api.SessionProvider(sess, live.DefaultModel)
		target, ok := live.idleTargets[id]
		if !ok {
			return contextcompact.IdleModelTarget{}, false
		}
		return target(ctx, sess), true
	}

	var manualCompactor api.ManualCompactionController
	if cfg.ResolveSettings != nil || len(first.idleTargets) > 0 {
		manualCompactor = contextcompact.NewManualCompactor(contextcompact.ManualCompactorConfig{
			Sessions:     services.Sessions,
			ResolveModel: resolveCompactionTarget,
			ShouldSkipEvent: func(ev *session.Event) bool {
				return mcpclient.IsSnapshot(ev) || usermemory.IsSnapshot(ev) || workspace.IsSnapshot(ev) || agentapp.IsSideChatBoundary(ev)
			},
			Logger: logger,
		})
	}

	if (cfg.ResolveSettings != nil || len(first.idleTargets) > 0) && services.Catalog != nil {
		idleCompactor := contextcompact.NewIdleWorker(contextcompact.IdleWorkerConfig{
			AppName:      cfg.AppName,
			Enabled:      cfg.IdleCompaction.Enabled,
			IdleAfter:    cfg.IdleCompaction.IdleAfter,
			MinTokens:    cfg.IdleCompaction.MinTokens,
			ScanInterval: cfg.IdleCompaction.ScanInterval,
			MaxIdleAge:   cfg.IdleCompaction.MaxIdleAge,
			Sessions:     services.Sessions,
			ListCandidates: func(listCtx context.Context, minActivityAt, maxActivityAt time.Time, after *contextcompact.IdleCursor, limit int) ([]contextcompact.IdleSessionCandidate, error) {
				return services.Catalog.ListIdleCandidates(listCtx, cfg.AppName, minActivityAt, maxActivityAt, after, limit)
			},
			IsSessionBusy: func(userID, sessionID string) bool {
				if shared != nil {
					s, e := shared.Snapshot(context.Background(), sessionrun.Key{App: cfg.AppName, User: userID, Session: sessionID})
					if e != nil || s.Active != nil || s.Gate != "ready" || len(s.Queue) > 0 && s.Pause == "" {
						return true
					}
				}
				if guard, ok := services.Sessions.(interface {
					RunActive(string, string, string) bool
				}); ok && guard.RunActive(cfg.AppName, userID, sessionID) {
					return true
				}
				if blocked, err := questionBroker.Blocked(context.Background(), userID, sessionID); err != nil || blocked {
					return true
				}
				return false
			},
			AcquireSessionCommit: func(userID, sessionID string) (func(), bool) {
				guard, ok := services.Sessions.(interface {
					TryAcquireBackgroundCommit(string, string, string) (func(), bool)
				})
				if !ok {
					return func() {}, true
				}
				return guard.TryAcquireBackgroundCommit(cfg.AppName, userID, sessionID)
			},
			ResolveModel: resolveCompactionTarget,
			ShouldSkipEvent: func(ev *session.Event) bool {
				return mcpclient.IsSnapshot(ev) || usermemory.IsSnapshot(ev) || workspace.IsSnapshot(ev) || agentapp.IsSideChatBoundary(ev)
			},
			OnCompacted: func(evt contextcompact.IdleCompactedEvent) {
				eventHub.PublishForUser(evt.UserID, "session_updated", map[string]any{
					"sessionId":    evt.SessionID,
					"reason":       "idle_compaction",
					"budgetBefore": evt.BudgetBefore,
					"budgetAfter":  evt.BudgetAfter,
				})
			},
			Logger: logger,
		})
		app.idleCompactor = idleCompactor
		app.addCloser(func(context.Context) { idleCompactor.Close() })
	}

	app.terminals = terminal.NewManager(terminal.Options{Logger: logger})
	tasks := asynctask.New(services.DB(), services.Sessions, eventHub.PublishAsyncTask)
	tasks.OnSubagentTask = eventHub.PublishSubagentTask
	tasks.OnInlineShellOutput = eventHub.PublishInlineShellOutput
	tasks.Logger = logger
	tasks.LogRoot = filepath.Join(dataDir, "task-logs")
	apiConfig := api.Config{
		SessionRuns: controller, EnableSessionRuns: shared != nil,
		ExecuteChannel: func(ctx context.Context, a sessionrun.Attempt) error {
			switch a.Item.Origin {
			case "feishu":
				if p := app.live.Load().feishu; p != nil {
					return p.ExecuteQueued(ctx, a)
				}
			case "weixin":
				if app.weixin != nil {
					return app.weixin.ExecuteQueued(ctx, a)
				}
			case "schedule":
				return app.scheduler.ExecuteQueued(ctx, a)
			}
			return sessionrun.Conflict("origin_unavailable")
		},
		Async:               tasks,
		Terminals:           app.terminals,
		AllowRemoteTerminal: cfg.HTTP.RemoteAccess.AllowRemoteTerminal,
		RestartEngine:       cfg.RestartEngine, EnvironmentOverrides: cfg.EnvironmentOverrides,
		Runtime: func() api.RuntimeSnapshot { return app.live.Load().RuntimeSnapshot },

		ControlRuns: controlRuns,
		BrowserBridgeConnected: func() bool {
			if app.browserSessions == nil {
				return false
			}
			relay := app.browserSessions.Relay()
			return relay != nil && relay.Connected()
		},
		AppName:  cfg.AppName,
		Sessions: services.Sessions,

		MCP:                app.mcp,
		DefaultModel:       app.DefaultModel,
		SessionCatalog:     services.Catalog,
		SessionLookup:      services.Catalog,
		InternalAPIKey:     cfg.HTTP.InternalAPIKey,
		DefaultUserID:      cfg.HTTP.DefaultUserID,
		Logger:             logger,
		SSEWriteTimeout:    cfg.Limits.SSEWriteTimeout,
		MaxConcurrentRuns:  cfg.Limits.MaxConcurrentRuns,
		RunStartsPerMinute: cfg.Limits.RunStartsPerMinute,
		AllowedOrigins:     cfg.HTTP.AllowedOrigins,
		WorkspaceDir:       workspaceDir,
		Projects:           projectStore,
		WorkspaceLoader:    workspaceLoader,
		SubagentRunDirs:    runScreenshotDirs,
		Media:              mediaStore,
		Settings:           settingsStore,
		ModelCatalogs:      catalogs,
		Events:             eventHub,
		DaemonContext:      apiContext,
		Questions:          questionBroker,
		Steer:              steerBroker,
		FeishuStatus:       app.feishu.status,
		AgentName:          cfg.AgentName,
		Memories:           app.memories,
		FeishuBind:         feishuBinder,
		Schedules:          scheduleService,
		Images:             imageFetcher,
		Version:            cfg.Version,
		Headless:           cfg.Headless,
		WorkDataDir:        workDataDir,
		WorkArtifacts:      plans,
		RunnerRestoresWork: true,
		IdleCompaction:     app.idleCompactor,
		ManualCompaction:   manualCompactor,
		OpenAIOAuth:        openAIOAuthMgr,
	}
	if app.weixin != nil {
		apiConfig.Weixin = app.weixin
	}
	if app.browserSessions != nil {
		apiConfig.BrowserSessions = app.browserSessions
	}
	if cfg.ResolveSettings != nil {
		apiConfig.PrepareSettings = builder.prepare
	} else {
		apiConfig.Runtime = nil
		apiConfig.Models = first.Models
		apiConfig.Runtimes = first.Runtimes
		apiConfig.BrowserTasks = first.BrowserTasks
		apiConfig.ComputerTasks = first.ComputerTasks
		apiConfig.DefaultBrowserTasks = first.DefaultBrowserTasks
		apiConfig.DefaultComputerTasks = first.DefaultComputerTasks
		apiConfig.SubagentModels = first.SubagentModels
		apiConfig.OpenAIOAuthActive = first.OpenAIOAuthActive
	}
	apiConfig.QuestionChannel = func(ctx context.Context, r hitl.Record, text *string) error {
		switch r.Origin.Channel {
		case "feishu":
			if bot := app.live.Load().feishu; bot != nil {
				return bot.QuestionDelivery(ctx, r, text)
			}
		case "weixin":
			if app.weixin != nil {
				return app.weixin.QuestionDelivery(ctx, r, text)
			}
		}
		return errors.New("question channel is unavailable")
	}
	productAPI, err = api.NewServer(apiConfig)
	if err != nil {
		return app, err
	}
	app.questionDBPath, app.questionServer = databasePath, productAPI
	builder.recordEarlyToolResult = productAPI.RecordEarlyToolResult
	app.feishu.observe = productAPI.ObserveChannelRun
	if first.feishu != nil {
		first.feishu.SetRunObserver(productAPI.ObserveChannelRun)
	}
	server.Store(productAPI)
	if app.weixin != nil {
		app.weixin.SetRunObserver(productAPI.ObserveChannelRun)
	}
	schedRunner.SetRunObserver(productAPI.ObserveChannelRun)
	app.headless = cfg.Headless
	app.remoteInitCfg = cfg.HTTP.RemoteAccess
	if !cfg.Headless && (app.remoteInitCfg.Enabled || app.remoteInitCfg.Tunnel.Enabled) {
		// Persist a generated token before exposing either remote entry.
		if ensured, ensureErr := settingsStore.EnsureRemoteToken(ctx); ensureErr != nil {
			logger.Warn("ensure remote access token failed", "error", ensureErr)
			app.remoteInitCfg.Token = ""
		} else {
			app.remoteInitCfg = ensured
		}
	}
	if !cfg.Headless {
		remoteMgr := newRemoteListenerManager(apiContext, productAPI, eventHub, logger)
		productAPI.SetRemoteController(remoteMgr)
		app.remoteManager = remoteMgr
		app.addCloser(func(closeCtx context.Context) {
			remoteMgr.Close(closeCtx)
		})
	}
	app.Handler = productAPI
	return app, nil
}

type compositeImageFetcher struct {
	local  *localmedia.Store
	remote api.ImageFetcher
}

func (c *compositeImageFetcher) FetchImageVariant(ctx context.Context, rawURL string, requestedWidth int) (localmedia.CachedRemoteImage, error) {
	if _, local := localmedia.ParseReference(rawURL); !local {
		if remote, ok := c.remote.(api.VariantImageFetcher); ok {
			return remote.FetchImageVariant(ctx, rawURL, requestedWidth)
		}
	}
	data, mimeType, err := c.FetchImage(ctx, rawURL)
	if err != nil {
		return localmedia.CachedRemoteImage{}, err
	}
	return localmedia.RemoteImageVariant(data, mimeType, requestedWidth), nil
}

func (c *compositeImageFetcher) LookupDimensions(ctx context.Context, urls []string) map[string]localmedia.ImageDimension {
	if remote, ok := c.remote.(api.ImageDimensionLookup); ok {
		return remote.LookupDimensions(ctx, urls)
	}
	return nil
}

func (c *compositeImageFetcher) FetchImage(ctx context.Context, rawURL string) ([]byte, string, error) {
	if c.local != nil {
		if _, ok := localmedia.ParseReference(rawURL); ok {
			return c.local.ReadByURI(ctx, rawURL)
		}
	}
	if c.remote == nil {
		return nil, "", fmt.Errorf("remote image fetcher unavailable")
	}
	return c.remote.FetchImage(ctx, rawURL)
}

// channelImageFetcher also serves native paths emitted by the agent. The HTTP
// image proxy uses compositeImageFetcher directly and accepts no native paths.
type channelImageFetcher struct {
	*compositeImageFetcher
	currentFiles func() *webtools.FileService
	files        *webtools.FileService
	runDirs      []string
}

func (f *channelImageFetcher) FetchImage(ctx context.Context, source string) ([]byte, string, error) {
	source, kind := localmedia.ParseChannelImage(source)
	switch kind {
	case localmedia.RemoteImage, localmedia.StoredImage:
		return f.compositeImageFetcher.FetchImage(ctx, source)
	case localmedia.LocalImage:
		files := f.files
		if f.currentFiles != nil {
			files = f.currentFiles()
		}
		if files == nil {
			return nil, "", fmt.Errorf("local image reader unavailable")
		}
		return files.ReadChannelImage(ctx, source, f.runDirs)
	default:
		return nil, "", fmt.Errorf("invalid channel image source")
	}
}

func assembleTools(
	ctx context.Context,
	cfg Config,
	workspaceDir string,
	questionBroker *hitl.Broker,
	logger *slog.Logger,
	enableApplyPatch bool,
) ([]tool.Tool, skill.Source, error) {
	var agentTools []tool.Tool
	if cfg.Tools.AskUser && questionBroker != nil {
		askUserTool, err := webtools.NewAskUserTool(questionBroker)
		if err != nil {
			return nil, nil, fmt.Errorf("configure ask_user: %w", err)
		}
		agentTools = append(agentTools, askUserTool)
	}
	if cfg.Tools.CurrentTime {
		currentTimeTool, err := webtools.NewCurrentTimeTool()
		if err != nil {
			return nil, nil, fmt.Errorf("configure current_time: %w", err)
		}
		agentTools = append(agentTools, currentTimeTool)
	}
	if cfg.Tools.WebFetch {
		fetchTool, err := webtools.NewFetchTool()
		if err != nil {
			return nil, nil, fmt.Errorf("configure web_fetch: %w", err)
		}
		agentTools = append(agentTools, fetchTool)
	}
	if cfg.Tools.Files {
		fileTools, err := webtools.NewFileTools(webtools.FileServiceConfig{
			WorkingDirectory: workspaceDir,
			EnableApplyPatch: enableApplyPatch,
		})
		if err != nil {
			return nil, nil, fmt.Errorf("configure file tools: %w", err)
		}
		agentTools = append(agentTools, fileTools...)
	}

	var builtinSkills skill.Source
	if strings.TrimSpace(cfg.Tools.SkillsDir) != "" {
		if info, statErr := os.Stat(cfg.Tools.SkillsDir); statErr == nil && info.IsDir() {
			var excludedSkills []string
			if !cfg.Tools.BrowserAgent {
				excludedSkills = append(excludedSkills, "agent-browser")
			}
			if !cfg.Tools.ComputerAgent {
				excludedSkills = append(excludedSkills, "computer-use")
			}
			builtinSkillSource, names, err := loadBuiltinSkillsFiltered(ctx, cfg.Tools.SkillsDir, cfg.Tools.RequiredSkills, excludedSkills)
			if err != nil {
				return nil, nil, fmt.Errorf("configure builtin skills: %w", err)
			}
			builtinSkills = builtinSkillSource
			logger.Info("builtin skills ready", "names", names)
		} else {
			logger.Warn("builtin skills directory not found; using workspace and user skill directories", "dir", cfg.Tools.SkillsDir)
		}
	}

	if cfg.Tools.Shell {
		shellConfig := webtools.ShellServiceConfig{WorkingDirectory: workspaceDir, LocalEnvironment: !cfg.Headless}
		shellTool, err := webtools.NewShellTool(shellConfig)
		if err != nil {
			logger.Warn("shell tool unavailable, agent runs without it", "error", err)
		} else {
			agentTools = append(agentTools, shellTool)
		}
	}
	asyncTools, err := webtools.AsyncTools()
	if err != nil {
		return nil, nil, err
	}
	agentTools = append(agentTools, asyncTools...)
	return agentTools, builtinSkills, nil
}

func validateConfig(cfg Config) error {
	if strings.TrimSpace(cfg.AppName) == "" {
		return fmt.Errorf("app name is required")
	}
	if strings.TrimSpace(cfg.Isolation.DatabasePath) == "" {
		return fmt.Errorf("database path is required")
	}
	if strings.TrimSpace(cfg.Isolation.WorkspaceDir) == "" {
		return fmt.Errorf("workspace directory is required")
	}
	if strings.TrimSpace(cfg.HTTP.InternalAPIKey) == "" {
		return fmt.Errorf("internal API key is required")
	}
	seen := map[string]struct{}{}
	for _, modelCfg := range cfg.Models {
		id := modelCfg.ID
		if id == "" {
			id = modelCfg.Provider
		}
		if strings.TrimSpace(id) == "" {
			return fmt.Errorf("model id is required")
		}
		if _, ok := seen[id]; ok {
			return fmt.Errorf("duplicate model id %q", id)
		}
		seen[id] = struct{}{}
		if modelCfg.Provider == ProviderThirdPartyResponses && (!model.IsResponsesConnection(id) || !model.ValidResponsesModel(modelCfg.Model) || modelCfg.BaseURL == "" || strings.TrimSpace(modelCfg.DisplayName) == "") {
			return fmt.Errorf("invalid third-party Responses connection")
		}
		if modelCfg.Provider == ProviderOpenAI && modelCfg.OpenAIOAuth {
			if cfg.Headless {
				return fmt.Errorf("model %q ChatGPT OAuth is forbidden in headless mode", id)
			}
		} else if modelCfg.Provider == ProviderOpenAI && modelCfg.APIKeyResolver != nil {
			// Dynamic credential resolver supplied explicitly.
		} else if modelCfg.Provider == ProviderGemini && !modelCfg.GeminiAIStudio {
			if strings.TrimSpace(modelCfg.APIKey) == "" &&
				strings.TrimSpace(modelCfg.Project) == "" &&
				strings.TrimSpace(modelCfg.CredentialsFile) == "" &&
				strings.TrimSpace(modelCfg.BaseURL) == "" {
				return fmt.Errorf("model %q requires an API key, GCP project/credentials, or base URL", id)
			}
		} else if strings.TrimSpace(modelCfg.APIKey) == "" {
			return fmt.Errorf("model %q API key is required", id)
		}
	}
	if cfg.HTTP.DefaultModel != "" && len(seen) > 0 {
		if _, ok := seen[cfg.HTTP.DefaultModel]; !ok {
			return fmt.Errorf("default model %q is not configured", cfg.HTTP.DefaultModel)
		}
	}
	if (cfg.Feishu.AppID == "") != (cfg.Feishu.AppSecret == "") {
		return fmt.Errorf("feishu app id and app secret must be configured together")
	}
	return nil
}

func (a *App) addCloser(fn func(context.Context)) {
	a.closeMu.Lock()
	defer a.closeMu.Unlock()
	a.closers = append(a.closers, fn)
}

// Close releases process-owned resources safely.
func (a *App) Close(ctx context.Context) {
	if a == nil || !a.closed.CompareAndSwap(false, true) {
		return
	}
	a.stopAPI()
	if a.controlRuns != nil {
		a.controlRuns.Close()
	}
	a.closeMu.Lock()
	closers := append([]func(context.Context){}, a.closers...)
	a.closeMu.Unlock()
	if ctx == nil {
		var cancel context.CancelFunc
		ctx, cancel = context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
	}
	for i := len(closers) - 1; i >= 0; i-- {
		closers[i](ctx)
	}
}

func (a *App) stopAPI() {
	// Give streams their Exit frame before cancelling the remote transports.
	if a.terminals != nil {
		a.terminals.CloseAll(context.Background())
	}
	a.eventHub.Close()
	if a.cancelAPIRuns != nil {
		a.cancelAPIRuns()
	}
}

// Run serves the loopback HTTP API and background Feishu and scheduler workers.
func (a *App) Run(ctx context.Context) error {
	if a == nil || a.Handler == nil {
		return fmt.Errorf("app handler is not initialized")
	}
	ln, err := net.Listen("tcp", a.Addr)
	if err != nil {
		return fmt.Errorf("listen %s: %w", a.Addr, err)
	}
	// Do not dispatch an abandoned receipt during Bootstrap, or in a second
	// listener using the same SQLite file. Kernel ownership ends even on SIGKILL.
	if a.questionServer != nil {
		lease, e := os.OpenFile(a.questionDBPath+".runner.lock", os.O_CREATE|os.O_RDWR, 0600)
		if e != nil {
			ln.Close()
			return e
		}
		if e = lockQuestionDispatcher(lease); e != nil {
			lease.Close()
			ln.Close()
			return fmt.Errorf("reserve question dispatcher: %w", e)
		}
		closeAsync, err := a.questionServer.StartAsync(ctx)
		if err != nil {
			lease.Close()
			ln.Close()
			return err
		}
		closeRuns, err := a.questionServer.StartSessionRuns(ctx)
		if err != nil {
			closeAsync()
			lease.Close()
			ln.Close()
			return err
		}
		resumeCtx, stop := context.WithCancel(ctx)
		done := make(chan struct{})
		go func() { defer close(done); a.questionServer.RunQuestionContinuations(resumeCtx) }()
		defer func() {
			// Never hand off the file lock while a runner could still have effects.
			// A non-cooperative adapter can outlive the drain deadline, not ownership.
			stop()
			drained := make(chan struct{})
			go func() { defer close(drained); defer lease.Close(); closeRuns(); <-done; closeAsync() }()
			select {
			case <-drained:
			case <-time.After(15 * time.Second):
				a.logger.Error("session workers did not drain; retaining dispatcher lock until exit")
			}
		}()
	}
	boundAddr := ln.Addr().String()
	a.Addr = boundAddr

	// Keep the primary (including headless) HTTP transport alive through the
	// bounded terminal drain, just like the separate remote listener.
	requestCtx, cancelRequests := context.WithCancel(context.WithoutCancel(ctx))
	defer cancelRequests()
	httpServer := &http.Server{
		Addr: boundAddr, Handler: a.Handler,
		BaseContext:       func(net.Listener) context.Context { return requestCtx },
		ReadHeaderTimeout: 10 * time.Second,
		IdleTimeout:       2 * time.Minute, MaxHeaderBytes: 1 << 20,
		ErrorLog: slog.NewLogLogger(a.logger.Handler(), slog.LevelError),
	}
	a.httpServer = httpServer
	if a.idleCompactor != nil {
		a.idleCompactor.Start(ctx)
	}
	if a.remoteManager != nil && (a.remoteInitCfg.Enabled || a.remoteInitCfg.Tunnel.Enabled) {
		a.remoteManager.Apply(ctx, a.remoteInitCfg)
	}
	if a.onReady != nil {
		a.onReady(boundAddr)
	}
	serveErrors := make(chan error, 3)
	go func() {
		a.logger.Info("tuka daemon listening",
			"app", a.AppName, "address", boundAddr,
			"default_model_provider", a.DefaultModel,
			"model_providers", a.Providers)
		serveErrors <- httpServer.Serve(ln)
	}()
	if a.feishu != nil {
		a.feishu.start(ctx)
	}
	if a.weixin != nil {
		go func() {
			if weixinErr := a.weixin.Start(ctx); weixinErr != nil && ctx.Err() == nil {
				a.logger.Error("Weixin bot stopped unexpectedly", "error", weixinErr)
			}
		}()
	}
	if a.scheduler != nil {
		go func() {
			if schedErr := a.scheduler.Start(ctx); schedErr != nil {
				serveErrors <- fmt.Errorf("scheduled task worker stopped: %w", schedErr)
			}
		}()
	}
	select {
	case err := <-serveErrors:
		a.stopAPI()
		if errors.Is(err, http.ErrServerClosed) {
			return nil
		}
		return err
	case <-ctx.Done():
		a.stopAPI()
		cancelRequests()
		shutdownContext, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		return httpServer.Shutdown(shutdownContext)
	}
}

func buildIdleToolDeclarations(tools []tool.Tool) []*genai.Tool {
	var decls []*genai.FunctionDeclaration
	for _, candidate := range tools {
		declarer, ok := candidate.(interface {
			Declaration() *genai.FunctionDeclaration
		})
		if !ok {
			continue
		}
		if decl := declarer.Declaration(); decl != nil {
			decls = append(decls, decl)
		}
	}
	if len(decls) == 0 {
		return nil
	}
	return []*genai.Tool{{FunctionDeclarations: decls}}
}

func buildIdleEstimateRequest(modelName, instruction string, toolDecls []*genai.Tool, events []*session.Event) *adkmodel.LLMRequest {
	req := &adkmodel.LLMRequest{
		Model:  modelName,
		Config: &genai.GenerateContentConfig{Tools: toolDecls},
	}
	if strings.TrimSpace(instruction) != "" {
		req.Config.SystemInstruction = genai.NewContentFromText(instruction, genai.RoleUser)
	}
	contents := make([]*genai.Content, 0, len(events))
	for _, ev := range events {
		if ev == nil || ev.Partial || ev.Content == nil || mcpclient.IsSnapshot(ev) || usermemory.IsSnapshot(ev) || workspace.IsSnapshot(ev) || agentapp.IsSideChatBoundary(ev) {
			continue
		}
		contents = append(contents, ev.Content)
	}
	req.Contents = contents
	return req
}
