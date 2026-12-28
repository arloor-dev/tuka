// Package feishu connects the Tuka runner to a Feishu bot over the
// official Lark SDK's WebSocket channel.
package feishu

import (
	"bytes"
	"context"
	"crypto/sha256"
	"errors"
	"fmt"
	"image"
	_ "image/gif"
	_ "image/jpeg"
	_ "image/png"
	"log/slog"
	"net/http"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"

	lark "github.com/larksuite/oapi-sdk-go/v3"
	"github.com/larksuite/oapi-sdk-go/v3/channel"
	channeltypes "github.com/larksuite/oapi-sdk-go/v3/channel/types"
	larkcore "github.com/larksuite/oapi-sdk-go/v3/core"
	larkevent "github.com/larksuite/oapi-sdk-go/v3/event"
	"github.com/larksuite/oapi-sdk-go/v3/event/dispatcher"
	larkim "github.com/larksuite/oapi-sdk-go/v3/service/im/v1"
	larkws "github.com/larksuite/oapi-sdk-go/v3/ws"

	"github.com/arloor/tuka/daemon/internal/channels"
	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/localmedia"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
	"github.com/arloor/tuka/daemon/internal/telemetry"
	"github.com/arloor/tuka/daemon/internal/workspace"
	_ "golang.org/x/image/webp"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/platform"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge/continuation"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

const (
	maxMessageBytes = 64 << 10
	// Keep the Feishu first-turn title policy aligned with the product HTTP
	// API: short messages remain as-is, while longer messages are summarized
	// by the configured title model.
	titleGenerationMinRunes = 8
	titleApplyWait          = 5 * time.Second
	// Image limits mirror the product HTTP API so both channels present the
	// same attachment contract to the agent.
	maxImagesPerMessage = 4
	maxImageBytes       = 10 << 20
	maxImageTotalBytes  = 20 << 20
	maxDeepSeekImageDim = 8192
)

var imagePlaceholderRe = regexp.MustCompile(`!\[[^\]]*\]\(([^)\s]+)\)`)

type conversationKind string

const (
	conversationPrivate conversationKind = "private"
	conversationGroup   conversationKind = "group"
	conversationTopic   conversationKind = "topic"
)

type conversationScope struct {
	kind     conversationKind
	key      string
	userID   string
	threadID string
	// bound reports that userID is the bound product account (the web/App
	// X-Tuka-User-ID) instead of an isolated feishu:* channel identity.
	// Explicit selection is limited to this owner's reduced-tool sessions.
	bound bool
}

// sessionSourceFeishu marks sessions created from the Feishu channel. The
// product API surfaces it so bound users can tell these conversations apart
// in the web/App session list.
const sessionSourceFeishu = sessioncatalog.SourceFeishu

// sessionStateFeishuEmpty keeps /new placeholders distinguishable from
// conversations after metadata-only updates such as changing modelProvider.
const sessionStateFeishuEmpty = "feishuEmpty"

// AccountBinder maps a Feishu open_id onto the local product user via a
// one-time 6-character pairing code confirmed in Tuka Desktop.
type AccountBinder interface {
	CreatePairingCode(ctx context.Context, openID string) (string, time.Time, error)
	BoundUserID(ctx context.Context, openID string) (string, bool, error)
	UnbindOpenID(ctx context.Context, openID string) (bool, error)
}

// TitleGenerator summarizes the opening message of a conversation. The
// harness supplies the same generator used by the product HTTP API.
type TitleGenerator interface {
	Generate(ctx context.Context, message string) (string, error)
}

// DefaultModelResolver reads the instance default for bound private chats.
// Existing conversations remain locked to their persisted modelProvider.
type DefaultModelResolver interface {
	DefaultModel(ctx context.Context, userID string) (string, error)
}

type SessionCatalog interface {
	List(ctx context.Context, query sessioncatalog.Query) (sessioncatalog.Page, error)
}

type SessionSelectionStore interface {
	Get(ctx context.Context, scopeKey, ownerUserID string) (sessionID string, ok bool, err error)
	Set(ctx context.Context, scopeKey, ownerUserID, sessionID string) error
	Clear(ctx context.Context, scopeKey, ownerUserID string) error
}

// RuntimeSnapshot keeps a turn's routing and workspace in one generation.
type RuntimeSnapshot struct {
	Models       map[string]ModelRuntime
	DefaultModel string
	WorkspaceDir string
}

// ModelRuntime contains the provider-specific dependencies of one conversation.
type ModelRuntime struct {
	BindBudget     func(context.Context) context.Context
	Runner         *runner.Runner
	ModelSystem    string
	TitleGenerator TitleGenerator
}

// Config contains the process-owned dependencies and Feishu credentials. The
// credentials are used only by the official SDK and are never added to an ADK
// session or model request.
type Config struct {
	SessionRuns       *sessionrun.Controller
	LiveAccess        func() (active, allowUnbound bool, groups []string)
	LiveRuntime       func() RuntimeSnapshot
	AppID             string
	AppSecret         string
	AppName           string
	Runtimes          map[string]ModelRuntime
	DefaultModel      string
	Sessions          session.Service
	Logger            *slog.Logger
	MaxConcurrentRuns int
	AgentName         string
	Binder            AccountBinder
	ModelResolver     DefaultModelResolver
	SetDefaultModel   func(context.Context, string) error
	SessionCatalog    SessionCatalog
	SessionSelections SessionSelectionStore
	// Images fetches external, stored and local Markdown images in answers so
	// they can be uploaded and displayed as Feishu images.
	Images ImageFetcher
	// Media persists inbound Feishu images into the local content-addressed store.
	Media *localmedia.Store
	// Memories backs /memory in bound private chats. Nil disables it.
	Memories MemoryManager
	// StrictAccess enforces Tuka Desktop's local security boundary: unbound DMs
	// only allow /bind, /unbind, /whoami, /help, and group/topic chats require
	// explicit chat_id whitelisting in AllowedGroupChatIDs.
	StrictAccess bool
	// AllowUnboundDM permits unbound private chats even when StrictAccess is true.
	AllowUnboundDM bool
	// AllowedGroupChatIDs restricts group/topic chats to explicitly whitelisted chat IDs.
	AllowedGroupChatIDs []string
	// OnStatus notifies the desktop UI whenever the WebSocket connection state changes.
	OnStatus func(state, lastError string)
	// OnBindRequest notifies the desktop UI when a Feishu user invokes /bind.
	OnBindRequest func(openID, code string)
	// ObserveRun mirrors the live ADK event stream into the product run buffer so
	// clients that open the session can follow partial progress through run_events.
	// The observer releases the turn before publishing the final status.
	ObserveRun tukaruntime.ChannelRunObserver
	// OnTitleUpdated notifies connected clients when an async title rewrite persists.
	OnTitleUpdated func(sessionID, title string)
	// Questions coordinates in-turn Human-in-the-Loop user questions.
	Questions *hitl.Broker
}

type outboundChannel interface {
	Send(context.Context, *channeltypes.SendInput) (*channeltypes.SendResult, error)
}

// mediaDownloader downloads images attached to a received message. Images in
// incoming messages (img_v3_* keys) are only available through the message
// resource API; the channel's DownloadFile uses the images API, which covers
// just app-uploaded keys and rejects message keys with 234001.
type mediaDownloader interface {
	DownloadImage(ctx context.Context, messageID, fileKey string) ([]byte, error)
}

type larkImageDownloader struct {
	client *lark.Client
}

func (d larkImageDownloader) DownloadImage(ctx context.Context, messageID, fileKey string) ([]byte, error) {
	resp, err := d.client.Im.MessageResource.Get(ctx,
		larkim.NewGetMessageResourceReqBuilder().
			MessageId(messageID).
			FileKey(fileKey).
			Type("image").
			Build(),
	)
	if err != nil {
		return nil, err
	}
	if resp == nil || !resp.Success() {
		if resp == nil {
			return nil, fmt.Errorf("download message image: empty response")
		}
		return nil, fmt.Errorf("download message image API error: %d - %s", resp.Code, resp.Msg)
	}
	var buf bytes.Buffer
	if _, err := buf.ReadFrom(resp.File); err != nil {
		return nil, fmt.Errorf("read image stream: %w", err)
	}
	return buf.Bytes(), nil
}

// Plugin is an optional Feishu transport for the same Runner and durable
// SessionService used by the product HTTP API.
type Plugin struct {
	selectionMu sync.Mutex
	channel     channeltypes.Channel
	outboundChannel
	downloader mediaDownloader
	apiClient  *lark.Client
	cardImages *cardImageResolver
	cfg        Config
	slots      chan struct{}
	runMu      sync.Mutex
	runs       map[string]*activeRun
	startCard  func(context.Context, cardMessageTarget) (responseStream, error)
	updateCard func(context.Context, string, string) error
	patchCard  func(context.Context, string, string) error
	// cardActionDelay leaves enough time for the SDK to send the callback ACK
	// before a callback-token card update is issued. Tests may shorten it.
	cardActionDelay time.Duration
	statusMu        sync.RWMutex
	statusState     string
	statusError     string
	allowedGroups   map[string]struct{}
	observeMu       sync.RWMutex
	observeRun      tukaruntime.ChannelRunObserver
	stopMu          sync.Mutex
	stopCh          chan struct{}
	stopped         bool
}

// SetRunObserver installs the live-event mirror after the HTTP server exists.
// It is safe to call before Start.
func (p *Plugin) SetRunObserver(observer tukaruntime.ChannelRunObserver) {
	if p == nil {
		return
	}
	p.observeMu.Lock()
	p.observeRun = observer
	p.observeMu.Unlock()
}

func (p *Plugin) runObserver() tukaruntime.ChannelRunObserver {
	if p == nil {
		return nil
	}
	p.observeMu.RLock()
	defer p.observeMu.RUnlock()
	if p.observeRun != nil {
		return p.observeRun
	}
	return p.cfg.ObserveRun
}

// New constructs a Feishu bot plugin. Start establishes the long-lived
// WebSocket connection; construction itself performs no network I/O.
func New(cfg Config) (*Plugin, error) {
	cfg.AppID = strings.TrimSpace(cfg.AppID)
	cfg.AppSecret = strings.TrimSpace(cfg.AppSecret)
	cfg.AppName = strings.TrimSpace(cfg.AppName)
	if cfg.AppID == "" || cfg.AppSecret == "" {
		return nil, fmt.Errorf("feishu app ID and app secret are required")
	}
	if cfg.AppName == "" || cfg.Sessions == nil {
		return nil, fmt.Errorf("app name and session service are required")
	}
	cfg.DefaultModel = strings.ToLower(strings.TrimSpace(cfg.DefaultModel))
	if cfg.DefaultModel == "" {
		return nil, fmt.Errorf("default model is required")
	}
	if len(cfg.Runtimes) == 0 {
		return nil, fmt.Errorf("at least one model runtime is required")
	}
	for name, runtime := range cfg.Runtimes {
		if strings.TrimSpace(name) == "" || runtime.Runner == nil {
			return nil, fmt.Errorf("model runtime %q is incomplete", name)
		}
	}
	if _, ok := cfg.Runtimes[cfg.DefaultModel]; !ok {
		return nil, fmt.Errorf("default model runtime %q is not configured", cfg.DefaultModel)
	}
	if cfg.Logger == nil {
		cfg.Logger = slog.Default()
	}
	if cfg.MaxConcurrentRuns <= 0 {
		cfg.MaxConcurrentRuns = 8
	}
	if cfg.MaxConcurrentRuns > 64 {
		return nil, fmt.Errorf("maximum concurrent Feishu runs cannot exceed 64")
	}

	sdkLogger := slogAdapter{logger: cfg.Logger}
	apiClient := lark.NewClient(cfg.AppID, cfg.AppSecret,
		lark.WithLogLevel(larkcore.LogLevelWarn),
		lark.WithLogger(sdkLogger),
	)
	eventDispatcher := dispatcher.NewEventDispatcher("", "")
	eventDispatcher.InitConfig(
		larkevent.WithLogLevel(larkcore.LogLevelWarn),
		larkevent.WithLogger(sdkLogger),
	)
	wsClient := larkws.NewClient(cfg.AppID, cfg.AppSecret,
		larkws.WithEventHandler(eventDispatcher),
		larkws.WithLogLevel(larkcore.LogLevelWarn),
		larkws.WithLogger(sdkLogger),
	)
	channelConfig := channeltypes.DefaultChannelConfig()
	// The SDK batches by chat ID by default. Disable that debounce because one
	// group can contain multiple thread IDs; merging adjacent messages from two
	// topics would destroy the conversation boundary established below. The SDK
	// still deduplicates messages and serializes handlers per chat, so Agent
	// runs are detached from handleMessage; otherwise /stop would wait for the
	// current reply to finish.
	channelConfig.Safety.Batch.DelayMs = 0
	feishuChannel := channel.NewChannel(apiClient, wsClient,
		channeltypes.WithSafetyConfig(channelConfig.Safety),
	)
	allowedGroups := make(map[string]struct{}, len(cfg.AllowedGroupChatIDs))
	for _, cid := range cfg.AllowedGroupChatIDs {
		if trimmed := strings.TrimSpace(cid); trimmed != "" {
			allowedGroups[trimmed] = struct{}{}
		}
	}
	plugin := &Plugin{
		channel:         feishuChannel,
		outboundChannel: feishuChannel,
		downloader:      larkImageDownloader{client: apiClient},
		apiClient:       apiClient,
		cardImages:      newCardImageResolver(cfg.Images, larkImageUploader{client: apiClient}, cfg.Logger),
		cfg:             cfg,
		slots:           make(chan struct{}, cfg.MaxConcurrentRuns),
		statusState:     "disconnected",
		allowedGroups:   allowedGroups,
	}
	plugin.registerHandlers()
	if cfg.LiveRuntime != nil {
		plugin.cfg.Runtimes = nil
	}
	if cfg.Questions != nil && cfg.LiveAccess == nil {
		cfg.Questions.AddHooks(hitl.Hooks{
			OnRequested: plugin.OnQuestionRequested,
		})
	}
	return plugin, nil
}

// Status returns the current Feishu WebSocket state ("disconnected", "connecting",
// "connected", "reconnecting", "error") and any last error message.
func (p *Plugin) Status() (string, string) {
	if p == nil {
		return "disabled", ""
	}
	p.statusMu.RLock()
	defer p.statusMu.RUnlock()
	if p.statusState == "" {
		return "disconnected", p.statusError
	}
	return p.statusState, p.statusError
}

func (p *Plugin) setStatus(state, errMsg string) {
	p.statusMu.Lock()
	p.statusState = state
	p.statusError = errMsg
	p.statusMu.Unlock()
	if p.cfg.OnStatus != nil {
		p.cfg.OnStatus(state, errMsg)
	}
}

func (p *Plugin) allowed(scope conversationScope, chatID string) bool {
	if !p.cfg.StrictAccess {
		return true
	}
	if p.cfg.LiveAccess != nil {
		active, unbound, groups := p.cfg.LiveAccess()
		if !active {
			return false
		}
		if scope.kind == conversationPrivate {
			return scope.bound || unbound
		}
		return slices.ContainsFunc(groups, func(id string) bool { return strings.TrimSpace(id) == strings.TrimSpace(chatID) })
	}
	if scope.kind == conversationPrivate {
		return scope.bound || p.cfg.AllowUnboundDM
	}
	return p.isGroupAllowed(chatID)
}

func (p *Plugin) isGroupAllowed(chatID string) bool {
	if len(p.allowedGroups) == 0 {
		return false
	}
	_, ok := p.allowedGroups[strings.TrimSpace(chatID)]
	return ok
}

func (p *Plugin) registerHandlers() {
	p.channel.OnMessage(p.handleMessage)
	p.channel.OnCardAction(p.dispatchCardAction)
	p.channel.OnReady(func() {
		p.cfg.Logger.Info("Feishu bot connected")
		p.setStatus("connected", "")
	})
	p.channel.OnReconnecting(func() {
		p.cfg.Logger.Warn("Feishu bot reconnecting")
		p.setStatus("reconnecting", "")
	})
	p.channel.OnReconnected(func() {
		p.cfg.Logger.Info("Feishu bot reconnected")
		p.setStatus("connected", "")
	})
	p.channel.OnDisconnected(func() {
		p.cfg.Logger.Warn("Feishu bot disconnected")
		p.setStatus("disconnected", "")
	})
	p.channel.OnError(func(err error) {
		p.cfg.Logger.Error("Feishu bot connection error", "error", err)
		errMsg := ""
		if err != nil {
			errMsg = err.Error()
		}
		p.setStatus("error", errMsg)
	})
}

func (p *Plugin) dispatchCardAction(
	eventContext context.Context,
	event *channeltypes.CardActionEvent,
) error {
	if event == nil {
		return nil
	}
	cloned := cloneCardActionEvent(event)
	delay := p.cardActionDelay
	if delay <= 0 {
		delay = 200 * time.Millisecond
	}
	go func() {
		time.Sleep(delay)
		if err := p.handleCardAction(context.WithoutCancel(eventContext), cloned); err != nil {
			p.cfg.Logger.Error("handle Feishu card action",
				"event_id", cloned.EventID,
				"message_id", cloned.MessageID,
				"error", err,
			)
		}
	}()
	return nil
}

func cloneCardActionEvent(event *channeltypes.CardActionEvent) *channeltypes.CardActionEvent {
	cloned := *event
	cloned.Action = event.Action
	cloned.Action.Value = cloneStringAnyMap(event.Action.Value)
	cloned.Action.FormValue = cloneStringAnyMap(event.Action.FormValue)
	cloned.Action.Options = append([]string(nil), event.Action.Options...)
	return &cloned
}

func cloneStringAnyMap(source map[string]any) map[string]any {
	if source == nil {
		return nil
	}
	cloned := make(map[string]any, len(source))
	for key, value := range source {
		cloned[key] = value
	}
	return cloned
}

// Start blocks while the official SDK owns and automatically reconnects the
// WebSocket. Call it in a process-supervised goroutine.
//
// Note: larkws.Client.Start ends with an unconditional `select {}` after a
// successful connection, so it never returns even after Stop() closes the
// underlying socket. We therefore wait on ctx cancellation and Stop() directly
// so shutdown completes immediately instead of hitting the supervisor timeout.
func (p *Plugin) Start(ctx context.Context) error {
	if p == nil || p.channel == nil {
		return fmt.Errorf("feishu plugin is not configured")
	}
	stopCh := p.stopSignal()
	select {
	case <-stopCh:
		p.setStatus("disconnected", "")
		return nil
	case <-ctx.Done():
		_ = p.Stop(context.Background())
		return ctx.Err()
	default:
	}
	p.setStatus("connecting", "")
	startDone := make(chan error, 1)
	go func() {
		startDone <- p.channel.Start(ctx)
	}()
	var err error
	select {
	case err = <-startDone:
	case <-ctx.Done():
		_ = p.Stop(context.Background())
		err = ctx.Err()
	case <-stopCh:
		err = nil
	}
	if err != nil && ctx.Err() == nil && !p.isStopped() {
		p.setStatus("error", err.Error())
	} else {
		p.setStatus("disconnected", "")
	}
	return err
}

// Stop closes the current WebSocket connection, cancels active Feishu runs,
// and unblocks Start immediately.
func (p *Plugin) Stop(ctx context.Context) error {
	if p == nil {
		return nil
	}
	p.cancelActiveRuns()
	firstStop := p.markStopped()
	var err error
	if firstStop && p.channel != nil {
		err = p.channel.Stop(ctx)
	}
	p.setStatus("disconnected", "")
	return err
}

func (p *Plugin) stopSignal() <-chan struct{} {
	p.stopMu.Lock()
	defer p.stopMu.Unlock()
	if p.stopCh == nil {
		p.stopCh = make(chan struct{})
		if p.stopped {
			close(p.stopCh)
		}
	}
	return p.stopCh
}

func (p *Plugin) markStopped() bool {
	p.stopMu.Lock()
	defer p.stopMu.Unlock()
	if p.stopped {
		return false
	}
	p.stopped = true
	if p.stopCh == nil {
		p.stopCh = make(chan struct{})
	}
	close(p.stopCh)
	return true
}

func (p *Plugin) isStopped() bool {
	p.stopMu.Lock()
	defer p.stopMu.Unlock()
	return p.stopped
}

func (p *Plugin) cancelActiveRuns() {
	p.runMu.Lock()
	cancels := make([]context.CancelFunc, 0, len(p.runs))
	for _, run := range p.runs {
		if run != nil && run.cancel != nil {
			cancels = append(cancels, run.cancel)
		}
	}
	p.runMu.Unlock()
	for _, cancel := range cancels {
		cancel()
	}
}

func (p *Plugin) handleMessage(eventContext context.Context, message *channeltypes.NormalizedMessage) error {
	if p.cfg.LiveAccess != nil {
		if active, _, _ := p.cfg.LiveAccess(); !active {
			return nil
		}
	}
	if message == nil || strings.TrimSpace(message.ChatID) == "" || strings.TrimSpace(message.MessageID) == "" {
		return nil
	}
	content := normalizedContent(message)
	fields := strings.Fields(content)
	if c := p.cfg.SessionRuns; c != nil && len(fields) > 0 {
		scope := p.resolveScope(eventContext, message)
		cmd := strings.ToLower(fields[0])
		isCommand := false
		switch cmd {
		case "/new", "/stop", "/bind", "/unbind", "/whoami", "/help":
			isCommand = len(fields) == 1
		case "/resume", "/queue", "/menu", "/sessions", "/plan", "/use", "/model", "/memory":
			isCommand = true
		}
		if isCommand {
			first, e := c.TakeCommand(eventContext, sessionrun.Key{App: p.cfg.AppName, User: scope.userID}, "feishu", p.cfg.AppID, message.MessageID)
			if e != nil || !first {
				return e
			}
		}
	}
	if len(fields) > 0 {
		switch strings.ToLower(fields[0]) {
		case "/bind":
			if len(fields) == 1 {
				return p.bindAccount(eventContext, message)
			}
		case "/unbind":
			if len(fields) == 1 {
				return p.unbindAccount(eventContext, message)
			}
		case "/whoami":
			if len(fields) == 1 {
				return p.whoami(eventContext, message)
			}
		case "/help":
			if len(fields) == 1 {
				return p.sendNotice(eventContext, message, "可用命令：/bind（获取桌面端配对码）、/unbind、/whoami、/new、/stop、/resume（恢复队列）、/queue（查看待发）、/queue clear（清空本渠道待发）、/sessions、/use、/model、/memory、/menu")
			}
		}
	}
	// Enforce local desktop security boundary before executing any agent or tool commands.
	if p.cfg.StrictAccess {
		scope := p.resolveScope(eventContext, message)
		if scope.kind == conversationPrivate {
			if !p.allowed(scope, message.ChatID) {
				return p.sendNotice(eventContext, message, "本机 Tuka 尚未绑定你的飞书账号。请发送 /bind 获取 6 位配对码，并在 Tuka 桌面端「设置 → 飞书」中输入确认后即可开始对话。")
			}
		} else if !p.allowed(scope, message.ChatID) {
			p.cfg.Logger.Info("ignored Feishu message from non-whitelisted group", "chat_id", message.ChatID)
			return nil
		}
	}
	if len(fields) > 0 {
		switch strings.ToLower(fields[0]) {
		case "/new":
			if len(fields) == 1 {
				return p.createNewSession(eventContext, message)
			}
		case "/stop":
			if len(fields) == 1 {
				return p.stopCurrentRun(eventContext, message)
			}
		case "/resume", "/queue":
			scope := p.resolveScope(eventContext, message)
			cur, err := p.currentSession(eventContext, scope)
			if err != nil {
				return err
			}
			k := sessionrun.Key{App: p.cfg.AppName, User: scope.userID}
			if cur != nil {
				k.Session = cur.ID()
			}
			in := sessionrun.ChannelInput{Account: p.cfg.AppID, Peer: message.UserID, Chat: message.ChatID, Thread: scope.threadID}
			return p.sendNotice(eventContext, message, channels.QueueCommand(eventContext, p.cfg.SessionRuns, k, "feishu", in, fields))
		case "/menu":
			return p.showMenu(eventContext, message, fields[1:])
		case "/sessions":
			return p.listSessions(eventContext, message, fields[1:])
		case "/plan":
			return p.sendNotice(eventContext, message, "飞书、微信和定时任务会话不支持 Plan 模式。需要方案时可直接要求文字回复，或在桌面端新建普通会话。")
		case "/use":
			return p.useSession(eventContext, message, fields[1:])
		case "/model":
			return p.showModelMenu(eventContext, message, fields[1:])
		case "/memory":
			return p.showMemories(eventContext, message, fields[1:])
		}
	}
	imageKeys := imageFileKeys(message)
	content = stripImagePlaceholders(content, imageKeys)
	if content == "" && len(imageKeys) == 0 {
		return p.sendNotice(eventContext, message, "暂时无法识别这条消息，请发送文本、富文本或图片内容。")
	}
	if len(imageKeys) > maxImagesPerMessage {
		return p.sendNotice(eventContext, message, fmt.Sprintf("一次最多发送 %d 张图片，请减少后重试。", maxImagesPerMessage))
	}
	if len(content) > maxMessageBytes {
		return p.sendNotice(eventContext, message, "消息过长，请缩短到 64 KiB 以内后重试。")
	}
	if handled, err := p.tryAnswerPendingQuestion(eventContext, message, content); handled {
		return err
	}
	return p.startAgentRun(eventContext, message, content, imageKeys)
}

type activeRun struct {
	owner     string
	cancel    context.CancelFunc
	sessionID string
	message   *channeltypes.NormalizedMessage
}

func (p *Plugin) setRunSession(userID, sessionID string, message *channeltypes.NormalizedMessage) {
	p.runMu.Lock()
	defer p.runMu.Unlock()
	if run := p.runs[userID]; run != nil {
		run.sessionID = sessionID
		run.message = message
	}
}

func (p *Plugin) activeRunForSession(userID, sessionID string) *channeltypes.NormalizedMessage {
	p.runMu.Lock()
	defer p.runMu.Unlock()
	key := userID
	if p.cfg.SessionRuns != nil {
		key = sessionID
	}
	run := p.runs[key]
	if run == nil || run.sessionID != sessionID || run.owner != "" && run.owner != userID {
		return nil
	}
	return run.message
}

func (p *Plugin) activeSessionIDForUser(userID string) string {
	p.runMu.Lock()
	defer p.runMu.Unlock()
	run := p.runs[userID]
	if run == nil {
		return ""
	}
	return run.sessionID
}

func (p *Plugin) OnQuestionRequested(q hitl.PendingQuestion) {
	msg := p.activeRunForSession(q.UserID, q.SessionID)
	if p.cfg.Questions != nil && p.cfg.Questions.Store != nil {
		r, err := p.cfg.Questions.Store.Lookup(context.Background(), q.UserID, q.SessionID, q.RequestID)
		if err == nil {
			if r.Origin.Channel == "feishu" {
				notice := formatFeishuQuestionNotice(q)
				go func() {
					ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
					defer cancel()
					if err := p.QuestionDelivery(ctx, r, &notice); err != nil {
						p.cfg.Logger.Warn("deliver Feishu question", "session", q.SessionID)
					}
				}()
			}
			return
		}
	}
	if msg == nil {
		return
	}
	notice := formatFeishuQuestionNotice(q)
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		if p.cfg.StrictAccess && !p.allowed(p.resolveScope(ctx, msg), msg.ChatID) {
			return
		}
		if err := p.sendNotice(ctx, msg, notice); err != nil {
			p.cfg.Logger.Warn("notify Feishu pending question", "session_id", q.SessionID, "error", err)
		}
	}()
}

