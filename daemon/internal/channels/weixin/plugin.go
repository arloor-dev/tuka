package weixin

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
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"sync"
	"time"
	"unicode/utf8"

	"github.com/arloor/tuka/daemon/internal/channels"
	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/localmedia"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
	"github.com/arloor/tuka/daemon/internal/telemetry"
	"github.com/arloor/tuka/daemon/internal/usermemory"
	"github.com/arloor/tuka/daemon/internal/weixinstate"
	"github.com/arloor/tuka/daemon/internal/workspace"
	"github.com/google/uuid"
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
	sessionSourceWeixin     = sessioncatalog.SourceWeixin
	sessionStateWeixinEmpty = "weixinEmpty"

	maxMessageBytes         = 64 << 10
	maxImagesPerMessage     = 4
	maxImageBytes           = 10 << 20
	maxImageTotalBytes      = 20 << 20
	maxDeepSeekImageDim     = 8192
	titleGenerationMinRunes = 8
	titleApplyWait          = 5 * time.Second

	maxOutboundTextChunks = 5
	maxChunkRunes         = 3500

	staleCooldownDuration = time.Hour
	maxConsecutiveErrors  = 3
	pollRetryDelay        = 2 * time.Second
	pollBackoffDelay      = 30 * time.Second
	typingKeepalivePeriod = 5 * time.Second

	quoteCacheLimit = 500
	seenMsgIDLimit  = 1000
)

var displayZone = time.FixedZone("Asia/Shanghai", 8*60*60)

const markdownImagePattern = `!\[([^\]\n]*)\]\((<[^>\n]+>|(?:\\[()]|\([^()\n]*\)|[^()\n])*?)\s*(?:\s+"[^"\n]*")?\)`

var markdownCodeOrImageRe = regexp.MustCompile(
	"(?ms:^[ \\t]{0,3}`{3,}[^\\n]*\\n.*?(?:^[ \\t]{0,3}`{3,}[ \\t]*$|\\z))|" +
		`(?ms:^[ \t]{0,3}~{3,}[^\n]*\n.*?(?:^[ \t]{0,3}~{3,}[ \t]*$|\z))|` +
		"`+[^`\\n]*`+|" + `\\[\\!]|` + markdownImagePattern,
)

type TitleGenerator interface {
	Generate(ctx context.Context, message string) (string, error)
}

type DefaultModelResolver interface {
	DefaultModel(ctx context.Context, userID string) (string, error)
}

type SessionCatalog interface {
	List(ctx context.Context, query sessioncatalog.Query) (sessioncatalog.Page, error)
}

type ImageFetcher interface {
	FetchImage(ctx context.Context, rawURL string) ([]byte, string, error)
}

type MemoryManager interface {
	Catalog(ctx context.Context, userID, cursor string, limit int) (usermemory.CatalogPage, error)
	Read(ctx context.Context, userID, name string, offset, limit int) (usermemory.File, error)
	Delete(ctx context.Context, userID, name, expected string) error
}

// RuntimeSnapshot keeps a turn's routing and workspace in one generation.
type RuntimeSnapshot struct {
	Models       map[string]ModelRuntime
	DefaultModel string
	WorkspaceDir string
}

type ModelRuntime struct {
	BindBudget     func(context.Context) context.Context
	Runner         *runner.Runner
	ModelSystem    string
	TitleGenerator TitleGenerator
}

// StatusSnapshot describes the live Weixin bot runtime state for Tuka Desktop.
type StatusSnapshot struct {
	State       string `json:"state"` // "unconfigured" | "connecting" | "connected" | "reconnecting" | "paused_cooldown" | "error"
	Error       string `json:"error,omitempty"`
	Bound       bool   `json:"bound"`
	AccountID   string `json:"accountId,omitempty"`
	ILinkUserID string `json:"ilinkUserId,omitempty"`
	PausedUntil string `json:"pausedUntil,omitempty"`
	BoundAt     string `json:"boundAt,omitempty"`
}

type Config struct {
	SessionRuns       *sessionrun.Controller
	LiveRuntime       func() RuntimeSnapshot
	AppName           string
	AgentName         string
	Runtimes          map[string]ModelRuntime
	DefaultModel      string
	Sessions          session.Service
	SessionCatalog    SessionCatalog
	State             *weixinstate.Store
	ModelResolver     DefaultModelResolver
	SetDefaultModel   func(context.Context, string) error
	Media             *localmedia.Store
	Images            ImageFetcher
	WorkspaceDir      string
	Memories          MemoryManager
	Questions         *hitl.Broker
	Logger            *slog.Logger
	Client            *Client
	BotAgent          string
	MaxConcurrentRuns int
	ObserveRun        tukaruntime.ChannelRunObserver
	OnStatus          func(StatusSnapshot)
	OnLoginUpdated    func(LoginState)
	OnTitleUpdated    func(sessionID, title string)
}

type activeRun struct {
	cancel     context.CancelFunc
	sessionID  string
	account    weixinstate.Account
	peerUserID string
	contextTok string
	typingTick string
}

type quoteEntry struct {
	body      string
	mediaNote string
}

// Plugin connects Tuka Desktop to personal WeChat (ClawBot) over the iLink Bot API.
type Plugin struct {
	cfg      Config
	client   *Client
	loginMgr *LoginManager
	slots    chan struct{}

	runMu            sync.Mutex
	parentCtx        context.Context
	acceptingAccount string
	runs             map[string]*activeRun
	recentLists      map[string][]string

	statusMu sync.RWMutex
	status   StatusSnapshot

	observeMu  sync.RWMutex
	observeRun tukaruntime.ChannelRunObserver

	reloadCh chan struct{}

	typingMu      sync.Mutex
	typingTickets map[string]string

	seenMu    sync.Mutex
	seenOrder []string
	seenSet   map[string]struct{}

	quoteMu    sync.Mutex
	quoteOrder []string
	quoteCache map[string]quoteEntry

	stopOnce sync.Once
	stopCh   chan struct{}
}

// New constructs a desktop Weixin channel plugin.
func New(cfg Config) (*Plugin, error) {
	cfg.AppName = strings.TrimSpace(cfg.AppName)
	cfg.DefaultModel = strings.ToLower(strings.TrimSpace(cfg.DefaultModel))
	if cfg.AppName == "" || cfg.Sessions == nil || cfg.State == nil {
		return nil, fmt.Errorf("app name, session service, and weixin state store are required")
	}
	if len(cfg.Runtimes) > 0 {
		if cfg.DefaultModel == "" {
			return nil, fmt.Errorf("default model is required")
		}
		if _, ok := cfg.Runtimes[cfg.DefaultModel]; !ok {
			return nil, fmt.Errorf("default model runtime %q is not configured", cfg.DefaultModel)
		}
	}
	if cfg.Logger == nil {
		cfg.Logger = slog.Default()
	}
	if cfg.MaxConcurrentRuns <= 0 {
		cfg.MaxConcurrentRuns = 8
	}
	client := cfg.Client
	if client == nil {
		client = NewClient(nil, cfg.BotAgent)
	}

	p := &Plugin{
		cfg:           cfg,
		client:        client,
		slots:         make(chan struct{}, cfg.MaxConcurrentRuns),
		runs:          make(map[string]*activeRun),
		recentLists:   make(map[string][]string),
		reloadCh:      make(chan struct{}, 1),
		typingTickets: make(map[string]string),
		seenSet:       make(map[string]struct{}),
		quoteCache:    make(map[string]quoteEntry),
		stopCh:        make(chan struct{}),
		status:        StatusSnapshot{State: "unconfigured"},
	}

	p.loginMgr = NewLoginManager(
		client,
		cfg.Logger,
		func(ctx context.Context) []string {
			tokens, _ := cfg.State.ListBotTokens(ctx, 10)
			return tokens
		},
		p.completeLogin,
		func(st LoginState) {
			if cfg.OnLoginUpdated != nil {
				cfg.OnLoginUpdated(st)
			}
		},
	)

	if acct, err := cfg.State.ActiveAccount(context.Background()); err == nil {
		p.status = snapshotForAccount("connecting", "", acct)
		p.acceptingAccount = acct.AccountID
	}

	if cfg.Questions != nil {
		cfg.Questions.AddHooks(hitl.Hooks{
			OnRequested: p.onQuestionRequested,
		})
	}
	return p, nil
}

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

// Status returns the current Weixin bot connection snapshot.
func (p *Plugin) Status() StatusSnapshot {
	if p == nil {
		return StatusSnapshot{State: "disabled"}
	}
	p.statusMu.RLock()
	defer p.statusMu.RUnlock()
	return p.status
}

func (p *Plugin) setStatus(next StatusSnapshot) {
	p.statusMu.Lock()
	changed := p.status != next
	p.status = next
	p.statusMu.Unlock()
	if changed && p.cfg.OnStatus != nil {
		p.cfg.OnStatus(next)
	}
}

func snapshotForAccount(state, errMsg string, acct weixinstate.Account) StatusSnapshot {
	snap := StatusSnapshot{
		State:       state,
		Error:       errMsg,
		Bound:       true,
		AccountID:   acct.AccountID,
		ILinkUserID: acct.ILinkUserID,
	}
	if !acct.BoundAt.IsZero() {
		snap.BoundAt = acct.BoundAt.UTC().Format(time.RFC3339Nano)
	}
	if !acct.PausedUntil.IsZero() && acct.PausedUntil.After(time.Now()) {
		snap.PausedUntil = acct.PausedUntil.UTC().Format(time.RFC3339Nano)
	}
	return snap
}

// StartLogin initiates a Weixin QR code login flow for the desktop user.
func (p *Plugin) StartLogin(ctx context.Context) (LoginState, error) {
	if p == nil {
		return LoginState{}, fmt.Errorf("weixin plugin is not configured")
	}
	return p.loginMgr.Start(ctx)
}

// LoginStatus returns the current QR login state.
func (p *Plugin) LoginStatus(sessionID string) (LoginState, bool) {
	if p == nil {
		return LoginState{}, false
	}
	return p.loginMgr.Status(sessionID)
}

// SubmitVerifyCode supplies the numeric code shown on the user's phone.
func (p *Plugin) SubmitVerifyCode(sessionID, code string) (LoginState, error) {
	if p == nil {
		return LoginState{}, fmt.Errorf("weixin plugin is not configured")
	}
	return p.loginMgr.SubmitVerifyCode(sessionID, code)
}

func (p *Plugin) completeLogin(ctx context.Context, res LoginResult) error {
	p.revokeAndCancelRuns()
	if res.AlreadyDone {
		acct, err := p.cfg.State.ActiveAccount(ctx)
		if err != nil {
			return fmt.Errorf("未找到本地微信凭据，请退出或重新扫码")
		}
		if !acct.PausedUntil.IsZero() {
			if err := p.cfg.State.SetPausedUntil(ctx, acct.AccountID, time.Time{}); err != nil {
				return err
			}
		}
		p.setAcceptingAccount(acct.AccountID)
	} else {
		baseURL := strings.TrimSpace(res.BaseURL)
		if baseURL == "" {
			baseURL = DefaultBaseURL
		}
		if err := p.cfg.State.SaveAccount(ctx, weixinstate.Account{
			AccountID:   res.AccountID,
			OwnerUserID: "local",
			ILinkUserID: res.ILinkUserID,
			BotToken:    res.BotToken,
			BaseURL:     baseURL,
			CDNBaseURL:  DefaultCDNBaseURL,
		}); err != nil {
			return err
		}
		p.setAcceptingAccount(res.AccountID)
	}
	p.triggerReload()
	return nil
}

// Reconnect clears any cooldown deadline and restarts the monitor loop.
func (p *Plugin) Reconnect(ctx context.Context) error {
	if p == nil {
		return fmt.Errorf("weixin plugin is not configured")
	}
	acct, err := p.cfg.State.ActiveAccount(ctx)
	if err != nil {
		if errors.Is(err, weixinstate.ErrNotFound) {
			p.setStatus(StatusSnapshot{State: "unconfigured"})
			return nil
		}
		return err
	}
	if !acct.PausedUntil.IsZero() {
		_ = p.cfg.State.SetPausedUntil(ctx, acct.AccountID, time.Time{})
	}
	p.triggerReload()
	return nil
}

// Logout disconnects the active Weixin account, notifies iLink stop, and clears credentials.
func (p *Plugin) Logout(ctx context.Context) (bool, error) {
	if p == nil {
		return false, nil
	}
	p.loginMgr.Cancel()
	p.revokeAndCancelRuns()
	acct, err := p.cfg.State.ActiveAccount(ctx)
	if err != nil {
		if errors.Is(err, weixinstate.ErrNotFound) {
			p.setStatus(StatusSnapshot{State: "unconfigured"})
			return false, nil
		}
		return false, err
	}
	notifyCtx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	_ = p.client.NotifyStop(notifyCtx, acct.BaseURL, acct.BotToken)
	cancel()

	removed, err := p.cfg.State.DeleteAccount(ctx, acct.AccountID)
	p.setStatus(StatusSnapshot{State: "unconfigured"})
	p.triggerReload()
	return removed, err
}

func (p *Plugin) triggerReload() {
	select {
	case p.reloadCh <- struct{}{}:
	default:
	}
}

// Start runs the Weixin monitor supervision loop until ctx or Stop is signaled.
func (p *Plugin) Start(ctx context.Context) error {
	if p == nil {
		return fmt.Errorf("weixin plugin is not configured")
	}
	p.runMu.Lock()
	p.parentCtx = ctx
	p.runMu.Unlock()
	for {
		select {
		case <-ctx.Done():
			return nil
		case <-p.stopCh:
			return nil
		default:
		}

		acct, err := p.cfg.State.ActiveAccount(ctx)
		if err != nil {
			if errors.Is(err, weixinstate.ErrNotFound) {
				p.setStatus(StatusSnapshot{State: "unconfigured"})
				select {
				case <-ctx.Done():
					return nil
				case <-p.stopCh:
					return nil
				case <-p.reloadCh:
					continue
				}
			}
			p.setStatus(StatusSnapshot{State: "error", Error: err.Error()})
			select {
			case <-ctx.Done():
				return nil
			case <-p.stopCh:
				return nil
			case <-p.reloadCh:
				continue
			case <-time.After(5 * time.Second):
				continue
			}
		}

		runCtx, cancelRun := context.WithCancel(ctx)
		done := make(chan struct{})
		go func() {
			defer close(done)
			p.monitorAccount(runCtx, acct)
		}()

		select {
		case <-ctx.Done():
			cancelRun()
			<-done
			p.bestEffortNotifyStop(acct)
			return nil
		case <-p.stopCh:
			cancelRun()
			<-done
			p.bestEffortNotifyStop(acct)
			return nil
		case <-p.reloadCh:
			cancelRun()
			<-done
		}
	}
}

// Stop signals Start to exit cleanly.
func (p *Plugin) Stop(_ context.Context) error {
	if p == nil {
		return nil
	}
	p.loginMgr.Cancel()
	p.revokeAndCancelRuns()
	p.stopOnce.Do(func() {
		close(p.stopCh)
	})
	return nil
}

func (p *Plugin) bestEffortNotifyStop(acct weixinstate.Account) {
	if strings.TrimSpace(acct.BotToken) == "" {
		return
	}
	ctx, cancel := context.WithTimeout(context.Background(), 4*time.Second)
	defer cancel()
	_ = p.client.NotifyStop(ctx, acct.BaseURL, acct.BotToken)
}

func (p *Plugin) monitorAccount(ctx context.Context, acct weixinstate.Account) {
	if !acct.PausedUntil.IsZero() && acct.PausedUntil.After(time.Now()) {
		p.setStatus(snapshotForAccount("paused_cooldown", "微信会话已过期（errcode -14），冷却中，请重新扫码连接", acct))
		wait := time.Until(acct.PausedUntil)
		timer := time.NewTimer(wait)
		select {
		case <-ctx.Done():
			timer.Stop()
			return
		case <-timer.C:
		}
		_ = p.cfg.State.SetPausedUntil(context.Background(), acct.AccountID, time.Time{})
		acct.PausedUntil = time.Time{}
	}

	p.setAcceptingAccount(acct.AccountID)
	defer p.clearAcceptingAccount(acct.AccountID)

	p.setStatus(snapshotForAccount("connecting", "", acct))
	startCtx, cancelStart := context.WithTimeout(ctx, 5*time.Second)
	_ = p.client.NotifyStart(startCtx, acct.BaseURL, acct.BotToken)
	cancelStart()

	syncBuf := acct.SyncBuf
	pollTimeout := defaultLongPollTimeout
	consecutiveFailures := 0
	inboundFailures := 0
	connected := false

	for ctx.Err() == nil {
		resp, err := p.client.GetUpdates(ctx, acct.BaseURL, acct.BotToken, syncBuf, pollTimeout)
		if err != nil {
			if ctx.Err() != nil {
				return
			}
			connected = false
			consecutiveFailures++
			p.cfg.Logger.Warn("weixin getUpdates error", "account_id", acct.AccountID, "attempt", consecutiveFailures, "error", err)
			p.setStatus(snapshotForAccount("reconnecting", err.Error(), acct))
			delay := pollRetryDelay
			if consecutiveFailures >= maxConsecutiveErrors {
				consecutiveFailures = 0
				delay = pollBackoffDelay
			}
			if !sleepCtx(ctx, delay) {
				return
			}
			continue
		}

		retVal := 0
		if resp.Ret != nil {
			retVal = *resp.Ret
		}
		errCode := 0
		if resp.Errcode != nil {
			errCode = *resp.Errcode
		}
		if retVal != 0 || errCode != 0 {
			connected = false
			if retVal == StaleTokenErrCode || errCode == StaleTokenErrCode {
				until := time.Now().UTC().Add(staleCooldownDuration)
				acct.PausedUntil = until
				_ = p.cfg.State.SetPausedUntil(context.Background(), acct.AccountID, until)
				p.cfg.Logger.Warn("weixin session expired (-14), pausing for 1 hour", "account_id", acct.AccountID)
				p.setStatus(snapshotForAccount("paused_cooldown", "微信登录凭据已失效（-14），已暂停 1 小时，请重新扫码连接", acct))
				if !sleepCtx(ctx, staleCooldownDuration) {
					return
				}
				_ = p.cfg.State.SetPausedUntil(context.Background(), acct.AccountID, time.Time{})
				acct.PausedUntil = time.Time{}
				p.setStatus(snapshotForAccount("reconnecting", "", acct))
				continue
			}
			consecutiveFailures++
			errMsg := fmt.Sprintf("ret=%d errcode=%d %s", retVal, errCode, strings.TrimSpace(resp.Errmsg))
			p.cfg.Logger.Warn("weixin getUpdates API error", "account_id", acct.AccountID, "error", errMsg)
			p.setStatus(snapshotForAccount("reconnecting", errMsg, acct))
			delay := pollRetryDelay
			if consecutiveFailures >= maxConsecutiveErrors {
				consecutiveFailures = 0
				delay = pollBackoffDelay
			}
			if !sleepCtx(ctx, delay) {
				return
			}
			continue
		}

		consecutiveFailures = 0
		if !connected {
			connected = true
			p.setStatus(snapshotForAccount("connected", "", acct))
		}
		if resp.LongpollingTimeoutMs > 0 {
			pollTimeout = time.Duration(resp.LongpollingTimeoutMs) * time.Millisecond
		}

		accepted := true
		for i := range resp.Msgs {
			if ctx.Err() != nil {
				return
			}
			if !p.handleInboundMessage(ctx, acct, &resp.Msgs[i], resp.GetUpdatesBuf, fmt.Sprint(i)) {
				accepted = false
				break
			}
		}
		if accepted && ctx.Err() == nil {
			if nextBuf := strings.TrimSpace(resp.GetUpdatesBuf); nextBuf != "" && nextBuf != syncBuf {
				if saveErr := p.cfg.State.UpdateSyncBuf(ctx, acct.AccountID, nextBuf); saveErr != nil {
					accepted = false
					p.cfg.Logger.Warn("save weixin sync_buf failed", "account_id", acct.AccountID, "error", saveErr)
				} else {
					syncBuf = nextBuf
				}
			}
		}
		if !accepted {
			delay := min(time.Second<<min(inboundFailures, 5), pollBackoffDelay)
			inboundFailures++
			if !sleepCtx(ctx, delay) {
				return
			}
		} else {
			inboundFailures = 0
		}
	}
}