func formatFeishuQuestionNotice(q hitl.PendingQuestion) string {
	var b strings.Builder
	b.WriteString("【需要你的回复】\n")
	for i, item := range q.Questions {
		if i > 0 {
			b.WriteString("\n")
		}
		if len(q.Questions) > 1 {
			fmt.Fprintf(&b, "%d. ", i+1)
		}
		if item.Header != "" {
			fmt.Fprintf(&b, "[%s] ", item.Header)
		}
		b.WriteString(item.Question)
		if item.MultiSelect {
			b.WriteString("（可多选，例如回复 1,2）")
		}
		b.WriteString("\n")
		for j, opt := range item.Options {
			fmt.Fprintf(&b, "  %d) %s", j+1, opt.Label)
			if opt.Description != "" {
				fmt.Fprintf(&b, " — %s", opt.Description)
			}
			b.WriteString("\n")
		}
	}
	b.WriteString("\n直接回复选项编号或自定义内容即可继续；回复「跳过」让 Agent 自行决定，或发送 /stop 中止。")
	return strings.TrimSpace(b.String())
}

func (p *Plugin) tryAnswerPendingQuestion(eventContext context.Context, message *channeltypes.NormalizedMessage, content string) (bool, error) {
	if p.cfg.Questions == nil || strings.TrimSpace(content) == "" {
		return false, nil
	}
	scope := p.resolveScope(eventContext, message)
	if st := p.cfg.Questions.Store; st != nil && message.MessageID != "" {
		seen, err := st.SeenMessage(eventContext, "feishu:"+p.cfg.AppID, message.MessageID)
		if seen || err != nil {
			return true, err
		}
	}
	var sessionID string
	if p.cfg.SessionRuns == nil {
		sessionID = p.activeSessionIDForUser(scope.userID)
	}
	if sessionID == "" {
		if current, err := p.currentSession(eventContext, scope); err == nil && current != nil {
			sessionID = current.ID()
		}
	}
	if sessionID == "" || p.cfg.Questions.PendingForSession(scope.userID, sessionID) == nil {
		return false, nil
	}
	_, res, err := p.cfg.Questions.AnswerMessage(eventContext, scope.userID, sessionID, content, "feishu:"+p.cfg.AppID, message.MessageID, hitl.Origin{Channel: "feishu", Account: p.cfg.AppID, Peer: message.UserID, Chat: message.ChatID, Thread: scope.threadID})
	if err != nil {
		if errors.Is(err, hitl.ErrNotFound) {
			return false, nil
		}
		return true, p.sendNotice(eventContext, message, "回复未能匹配当前提问，请直接回复选项编号或文本内容。")
	}
	if res.Status == hitl.StatusDismissed {
		return true, p.sendNotice(eventContext, message, "已跳过该提问，Agent 将继续执行…")
	}
	return true, p.sendNotice(eventContext, message, "已收到你的回复，Agent 正在继续执行…")
}

func (p *Plugin) tryStartRun(runKey string, run *activeRun) bool {
	p.runMu.Lock()
	defer p.runMu.Unlock()
	if p.runs == nil {
		p.runs = make(map[string]*activeRun)
	}
	if p.runs[runKey] != nil {
		return false
	}
	p.runs[runKey] = run
	return true
}

func (p *Plugin) stopRun(userID string) bool {
	p.runMu.Lock()
	run := p.runs[userID]
	p.runMu.Unlock()
	if run == nil {
		return false
	}
	run.cancel()
	return true
}

func (p *Plugin) finishRun(runKey string, run *activeRun) {
	p.runMu.Lock()
	defer p.runMu.Unlock()
	if p.runs[runKey] == run {
		delete(p.runs, runKey)
	}
}

func (p *Plugin) stopCurrentRun(eventContext context.Context, message *channeltypes.NormalizedMessage) error {
	ctx, cancel := context.WithTimeout(context.WithoutCancel(eventContext), 30*time.Second)
	defer cancel()
	scope := p.resolveScope(ctx, message)
	if c := p.cfg.SessionRuns; c != nil {
		cur, err := p.currentSession(ctx, scope)
		if err != nil {
			return err
		}
		stopped := false
		if cur != nil {
			k := sessionrun.Key{App: p.cfg.AppName, User: scope.userID, Session: cur.ID()}
			in := sessionrun.ChannelInput{Account: p.cfg.AppID, Peer: message.UserID, Chat: message.ChatID, Thread: scope.threadID}
			var questionID string
			if p.cfg.Questions != nil && p.cfg.Questions.Store != nil {
				if q := p.cfg.Questions.PendingForSession(k.User, k.Session); q != nil {
					questionID = q.RequestID
				}
			}
			if questionID == "" {
				result, err := c.StopChannel(ctx, k, "feishu", in)
				if err != nil {
					return err
				}
				if result == sessionrun.StopResultOtherOrigin {
					return p.sendNotice(ctx, message, channels.OtherOrigin)
				}
				stopped = result == sessionrun.StopResultStopped
			} else {
				if q := p.cfg.Questions.PendingForSession(k.User, k.Session); q != nil && q.RequestID == questionID {
					record, e := p.cfg.Questions.Store.Lookup(ctx, k.User, k.Session, q.RequestID)
					if e != nil {
						return e
					}
					o := record.Origin
					if o.Channel == "feishu" && o.Account == in.Account && o.Peer == in.Peer && o.Chat == in.Chat && o.Thread == in.Thread {
						stopped, err = p.cfg.Questions.CancelQuestion(ctx, k.User, k.Session, q.RequestID)
						if err != nil {
							return err
						}
					} else {
						return p.sendNotice(ctx, message, channels.OtherOrigin)
					}
				}
			}
		}
		if !stopped {
			return p.sendNotice(ctx, message, "当前没有正在执行的回复。")
		}
		return p.sendNotice(ctx, message, "已停止当前回复。")
	}
	stopped := p.stopRun(scope.userID)
	if p.cfg.Questions != nil && p.cfg.Questions.Store != nil {
		if cur, e := p.currentSession(ctx, scope); e == nil && cur != nil {
			q, e := p.cfg.Questions.Cancel(ctx, scope.userID, cur.ID())
			if e != nil {
				return e
			}
			stopped = q || stopped
		}
	}
	if guard, ok := p.cfg.Sessions.(interface {
		CancelRun(string, string, string) bool
	}); ok {
		current, err := p.currentSession(ctx, scope)
		if err != nil {
			return p.sendNotice(ctx, message, "读取当前会话失败，请稍后重试。")
		}
		if current != nil {
			stopped = guard.CancelRun(p.cfg.AppName, scope.userID, current.ID()) || stopped
		}
	}
	if !stopped {
		return p.sendNotice(ctx, message, "当前没有正在执行的回复。")
	}
	return p.sendNotice(ctx, message, "已停止当前回复。")
}