func sleepCtx(ctx context.Context, d time.Duration) bool {
	t := time.NewTimer(d)
	defer t.Stop()
	select {
	case <-ctx.Done():
		return false
	case <-t.C:
		return true
	}
}

func (p *Plugin) handleInboundMessage(ctx context.Context, acct weixinstate.Account, msg *WeixinMessage, batch ...string) bool {
	if msg == nil || !p.isAcceptingAccount(acct.AccountID) {
		return true
	}
	if msg.MessageType != 0 && msg.MessageType != MessageTypeUser {
		return true
	}
	if strings.TrimSpace(msg.GroupID) != "" {
		p.cfg.Logger.Warn("ignored weixin group message")
		return true
	}
	from := strings.TrimSpace(msg.FromUserID)
	if from == "" {
		return true
	}
	if acct.ILinkUserID != "" && from != acct.ILinkUserID {
		p.cfg.Logger.Warn("ignored weixin message from unauthorized sender", "from_len", len(from))
		return true
	}
	msgID := weixinMessageID(msg)
	if c := p.cfg.SessionRuns; c != nil {
		if msgID == "" {
			if len(batch) == 0 || strings.TrimSpace(batch[0]) == "" {
				p.cfg.Logger.Warn("ignored unidentifiable weixin message")
				return true
			}
			msgID = fmt.Sprintf("batch:%x", sha256.Sum256([]byte(strings.Join(batch, "\x00"))))
		}
		seen, e := c.Seen(ctx, sessionrun.Key{App: p.cfg.AppName, User: acct.OwnerUserID}, "weixin", acct.AccountID, msgID)
		if e != nil || seen {
			return seen
		}
	} else if msgID != "" && p.markSeenMessage(msgID) {
		return true
	}

	contextToken := strings.TrimSpace(msg.ContextToken)
	if contextToken != "" {
		if err := p.cfg.State.SaveContextToken(ctx, acct.AccountID, from, contextToken); err != nil {
			p.cfg.Logger.Warn("persist weixin context_token failed")
			if p.cfg.SessionRuns != nil {
				return false
			}
		}
	} else if stored, ok, _ := p.cfg.State.GetContextToken(ctx, acct.AccountID, from); ok {
		contextToken = stored
	}

	text := extractTextBody(msg.ItemList)
	if strings.HasPrefix(strings.TrimSpace(text), "/") {
		if c := p.cfg.SessionRuns; c != nil {
			switch strings.ToLower(strings.Fields(text)[0]) {
			case "/help", "/menu", "/whoami", "/unbind", "/stop", "/resume", "/queue", "/new", "/sessions", "/plan", "/use", "/model", "/memory":
				first, e := c.TakeCommand(ctx, sessionrun.Key{App: p.cfg.AppName, User: acct.OwnerUserID}, "weixin", acct.AccountID, msgID)
				if e != nil || !first {
					return e == nil
				}
			}
		}
		handled, err := p.handleSlashCommand(ctx, acct, from, contextToken, text)
		if err != nil {
			p.cfg.Logger.Warn("handle weixin slash command", "error", err)
		}
		if handled {
			return true
		}
	}

	if handled, err := p.tryAnswerPendingQuestion(ctx, acct, from, contextToken, text, msgID); handled {
		if err != nil {
			p.cfg.Logger.Warn("answer pending question from weixin", "error", err)
		}
		return err == nil || p.cfg.SessionRuns == nil
	}

	prompt, images, mediaSummary, file := p.prepareInboundTurn(ctx, acct, msg, text, msgID)
	if p.cfg.SessionRuns != nil {
		if media, _ := selectInboundMediaItem(msg.ItemList); media != nil && mediaSummary == "" && !(media.VoiceItem != nil && strings.TrimSpace(media.VoiceItem.Text) != "") {
			_ = p.sendText(ctx, acct, from, contextToken, "附件读取失败，未发送本条消息。请重新发送。")
			_, err := p.cfg.SessionRuns.TakeCommand(ctx, sessionrun.Key{App: p.cfg.AppName, User: acct.OwnerUserID}, "weixin", acct.AccountID, msgID)
			return err == nil
		}
	}
	if msgID != "" {
		p.rememberMessage(msgID, text, mediaSummary)
	}
	if strings.TrimSpace(prompt) == "" && len(images) == 0 {
		_ = p.sendText(ctx, acct, from, contextToken, "暂时无法识别这条消息，请发送文本、图片或文件。")
		return true
	}
	if len(prompt) > maxMessageBytes {
		_ = p.sendText(ctx, acct, from, contextToken, "消息过长，请缩短到 64 KiB 以内后重试。")
		return true
	}

	if p.cfg.SessionRuns != nil {
		result, err := p.enqueue(ctx, acct, from, msgID, prompt, images, file)
		if err == nil {
			if notice := channels.EnqueueNotice(result); notice != "" {
				_ = p.sendText(ctx, acct, from, contextToken, notice)
			}
			return true
		}
		var notice string
		switch {
		case errors.Is(err, sessionrun.Conflict("queue_full")):
			notice = "待发队列已满，本条消息未入队。请用 /queue 查看或 /queue clear 清空本渠道待发消息后重发。"
		case errors.Is(err, sessionrun.Conflict("invalid_argument")):
			notice = "消息格式或大小不符合要求，未入队。请调整后重发。"
		case errors.Is(err, sessionrun.Conflict("session_busy")), errors.Is(err, sessionrun.Conflict("history_changed")):
			notice = "当前会话已变更或暂不可用，消息未入队。请用 /new 开启新会话后重发。"
		case errors.Is(err, errImageNotPersisted):
			notice = "图片保存失败，消息未入队。请重新发送图片。"
		default:
			return false
		}
		first, err := p.cfg.SessionRuns.TakeCommand(ctx, sessionrun.Key{App: p.cfg.AppName, User: acct.OwnerUserID}, "weixin", acct.AccountID, msgID)
		if err != nil {
			return false
		}
		if first {
			_ = p.sendText(ctx, acct, from, contextToken, notice)
		}
		return true
	}
	p.startAgentRun(ctx, acct, from, contextToken, prompt, images)
	return true
}

type inboundImage struct {
	part   *genai.Part
	width  int
	height int
}