func (p *Plugin) startAgentRun(eventContext context.Context, message *channeltypes.NormalizedMessage, content string, imageKeys []string) error {
	scope := p.resolveScope(eventContext, message)
	if p.cfg.SessionRuns != nil {
		return p.enqueue(eventContext, scope, message, content, imageKeys)
	}
	// The SDK acknowledges the event before this asynchronously queued handler
	// runs, and serializes handlers per chat. Detach the Agent run so /stop in
	// the same chat can be handled before the current reply finishes.
	// Interactive Feishu runs last until completion or /stop; the HTTP run
	// timeout must not terminate long-running conversations. Individual tools
	// retain their own execution deadlines.
	runContext, cancel := context.WithCancel(context.WithoutCancel(eventContext))
	run := &activeRun{cancel: cancel}
	if !p.tryStartRun(scope.userID, run) {
		cancel()
		return p.sendNotice(eventContext, message, "当前正在生成回复，发送 /stop 可中止。")
	}
	if p.slots != nil {
		select {
		case p.slots <- struct{}{}:
		default:
			p.finishRun(scope.userID, run)
			cancel()
			return p.sendNotice(eventContext, message, "当前请求较多，请稍后再试。")
		}
	}
	go p.executeAgentMessage(runContext, eventContext, message, content, imageKeys, scope, run)
	return nil
}

func (p *Plugin) executeAgentMessage(runContext, eventContext context.Context, message *channeltypes.NormalizedMessage, content string, imageKeys []string, scope conversationScope, run *activeRun) {
	userID := scope.userID
	defer run.cancel()
	defer p.finishRun(userID, run)
	if p.slots != nil {
		defer func() { <-p.slots }()
	}
	if runContext.Err() != nil {
		return
	}
	var imageParts []*genai.Part
	if len(imageKeys) > 0 {
		var failed []int
		imageParts, failed = p.downloadImages(runContext, message.MessageID, imageKeys)
		if runContext.Err() != nil {
			return
		}
		if len(imageParts) == 0 && content == "" {
			if err := p.sendNotice(runContext, message, "图片下载失败，请稍后重试。"); err != nil {
				p.cfg.Logger.Error("notify Feishu image download failure", "message_id", message.MessageID, "error", err)
			}
			return
		}
		if len(failed) > 0 {
			content = appendImageFailureNote(content, failed)
		}
	}
	firstTarget, followupTarget := responseCardTargets(message)
	stream, err := p.startResponseCard(runContext, firstTarget)
	if err != nil {
		if runContext.Err() != nil {
			return
		}
		p.cfg.Logger.Error("start Feishu response stream", "message_id", message.MessageID, "error", err)
		if noticeErr := p.sendNotice(runContext, message, "无法创建流式回复，请确认应用已开通并发布 cardkit:card:write 权限。"); noticeErr != nil {
			p.cfg.Logger.Error("notify Feishu stream failure", "message_id", message.MessageID, "error", noticeErr)
		}
		return
	}
	responses := &responseCardSet{
		current: stream,
		start: func(ctx context.Context) (responseStream, error) {
			return p.startResponseCard(ctx, followupTarget)
		},
	}

	err = p.runAgent(runContext, scope, message, content, imageParts, responses)
	finishContext, finishCancel := context.WithTimeout(context.WithoutCancel(eventContext), 30*time.Second)
	defer finishCancel()
	if err != nil {
		if !errors.Is(err, context.Canceled) {
			p.cfg.Logger.Error("run Agent for Feishu message", "message_id", message.MessageID, "error", err)
		}
		_ = responses.Append(finishContext, userFacingError(err))
	}
	if closeErr := responses.Close(finishContext); closeErr != nil {
		p.cfg.Logger.Error("close Feishu response stream", "message_id", message.MessageID, "error", closeErr)
	}
}

func responseCardTargets(message *channeltypes.NormalizedMessage) (cardMessageTarget, cardMessageTarget) {
	return cardMessageTarget{replyMessageID: message.MessageID}, cardMessageTarget{chatID: message.ChatID}
}

func (p *Plugin) runAgent(ctx context.Context, scope conversationScope, message *channeltypes.NormalizedMessage, content string, imageParts []*genai.Part, responses *responseCardSet) (runErr error) {
	var current session.Session
	var err error
	queued, isQueued := sessionrun.Current(ctx)
	if isQueued {
		var stored *session.GetResponse
		stored, err = p.cfg.Sessions.Get(ctx, &session.GetRequest{AppName: queued.App, UserID: queued.User, SessionID: queued.Session, NumRecentEvents: 1})
		if err == nil {
			current = stored.Session
		}
	} else {
		current, err = p.currentSession(ctx, scope)
	}
	if err != nil {
		return fmt.Errorf("resolve current Feishu session: %w", err)
	}
	turn, err := tukaruntime.BeginChannelRun(hitl.WithMode(ctx, hitl.ModeInteractive), p.cfg.Sessions, p.cfg.AppName, scope.userID, current)
	if err != nil {
		return err
	}
	defer turn.Close()
	ctx, current = turn.Context, turn.Current
	sessionID := turn.SessionID
	isNew := current == nil || sessioncatalog.IsEmptyChannel(current)
	modelName := sessionModel(current)
	if !isQueued {
		p.setRunSession(scope.userID, sessionID, message)

		if err := p.selectSession(ctx, scope, sessionID); err != nil {
			return fmt.Errorf("persist current Feishu session: %w", err)
		}
	}
	live := p.runtime()
	if modelName == "" {
		modelName = live.DefaultModel
		if p.cfg.LiveRuntime == nil {
			modelName = p.defaultModelForScope(ctx, scope)
		}
	}
	runtime, err := live.modelRuntime(modelName)
	if err != nil {
		return err
	}
	if err := validateImageParts(imageParts, modelName); err != nil {
		return err
	}
	prompt := content
	switch scope.kind {
	case conversationGroup:
		prompt = fmt.Sprintf("飞书群聊成员 %s 说：\n\n%s", hashedMemberID(message.UserID), content)
	case conversationTopic:
		prompt = fmt.Sprintf("飞书群话题成员 %s 说：\n\n%s", hashedMemberID(message.UserID), content)
	}
	var options []runner.RunOption
	var initialTitle string
	prepersisted := false
	if isNew {
		state := p.newSessionState(ctx, scope.kind, content, modelName)
		if live.WorkspaceDir != "" {
			state[workspace.RootsKey] = []string{live.WorkspaceDir}
		}
		sessioncatalog.InitChannelTurn(state, current)
		initialTitle, _ = state["title"].(string)
		if p.cfg.Sessions != nil {
			if current == nil {
				if _, createErr := p.cfg.Sessions.Create(ctx, &session.CreateRequest{
					AppName: p.cfg.AppName, UserID: scope.userID, SessionID: sessionID, State: state,
				}); createErr != nil {
					return fmt.Errorf("create Feishu session: %w", createErr)
				}
				prepersisted = true
			} else {
				meta := session.NewEvent(ctx, "metadata-"+platform.NewUUID(ctx))
				meta.Author = "system"
				meta.LLMResponse = model.LLMResponse{}
				meta.Actions.StateDelta = state
				if ts := current.LastUpdateTime(); !ts.IsZero() {
					meta.Timestamp = ts
				}
				if appendErr := p.cfg.Sessions.AppendEvent(ctx, current, meta); appendErr != nil {
					return fmt.Errorf("initialize Feishu session state: %w", appendErr)
				}
				prepersisted = true
			}
		}
		if !prepersisted {
			options = append(options, runner.WithStateDelta(state))
		}
	}
	var titleDone <-chan struct{}
	if isNew && prepersisted && runtime.TitleGenerator != nil && visibleRuneCount(content) >= titleGenerationMinRunes {
		titleDone = p.startAsyncTitleRewrite(ctx, scope.userID, sessionID, initialTitle, runtime.TitleGenerator, content)
	}
	turn.Context = hitl.WithOrigin(turn.Context, hitl.Origin{Channel: "feishu", Provider: modelName, Account: p.cfg.AppID, Peer: message.UserID, Chat: message.ChatID, ChatType: message.ChatType, Thread: scope.threadID, Message: message.MessageID})
	if blocked, err := p.cfg.Questions.Blocked(ctx, scope.userID, sessionID); err != nil || blocked {
		return errors.New("请先处理当前提问")
	}
	runErr = p.streamAgent(turn, runtime, modelName, scope.userID, sessionSourceFeishu, prompt, imageParts, responses, options...)
	if runErr == nil {
		p.waitForAsyncTitle(titleDone, titleApplyWait)
	}
	return runErr
}

func (p *Plugin) startAsyncTitleRewrite(
	ctx context.Context,
	userID, sessionID, initialTitle string,
	generator TitleGenerator,
	message string,
) <-chan struct{} {
	done := make(chan struct{})
	baseCtx := context.WithoutCancel(ctx)
	go func() {
		defer close(done)
		title, err := generator.Generate(baseCtx, message)
		if err != nil {
			p.cfg.Logger.Warn("Feishu session title generation failed", "session", sessionID, "error", err)
			return
		}
		title = strings.TrimSpace(title)
		if title == "" {
			p.cfg.Logger.Warn("Feishu session title generation returned an empty title", "session", sessionID)
			return
		}
		persistCtx, cancel := context.WithTimeout(baseCtx, 10*time.Second)
		defer cancel()
		persisted, err := tukaruntime.UpdateGeneratedTitle(persistCtx, p.cfg.Sessions, p.cfg.AppName, userID, sessionID, initialTitle, title)
		if err != nil {
			p.cfg.Logger.Warn("persist generated Feishu session title", "session", sessionID, "error", err)
			return
		}
		if persisted && p.cfg.OnTitleUpdated != nil {
			p.cfg.OnTitleUpdated(sessionID, title)
		}
	}()
	return done
}

func (p *Plugin) waitForAsyncTitle(done <-chan struct{}, wait time.Duration) {
	if done == nil {
		return
	}
	select {
	case <-done:
		return
	default:
	}
	if wait <= 0 {
		return
	}
	timer := time.NewTimer(wait)
	defer timer.Stop()
	select {
	case <-done:
	case <-timer.C:
	}
}

// newSessionState mirrors the HTTP API's new-session state: a title derived
// from the first message, the immutable model binding, and a source marker so
// bound users can recognize (and the channel can re-find) Feishu
// conversations inside their product session list.
func (p *Plugin) newSessionState(ctx context.Context, kind conversationKind, content, modelName string) map[string]any {
	title := compactText(content, 28)
	if title == "" {
		title = scopeTitle(kind)
	}
	state := map[string]any{
		"title":     title,
		"source":    sessionSourceFeishu,
		"createdAt": platform.Now(ctx).UTC().Format(time.RFC3339Nano),
	}
	if model := strings.ToLower(strings.TrimSpace(modelName)); model != "" {
		state["modelProvider"] = model
	}
	return state
}

// resolveScope maps a message onto its session owner. A bound private chat
// runs under the product user, so its conversations show up in the web/App
// session list; unbound chats keep the isolated feishu:* identity. Binding
// lookup failures degrade to the isolated identity rather than dropping the
// message.
func (p *Plugin) resolveScope(ctx context.Context, message *channeltypes.NormalizedMessage) conversationScope {
	scope := scopeForMessage(message)
	if scope.kind != conversationPrivate || p.cfg.Binder == nil {
		return scope
	}
	openID := strings.TrimSpace(message.UserID)
	if openID == "" {
		return scope
	}
	userID, ok, err := p.cfg.Binder.BoundUserID(ctx, openID)
	if err != nil {
		p.cfg.Logger.Warn("resolve Feishu binding for session owner; falling back to channel identity",
			"message_id", message.MessageID, "error", err)
		return scope
	}
	userID = strings.TrimSpace(userID)
	if !ok || userID == "" {
		return scope
	}
	scope.userID = userID
	scope.bound = true
	return scope
}

// RunScheduled creates a product-user session (the web/App X-Tuka-User-ID)
// and streams the agent result to the bound Feishu private chat. Feishu
// open_id is only the delivery target; it never becomes the session owner.
func (p *Plugin) RunScheduled(ctx context.Context, ownerUserID, openID, taskName, sessionTitle, prompt string, occurrence ...string) (string, error) {
	if p == nil {
		return "", fmt.Errorf("feishu channel is not configured")
	}
	ownerUserID = strings.TrimSpace(ownerUserID)
	openID = strings.TrimSpace(openID)
	taskName = strings.TrimSpace(taskName)
	sessionTitle = strings.TrimSpace(sessionTitle)
	prompt = strings.TrimSpace(prompt)
	if ownerUserID == "" || taskName == "" || prompt == "" {
		return "", fmt.Errorf("scheduled task owner, name, and prompt are required")
	}
	if sessionTitle == "" {
		sessionTitle = taskName
	}
	userID := ownerUserID
	live := p.runtime()
	modelName := live.DefaultModel
	if p.cfg.LiveRuntime == nil {
		modelName = p.defaultModelForUser(ctx, userID)
	}
	runtime, err := live.modelRuntime(modelName)
	if err != nil {
		return "", err
	}
	if p.slots != nil {
		select {
		case p.slots <- struct{}{}:
			defer func() { <-p.slots }()
		case <-ctx.Done():
			return "", ctx.Err()
		default:
			if _, queued := sessionrun.Current(ctx); queued {
				return "", sessionrun.Conflict("session_busy")
			}
			return "", fmt.Errorf("当前请求较多，定时任务稍后再试")
		}
	}
	turn, err := tukaruntime.BeginChannelRun(hitl.WithMode(ctx, hitl.ModeNonInteractive), p.cfg.Sessions, p.cfg.AppName, userID, nil)
	if err != nil {
		return "", err
	}
	defer turn.Close()
	ctx = turn.Context
	sessionID := turn.SessionID
	state := map[string]any{
		"title": sessionTitle, "source": sessioncatalog.SourceSchedule,
		"scheduleName": taskName, "modelProvider": modelName,
		"createdAt": platform.Now(ctx).UTC().Format(time.RFC3339Nano),
	}
	if len(occurrence) > 0 {
		state["scheduleOccurrence"] = occurrence[0]
	}
	if live.WorkspaceDir != "" {
		state[workspace.RootsKey] = []string{live.WorkspaceDir}
	}
	_, err = p.cfg.Sessions.Create(ctx, &session.CreateRequest{
		AppName: p.cfg.AppName, UserID: userID, SessionID: sessionID, State: state,
	})
	if err != nil {
		return "", fmt.Errorf("create scheduled Feishu session: %w", err)
	}
	var responses *responseCardSet
	if openID != "" {
		firstTarget := cardMessageTarget{openID: openID, title: "定时任务 · " + sessionTitle}
		followupTarget := cardMessageTarget{openID: openID}
		start := p.trackedCards(ctx)
		stream, startErr := start(ctx, firstTarget)
		if startErr != nil {
			return sessionID, startErr
		}
		responses = &responseCardSet{
			current: stream,
			footer:  "\n\n本条定时任务推送不支持直接续聊。请发送 `/sessions`，手动切换到对应的定时任务会话后再提问。",
			start: func(ctx context.Context) (responseStream, error) {
				return start(ctx, followupTarget)
			},
		}
	}
	runPrompt := fmt.Sprintf("这是定时任务「%s」的自动执行。请按下面的指令完成，并把结果整理成清晰易读的 Markdown。\n\n%s", taskName, prompt)
	err = p.streamAgent(turn, runtime, modelName, userID, sessioncatalog.SourceSchedule, runPrompt, nil, responses)
	if responses != nil {
		finishContext, finishCancel := context.WithTimeout(context.WithoutCancel(ctx), 30*time.Second)
		defer finishCancel()
		if err != nil && !errors.Is(err, context.Canceled) {
			_ = responses.Append(finishContext, userFacingError(err))
		}
		if closeErr := responses.Close(finishContext); closeErr != nil && err == nil {
			return sessionID, closeErr
		}
	}
	return sessionID, err
}

func (p *Plugin) startResponseCard(ctx context.Context, target cardMessageTarget) (responseStream, error) {
	if p.startCard != nil {
		return p.startCard(ctx, target)
	}
	return startCardKitStream(ctx, p.apiClient, target, p.cardImages)
}

// closeInterruptedToolCalls must run while streamAgent holds the session's run
// reservation. Failure only leaves ADK to drop the open calls per prompt.
func (p *Plugin) closeInterruptedToolCalls(ctx context.Context, userID, sessionID string) {
	ctx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 10*time.Second)
	defer cancel()
	closed, err := tukaruntime.CloseInterruptedToolCalls(ctx, p.cfg.Sessions, p.cfg.AppName, userID, sessionID)
	if err != nil {
		p.cfg.Logger.Warn("close interrupted Feishu tool calls", "session", sessionID, "error", err)
		return
	}
	if closed > 0 {
		p.cfg.Logger.Info("closed interrupted Feishu tool calls", "session", sessionID, "calls", closed)
	}
}

func (p *Plugin) streamAgent(turn *tukaruntime.ChannelRun, runtime ModelRuntime, modelName, userID, source, prompt string, imageParts []*genai.Part, responses *responseCardSet, options ...runner.RunOption) (runErr error) {
	sessionID := turn.SessionID
	ctx := turn.Context
	var appendLive func(*session.Event)
	if observer := p.runObserver(); observer != nil {
		var finish func(error)
		appendLive, finish = observer(userID, source, turn)
		defer func() { finish(runErr) }()
	} else {
		defer turn.Close()
	}
	p.closeInterruptedToolCalls(ctx, userID, sessionID)
	defer func() {
		if ctx.Err() != nil {
			p.closeInterruptedToolCalls(ctx, userID, sessionID)
		}
	}()
	modelSystem := strings.TrimSpace(runtime.ModelSystem)
	if modelSystem == "" {
		modelSystem = modelName
	}
	runInfo := telemetry.RunInfo{
		AppName: p.cfg.AppName, AgentName: p.cfg.AgentName,
		UserID: userID, SessionID: sessionID, System: modelSystem,
	}
	ctx, runSpans := telemetry.StartRunSpans(telemetry.ContextWithRunInfo(ctx, runInfo), runInfo, prompt)
	var runTokens int64
	var runOutput string
	defer func() { runSpans.End(runTokens, runOutput, runErr) }()

	input := genai.NewContentFromText(prompt, genai.RoleUser)
	input.Parts = append(input.Parts, imageParts...)
	runOptions := append([]runner.RunOption{runner.WithYieldUserMessage()}, options...)
	if runtime.BindBudget != nil {
		ctx = runtime.BindBudget(ctx)
	}
	events := runtime.Runner.Run(ctx, userID, sessionID, input, agent.RunConfig{
		StreamingMode: agent.StreamingModeSSE,
	}, runOptions...)
	var parked bool
	var delivered bool
	streamedResponses := make(map[string]bool)
	var streamErr error
	for event, err := range events {
		if err != nil {
			return err
		}
		if event == nil {
			continue
		}
		if pending, err := p.cfg.Questions.Park(ctx, userID, sessionID, event); err != nil {
			return err
		} else if pending {
			parked = true
		}
		if appendLive != nil {
			appendLive(event)
		}
		if event.UsageMetadata != nil {
			runTokens += int64(event.UsageMetadata.TotalTokenCount)
		}
		if event.Content == nil || event.Content.Role != genai.RoleModel {
			continue
		}
		responseID := modelResponseID(event)
		responseKey := responseID
		if responseKey == "" {
			responseKey = "legacy-response"
		}
		text := answerText(event.Content)
		if event.Partial {
			if text != "" {
				delivered = true
				streamedResponses[responseKey] = true
				if responses != nil && streamErr == nil {
					streamErr = responses.AppendResponse(ctx, responseID, text)
				}
			}
			continue
		}
		if text != "" {
			delivered = true
			if !continuation.Pending(event) {
				runOutput = text
			}
			if responses != nil && !streamedResponses[responseKey] && streamErr == nil {
				streamErr = responses.AppendResponse(ctx, responseID, text)
			}
		}
		// Providers assign one response ID per model call in the agent loop.
		// Empty IDs retain the canonical-event boundary for compatibility.
		if responses != nil && streamErr == nil {
			if continuation.IsFinalResponse(event) {
				streamErr = responses.FinishFinalResponseID(ctx, responseID)
			} else if streamedResponses[responseKey] || text != "" {
				streamErr = responses.FinishResponseID(ctx, responseID)
			}
		}
		delete(streamedResponses, responseKey)
	}
	if streamErr != nil {
		return streamErr
	}
	if parked || delivered || responses == nil {
		return nil
	}
	return responses.Append(ctx, "Agent 已完成处理，但没有生成文本回复。")
}