func (p *Plugin) prepareInboundTurn(ctx context.Context, acct weixinstate.Account, msg *WeixinMessage, rawText, msgID string) (string, []inboundImage, string, sessionrun.ChannelInput) {
	var file sessionrun.ChannelInput
	var parts []string
	var images []inboundImage
	var mediaSummary string

	if quoteText := p.resolveQuotePrefix(msg.ItemList); quoteText != "" {
		parts = append(parts, quoteText)
	}

	mediaItem, isRef := selectInboundMediaItem(msg.ItemList)
	if mediaItem != nil {
		label := "附件"
		if isRef {
			label = "引用附件"
		}
		switch mediaItem.Type {
		case MessageItemTypeImage:
			img := mediaItem.ImageItem
			if img != nil && img.Media != nil {
				data, err := p.client.DownloadMedia(ctx, acct.CDNBaseURL, img.Media, img.AESKey, maxImageBytes)
				if err != nil {
					p.cfg.Logger.Warn("download weixin image failed", "error", err)
					parts = append(parts, fmt.Sprintf("（%s图片下载失败）", label))
				} else if built, ok := p.buildImagePart(ctx, data); ok {
					images = append(images, built)
					mediaSummary = "[图片]"
				} else {
					parts = append(parts, fmt.Sprintf("（%s图片格式不受支持或超过大小限制）", label))
				}
			}
		case MessageItemTypeFile:
			fi := mediaItem.FileItem
			if fi != nil && fi.Media != nil {
				data, err := p.client.DownloadMedia(ctx, acct.CDNBaseURL, fi.Media, "", maxCDNDownloadBytes)
				if err != nil {
					p.cfg.Logger.Warn("download weixin file failed", "error", err)
					parts = append(parts, fmt.Sprintf("（%s文件 %s 下载失败）", label, fi.FileName))
				} else if savedPath, saveErr := p.saveInboundWorkspaceFile(ctx, acct, msgID, fi.FileName, data); saveErr == nil {
					file.WorkspaceFile = savedPath
					file.FileDigest = fmt.Sprintf("%x", sha256.Sum256(data))
					name := strings.TrimSpace(fi.FileName)
					if name == "" {
						name = filepath.Base(savedPath)
					}
					mediaSummary = "[文件: " + name + "]"
					parts = append(parts, fmt.Sprintf("用户发送了%s「%s」，已保存至工作区 `%s`，如有需要请用文件工具查看。", label, name, savedPath))
				}
			}
		case MessageItemTypeVideo:
			vi := mediaItem.VideoItem
			if vi != nil && vi.Media != nil {
				data, err := p.client.DownloadMedia(ctx, acct.CDNBaseURL, vi.Media, "", maxCDNDownloadBytes)
				if err != nil {
					p.cfg.Logger.Warn("download weixin video failed", "error", err)
					parts = append(parts, fmt.Sprintf("（%s视频下载失败）", label))
				} else if savedPath, saveErr := p.saveInboundWorkspaceFile(ctx, acct, msgID, "weixin-video.mp4", data); saveErr == nil {
					file.WorkspaceFile = savedPath
					file.FileDigest = fmt.Sprintf("%x", sha256.Sum256(data))
					mediaSummary = "[视频]"
					parts = append(parts, fmt.Sprintf("用户发送了%s视频文件，已保存至 `%s`。", label, savedPath))
				}
			}
		case MessageItemTypeVoice:
			vo := mediaItem.VoiceItem
			if vo != nil && vo.Media != nil && strings.TrimSpace(vo.Text) == "" {
				data, err := p.client.DownloadMedia(ctx, acct.CDNBaseURL, vo.Media, "", maxCDNDownloadBytes)
				if err == nil {
					if savedPath, saveErr := p.saveInboundWorkspaceFile(ctx, acct, msgID, "weixin-voice.silk", data); saveErr == nil {
						file.WorkspaceFile = savedPath
						file.FileDigest = fmt.Sprintf("%x", sha256.Sum256(data))
						mediaSummary = "[语音]"
						parts = append(parts, fmt.Sprintf("用户发送了一段语音（未附带转写文本），原始文件已保存至 `%s`。", savedPath))
					}
				}
			}
		}
	}

	if trimmed := strings.TrimSpace(rawText); trimmed != "" {
		parts = append(parts, trimmed)
	}
	return strings.TrimSpace(strings.Join(parts, "\n\n")), images, mediaSummary, file
}

func (p *Plugin) buildImagePart(ctx context.Context, data []byte) (inboundImage, bool) {
	mimeType := http.DetectContentType(data)
	switch mimeType {
	case "image/jpeg", "image/png", "image/webp", "image/gif":
	default:
		return inboundImage{}, false
	}
	if len(data) > maxImageBytes {
		return inboundImage{}, false
	}
	cfg, format, err := image.DecodeConfig(bytes.NewReader(data))
	if err != nil || cfg.Width <= 0 || cfg.Height <= 0 || !imageFormatMatchesMIME(format, mimeType) {
		return inboundImage{}, false
	}
	if p.cfg.Media != nil {
		if saved, err := p.cfg.Media.Save(ctx, data, mimeType, "weixin-image"); err == nil {
			return inboundImage{
				part: &genai.Part{FileData: &genai.FileData{
					FileURI: saved.URI, MIMEType: mimeType, DisplayName: "weixin-image",
				}},
				width:  cfg.Width,
				height: cfg.Height,
			}, true
		}
	}
	return inboundImage{
		part: &genai.Part{InlineData: &genai.Blob{
			Data: data, MIMEType: mimeType, DisplayName: "weixin-image",
		}},
		width:  cfg.Width,
		height: cfg.Height,
	}, true
}

func (p *Plugin) saveInboundWorkspaceFile(ctx context.Context, acct weixinstate.Account, msgID, filename string, data []byte) (string, error) {
	root := p.cfg.WorkspaceDir
	if p.cfg.LiveRuntime != nil {
		root = p.cfg.LiveRuntime().WorkspaceDir
		current, err := p.currentSession(ctx, acct)
		if err != nil {
			return "", err
		}
		if current != nil {
			if roots := workspace.SessionRoots(current.State(), root); len(roots) > 0 {
				root = roots[0]
			}
		}
	}
	if strings.TrimSpace(root) == "" {
		return "", fmt.Errorf("workspace directory unavailable")
	}
	fs, err := os.OpenRoot(root)
	if err != nil {
		return "", err
	}
	defer fs.Close()
	dir := filepath.Join("media", "weixin-inbound")
	if err := fs.MkdirAll(dir, 0755); err != nil {
		return "", err
	}
	base := filepath.Base(strings.TrimSpace(filename))
	if base == "" || base == "." || base == "/" {
		base = "attachment.bin"
	}
	base = strings.Map(func(r rune) rune {
		if r == '/' || r == '\\' || r == '\x00' {
			return '_'
		}
		return r
	}, base)
	if msgID == "" {
		msgID = uuid.NewString()
	}
	key := sha256.Sum256([]byte(acct.AccountID + "\x00" + msgID))
	target := filepath.Join(dir, fmt.Sprintf("%x-%s", key[:16], base))
	tmp := filepath.Join(dir, uuid.NewString()+".tmp")
	f, err := fs.OpenFile(tmp, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0600)
	if err != nil {
		return "", err
	}
	defer fs.Remove(tmp)
	_, err = f.Write(data)
	if err == nil {
		err = f.Sync()
	}
	closeErr := f.Close()
	if err != nil {
		return "", err
	}
	if closeErr != nil {
		return "", closeErr
	}
	if err = fs.Link(tmp, target); err != nil {
		if !os.IsExist(err) {
			return "", err
		}
		old, e := fs.ReadFile(target)
		if e != nil || !bytes.Equal(old, data) {
			return "", fmt.Errorf("inbound file changed")
		}
	}
	return filepath.ToSlash(target), nil
}

func (p *Plugin) startAgentRun(ctx context.Context, acct weixinstate.Account, peerUserID, contextToken, prompt string, images []inboundImage) {
	parentCtx := p.runParentCtx()
	runCtx, cancel := context.WithCancel(parentCtx)
	run := &activeRun{
		cancel:     cancel,
		account:    acct,
		peerUserID: peerUserID,
		contextTok: contextToken,
	}
	started, busy := p.tryStartRun(acct.OwnerUserID, acct.AccountID, run)
	if !started {
		cancel()
		if busy {
			_ = p.sendText(ctx, acct, peerUserID, contextToken, "当前正在生成回复，发送 /stop 可中止。")
		}
		return
	}
	if p.slots != nil {
		select {
		case p.slots <- struct{}{}:
		default:
			p.finishRun(acct.OwnerUserID, run)
			cancel()
			_ = p.sendText(ctx, acct, peerUserID, contextToken, "当前请求较多，请稍后再试。")
			return
		}
	}
	go p.executeAgentTurn(runCtx, acct, peerUserID, contextToken, prompt, images, run)
}

func (p *Plugin) executeAgentTurn(ctx context.Context, acct weixinstate.Account, peerUserID, contextToken, prompt string, images []inboundImage, run *activeRun) {
	defer run.cancel()
	defer p.finishRun(acct.OwnerUserID, run)
	if p.slots != nil {
		defer func() { <-p.slots }()
	}
	if ctx.Err() != nil {
		return
	}

	stopTyping := p.startTypingKeepalive(ctx, acct, peerUserID, contextToken, run)
	defer stopTyping()

	answer, err := p.runAgent(ctx, acct, prompt, images, run)
	if errors.Is(err, errQuestionPaused) {
		return
	}
	if ctx.Err() != nil || !p.isAccountActive(context.Background(), acct.AccountID) {
		return
	}
	sendCtx, sendCancel := context.WithTimeout(ctx, 45*time.Second)
	defer sendCancel()

	if err != nil {
		p.cfg.Logger.Error("run agent for weixin message", "error", err)
		if errText := strings.TrimSpace(userFacingError(err)); errText != "" {
			_ = p.sendText(sendCtx, acct, peerUserID, contextToken, errText)
		}
		return
	}
	if strings.TrimSpace(answer) == "" {
		answer = "Agent 已完成处理，但没有生成文本回复。"
	}
	if sendErr := p.deliverMarkdownAndImages(sendCtx, acct, peerUserID, contextToken, answer, ""); sendErr != nil {
		p.cfg.Logger.Error("send weixin reply", "error", sendErr)
	}
}