func modelResponseID(event *session.Event) string {
	if event == nil || event.CustomMetadata == nil {
		return ""
	}
	responseID, _ := event.CustomMetadata[contracts.ResponseIDMetadataKey].(string)
	return strings.TrimSpace(responseID)
}

func (p *Plugin) bindAccount(eventContext context.Context, message *channeltypes.NormalizedMessage) error {
	ctx, cancel := context.WithTimeout(context.WithoutCancel(eventContext), 30*time.Second)
	defer cancel()
	if scopeForMessage(message).kind != conversationPrivate {
		return p.sendNotice(ctx, message, "请私聊机器人发送 /bind，获取 Tuka 桌面端配对码。")
	}
	openID := strings.TrimSpace(message.UserID)
	if openID == "" {
		return p.sendNotice(ctx, message, "无法识别当前飞书用户，请稍后重试。")
	}
	if p.cfg.Binder == nil {
		return p.sendNotice(ctx, message, "账号绑定功能暂未启用。")
	}
	code, _, err := p.cfg.Binder.CreatePairingCode(ctx, openID)
	if err != nil {
		p.cfg.Logger.Error("create Feishu pairing code", "message_id", message.MessageID, "error", err)
		return p.sendNotice(ctx, message, "生成配对码失败，请稍后重试。")
	}
	if p.cfg.OnBindRequest != nil {
		p.cfg.OnBindRequest(openID, code)
	}
	notice := fmt.Sprintf("配对码：`%s`（10 分钟内有效，仅可使用一次）\n\n请打开本机 Tuka 桌面端 →「设置 → 飞书」，输入该配对码确认绑定。\n绑定后，飞书私聊与桌面端共享会话列表、模型设置、本地技能与长期记忆。", code)
	return p.sendNotice(ctx, message, notice)
}

func (p *Plugin) unbindAccount(eventContext context.Context, message *channeltypes.NormalizedMessage) error {
	ctx, cancel := context.WithTimeout(context.WithoutCancel(eventContext), 30*time.Second)
	defer cancel()
	if scopeForMessage(message).kind != conversationPrivate {
		return p.sendNotice(ctx, message, "请私聊机器人发送 /unbind 解除绑定。")
	}
	openID := strings.TrimSpace(message.UserID)
	if openID == "" {
		return p.sendNotice(ctx, message, "无法识别当前飞书用户，请稍后重试。")
	}
	if p.cfg.Binder == nil {
		return p.sendNotice(ctx, message, "账号绑定功能暂未启用。")
	}
	removed, err := p.cfg.Binder.UnbindOpenID(ctx, openID)
	if err != nil {
		p.cfg.Logger.Error("unbind Feishu account", "message_id", message.MessageID, "error", err)
		return p.sendNotice(ctx, message, "解除绑定失败，请稍后重试。")
	}
	if !removed {
		return p.sendNotice(ctx, message, "当前没有绑定的网页账号。")
	}
	return p.sendNotice(ctx, message, "已解除绑定。之后飞书私聊的对话将独立保存，且只使用内置技能。")
}

func (p *Plugin) whoami(eventContext context.Context, message *channeltypes.NormalizedMessage) error {
	ctx, cancel := context.WithTimeout(context.WithoutCancel(eventContext), 30*time.Second)
	defer cancel()
	if scopeForMessage(message).kind != conversationPrivate {
		return p.sendNotice(ctx, message, "请私聊机器人发送 /whoami 查看绑定状态。")
	}
	openID := strings.TrimSpace(message.UserID)
	if openID == "" {
		return p.sendNotice(ctx, message, "无法识别当前飞书用户，请稍后重试。")
	}
	if p.cfg.Binder == nil {
		return p.sendNotice(ctx, message, "账号绑定功能暂未启用。")
	}
	userID, ok, err := p.cfg.Binder.BoundUserID(ctx, openID)
	if err != nil {
		p.cfg.Logger.Error("lookup Feishu binding", "message_id", message.MessageID, "error", err)
		return p.sendNotice(ctx, message, "查询绑定状态失败，请稍后重试。")
	}
	if !ok {
		return p.sendNotice(ctx, message, "当前未绑定网页账号。私聊发送 /bind 开始绑定。")
	}
	return p.sendNotice(ctx, message, "已绑定网页账号："+displayBoundAccount(userID)+"\n发送 /unbind 可解除绑定。")
}

func (p *Plugin) createNewSession(eventContext context.Context, message *channeltypes.NormalizedMessage) error {
	ctx, cancel := context.WithTimeout(context.WithoutCancel(eventContext), 30*time.Second)
	defer cancel()
	scope := p.resolveScope(ctx, message)
	if p.cfg.SessionRuns == nil && p.hasActiveRun(scope.userID) {
		return p.sendNotice(ctx, message, "当前回复仍在执行，请先发送 /stop 或等待完成后再创建新会话。")
	}
	// A repeated /new keeps selecting the existing empty placeholder.
	current, err := p.currentSession(ctx, scope)
	if err != nil {
		p.cfg.Logger.Warn("find reusable empty Feishu session", "message_id", message.MessageID, "error", err)
	} else if current != nil && sessioncatalog.IsEmptyChannel(current) && p.cfg.SessionRuns.ReusablePlaceholder(ctx, sessionrun.Key{App: p.cfg.AppName, User: scope.userID, Session: current.ID()}) {
		modelName := p.defaultModelForScope(ctx, scope)
		if err := tukaruntime.SetEmptyChannelModel(ctx, p.cfg.Sessions, current, modelName); err != nil {
			if errors.Is(err, tukaruntime.ErrSessionBusy) {
				return p.sendNotice(ctx, message, strings.TrimSpace(userFacingError(err)))
			}
			p.cfg.Logger.Error("update reused Feishu session model", "message_id", message.MessageID,
				"session", current.ID(), "model_provider", modelName, "error", err)
			return p.sendNotice(ctx, message, "更新新会话模型失败，请稍后重试。")
		}
		if err := p.selectSession(ctx, scope, current.ID()); err != nil {
			p.cfg.Logger.Error("select reused Feishu session", "message_id", message.MessageID,
				"session", current.ID(), "error", err)
			return p.sendNotice(ctx, message, "选择新会话失败，请稍后重试。")
		}
		return p.sendNotice(ctx, message, "当前已是新会话，Session ID："+current.ID())
	}
	modelName := p.defaultModelForScope(ctx, scope)
	sessionID := platform.NewUUID(ctx)
	state := p.newSessionState(ctx, scope.kind, "", modelName)
	state[sessionStateFeishuEmpty] = true
	_, err = p.cfg.Sessions.Create(ctx, &session.CreateRequest{
		AppName:   p.cfg.AppName,
		UserID:    scope.userID,
		SessionID: sessionID,
		State:     state,
	})
	if err != nil {
		p.cfg.Logger.Error("create Feishu session", "message_id", message.MessageID, "error", err)
		return p.sendNotice(ctx, message, "创建新会话失败，请稍后重试。")
	}
	if err := p.selectSession(ctx, scope, sessionID); err != nil {
		p.cfg.Logger.Error("select new Feishu session", "message_id", message.MessageID,
			"session", sessionID, "error", err)
		return p.sendNotice(ctx, message, "新会话已创建，但选择失败，请稍后重试。")
	}
	return p.sendNotice(ctx, message, "已创建新会话，Session ID："+sessionID)
}

const feishuSessionsPageSize = 10

func (p *Plugin) listSessions(eventContext context.Context, message *channeltypes.NormalizedMessage, args []string) error {
	ctx, cancel := context.WithTimeout(context.WithoutCancel(eventContext), 30*time.Second)
	defer cancel()
	if len(args) != 0 {
		return p.sendNotice(ctx, message, "用法：/sessions")
	}
	scope := p.resolveScope(ctx, message)
	page, err := p.sessionPage(ctx, scope, nil, nil)
	if err != nil {
		p.cfg.Logger.Error("list Feishu sessions", "message_id", message.MessageID, "error", err)
		return p.sendNotice(ctx, message, "查询历史会话失败，请稍后重试。")
	}
	if len(page.Items) == 0 {
		return p.sendNotice(ctx, message, "暂无可切换的历史会话。发送 /new 创建新会话。")
	}
	current, err := p.currentSession(ctx, scope)
	if err != nil {
		p.cfg.Logger.Error("resolve selected Feishu session", "message_id", message.MessageID, "error", err)
		return p.sendNotice(ctx, message, "查询当前会话失败，请稍后重试。")
	}
	content, fallback, err := buildSessionsCard(scope, page, currentSessionID(current), false, page.HasMore)
	if err != nil {
		return fmt.Errorf("build Feishu sessions card: %w", err)
	}
	_, err = p.Send(ctx, &channeltypes.SendInput{
		ChatID: message.ChatID, ReplyMessageID: message.MessageID,
		Card: content, Markdown: fallback, Title: "历史会话",
	})
	return err
}

func (p *Plugin) useSession(eventContext context.Context, message *channeltypes.NormalizedMessage, args []string) error {
	ctx, cancel := context.WithTimeout(context.WithoutCancel(eventContext), 30*time.Second)
	defer cancel()
	if len(args) != 1 {
		return p.sendNotice(ctx, message, "用法：/use <Session ID>")
	}
	scope := p.resolveScope(ctx, message)
	if p.cfg.SessionRuns == nil && p.hasActiveRun(scope.userID) {
		return p.sendNotice(ctx, message, "当前回复仍在执行，请先发送 /stop 或等待完成后再切换会话。")
	}
	return p.selectSessionByID(ctx, message, scope, strings.TrimSpace(args[0]))
}

func (p *Plugin) selectSessionByID(
	ctx context.Context,
	message *channeltypes.NormalizedMessage,
	scope conversationScope,
	target string,
) error {
	if target == "" {
		return p.sendNotice(ctx, message, "用法：/use <Session ID>")
	}
	stored, err := p.cfg.Sessions.Get(ctx, &session.GetRequest{
		AppName: p.cfg.AppName, UserID: scope.userID, SessionID: target, NumRecentEvents: 1,
	})
	if err != nil {
		if errors.Is(err, session.ErrNotFound) {
			return p.sendNotice(ctx, message, "未找到该会话，请发送 /sessions 查看可切换的会话。")
		}
		p.cfg.Logger.Error("load Feishu session for selection", "message_id", message.MessageID,
			"session", target, "error", err)
		return p.sendNotice(ctx, message, "读取会话失败，请稍后重试。")
	}
	selected := stored.Session
	if sessioncatalog.ReducedToolSource(selected) == "" {
		return p.sendNotice(ctx, message, "只能切换到飞书、微信或定时任务会话，请发送 /sessions 查看。")
	}
	if err := p.selectSession(ctx, scope, selected.ID()); err != nil {
		p.cfg.Logger.Error("select Feishu session", "message_id", message.MessageID,
			"session", selected.ID(), "error", err)
		return p.sendNotice(ctx, message, "切换会话失败，请稍后重试。")
	}
	title := sessionTitle(selected)
	if title == "" {
		title = "新对话"
	}
	return p.sendNotice(ctx, message, "已切换到："+title+"\nSession ID："+selected.ID())
}

func (p *Plugin) sessionPage(
	ctx context.Context,
	scope conversationScope,
	after, before *sessioncatalog.Cursor,
) (sessioncatalog.Page, error) {
	if p.cfg.SessionCatalog == nil {
		return sessioncatalog.Page{}, fmt.Errorf("session catalog is not configured")
	}
	query := sessioncatalog.Query{
		AppName: p.cfg.AppName, UserID: scope.userID,
		Limit: feishuSessionsPageSize, After: after, Before: before, IncludeEmptyFeishu: true, ReducedToolsOnly: true,
	}
	return p.cfg.SessionCatalog.List(ctx, query)
}

func currentSessionID(current session.Session) string {
	if current == nil {
		return ""
	}
	return current.ID()
}

func (p *Plugin) hasActiveRun(userID string) bool {
	p.runMu.Lock()
	defer p.runMu.Unlock()
	return p.runs[userID] != nil
}

// currentSessionID returns the conversation this chat should continue, or a
// fresh ID (isNew=true) when none exists. An empty /new placeholder remains a
// first turn even after metadata-only updates: its first real message must
// initialize state and trigger title generation. Automatic selection stays
// within Feishu; other sources require an explicit selection.
func (p *Plugin) currentSessionID(ctx context.Context, scope conversationScope) (sessionID string, isNew bool, err error) {
	current, err := p.currentSession(ctx, scope)
	if err != nil {
		return "", false, err
	}
	if current == nil {
		return platform.NewUUID(ctx), true, nil
	}
	return current.ID(), sessioncatalog.IsEmptyChannel(current), nil
}

func (p *Plugin) currentSession(ctx context.Context, scope conversationScope) (session.Session, error) {
	if selected, ok, err := p.selectedSession(ctx, scope); err != nil {
		return nil, err
	} else if ok {
		return selected, nil
	}
	current, err := p.latestFeishuSession(ctx, scope)
	if err != nil {
		return nil, err
	}
	if !isFeishuSession(current) {
		return nil, nil
	}
	if err := p.selectSession(ctx, scope, current.ID()); err != nil {
		return nil, err
	}
	stored, err := p.cfg.Sessions.Get(ctx, &session.GetRequest{
		AppName: p.cfg.AppName, UserID: scope.userID, SessionID: current.ID(), NumRecentEvents: 1,
	})
	if err != nil {
		return nil, err
	}
	return stored.Session, nil
}

func (p *Plugin) selectedSession(ctx context.Context, scope conversationScope) (session.Session, bool, error) {
	if p.cfg.SessionSelections == nil || strings.TrimSpace(scope.key) == "" {
		return nil, false, nil
	}
	sessionID, ok, err := p.cfg.SessionSelections.Get(ctx, scope.key, scope.userID)
	if err != nil || !ok {
		return nil, false, err
	}
	stored, err := p.cfg.Sessions.Get(ctx, &session.GetRequest{
		AppName: p.cfg.AppName, UserID: scope.userID, SessionID: sessionID, NumRecentEvents: 1,
	})
	if err != nil && !errors.Is(err, session.ErrNotFound) {
		return nil, false, err
	}
	if err != nil || sessioncatalog.ReducedToolSource(stored.Session) == "" {
		// Discard pre-restriction selections before handling replies or /stop.
		return nil, false, p.cfg.SessionSelections.Clear(ctx, scope.key, scope.userID)
	}
	return stored.Session, true, nil
}

func (p *Plugin) selectSession(ctx context.Context, scope conversationScope, sessionID string) error {
	if p.cfg.SessionSelections == nil || strings.TrimSpace(scope.key) == "" {
		return nil
	}
	return p.cfg.SessionSelections.Set(ctx, scope.key, scope.userID, sessionID)
}

func (p *Plugin) defaultModelForScope(ctx context.Context, scope conversationScope) string {
	if !scope.bound {
		if p.cfg.LiveRuntime != nil {
			return p.cfg.LiveRuntime().DefaultModel
		}
		return strings.ToLower(strings.TrimSpace(p.cfg.DefaultModel))
	}
	return p.defaultModelForUser(ctx, scope.userID)
}

func (p *Plugin) defaultModelForUser(ctx context.Context, userID string) string {
	if p.cfg.LiveRuntime != nil {
		return p.cfg.LiveRuntime().DefaultModel
	}
	fallback := strings.ToLower(strings.TrimSpace(p.cfg.DefaultModel))
	if p.cfg.ModelResolver == nil {
		return fallback
	}
	modelName, err := p.cfg.ModelResolver.DefaultModel(ctx, userID)
	if err != nil {
		p.cfg.Logger.Warn("load user default model for Feishu; using process default",
			"user_id", userID, "default_model", fallback, "error", err)
		return fallback
	}
	modelName = strings.ToLower(strings.TrimSpace(modelName))
	if _, ok := p.cfg.Runtimes[modelName]; !ok {
		p.cfg.Logger.Warn("user default model is not configured for Feishu; using process default",
			"user_id", userID, "configured_model", modelName, "default_model", fallback)
		return fallback
	}
	return modelName
}

func (p *Plugin) runtime() RuntimeSnapshot {
	if p.cfg.LiveRuntime != nil {
		return p.cfg.LiveRuntime()
	}
	return RuntimeSnapshot{Models: p.cfg.Runtimes, DefaultModel: p.cfg.DefaultModel}
}

func (live RuntimeSnapshot) modelRuntime(modelName string) (ModelRuntime, error) {
	modelName = strings.ToLower(strings.TrimSpace(modelName))
	runtime, ok := live.Models[modelName]
	if !ok || runtime.Runner == nil {
		return ModelRuntime{}, fmt.Errorf("feishu conversation model %q is not configured", modelName)
	}
	return runtime, nil
}

func sessionModel(value session.Session) string {
	if value == nil {
		return ""
	}
	raw, err := value.State().Get("modelProvider")
	if err != nil {
		return ""
	}
	modelName, _ := raw.(string)
	return strings.ToLower(strings.TrimSpace(modelName))
}

func sessionTitle(value session.Session) string {
	if value == nil {
		return ""
	}
	raw, err := value.State().Get("title")
	if err != nil {
		return ""
	}
	title, _ := raw.(string)
	return strings.TrimSpace(title)
}

func (p *Plugin) latestFeishuSession(ctx context.Context, scope conversationScope) (session.Session, error) {
	if p.cfg.SessionCatalog != nil {
		query := sessioncatalog.Query{
			AppName: p.cfg.AppName, UserID: scope.userID, Source: sessionSourceFeishu, Limit: 1, IncludeEmptyFeishu: true,
		}
		page, err := p.cfg.SessionCatalog.List(ctx, query)
		if err != nil {
			return nil, err
		}
		if len(page.Items) == 0 {
			return nil, nil
		}
		stored, err := p.cfg.Sessions.Get(ctx, &session.GetRequest{
			AppName: p.cfg.AppName, UserID: scope.userID, SessionID: page.Items[0].ID, NumRecentEvents: 1,
		})
		if err != nil {
			return nil, err
		}
		return stored.Session, nil
	}
	response, err := p.cfg.Sessions.List(ctx, &session.ListRequest{
		AppName: p.cfg.AppName,
		UserID:  scope.userID,
	})
	if err != nil {
		return nil, err
	}
	var current session.Session
	for _, candidate := range response.Sessions {
		if !isFeishuSession(candidate) {
			continue
		}
		if current == nil || candidate.LastUpdateTime().After(current.LastUpdateTime()) {
			current = candidate
		}
	}
	return current, nil
}

func isFeishuSession(value session.Session) bool {
	return sessioncatalog.ReducedToolSource(value) == sessionSourceFeishu
}

func scopeForMessage(message *channeltypes.NormalizedMessage) conversationScope {
	if message.ChatType == "p2p" {
		identity := strings.TrimSpace(message.UserID)
		if identity == "" {
			identity = message.ChatID
		}
		return conversationScope{
			kind:   conversationPrivate,
			key:    "p2p:" + strings.TrimSpace(message.ChatID),
			userID: "feishu:private:" + identity,
		}
	}
	if threadID := messageThreadID(message); threadID != "" {
		return conversationScope{
			kind:     conversationTopic,
			key:      "topic:" + strings.TrimSpace(message.ChatID) + ":" + threadID,
			userID:   "feishu:topic:" + message.ChatID + ":" + threadID,
			threadID: threadID,
		}
	}
	return conversationScope{
		kind:   conversationGroup,
		key:    "group:" + strings.TrimSpace(message.ChatID),
		userID: "feishu:group:" + message.ChatID,
	}
}

type cardActionThreadContext struct {
	threadID string
}

func messageThreadID(message *channeltypes.NormalizedMessage) string {
	if actionContext, ok := message.RawEvent.(cardActionThreadContext); ok {
		return strings.TrimSpace(actionContext.threadID)
	}
	event, ok := message.RawEvent.(*larkim.P2MessageReceiveV1)
	if !ok || event == nil || event.Event == nil || event.Event.Message == nil || event.Event.Message.ThreadId == nil {
		return ""
	}
	return strings.TrimSpace(*event.Event.Message.ThreadId)
}