func (p *Plugin) runAgent(ctx context.Context, acct weixinstate.Account, prompt string, images []inboundImage, run *activeRun) (string, error) {
	live := p.runtime()
	if len(live.Models) == 0 {
		return "", contracts.E(contracts.ErrInvalidArgument, "尚未配置模型 API Key，请先在 Tuka 桌面端设置中配置模型后再对话。", nil)
	}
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
		current, err = p.currentSession(ctx, acct)
	}
	if err != nil {
		return "", fmt.Errorf("resolve current weixin session: %w", err)
	}
	turn, err := tukaruntime.BeginChannelRun(hitl.WithMode(ctx, hitl.ModeInteractive), p.cfg.Sessions, p.cfg.AppName, acct.OwnerUserID, current)
	if isQueued && errors.Is(err, tukaruntime.ErrSessionBusy) {
		return "", sessionrun.Conflict("session_busy")
	}
	if err != nil {
		return "", err
	}
	defer turn.Close()
	ctx, current = turn.Context, turn.Current
	sessionID := turn.SessionID
	isNew := current == nil || sessioncatalog.IsEmptyChannel(current)
	modelName := sessionModel(current)
	if !isQueued {
		p.setRunSession(acct.OwnerUserID, sessionID)

		if err := p.selectSession(ctx, acct, sessionID); err != nil {
			return "", fmt.Errorf("persist weixin session selection: %w", err)
		}
	}
	if modelName == "" {
		modelName = live.DefaultModel
		if p.cfg.LiveRuntime == nil {
			modelName = p.defaultModelForUser(ctx, acct.OwnerUserID)
		}
	}
	rt, err := live.modelRuntime(modelName)
	if err != nil {
		if isQueued {
			return "", sessionrun.Conflict("model_unavailable")
		}
		return "", err
	}
	if err := validateInboundImages(images, modelName); err != nil {
		return "", err
	}
	imageParts := make([]*genai.Part, 0, len(images))
	for _, img := range images {
		if img.part != nil {
			imageParts = append(imageParts, img.part)
		}
	}

	var options []runner.RunOption
	var initialTitle string
	prepersisted := false
	if isNew {
		state := p.newSessionState(ctx, prompt, modelName)
		if live.WorkspaceDir != "" {
			state[workspace.RootsKey] = []string{live.WorkspaceDir}
		}
		sessioncatalog.InitChannelTurn(state, current)
		initialTitle, _ = state["title"].(string)
		if current == nil {
			if _, createErr := p.cfg.Sessions.Create(ctx, &session.CreateRequest{
				AppName: p.cfg.AppName, UserID: acct.OwnerUserID, SessionID: sessionID, State: state,
			}); createErr != nil {
				return "", fmt.Errorf("create weixin session: %w", createErr)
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
				return "", fmt.Errorf("initialize weixin session state: %w", appendErr)
			}
			prepersisted = true
		}
		if !prepersisted {
			options = append(options, runner.WithStateDelta(state))
		}
	}

	var titleDone <-chan struct{}
	if isNew && prepersisted && rt.TitleGenerator != nil && visibleRuneCount(prompt) >= titleGenerationMinRunes {
		titleDone = p.startAsyncTitleRewrite(ctx, acct.OwnerUserID, sessionID, initialTitle, rt.TitleGenerator, prompt)
	}

	turn.Context = hitl.WithOrigin(turn.Context, hitl.Origin{Channel: "weixin", Provider: modelName, Account: acct.AccountID, Peer: run.peerUserID})
	if blocked, err := p.cfg.Questions.Blocked(ctx, acct.OwnerUserID, sessionID); err != nil || blocked {
		return "", errors.New("请先处理当前提问")
	}
	answer, runErr := p.executeRunner(turn, rt, modelName, acct.OwnerUserID, prompt, imageParts, options...)
	if runErr == nil {
		p.waitForAsyncTitle(titleDone, titleApplyWait)
	}
	return answer, runErr
}

func (p *Plugin) executeRunner(turn *tukaruntime.ChannelRun, rt ModelRuntime, modelName, userID, prompt string, imageParts []*genai.Part, options ...runner.RunOption) (answer string, runErr error) {
	sessionID := turn.SessionID
	ctx := turn.Context
	var appendLive func(*session.Event)
	if observer := p.runObserver(); observer != nil {
		var finish func(error)
		appendLive, finish = observer(userID, sessionSourceWeixin, turn)
		defer func() {
			if errors.Is(runErr, errQuestionPaused) {
				finish(nil)
			} else {
				finish(runErr)
			}
		}()
	} else {
		defer turn.Close()
	}
	modelSystem := strings.TrimSpace(rt.ModelSystem)
	if modelSystem == "" {
		modelSystem = modelName
	}
	runInfo := telemetry.RunInfo{
		AppName: p.cfg.AppName, AgentName: p.cfg.AgentName,
		UserID: userID, SessionID: sessionID, System: modelSystem,
	}
	ctx, runSpans := telemetry.StartRunSpans(telemetry.ContextWithRunInfo(ctx, runInfo), runInfo, prompt)
	var runTokens int64
	var finalAnswer string
	defer func() { runSpans.End(runTokens, finalAnswer, runErr) }()

	input := genai.NewContentFromText(prompt, genai.RoleUser)
	input.Parts = append(input.Parts, imageParts...)
	runOptions := append([]runner.RunOption{runner.WithYieldUserMessage()}, options...)
	if rt.BindBudget != nil {
		ctx = rt.BindBudget(ctx)
	}

	events := rt.Runner.Run(ctx, userID, sessionID, input, agent.RunConfig{
		StreamingMode: agent.StreamingModeSSE,
	}, runOptions...)

	var parked bool
	var lastNonEmptyText string
	for event, err := range events {
		if err != nil {
			return "", err
		}
		if event == nil {
			continue
		}
		if pending, err := p.cfg.Questions.Park(ctx, userID, sessionID, event); err != nil {
			return "", err
		} else if pending {
			parked = true
		}
		if appendLive != nil {
			appendLive(event)
		}
		if event.UsageMetadata != nil {
			runTokens += int64(event.UsageMetadata.TotalTokenCount)
		}
		if event.Partial || continuation.Pending(event) || event.Content == nil || event.Content.Role != genai.RoleModel {
			continue
		}
		if text := strings.TrimSpace(answerText(event.Content)); text != "" {
			lastNonEmptyText = text
			if continuation.IsFinalResponse(event) {
				finalAnswer = text
			}
		}
	}
	if parked {
		return "", errQuestionPaused
	}
	if finalAnswer == "" {
		finalAnswer = lastNonEmptyText
	}
	return finalAnswer, nil
}

// PushScheduled delivers a finished scheduled task summary to the bound Weixin user
// if an account and context_token are available. Missing context_token is ignored
// gracefully so scheduled tasks never fail just because WeChat hasn't chatted yet.
func (p *Plugin) PushScheduled(ctx context.Context, ownerUserID, taskName, answer string) error {
	if p == nil {
		return nil
	}
	acct, err := p.cfg.State.AccountByOwner(ctx, ownerUserID)
	if err != nil {
		if errors.Is(err, weixinstate.ErrNotFound) {
			return nil
		}
		return err
	}
	if !acct.PausedUntil.IsZero() && acct.PausedUntil.After(time.Now()) {
		return fmt.Errorf("weixin account is in -14 cooldown")
	}
	contextToken, ok, err := p.cfg.State.GetContextToken(ctx, acct.AccountID, acct.ILinkUserID)
	if err != nil || !ok {
		return nil
	}
	body := fmt.Sprintf("【定时任务 · %s】\n\n%s", strings.TrimSpace(taskName), strings.TrimSpace(answer))
	const footer = "\n\n本条定时任务推送不支持直接续聊。请发送 /sessions，再用 /use 序号 手动切换到对应的定时任务会话。"
	return p.deliverMarkdownAndImages(ctx, acct, acct.ILinkUserID, contextToken, body, footer)
}

type weixinOutboundItem struct {
	text  string
	image string
}

type weixinMarkdownSegment struct {
	text  string
	image string
}

// splitMarkdownByImages splits markdown into ordered text/image segments while
// preserving image positions. Image tags inside code spans/fences are ignored,
// and duplicate image sources are kept only at their first occurrence.
func splitMarkdownByImages(markdown string) []weixinMarkdownSegment {
	var segments []weixinMarkdownSegment
	appendText := func(text string) {
		if text == "" {
			return
		}
		if n := len(segments); n > 0 && segments[n-1].image == "" {
			segments[n-1].text += text
			return
		}
		segments = append(segments, weixinMarkdownSegment{text: text})
	}
	seen := make(map[string]struct{})
	cursor := 0
	for _, match := range markdownCodeOrImageRe.FindAllStringSubmatchIndex(markdown, -1) {
		if len(match) < 6 || match[0] < 0 || match[1] > len(markdown) {
			continue
		}
		if !strings.HasPrefix(markdown[match[0]:match[1]], "![") {
			continue
		}
		src := strings.TrimSpace(markdown[match[4]:match[5]])
		if strings.HasPrefix(src, "<") && strings.HasSuffix(src, ">") && len(src) >= 2 {
			src = strings.TrimSpace(src[1 : len(src)-1])
		}
		src = strings.ReplaceAll(src, `\(`, "(")
		src = strings.ReplaceAll(src, `\)`, ")")
		if src == "" {
			continue
		}
		if match[0] > cursor {
			appendText(markdown[cursor:match[0]])
		}
		if _, ok := seen[src]; !ok {
			seen[src] = struct{}{}
			segments = append(segments, weixinMarkdownSegment{image: src})
		}
		cursor = match[1]
	}
	if cursor < len(markdown) {
		appendText(markdown[cursor:])
	}
	return segments
}

func (p *Plugin) deliverMarkdownAndImages(ctx context.Context, acct weixinstate.Account, peerUserID, contextToken, rawMarkdown, footer string) error {
	segments := splitMarkdownByImages(rawMarkdown)
	limit := maxChunkRunes - utf8.RuneCountInString(footer)
	if limit < 1 {
		limit = 1
	}
	// Drop unsendable images first, then coalesce adjacent text segments so
	// skipped images don't split text into extra chunks.
	filteredSegments := make([]weixinMarkdownSegment, 0, len(segments))
	imagesPlanned := 0
	for _, seg := range segments {
		if seg.image != "" {
			if p.cfg.Images == nil || imagesPlanned >= maxImagesPerMessage {
				continue
			}
			imagesPlanned++
		}
		if n := len(filteredSegments); n > 0 && seg.image == "" && filteredSegments[n-1].image == "" {
			filteredSegments[n-1].text += seg.text
			continue
		}
		filteredSegments = append(filteredSegments, seg)
	}

	var items []weixinOutboundItem
	textChunksUsed := 0
	truncated := false
	for _, seg := range filteredSegments {
		if truncated {
			break
		}
		if seg.image != "" {
			items = append(items, weixinOutboundItem{image: seg.image})
			continue
		}
		filtered := strings.TrimSpace(FilterMarkdown(seg.text))
		if filtered == "" {
			continue
		}
		chunks := SplitMessageText(filtered, limit)
		if len(chunks) == 0 {
			continue
		}
		remaining := maxOutboundTextChunks - textChunksUsed
		if remaining <= 0 {
			truncated = true
			break
		}
		if len(chunks) > remaining {
			chunks = chunks[:remaining]
			truncated = true
		}
		textChunksUsed += len(chunks)
		for _, chunk := range chunks {
			items = append(items, weixinOutboundItem{text: chunk})
		}
	}
	if truncated {
		const truncationNotice = "\n\n…（回复过长已截断，完整内容请在 Tuka 桌面端查看）"
		keep := limit - utf8.RuneCountInString(truncationNotice)
		if keep < 0 {
			keep = 0
		}
		for i := len(items) - 1; i >= 0; i-- {
			if items[i].text == "" {
				continue
			}
			runes := []rune(items[i].text)
			if len(runes) > keep {
				runes = runes[:keep]
			}
			items[i].text = strings.TrimSpace(string(runes)) + truncationNotice
			break
		}
	}
	if footer != "" {
		for i := len(items) - 1; i >= 0; i-- {
			if items[i].text != "" {
				items[i].text += footer
				break
			}
		}
	}

	sentText := 0
	sentImages := 0
	failedImages := 0
	a, tracked := sessionrun.Current(ctx)
	record := func(part int, receipt string) error {
		if tracked && p.cfg.SessionRuns != nil {
			return p.cfg.SessionRuns.Delivery(ctx, a, "weixin", part, receipt)
		}
		return nil
	}
	for part, item := range items {
		if item.text != "" {
			if err := record(part, ""); err != nil {
				return err
			}
			if err := p.sendText(ctx, acct, peerUserID, contextToken, item.text); err != nil {
				return err
			}
			if err := record(part, "sent"); err != nil {
				return err
			}
			sentText++
			continue
		}
		data, _, err := p.cfg.Images.FetchImage(ctx, item.image)
		if err != nil || len(data) == 0 {
			p.cfg.Logger.Warn("fetch outbound weixin image failed", "source", item.image, "error", err)
			failedImages++
			continue
		}
		uploaded, upErr := p.client.UploadMedia(ctx, acct.BaseURL, acct.CDNBaseURL, acct.BotToken, peerUserID, UploadMediaTypeImage, data)
		if upErr != nil {
			p.cfg.Logger.Warn("upload outbound weixin image failed", "source", item.image, "error", upErr)
			failedImages++
			continue
		}
		if err := record(part, ""); err != nil {
			return err
		}
		if sendErr := p.sendImageItem(ctx, acct, peerUserID, contextToken, uploaded); sendErr != nil {
			p.cfg.Logger.Warn("send outbound weixin image failed", "source", item.image, "error", sendErr)
			failedImages++
			continue
		}
		if err := record(part, "sent"); err != nil {
			return err
		}
		sentImages++
	}
	if tracked && failedImages > 0 {
		return sessionrun.Conflict("delivery_unknown")
	}
	if sentText == 0 && sentImages == 0 && failedImages > 0 {
		return p.sendText(ctx, acct, peerUserID, contextToken, "图片发送失败，请在 Tuka 桌面端查看完整回复。")
	}
	return nil
}

func (p *Plugin) sendText(ctx context.Context, acct weixinstate.Account, peerUserID, contextToken, text string) error {
	text = strings.TrimSpace(text)
	if text == "" {
		return nil
	}
	_, err := p.client.SendMessage(ctx, acct.BaseURL, acct.BotToken, WeixinMessage{
		FromUserID:   "",
		ToUserID:     peerUserID,
		ClientID:     "tuka-wx-" + uuid.NewString(),
		MessageType:  MessageTypeBot,
		MessageState: MessageStateFinish,
		ContextToken: contextToken,
		ItemList: []MessageItem{{
			Type:     MessageItemTypeText,
			TextItem: &TextItem{Text: text},
		}},
	})
	return err
}

func (p *Plugin) sendImageItem(ctx context.Context, acct weixinstate.Account, peerUserID, contextToken string, uploaded UploadedMedia) error {
	_, err := p.client.SendMessage(ctx, acct.BaseURL, acct.BotToken, WeixinMessage{
		FromUserID:   "",
		ToUserID:     peerUserID,
		ClientID:     "tuka-wx-" + uuid.NewString(),
		MessageType:  MessageTypeBot,
		MessageState: MessageStateFinish,
		ContextToken: contextToken,
		ItemList: []MessageItem{{
			Type: MessageItemTypeImage,
			ImageItem: &ImageItem{
				Media: &CDNMedia{
					EncryptQueryParam: uploaded.DownloadParam,
					AESKey:            uploaded.AESKeyBase64,
					EncryptType:       1,
				},
				MidSize: uploaded.CipherSize,
			},
		}},
	})
	return err
}

func (p *Plugin) startTypingKeepalive(ctx context.Context, acct weixinstate.Account, peerUserID, contextToken string, run *activeRun) func() {
	ticket := p.resolveTypingTicket(ctx, acct, peerUserID, contextToken)
	if ticket == "" {
		return func() {}
	}
	run.typingTick = ticket
	_ = p.client.SendTyping(ctx, acct.BaseURL, acct.BotToken, SendTypingReq{
		ILinkUserID:  peerUserID,
		TypingTicket: ticket,
		Status:       TypingStatusTyping,
	})
	keepCtx, cancelKeep := context.WithCancel(ctx)
	done := make(chan struct{})
	go func() {
		defer close(done)
		ticker := time.NewTicker(typingKeepalivePeriod)
		defer ticker.Stop()
		for {
			select {
			case <-keepCtx.Done():
				return
			case <-ticker.C:
				_ = p.client.SendTyping(keepCtx, acct.BaseURL, acct.BotToken, SendTypingReq{
					ILinkUserID:  peerUserID,
					TypingTicket: ticket,
					Status:       TypingStatusTyping,
				})
			}
		}
	}()
	return func() {
		cancelKeep()
		<-done
		stopCtx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
		defer cancel()
		_ = p.client.SendTyping(stopCtx, acct.BaseURL, acct.BotToken, SendTypingReq{
			ILinkUserID:  peerUserID,
			TypingTicket: ticket,
			Status:       TypingStatusCancel,
		})
	}
}

func (p *Plugin) resolveTypingTicket(ctx context.Context, acct weixinstate.Account, peerUserID, contextToken string) string {
	key := acct.AccountID + ":" + peerUserID
	p.typingMu.Lock()
	cached := p.typingTickets[key]
	p.typingMu.Unlock()
	if cached != "" {
		return cached
	}
	cfgCtx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	resp, err := p.client.GetConfig(cfgCtx, acct.BaseURL, acct.BotToken, peerUserID, contextToken)
	if err != nil || strings.TrimSpace(resp.TypingTicket) == "" {
		return ""
	}
	ticket := strings.TrimSpace(resp.TypingTicket)
	p.typingMu.Lock()
	p.typingTickets[key] = ticket
	p.typingMu.Unlock()
	return ticket
}

func (p *Plugin) onQuestionRequested(q hitl.PendingQuestion) {
	if p.cfg.Questions != nil && p.cfg.Questions.Store != nil {
		r, err := p.cfg.Questions.Store.Lookup(context.Background(), q.UserID, q.SessionID, q.RequestID)
		if err == nil {
			if r.Origin.Channel == "weixin" {
				notice := formatWeixinQuestionNotice(q)
				go func() {
					ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
					defer cancel()
					if err := p.QuestionDelivery(ctx, r, &notice); err != nil {
						p.cfg.Logger.Warn("deliver Weixin question", "session", q.SessionID)
					}
				}()
			}
			return
		}
	}
	p.runMu.Lock()
	key := q.UserID
	if p.cfg.SessionRuns != nil {
		key = q.SessionID
	}
	run := p.runs[key]
	if run == nil || run.sessionID != q.SessionID || run.account.OwnerUserID != q.UserID {
		p.runMu.Unlock()
		return
	}
	acct := run.account
	peer := run.peerUserID
	tok := run.contextTok
	p.runMu.Unlock()

	notice := formatWeixinQuestionNotice(q)
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		if err := p.sendText(ctx, acct, peer, tok, notice); err != nil {
			p.cfg.Logger.Warn("notify weixin pending question", "session_id", q.SessionID, "error", err)
		}
	}()
}