func scopeTitle(kind conversationKind) string {
	switch kind {
	case conversationPrivate:
		return "飞书私聊"
	case conversationTopic:
		return "飞书话题"
	default:
		return "飞书群聊"
	}
}

func displayBoundAccount(userID string) string {
	userID = strings.TrimSpace(userID)
	name, domain, ok := strings.Cut(userID, "@")
	if !ok || name == "" || domain == "" {
		return "当前网页账号"
	}
	return name + "（" + domain + "）"
}

func (p *Plugin) sendNotice(ctx context.Context, message *channeltypes.NormalizedMessage, text string) error {
	_, err := p.Send(ctx, &channeltypes.SendInput{
		ChatID: message.ChatID, ReplyMessageID: message.MessageID, Text: text,
	})
	return err
}

func normalizedContent(message *channeltypes.NormalizedMessage) string {
	content := message.Content
	for _, mention := range message.Mentions {
		if mention.IsBot && mention.Key != "" {
			content = strings.ReplaceAll(content, mention.Key, "")
		}
	}
	return strings.TrimSpace(content)
}

// imageFileKeys returns the deduplicated file keys of image resources the SDK
// normalized out of image messages and rich-text posts.
func imageFileKeys(message *channeltypes.NormalizedMessage) []string {
	seen := make(map[string]bool)
	var keys []string
	for _, resource := range message.Resources {
		if resource.Type != "image" {
			continue
		}
		key := strings.TrimSpace(resource.FileKey)
		if key == "" || seen[key] {
			continue
		}
		seen[key] = true
		keys = append(keys, key)
	}
	return keys
}

// stripImagePlaceholders removes the ![...](file_key) markdown the SDK left in
// the text for images that are handed to the model as binary parts. Placeholders
// whose key is not a known image resource (for example a URL the user typed)
// are preserved.
func stripImagePlaceholders(content string, imageKeys []string) string {
	if len(imageKeys) == 0 || content == "" {
		return content
	}
	known := make(map[string]bool, len(imageKeys))
	for _, key := range imageKeys {
		known[key] = true
	}
	stripped := imagePlaceholderRe.ReplaceAllStringFunc(content, func(match string) string {
		groups := imagePlaceholderRe.FindStringSubmatch(match)
		if len(groups) == 2 && known[groups[1]] {
			return ""
		}
		return match
	})
	return strings.TrimSpace(stripped)
}

// downloadImages fetches image bytes through the bot's message-resource
// permission and validates them against the same limits as the HTTP API.
// Failed positions (1-based) are reported so the prompt can note them instead
// of failing the whole turn.
func (p *Plugin) downloadImages(ctx context.Context, messageID string, imageKeys []string) (parts []*genai.Part, failed []int) {
	totalBytes := 0
	for index, key := range imageKeys {
		position := index + 1
		if p.downloader == nil || messageID == "" {
			failed = append(failed, position)
			continue
		}
		data, err := p.downloader.DownloadImage(ctx, messageID, key)
		if err != nil {
			p.cfg.Logger.Warn("download Feishu image", "message_id", messageID, "file_key", key, "error", err)
			failed = append(failed, position)
			continue
		}
		mimeType := http.DetectContentType(data)
		switch mimeType {
		case "image/jpeg", "image/png", "image/webp", "image/gif":
		default:
			p.cfg.Logger.Warn("unsupported Feishu image type", "file_key", key, "mime", mimeType)
			failed = append(failed, position)
			continue
		}
		if len(data) > maxImageBytes || totalBytes+len(data) > maxImageTotalBytes {
			failed = append(failed, position)
			continue
		}
		totalBytes += len(data)
		displayName := fmt.Sprintf("feishu-image-%d", position)
		if p.cfg.Media != nil {
			if saved, saveErr := p.cfg.Media.Save(ctx, data, mimeType, displayName); saveErr == nil {
				parts = append(parts, &genai.Part{FileData: &genai.FileData{
					FileURI: saved.URI, MIMEType: mimeType, DisplayName: displayName,
				}})
				continue
			} else {
				p.cfg.Logger.Warn("save Feishu image to local media store; falling back to inline data", "error", saveErr)
			}
		}
		parts = append(parts, &genai.Part{InlineData: &genai.Blob{
			Data: data, MIMEType: mimeType, DisplayName: displayName,
		}})
	}
	return parts, failed
}

func validateImageParts(parts []*genai.Part, modelName string) error {
	maxDimension := 0
	if strings.EqualFold(strings.TrimSpace(modelName), "deepseek") {
		maxDimension = maxDeepSeekImageDim
	}
	for index, part := range parts {
		if part == nil || part.InlineData == nil {
			continue
		}
		blob := part.InlineData
		config, format, err := image.DecodeConfig(bytes.NewReader(blob.Data))
		if err != nil || config.Width <= 0 || config.Height <= 0 ||
			!imageFormatMatchesMIME(format, blob.MIMEType) {
			return contracts.E(contracts.ErrInvalidArgument,
				fmt.Sprintf("第 %d 张图片内容无法解析。", index+1), err)
		}
		if maxDimension > 0 && (config.Width > maxDimension || config.Height > maxDimension) {
			return contracts.E(contracts.ErrInvalidArgument,
				fmt.Sprintf("第 %d 张图片尺寸为 %d×%d，最长边不能超过 %d 像素。",
					index+1, config.Width, config.Height, maxDimension), nil)
		}
	}
	return nil
}

func imageFormatMatchesMIME(format, mimeType string) bool {
	switch strings.ToLower(format) {
	case "jpeg":
		return mimeType == "image/jpeg"
	case "png":
		return mimeType == "image/png"
	case "gif":
		return mimeType == "image/gif"
	case "webp":
		return mimeType == "image/webp"
	default:
		return false
	}
}

func appendImageFailureNote(content string, failed []int) string {
	positions := make([]string, 0, len(failed))
	for _, position := range failed {
		positions = append(positions, strconv.Itoa(position))
	}
	note := "（第 " + strings.Join(positions, "、") + " 张图片下载失败）"
	if content == "" {
		return note
	}
	return content + "\n\n" + note
}

// compactText mirrors the HTTP API's title normalization: collapse
// whitespace and truncate to maxRunes with an ellipsis.
func compactText(input string, maxRunes int) string {
	text := strings.Join(strings.Fields(strings.TrimSpace(input)), " ")
	runes := []rune(text)
	if len(runes) <= maxRunes {
		return text
	}
	if maxRunes < 2 {
		return string(runes[:maxRunes])
	}
	return fmt.Sprintf("%s…", string(runes[:maxRunes-1]))
}

func visibleRuneCount(input string) int {
	return len([]rune(strings.Join(strings.Fields(strings.TrimSpace(input)), " ")))
}

func hashedMemberID(value string) string {
	digest := sha256.Sum256([]byte(value))
	return fmt.Sprintf("member-%x", digest[:16])
}

func answerText(content *genai.Content) string {
	var result strings.Builder
	for _, part := range content.Parts {
		if part != nil && !part.Thought && part.Text != "" {
			result.WriteString(part.Text)
		}
	}
	return result.String()
}

func userFacingError(err error) string {
	switch {
	case errors.Is(err, tukaruntime.ErrSessionBusy):
		return "\n\n会话正在处理另一条消息，请稍后再试。"
	case errors.Is(err, context.DeadlineExceeded):
		return "\n\n响应超时，请稍后重试。"
	case errors.Is(err, context.Canceled):
		return "\n\n请求已取消。"
	case isMaxLLMCallsError(err):
		return "\n\n本轮已达到配置的模型调用上限，请继续发送消息以接着执行。"
	}
	var contractErr *contracts.Error
	if errors.As(err, &contractErr) {
		switch contractErr.Code {
		case contracts.ErrInvalidArgument:
			if msg := strings.TrimSpace(contractErr.Message); msg != "" {
				return "\n\n" + msg
			}
			return "\n\n模型服务未接受当前请求，请调整内容后重试。"
		case contracts.ErrUnavailable:
			return "\n\n模型上游服务暂时不可用或连接中断，请稍后重试。"
		case contracts.ErrRateLimited:
			return "\n\n模型上游请求过多，请稍后重试。"
		case contracts.ErrTimeout:
			return "\n\n模型上游响应超时，请稍后重试。"
		case contracts.ErrAuthRequired:
			return "\n\n模型服务鉴权失败，请联系管理员检查上游凭据。"
		case contracts.ErrPermissionDenied:
			return "\n\n模型服务拒绝了当前请求，请联系管理员检查上游权限。"
		case contracts.ErrOutputLimit:
			return "\n\n回答达到模型输出上限，请缩小问题范围后重试。"
		case contracts.ErrProviderProtocol:
			if contractErr.Retryable {
				return "\n\n模型上游响应流意外中断，请稍后重试。"
			}
			return "\n\n模型上游返回了无法识别的响应。"
		case contracts.ErrUnsupportedCapability:
			return "\n\n当前模型不支持这项请求能力。"
		case contracts.ErrBudgetExceeded:
			return "\n\n本次请求超出模型资源预算，请缩小问题范围后重试。"
		case contracts.ErrCancelled:
			return "\n\n请求已取消。"
		}
	}
	return "\n\n处理消息失败，请稍后重试。"
}

func isMaxLLMCallsError(err error) bool {
	if err == nil {
		return false
	}
	lower := strings.ToLower(err.Error())
	return strings.Contains(lower, "max number of llm calls exceeded") ||
		strings.Contains(lower, "max llm calls")
}

type slogAdapter struct {
	logger *slog.Logger
}

func (l slogAdapter) Debug(context.Context, ...interface{})       {}
func (l slogAdapter) Info(context.Context, ...interface{})        {}
func (l slogAdapter) Warn(_ context.Context, args ...interface{}) { l.logger.Warn(fmt.Sprint(args...)) }
func (l slogAdapter) Error(_ context.Context, args ...interface{}) {
	l.logger.Error(fmt.Sprint(args...))
}

func (p *Plugin) QuestionDelivery(ctx context.Context, r hitl.Record, text *string) error {
	o := r.Origin
	if o.Channel != "feishu" || o.Account != p.cfg.AppID || o.Chat == "" || o.Message == "" {
		return errors.New("invalid Feishu question target")
	}
	msg := &channeltypes.NormalizedMessage{UserID: o.Peer, ChatType: o.ChatType, ChatID: o.Chat, MessageID: o.Message, RawEvent: cardActionThreadContext{threadID: o.Thread}}
	scope := p.resolveScope(ctx, msg)
	if scope.userID != r.UserID || !p.allowed(scope, o.Chat) {
		return errors.New("Feishu question target no longer authorized")
	}
	if text == nil {
		return nil
	}
	return p.sendNotice(ctx, msg, *text)
}