func (p *Plugin) tryAnswerPendingQuestion(ctx context.Context, acct weixinstate.Account, peerUserID, contextToken, content, msgID string) (bool, error) {
	if p.cfg.Questions == nil || strings.TrimSpace(content) == "" {
		return false, nil
	}
	if st := p.cfg.Questions.Store; st != nil && msgID != "" {
		seen, err := st.SeenMessage(ctx, "weixin:"+acct.AccountID, msgID)
		if seen || err != nil {
			return true, err
		}
	}
	var sessionID string
	if p.cfg.SessionRuns == nil {
		sessionID = p.activeSessionIDForUser(acct.OwnerUserID)
	}
	if sessionID == "" {
		if current, err := p.currentSession(ctx, acct); err == nil && current != nil {
			sessionID = current.ID()
		}
	}
	if sessionID == "" || p.cfg.Questions.PendingForSession(acct.OwnerUserID, sessionID) == nil {
		return false, nil
	}
	_, res, err := p.cfg.Questions.AnswerMessage(ctx, acct.OwnerUserID, sessionID, content, "weixin:"+acct.AccountID, msgID, hitl.Origin{Channel: "weixin", Account: acct.AccountID, Peer: peerUserID})
	if err != nil {
		if errors.Is(err, hitl.ErrNotFound) {
			return false, nil
		}
		return true, p.sendText(ctx, acct, peerUserID, contextToken, "回复未能匹配当前提问，请直接回复选项编号或文本内容。")
	}
	if res.Status == hitl.StatusDismissed {
		return true, p.sendText(ctx, acct, peerUserID, contextToken, "已跳过该提问，Agent 将继续执行…")
	}
	return true, p.sendText(ctx, acct, peerUserID, contextToken, "已收到你的回复，Agent 正在继续执行…")
}

func formatWeixinQuestionNotice(q hitl.PendingQuestion) string {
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

func (p *Plugin) scopeKey(acct weixinstate.Account) string {
	return "dm:" + acct.ILinkUserID
}

func (p *Plugin) currentSession(ctx context.Context, acct weixinstate.Account) (session.Session, error) {
	sel := p.cfg.State.SelectionStore()
	if sessionID, ok, err := sel.Get(ctx, p.scopeKey(acct), acct.OwnerUserID); err != nil {
		return nil, err
	} else if ok {
		stored, getErr := p.cfg.Sessions.Get(ctx, &session.GetRequest{
			AppName: p.cfg.AppName, UserID: acct.OwnerUserID, SessionID: sessionID, NumRecentEvents: 1,
		})
		if getErr == nil && sessioncatalog.ReducedToolSource(stored.Session) != "" {
			return stored.Session, nil
		}
		if getErr != nil && !errors.Is(getErr, session.ErrNotFound) {
			return nil, getErr
		}
		if err := sel.Clear(ctx, p.scopeKey(acct), acct.OwnerUserID); err != nil {
			return nil, err
		}
	}
	if p.cfg.SessionCatalog != nil {
		page, err := p.cfg.SessionCatalog.List(ctx, sessioncatalog.Query{
			AppName:            p.cfg.AppName,
			UserID:             acct.OwnerUserID,
			Source:             sessionSourceWeixin,
			Limit:              1,
			IncludeEmptyFeishu: true,
		})
		if err != nil {
			return nil, err
		}
		if len(page.Items) > 0 {
			stored, getErr := p.cfg.Sessions.Get(ctx, &session.GetRequest{
				AppName: p.cfg.AppName, UserID: acct.OwnerUserID, SessionID: page.Items[0].ID, NumRecentEvents: 1,
			})
			if getErr == nil && sessioncatalog.ReducedToolSource(stored.Session) == sessionSourceWeixin {
				return stored.Session, p.selectSession(ctx, acct, stored.Session.ID())
			}
		}
	}
	return nil, nil
}

func (p *Plugin) selectSession(ctx context.Context, acct weixinstate.Account, sessionID string) error {
	return p.cfg.State.SelectionStore().Set(ctx, p.scopeKey(acct), acct.OwnerUserID, sessionID)
}

func (p *Plugin) newSessionState(ctx context.Context, content, modelName string) map[string]any {
	title := compactText(content, 28)
	if title == "" {
		title = "微信对话"
	}
	state := map[string]any{
		"title":     title,
		"source":    sessionSourceWeixin,
		"createdAt": platform.Now(ctx).UTC().Format(time.RFC3339Nano),
	}
	if model := strings.ToLower(strings.TrimSpace(modelName)); model != "" {
		state["modelProvider"] = model
	}
	return state
}

func (p *Plugin) defaultModelForUser(ctx context.Context, userID string) string {
	if p.cfg.LiveRuntime != nil {
		return p.cfg.LiveRuntime().DefaultModel
	}
	fallback := strings.ToLower(strings.TrimSpace(p.cfg.DefaultModel))
	if p.cfg.ModelResolver == nil {
		return fallback
	}
	name, err := p.cfg.ModelResolver.DefaultModel(ctx, userID)
	if err != nil {
		return fallback
	}
	name = strings.ToLower(strings.TrimSpace(name))
	if _, ok := p.runtime().Models[name]; !ok {
		return fallback
	}
	return name
}

func (p *Plugin) runtime() RuntimeSnapshot {
	if p.cfg.LiveRuntime != nil {
		return p.cfg.LiveRuntime()
	}
	return RuntimeSnapshot{Models: p.cfg.Runtimes, DefaultModel: p.cfg.DefaultModel}
}

func (live RuntimeSnapshot) modelRuntime(modelName string) (ModelRuntime, error) {
	modelName = strings.ToLower(strings.TrimSpace(modelName))
	rt, ok := live.Models[modelName]
	if !ok || rt.Runner == nil {
		return ModelRuntime{}, fmt.Errorf("weixin conversation model %q is not configured", modelName)
	}
	return rt, nil
}

func (p *Plugin) startAsyncTitleRewrite(ctx context.Context, userID, sessionID, initialTitle string, generator TitleGenerator, message string) <-chan struct{} {
	done := make(chan struct{})
	baseCtx := context.WithoutCancel(ctx)
	go func() {
		defer close(done)
		title, err := generator.Generate(baseCtx, message)
		if err != nil {
			return
		}
		title = strings.TrimSpace(title)
		if title == "" {
			return
		}
		persistCtx, cancel := context.WithTimeout(baseCtx, 10*time.Second)
		defer cancel()
		persisted, err := tukaruntime.UpdateGeneratedTitle(persistCtx, p.cfg.Sessions, p.cfg.AppName, userID, sessionID, initialTitle, title)
		if err == nil && persisted && p.cfg.OnTitleUpdated != nil {
			p.cfg.OnTitleUpdated(sessionID, title)
		}
	}()
	return done
}

func (p *Plugin) waitForAsyncTitle(done <-chan struct{}, wait time.Duration) {
	if done == nil || wait <= 0 {
		return
	}
	timer := time.NewTimer(wait)
	defer timer.Stop()
	select {
	case <-done:
	case <-timer.C:
	}
}

func (p *Plugin) tryStartRun(runKey, accountID string, run *activeRun) (started, busy bool) {
	p.runMu.Lock()
	defer p.runMu.Unlock()
	if p.acceptingAccount != accountID {
		return false, false
	}
	if p.runs[runKey] != nil {
		return false, true
	}
	p.runs[runKey] = run
	return true, false
}

func (p *Plugin) finishRun(runKey string, run *activeRun) {
	p.runMu.Lock()
	defer p.runMu.Unlock()
	if p.runs[runKey] == run {
		delete(p.runs, runKey)
	}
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

func (p *Plugin) setAcceptingAccount(accountID string) {
	p.runMu.Lock()
	p.acceptingAccount = accountID
	p.runMu.Unlock()
}

func (p *Plugin) clearAcceptingAccount(accountID string) {
	p.runMu.Lock()
	if p.acceptingAccount == accountID {
		p.acceptingAccount = ""
	}
	p.runMu.Unlock()
}

func (p *Plugin) isAcceptingAccount(accountID string) bool {
	p.runMu.Lock()
	ok := p.acceptingAccount != "" && p.acceptingAccount == accountID
	p.runMu.Unlock()
	return ok
}

func (p *Plugin) revokeAndCancelRuns() {
	p.runMu.Lock()
	p.acceptingAccount = ""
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

func (p *Plugin) runParentCtx() context.Context {
	p.runMu.Lock()
	parent := p.parentCtx
	p.runMu.Unlock()
	if parent == nil {
		return context.Background()
	}
	return parent
}

func (p *Plugin) isAccountActive(ctx context.Context, accountID string) bool {
	acct, err := p.cfg.State.ActiveAccount(ctx)
	return err == nil && acct.AccountID == accountID
}

func (p *Plugin) hasActiveRun(userID string) bool {
	p.runMu.Lock()
	defer p.runMu.Unlock()
	return p.runs[userID] != nil
}

func (p *Plugin) setRunSession(userID, sessionID string) {
	p.runMu.Lock()
	defer p.runMu.Unlock()
	if run := p.runs[userID]; run != nil {
		run.sessionID = sessionID
	}
}

func (p *Plugin) activeSessionIDForUser(userID string) string {
	p.runMu.Lock()
	defer p.runMu.Unlock()
	if run := p.runs[userID]; run != nil {
		return run.sessionID
	}
	return ""
}

func (p *Plugin) setRecentSessionList(userID string, ids []string) {
	p.runMu.Lock()
	defer p.runMu.Unlock()
	p.recentLists[userID] = append([]string(nil), ids...)
}

func (p *Plugin) resolveSessionIndex(userID string, idx int) string {
	p.runMu.Lock()
	defer p.runMu.Unlock()
	list := p.recentLists[userID]
	if idx < 1 || idx > len(list) {
		return ""
	}
	return list[idx-1]
}

func (p *Plugin) markSeenMessage(id string) bool {
	p.seenMu.Lock()
	defer p.seenMu.Unlock()
	if _, exists := p.seenSet[id]; exists {
		return true
	}
	p.seenSet[id] = struct{}{}
	p.seenOrder = append(p.seenOrder, id)
	for len(p.seenOrder) > seenMsgIDLimit {
		evict := p.seenOrder[0]
		p.seenOrder = p.seenOrder[1:]
		delete(p.seenSet, evict)
	}
	return false
}

func (p *Plugin) rememberMessage(id, text, mediaNote string) {
	if id == "" || (strings.TrimSpace(text) == "" && strings.TrimSpace(mediaNote) == "") {
		return
	}
	p.quoteMu.Lock()
	defer p.quoteMu.Unlock()
	if _, exists := p.quoteCache[id]; !exists {
		p.quoteOrder = append(p.quoteOrder, id)
	}
	p.quoteCache[id] = quoteEntry{body: strings.TrimSpace(text), mediaNote: mediaNote}
	for len(p.quoteOrder) > quoteCacheLimit {
		evict := p.quoteOrder[0]
		p.quoteOrder = p.quoteOrder[1:]
		delete(p.quoteCache, evict)
	}
}

func (p *Plugin) resolveQuotePrefix(items []MessageItem) string {
	for _, it := range items {
		if it.RefMsg == nil {
			continue
		}
		ref := it.RefMsg
		var pieces []string
		if t := strings.TrimSpace(ref.Title); t != "" {
			pieces = append(pieces, t)
		}
		if ref.MessageItem != nil {
			if body := extractTextBody([]MessageItem{*ref.MessageItem}); body != "" {
				pieces = append(pieces, body)
			}
		}
		if len(pieces) == 0 && strings.TrimSpace(ref.SvrID) != "" {
			p.quoteMu.Lock()
			cached, ok := p.quoteCache[strings.TrimSpace(ref.SvrID)]
			p.quoteMu.Unlock()
			if ok {
				if cached.body != "" {
					pieces = append(pieces, cached.body)
				} else if cached.mediaNote != "" {
					pieces = append(pieces, cached.mediaNote)
				}
			}
		}
		if len(pieces) > 0 {
			return "[引用消息：" + strings.Join(pieces, " | ") + "]"
		}
	}
	return ""
}

func weixinMessageID(msg *WeixinMessage) string {
	if msg == nil {
		return ""
	}
	if id := strings.TrimSpace(msg.MessageID); id != "" {
		return id
	}
	for _, it := range msg.ItemList {
		if id := strings.TrimSpace(it.MsgID); id != "" {
			return id
		}
	}
	return ""
}

func extractTextBody(items []MessageItem) string {
	for _, item := range items {
		if item.Type == MessageItemTypeText && item.TextItem != nil && item.TextItem.Text != "" {
			return item.TextItem.Text
		}
		if item.Type == MessageItemTypeVoice && item.VoiceItem != nil && strings.TrimSpace(item.VoiceItem.Text) != "" {
			return item.VoiceItem.Text
		}
	}
	return ""
}

func selectInboundMediaItem(items []MessageItem) (*MessageItem, bool) {
	for _, want := range []int{MessageItemTypeImage, MessageItemTypeVideo, MessageItemTypeFile, MessageItemTypeVoice} {
		for i := range items {
			it := &items[i]
			if it.Type != want {
				continue
			}
			if want == MessageItemTypeVoice && it.VoiceItem != nil && strings.TrimSpace(it.VoiceItem.Text) != "" {
				continue
			}
			if hasDownloadableMedia(it) {
				return it, false
			}
		}
	}
	for i := range items {
		if items[i].Type == MessageItemTypeText && items[i].RefMsg != nil && items[i].RefMsg.MessageItem != nil {
			refItem := items[i].RefMsg.MessageItem
			if hasDownloadableMedia(refItem) {
				return refItem, true
			}
		}
	}
	return nil, false
}

func hasDownloadableMedia(item *MessageItem) bool {
	if item == nil {
		return false
	}
	var m *CDNMedia
	switch item.Type {
	case MessageItemTypeImage:
		if item.ImageItem != nil {
			m = item.ImageItem.Media
		}
	case MessageItemTypeVideo:
		if item.VideoItem != nil {
			m = item.VideoItem.Media
		}
	case MessageItemTypeFile:
		if item.FileItem != nil {
			m = item.FileItem.Media
		}
	case MessageItemTypeVoice:
		if item.VoiceItem != nil {
			m = item.VoiceItem.Media
		}
	}
	return m != nil && (strings.TrimSpace(m.EncryptQueryParam) != "" || strings.TrimSpace(m.FullURL) != "")
}

func sessionModel(value session.Session) string {
	if value == nil {
		return ""
	}
	raw, err := value.State().Get("modelProvider")
	if err != nil {
		return ""
	}
	name, _ := raw.(string)
	return strings.ToLower(strings.TrimSpace(name))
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

func answerText(content *genai.Content) string {
	var result strings.Builder
	for _, part := range content.Parts {
		if part != nil && !part.Thought && part.Text != "" {
			result.WriteString(part.Text)
		}
	}
	return result.String()
}

func validateInboundImages(images []inboundImage, modelName string) error {
	maxDimension := 0
	if strings.EqualFold(strings.TrimSpace(modelName), "deepseek") {
		maxDimension = maxDeepSeekImageDim
	}
	for index, img := range images {
		if img.part == nil {
			continue
		}
		if img.part.InlineData != nil {
			blob := img.part.InlineData
			cfg, format, err := image.DecodeConfig(bytes.NewReader(blob.Data))
			if err != nil || cfg.Width <= 0 || cfg.Height <= 0 || !imageFormatMatchesMIME(format, blob.MIMEType) {
				return contracts.E(contracts.ErrInvalidArgument,
					fmt.Sprintf("第 %d 张图片内容无法解析。", index+1), err)
			}
			img.width, img.height = cfg.Width, cfg.Height
		}
		if maxDimension > 0 && (img.width > maxDimension || img.height > maxDimension) {
			return contracts.E(contracts.ErrInvalidArgument,
				fmt.Sprintf("第 %d 张图片尺寸为 %d×%d，最长边不能超过 %d 像素。", index+1, img.width, img.height, maxDimension), nil)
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

func userFacingError(err error) string {
	switch {
	case errors.Is(err, sessionrun.Conflict("model_unavailable")):
		return "当前模型不可用，请检查模型设置，或发送 /model 切换模型。"
	case errors.Is(err, tukaruntime.ErrSessionBusy):
		return "会话正在处理另一条消息，请稍后再试。"
	case errors.Is(err, context.DeadlineExceeded):
		return "响应超时，请稍后重试。"
	case errors.Is(err, context.Canceled):
		return "请求已取消。"
	case strings.Contains(strings.ToLower(err.Error()), "max number of llm calls exceeded") ||
		strings.Contains(strings.ToLower(err.Error()), "max llm calls"):
		return "本轮已达到配置的模型调用上限，请继续发送消息以接着执行。"
	}
	var contractErr *contracts.Error
	if errors.As(err, &contractErr) {
		switch contractErr.Code {
		case contracts.ErrInvalidArgument:
			if msg := strings.TrimSpace(contractErr.Message); msg != "" {
				return msg
			}
			return "模型服务未接受当前请求，请调整内容后重试。"
		case contracts.ErrUnavailable:
			return "模型上游服务暂时不可用或连接中断，请稍后重试。"
		case contracts.ErrRateLimited:
			return "模型上游请求过多，请稍后重试。"
		case contracts.ErrTimeout:
			return "模型上游响应超时，请稍后重试。"
		case contracts.ErrAuthRequired, contracts.ErrPermissionDenied:
			return "模型服务鉴权失败，请检查桌面端设置中的 API 凭据。"
		case contracts.ErrOutputLimit:
			return "回答达到模型输出上限，请缩小问题范围后重试。"
		}
	}
	return "处理消息失败，请稍后重试。"
}

func (p *Plugin) QuestionDelivery(ctx context.Context, r hitl.Record, text *string) error {
	o := r.Origin
	acct, err := p.cfg.State.ActiveAccount(ctx)
	if err != nil {
		return err
	}
	if o.Channel != "weixin" || acct.AccountID != o.Account || acct.OwnerUserID != r.UserID || o.Peer == "" || (acct.ILinkUserID != "" && acct.ILinkUserID != o.Peer) {
		return errors.New("Weixin question target no longer authorized")
	}
	tok, ok, err := p.cfg.State.GetContextToken(ctx, o.Account, o.Peer)
	if err != nil {
		return err
	}
	if !ok {
		return errors.New("Weixin conversation is unavailable")
	}
	if text == nil {
		return nil
	}
	return p.deliverMarkdownAndImages(ctx, acct, o.Peer, tok, *text, "")
}

var errQuestionPaused = errors.New("waiting for question answer")
