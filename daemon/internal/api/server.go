package api

import (
	"cmp"
	"context"
	"crypto/sha256"
	"database/sql"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"maps"
	"net/http"
	"path/filepath"
	"regexp"
	"slices"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/arloor/tuka/daemon/internal/asynctask"
	"github.com/arloor/tuka/daemon/internal/sessionrun"

	"github.com/arloor/tuka/daemon/internal/browseragent"
	"github.com/arloor/tuka/daemon/internal/computeragent"
	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/controlrun"
	"github.com/arloor/tuka/daemon/internal/feishubind"
	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/localmedia"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	"github.com/arloor/tuka/daemon/internal/mcpclient"
	"github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/model/resilience"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/scheduletask"
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"github.com/arloor/tuka/daemon/internal/telemetry"
	"github.com/arloor/tuka/daemon/internal/terminal"
	"github.com/arloor/tuka/daemon/internal/usermemory"
	"github.com/arloor/tuka/daemon/internal/work"
	"github.com/arloor/tuka/daemon/internal/workspace"
	"github.com/google/uuid"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/platform"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge/continuation"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
	"gorm.io/gorm"
)

const (
	defaultUserHeader          = "X-Tuka-User-ID"
	sessionLoadRequestIDHeader = "X-Tuka-Session-Load-ID"
	slowSessionLoad            = 200 * time.Millisecond
	sessionTitleKey            = "title"
	sessionModelKey            = "modelProvider"
	sessionSourceKey           = "source"
	sessionSourceSchedule      = sessioncatalog.SourceSchedule
	sessionSourceFeishu        = sessioncatalog.SourceFeishu
	sessionSourceWeixin        = sessioncatalog.SourceWeixin
	defaultModel               = "deepseek"
	maxMessageBytes            = 64 << 10
	maxRunRequestBytes         = 30 << 20
	maxImageBytes              = 10 << 20
	maxImageTotalBytes         = 20 << 20
	maxImagesPerTurn           = 4
	maxFilesPerTurn            = 4
	maxAttachmentsTurn         = 4
)

var safeIdentity = regexp.MustCompile(`^[A-Za-z0-9@._:+-]{1,160}$`)

var errInvalidSessionID = errors.New("invalid session id")

const MinimumInternalAPIKeyBytes = 32

// RuntimeSnapshot is immutable after publication. A turn takes one snapshot
// before selecting a provider and keeps its runner through the entire stream.
type RuntimeSnapshot struct {
	WebSearch            localsettings.SearchView
	Runtimes             map[string]ModelRuntime
	Models               []string
	DefaultModel         string
	SubagentModels       localsettings.SubagentModelsConfig
	WorkspaceDir         string
	OpenAIOAuthActive    bool
	BrowserTasks         map[string]*browseragent.TaskRunner
	ComputerTasks        map[string]*computeragent.TaskRunner
	DefaultBrowserTasks  *browseragent.TaskRunner
	DefaultComputerTasks *computeragent.TaskRunner
}

type Config struct {
	ExecuteChannel         func(context.Context, sessionrun.Attempt) error
	SessionRuns            *sessionrun.Controller
	EnableSessionRuns      bool
	Async                  *asynctask.Manager
	Terminals              *terminal.Manager
	AllowRemoteTerminal    *bool
	Runtime                func() RuntimeSnapshot
	PrepareSettings        localsettings.Prepare
	EnvironmentOverrides   []string
	RestartEngine          func()
	BrowserTasks           map[string]*browseragent.TaskRunner
	ComputerTasks          map[string]*computeragent.TaskRunner
	DefaultBrowserTasks    *browseragent.TaskRunner
	DefaultComputerTasks   *computeragent.TaskRunner
	SubagentModels         localsettings.SubagentModelsConfig
	ControlRuns            *controlrun.Registry
	BrowserBridgeConnected func() bool
	AppName                string
	// Runner is retained for simple embedders and tests. Production supplies
	// Runtimes so each conversation can be permanently bound to one provider.
	Runner   *runner.Runner
	Runtimes map[string]ModelRuntime
	// Models lists the runtime IDs in presentation order for GET
	// /api/chat/models. Empty falls back to sorted Runtimes keys.
	Models             []string
	DefaultModel       string
	WorkDataDir        string
	WorkArtifacts      *work.ArtifactService
	RunnerRestoresWork bool // All configured runners have the work.BeforeRun plugin.
	Sessions           session.Service
	SessionLookup      *sessioncatalog.Store
	SessionCatalog     interface {
		List(context.Context, sessioncatalog.Query) (sessioncatalog.Page, error)
		UpdateNavigation(context.Context, string, string, string, sessioncatalog.NavigationPatch) error
	}
	Logger               *slog.Logger
	UserHeader           string
	DefaultUserID        string
	InternalAPIKey       string
	SSEWriteTimeout      time.Duration
	SSEKeepaliveInterval time.Duration
	MaxConcurrentRuns    int
	RunStartsPerMinute   int
	AllowedOrigins       []string
	WorkspaceDir         string
	Projects             *workspace.Store
	WorkspaceLoader      workspace.Loader
	// SubagentRunDirs lists durable automation run directories (browser-runs,
	// computer-runs) whose <session>/<run>/screenshots/{shot-,crop-}* images may
	// be read via /api/chat/workspace/file using os.OpenInRoot.
	SubagentRunDirs []string
	// Media stores locally uploaded images and documents content-addressed on disk.
	Media *localmedia.Store
	// Settings manages local config.json and dynamic preferences (default_model).
	Settings      *localsettings.Store
	ModelCatalogs *ModelCatalogs
	// Events fans out real-time SSE notifications to connected desktop clients.
	Events *EventHub
	// DaemonContext cancels work that intentionally survives a client disconnect.
	DaemonContext context.Context
	// Questions coordinates in-turn Human-in-the-Loop user questions.
	Questions       *hitl.Broker
	QuestionChannel func(context.Context, hitl.Record, *string) error
	// Steer coordinates live mid-run user guidance for active runs and subagents.
	Steer *hitl.SteerBroker
	// FeishuStatus reports the live Feishu WebSocket state ("disabled", "connected", ...).
	FeishuStatus func() (state, lastError string)
	// AgentName and ModelSystem identify the agent and model provider on
	// APMPlus run spans.
	AgentName       string
	ModelSystem     string
	TitleGenerator  *TitleGenerator
	MCP             *mcpclient.Manager
	Memories        *usermemory.Service
	BrowserSessions interface {
		CloseSession(userID, sessionID string)
	}
	FeishuBind        *feishubind.Service
	Weixin            WeixinController
	Schedules         scheduleAPI
	Images            ImageFetcher
	Version           string
	Headless          bool
	Remote            RemoteController
	IdleCompaction    IdleCompactionController
	ManualCompaction  ManualCompactionController
	OpenAIOAuth       OpenAIOAuthController
	OpenAIOAuthActive bool
}

// IdleCompactionController applies live idle context compaction configuration
// updates without restarting the daemon.
type IdleCompactionController interface {
	Apply(enabled bool, idleAfter time.Duration, minTokens int)
}

type scheduleAPI interface {
	List(context.Context, string) ([]scheduletask.Task, error)
	Get(context.Context, string, int64) (scheduletask.Task, error)
	Create(context.Context, string, scheduletask.Draft) (scheduletask.Task, error)
	Update(context.Context, string, int64, scheduletask.Draft) (scheduletask.Task, error)
	Delete(context.Context, string, int64) error
	RunNow(context.Context, string, int64) (scheduletask.Task, error)
}

type ModelRuntime struct {
	DisplayName    string
	Runner         *runner.Runner
	MainLLM        *adkbridge.Bridge
	TitleGenerator *TitleGenerator
	ModelSystem    string
	CatalogProfile func() CatalogProfile
}

type Server struct {
	questionWake         chan struct{}
	writes               sync.RWMutex
	bootID, instanceID   string
	cfg                  Config
	defaultModelMu       sync.RWMutex
	internalAPIKeyHash   [sha256.Size]byte
	ticketSalt           [32]byte
	staticAllowedOrigins map[string]struct{}
	modelChoiceMu        sync.Mutex
	remoteOpsMu          sync.Mutex
	paired               pairings
	remoteMu             sync.RWMutex
	remoteAPIKeyHash     [sha256.Size]byte
	remoteKeyChanged     chan struct{}
	hasRemoteAPIKey      bool
	remoteAllowedOrigins map[string]struct{}
	handler              http.Handler
	remoteHandler        http.Handler
	turns                sessionTurnLocks
	runs                 runRegistry
	admit                *runAdmission
	reservations         sync.Map
}

type runAdmission struct {
	mu              sync.Mutex
	slots           chan struct{}
	starts          []time.Time
	startsPerMinute int
}

func newRunAdmission(maxConcurrent, startsPerMinute int) *runAdmission {
	return &runAdmission{
		slots: make(chan struct{}, maxConcurrent), startsPerMinute: startsPerMinute,
	}
}

func (a *runAdmission) tryAcquire(now time.Time) (release func(), retryAfter time.Duration, ok bool) {
	a.mu.Lock()
	defer a.mu.Unlock()
	windowStart := now.Add(-time.Minute)
	firstCurrent := 0
	for firstCurrent < len(a.starts) && !a.starts[firstCurrent].After(windowStart) {
		firstCurrent++
	}
	if firstCurrent > 0 {
		copy(a.starts, a.starts[firstCurrent:])
		a.starts = a.starts[:len(a.starts)-firstCurrent]
	}
	if len(a.starts) >= a.startsPerMinute {
		retry := a.starts[0].Add(time.Minute).Sub(now)
		if retry < time.Second {
			retry = time.Second
		}
		return nil, retry, false
	}
	select {
	case a.slots <- struct{}{}:
		a.starts = append(a.starts, now)
		return func() { <-a.slots }, 0, true
	default:
		return nil, 2 * time.Second, false
	}
}

// A lost claim or a busy channel did not consume a model start.
func (a *runAdmission) refund(at time.Time) {
	a.mu.Lock()
	defer a.mu.Unlock()
	if i := slices.Index(a.starts, at); i >= 0 {
		a.starts = slices.Delete(a.starts, i, i+1)
	}
}
func (a *runAdmission) acquireHTTP(w http.ResponseWriter) (func(), bool) {
	release, retryAfter, admitted := a.tryAcquire(time.Now())
	if !admitted {
		seconds := int64((retryAfter + time.Second - 1) / time.Second)
		w.Header().Set("Retry-After", strconv.FormatInt(seconds, 10))
		writeJSON(w, http.StatusTooManyRequests, ErrorView{
			Code: "rate_limited", Message: "Agent 当前请求过多，请稍后重试", Retryable: true,
		})
		return nil, false
	}
	return release, true
}

// sessionTurnLocks rejects overlapping mutations for one conversation before
// an SSE response is committed. ADK Session values are optimistic snapshots;
// concurrent runs against the same snapshot can otherwise leave an orphaned
// user event when one AppendEvent loses the race.
type sessionTurnLocks struct {
	mu   sync.Mutex
	held map[string]struct{}
}

func (l *sessionTurnLocks) tryAcquire(userID, sessionID string) (func(), bool) {
	key := userID + "\x00" + sessionID
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.held == nil {
		l.held = make(map[string]struct{})
	}
	if _, exists := l.held[key]; exists {
		return nil, false
	}
	l.held[key] = struct{}{}
	return func() {
		l.mu.Lock()
		delete(l.held, key)
		l.mu.Unlock()
	}, true
}

// runRegistry tracks each active run's cancel function and temporary projected
// event stream. Keys match sessionTurnLocks; the turn lock already guarantees
// at most one run per session at a time, so register never fights over a live
// entry.
type runRegistry struct {
	mu         sync.Mutex
	runs       map[string]*activeRun
	recent     map[string]*activeRun
	lastErrors map[string]*ErrorView
}

type EarlyToolResult struct {
	InvocationID string `json:"invocationId,omitempty"`
	CallID       string `json:"callId"`
	Name         string `json:"name,omitempty"`
	Result       any    `json:"result,omitempty"`
}

type activeRun struct {
	id               string
	changed          chan struct{}
	closed           bool
	closedAt         time.Time
	settled          chan struct{}
	base             uint64
	sizes            []int
	bytes            int
	earlyToolResults []EarlyToolResult
	cancel           context.CancelFunc
	turnCancel       context.CancelCauseFunc
	events           []EventView
	disallowSteer    bool
	steerClosed      bool
}

func (r *runRegistry) register(userID, sessionID string, cancel context.CancelFunc) (unregister func()) {
	unregister, _ = r.registerStream(userID, sessionID, &activeRun{cancel: cancel})
	return unregister
}

func (r *runRegistry) registerStream(userID, sessionID string, run *activeRun) (unregister func(), appendEvent func(EventView)) {
	key := userID + "\x00" + sessionID
	r.mu.Lock()
	if r.runs == nil {
		r.runs = make(map[string]*activeRun)
	}
	run.settled = make(chan struct{})
	r.runs[key] = run
	delete(r.lastErrors, key)
	r.mu.Unlock()
	unregister = func() {
		r.mu.Lock()
		if r.runs[key] == run {
			if run.changed != nil {
				close(run.changed)
				run.changed = nil
			}
			delete(r.runs, key)
			run.closed = true
			if run.id != "" {
				r.remember(run)
			}
		}
		r.mu.Unlock()
	}
	appendEvent = func(event EventView) {
		raw, _ := json.Marshal(event)
		r.mu.Lock()
		if r.runs[key] == run {
			run.appendEvent(event, len(raw))
		}
		r.mu.Unlock()
	}
	return unregister, appendEvent
}

// Called under mu. The timer captures only the ID and timestamp so eviction
// immediately releases the registry's reference to the event buffer.
func (r *runRegistry) remember(run *activeRun) {
	if r.recent == nil {
		r.recent = make(map[string]*activeRun)
	}
	if len(r.recent) >= 32 {
		var oldest *activeRun
		for _, v := range r.recent {
			if oldest == nil || v.closedAt.Before(oldest.closedAt) {
				oldest = v
			}
		}
		delete(r.recent, oldest.id)
	}
	id, at := run.id, time.Now()
	run.closedAt = at
	r.recent[id] = run
	time.AfterFunc(5*time.Second, func() {
		r.mu.Lock()
		defer r.mu.Unlock()
		if v := r.recent[id]; v != nil && v.closedAt == at {
			delete(r.recent, id)
		}
	})
}

func (r *runRegistry) markSettled(id string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	run := r.recent[id]
	if run == nil {
		for _, v := range r.runs {
			if v.id == id {
				run = v
				break
			}
		}
	}
	if run != nil && run.settled != nil {
		select {
		case <-run.settled:
		default:
			close(run.settled)
		}
	}
}

func (r *runRegistry) setLastError(userID, sessionID string, err ErrorView) {
	r.mu.Lock()
	defer r.mu.Unlock()
	key := userID + "\x00" + sessionID
	const maxLastErrors = 128
	if r.lastErrors == nil {
		r.lastErrors = make(map[string]*ErrorView)
	}
	if len(r.lastErrors) >= maxLastErrors && r.lastErrors[key] == nil {
		for evictedKey := range r.lastErrors {
			delete(r.lastErrors, evictedKey)
			break
		}
	}
	r.lastErrors[key] = &err
}

func (r *runRegistry) clearLastError(userID, sessionID string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	delete(r.lastErrors, userID+"\x00"+sessionID)
}

func (r *runRegistry) lastError(userID, sessionID string) *ErrorView {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.lastErrors[userID+"\x00"+sessionID]
}

func (r *runRegistry) cancel(userID, sessionID string) bool {
	key := userID + "\x00" + sessionID
	r.mu.Lock()
	run, exists := r.runs[key]
	r.mu.Unlock()
	if !exists {
		return false
	}
	run.cancel()
	return true
}

func (r *runRegistry) setTurnCancel(userID, sessionID string, cancel context.CancelCauseFunc) {
	key := userID + "\x00" + sessionID
	r.mu.Lock()
	if run := r.runs[key]; run != nil {
		run.turnCancel = cancel
	}
	r.mu.Unlock()
}

func (r *runRegistry) running(userID, sessionID string) bool {
	key := userID + "\x00" + sessionID
	r.mu.Lock()
	_, exists := r.runs[key]
	r.mu.Unlock()
	return exists
}

// appendEvent keeps the exact projected event stream for the lifetime of an
// active run. Unlike SessionService this intentionally includes partial
// events, allowing a re-entering client to reconstruct the live preview. The
// bounded buffer remains available briefly after unregister for SSE replay.
func (r *runRegistry) appendEvent(userID, sessionID string, event EventView) {
	raw, _ := json.Marshal(event)
	key := userID + "\x00" + sessionID
	r.mu.Lock()
	defer r.mu.Unlock()
	if run := r.runs[key]; run != nil {
		run.appendEvent(event, len(raw))
	}
}

// appendEvent is called with the registry lock held.
func (run *activeRun) appendEvent(event EventView, size int) {
	if run.changed != nil {
		close(run.changed)
		run.changed = nil
	}
	run.events = append(run.events, event)
	run.bytes += size
	run.sizes = append(run.sizes, size)
	for len(run.events) > 4096 || run.bytes > 16<<20 {
		run.bytes -= run.sizes[0]
		run.sizes = run.sizes[1:]
		run.events[0] = EventView{}
		run.events = run.events[1:]
		run.base++
	}
	for _, part := range event.Parts {
		if part.Type == "tool_result" && part.CallID != "" {
			run.earlyToolResults = slices.DeleteFunc(run.earlyToolResults, func(item EarlyToolResult) bool {
				return item.CallID == part.CallID && (item.InvocationID == "" || event.InvocationID == "" || item.InvocationID == event.InvocationID)
			})
		}
	}
}

func (r *runRegistry) recordEarlyToolResult(userID, sessionID string, item EarlyToolResult) {
	item.CallID = strings.TrimSpace(item.CallID)
	item.InvocationID = strings.TrimSpace(item.InvocationID)
	if item.CallID == "" {
		return
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	run := r.runs[userID+"\x00"+sessionID]
	if run == nil {
		return
	}
	for i, existing := range run.earlyToolResults {
		if existing.InvocationID == item.InvocationID && existing.CallID == item.CallID {
			run.earlyToolResults[i] = item
			return
		}
	}
	run.earlyToolResults = append(run.earlyToolResults, item)
}

func (r *runRegistry) earlyToolResultsSnapshot(userID, sessionID string) []EarlyToolResult {
	r.mu.Lock()
	defer r.mu.Unlock()
	if run := r.runs[userID+"\x00"+sessionID]; run != nil && len(run.earlyToolResults) > 0 {
		return slices.Clone(run.earlyToolResults)
	}
	return nil
}

func (s *Server) RecordEarlyToolResult(userID, sessionID, invocationID, callID, name string, result any) {
	s.runs.recordEarlyToolResult(userID, sessionID, EarlyToolResult{
		InvocationID: invocationID, CallID: callID, Name: name, Result: result,
	})
}

func (r *runRegistry) eventsAfter(userID, sessionID string, cursor uint64) ([]EventView, uint64, bool) {
	key := userID + "\x00" + sessionID
	r.mu.Lock()
	defer r.mu.Unlock()
	run := r.runs[key]
	if run == nil {
		return []EventView{}, 0, false
	}
	if cursor < run.base || cursor > run.base+uint64(len(run.events)) {
		cursor = run.base
	}
	remaining := run.events[cursor-run.base:]
	events := make([]EventView, len(remaining))
	copy(events, remaining)
	return events, run.base + uint64(len(run.events)), true
}

type ErrorView struct {
	PreviousThinkingLevel string `json:"previousThinkingLevel,omitempty"`
	PreviousModel         string `json:"previousModel,omitempty"`
	TargetModel           string `json:"targetModel,omitempty"`
	EstimatedInputTokens  int    `json:"estimatedInputTokens,omitempty"`
	MaxInputTokens        int64  `json:"maxInputTokens,omitempty"`
	Code                  string `json:"code"`
	Message               string `json:"message"`
	Retryable             bool   `json:"retryable,omitempty"`
}

func NewServer(cfg Config) (*Server, error) {
	if cfg.AppName == "" || cfg.Sessions == nil {
		return nil, fmt.Errorf("app name and session service are required")
	}
	if len(cfg.Runtimes) == 0 && cfg.Runner != nil {
		if cfg.DefaultModel == "" {
			cfg.DefaultModel = defaultModel
		}
		cfg.Runtimes = map[string]ModelRuntime{
			cfg.DefaultModel: {Runner: cfg.Runner, TitleGenerator: cfg.TitleGenerator, ModelSystem: cfg.ModelSystem},
		}
	}
	if len(cfg.Runtimes) > 0 {
		if cfg.DefaultModel == "" {
			cfg.DefaultModel = defaultModel
		}
		if _, ok := cfg.Runtimes[cfg.DefaultModel]; !ok {
			for k := range cfg.Runtimes {
				cfg.DefaultModel = k
				break
			}
		}
		for name, runtime := range cfg.Runtimes {
			if strings.TrimSpace(name) == "" || runtime.Runner == nil {
				return nil, fmt.Errorf("model runtime %q is incomplete", name)
			}
		}
	}
	internalAPIKey := strings.TrimSpace(cfg.InternalAPIKey)
	if len(internalAPIKey) < MinimumInternalAPIKeyBytes {
		return nil, fmt.Errorf("internal API key must contain at least %d bytes", MinimumInternalAPIKeyBytes)
	}
	if cfg.Logger == nil {
		cfg.Logger = slog.Default()
	}
	if cfg.DaemonContext == nil {
		cfg.DaemonContext = context.Background()
	}
	if cfg.ModelCatalogs == nil {
		var path string
		if cfg.Settings != nil {
			path = cfg.Settings.ConfigPath()
		}
		cfg.ModelCatalogs = NewModelCatalogs(path)
	}
	if cfg.UserHeader == "" {
		cfg.UserHeader = defaultUserHeader
	}
	if cfg.SSEWriteTimeout <= 0 {
		cfg.SSEWriteTimeout = 30 * time.Second
	}
	if cfg.SSEKeepaliveInterval == 0 {
		cfg.SSEKeepaliveInterval = 20 * time.Second
	}
	if cfg.MaxConcurrentRuns <= 0 {
		cfg.MaxConcurrentRuns = 8
	}
	if cfg.MaxConcurrentRuns > 64 {
		return nil, fmt.Errorf("max concurrent runs cannot exceed 64")
	}
	if cfg.RunStartsPerMinute <= 0 {
		cfg.RunStartsPerMinute = 30
	}
	if cfg.RunStartsPerMinute > 600 {
		return nil, fmt.Errorf("run starts per minute cannot exceed 600")
	}
	internalAPIKeyHash := sha256.Sum256([]byte(internalAPIKey))
	cfg.InternalAPIKey = ""
	staticOrigins := make(map[string]struct{}, len(cfg.AllowedOrigins))
	for _, origin := range cfg.AllowedOrigins {
		if cleaned := strings.TrimRight(strings.TrimSpace(origin), "/"); cleaned != "" {
			staticOrigins[cleaned] = struct{}{}
		}
	}
	server := &Server{
		bootID:               uuid.NewString(),
		instanceID:           persistentID(cfg.WorkDataDir),
		cfg:                  cfg,
		internalAPIKeyHash:   internalAPIKeyHash,
		ticketSalt:           newTicketSalt(),
		staticAllowedOrigins: staticOrigins,
		remoteAllowedOrigins: make(map[string]struct{}),
		admit:                newRunAdmission(cfg.MaxConcurrentRuns, cfg.RunStartsPerMinute),
	}
	if cfg.SessionRuns != nil {
		cfg.SessionRuns.Boot = server.bootID
	}
	if server.cfg.Terminals == nil {
		server.cfg.Terminals = terminal.NewManager(terminal.Options{Logger: cfg.Logger})
	}
	if cfg.AllowRemoteTerminal != nil {
		server.SetRemoteTerminalEnabled(*cfg.AllowRemoteTerminal)
	}
	mux := http.NewServeMux()
	mux.HandleFunc("POST /api/chat/terminals", server.terminalRequest)
	mux.HandleFunc("GET /api/chat/terminals", server.terminalRequest)
	mux.HandleFunc("GET /api/chat/terminals/{id}/stream", server.terminalRequest)
	mux.HandleFunc("POST /api/chat/terminals/{id}/input", server.terminalRequest)
	mux.HandleFunc("POST /api/chat/terminals/{id}/resize", server.terminalRequest)
	mux.HandleFunc("DELETE /api/chat/terminals/{id}", server.terminalRequest)
	mux.HandleFunc("POST /api/chat/instance/restart", server.restartEngine)
	mux.HandleFunc("GET /api/chat/workspace/directories", server.directories)
	mux.HandleFunc("POST /api/chat/auth/openai/complete", server.completeOAuth)
	mux.HandleFunc("GET /api/chat/capabilities", server.getCapabilities)
	mux.HandleFunc("GET /api/chat/remote/status", server.getRemoteStatus)
	mux.HandleFunc("GET /api/chat/remote/devices", server.relayDevices)
	mux.HandleFunc("DELETE /api/chat/remote/devices/{id}", server.relayDevices)
	mux.HandleFunc("POST /api/chat/remote/token/reveal", server.revealRemoteToken)
	mux.HandleFunc("POST /api/chat/remote/token/rotate", server.rotateRemoteToken)
	mux.HandleFunc("POST /api/chat/media-ticket", server.issueMediaTicket)
	mux.HandleFunc("GET /api/chat/events", server.streamGlobalEvents)
	mux.HandleFunc("GET /api/chat/models", server.listModels)
	mux.HandleFunc("GET /api/chat/model-catalog", server.configuredModelCatalog)
	mux.HandleFunc("GET /api/chat/projects", server.projects)
	mux.HandleFunc("POST /api/chat/projects", server.projects)
	mux.HandleFunc("PUT /api/chat/projects/{projectID}", server.projects)
	mux.HandleFunc("DELETE /api/chat/projects/{projectID}", server.projects)
	mux.HandleFunc("GET /api/chat/workspace", server.workspaceContext)
	mux.HandleFunc("GET /api/chat/workspace/file", server.serveWorkspaceFile)
	mux.HandleFunc("HEAD /api/chat/workspace/file", server.serveWorkspaceFile)
	mux.HandleFunc("GET /api/chat/workspace/files", server.workspaceFiles)
	mux.HandleFunc("GET /api/chat/workspace/git", server.workspaceGitStatus)
	mux.HandleFunc("GET /api/chat/workspace/diff", server.workspaceGitDiff)
	for _, pattern := range []string{
		"GET /api/chat/mcp/servers",
		"POST /api/chat/mcp/servers/import",
		"GET /api/chat/mcp/servers/{id}",
		"PUT /api/chat/mcp/servers/{id}",
		"DELETE /api/chat/mcp/servers/{id}",
		"GET /api/chat/mcp/servers/{id}/{op}",
		"POST /api/chat/mcp/servers/{id}/{op}",
		"PUT /api/chat/mcp/servers/{id}/{op}",
	} {
		mux.HandleFunc(pattern, server.mcp)
	}
	mux.HandleFunc("GET /api/chat/settings", server.getSettings)
	mux.HandleFunc("POST /api/chat/settings/models", server.discoverModels)
	mux.HandleFunc("GET /api/chat/settings/opencode-go/usage", server.openCodeUsage)
	mux.HandleFunc("PUT /api/chat/settings/model-choice", server.updateModelChoice)
	mux.HandleFunc("PUT /api/chat/settings", server.updateSettings)
	mux.HandleFunc("GET /api/chat/auth/openai/status", server.getOpenAIOAuthStatus)
	mux.HandleFunc("GET /api/chat/auth/openai/usage", server.getOpenAIOAuthUsage)
	mux.HandleFunc("POST /api/chat/auth/openai/start", server.startOpenAIOAuth)
	mux.HandleFunc("POST /api/chat/auth/openai/switch", server.switchOpenAIOAuth)
	mux.HandleFunc("POST /api/chat/auth/openai/cancel", server.cancelOpenAIOAuth)
	mux.HandleFunc("POST /api/chat/auth/openai/logout", server.logoutOpenAIOAuth)
	mux.HandleFunc("POST /api/chat/media", server.uploadMedia)
	mux.HandleFunc("GET /api/chat/media/{id}", server.serveMedia)
	mux.HandleFunc("HEAD /api/chat/media/{id}", server.serveMedia)
	mux.HandleFunc("GET /api/chat/memories", server.memories)
	mux.HandleFunc("GET /api/chat/memories/search", server.memories)
	mux.HandleFunc("GET /api/chat/memories/files/{path...}", server.memories)
	mux.HandleFunc("PUT /api/chat/memories/files/{path...}", server.memories)
	mux.HandleFunc("DELETE /api/chat/memories/files/{path...}", server.memories)
	mux.HandleFunc("GET /api/chat/sessions", server.listSessions)
	mux.HandleFunc("GET /api/chat/questions", server.listPendingQuestions)
	mux.HandleFunc("GET /api/chat/sessions/{sessionID}", server.getSession)
	mux.HandleFunc("GET /api/chat/sessions/{sessionID}/side-chats", server.listSideChats)
	mux.HandleFunc("POST /api/chat/sessions/{sessionID}/side-chats", server.createSideChat)
	mux.HandleFunc("GET /api/chat/sessions/{sessionID}/run_events", server.getRunEvents)
	mux.HandleFunc("POST /api/chat/sessions/{sessionID}/questions/{requestID}/answer", server.answerQuestion)
	mux.HandleFunc("GET /api/chat/sessions/{sessionID}/export", server.exportSession)
	mux.HandleFunc("PATCH /api/chat/sessions/{sessionID}/navigation", server.patchSessionNavigation)
	mux.HandleFunc("PATCH /api/chat/sessions/{sessionID}", server.renameSession)
	mux.HandleFunc("DELETE /api/chat/sessions/{sessionID}", server.deleteSession)
	server.mountSessionRuns(mux)
	mux.HandleFunc("POST /api/chat/run_sse", server.runSSE)
	mux.HandleFunc("GET /api/chat/sessions/{sessionID}/async-tasks", server.asyncTask)
	mux.HandleFunc("GET /api/chat/sessions/{sessionID}/async-tasks/{taskID}/output", server.asyncTask)
	mux.HandleFunc("GET /api/chat/sessions/{sessionID}/async-tasks/{taskID}/output/raw", server.asyncTask)
	mux.HandleFunc("POST /api/chat/sessions/{sessionID}/async-tasks/{taskID}/cancel", server.asyncTask)
	mux.HandleFunc("GET /api/chat/sessions/{sessionID}/shell-output", server.inlineShellOutput)
	mux.HandleFunc("GET /api/chat/sessions/{sessionID}/subagent-sessions/{subagentSessionID}", server.getSubagentSession)
	mux.HandleFunc("POST /api/chat/sessions/{sessionID}/steer", server.steerRun)
	mux.HandleFunc("POST /api/chat/sessions/{sessionID}/cancel", server.cancelRun)
	mux.HandleFunc("POST /api/computer/tasks", server.computerTask)
	mux.HandleFunc("POST /api/browser/tasks", server.browserTask)
	mux.HandleFunc("GET /api/chat/control-runs", server.controlRuns)
	mux.HandleFunc("POST /api/chat/sessions/{sessionID}/artifacts/restore", server.restoreArtifact)
	mux.HandleFunc("POST /api/chat/sessions/{sessionID}/rollback", server.rollbackSession)
	mux.HandleFunc("POST /api/chat/sessions/{sessionID}/compact", server.compactSession)
	mux.HandleFunc("GET /api/chat/image_proxy", server.proxyImage)
	mux.HandleFunc("GET /api/chat/feishu/status", server.getFeishuStatus)
	mux.HandleFunc("GET /api/chat/feishu/bind", server.getFeishuBind)
	mux.HandleFunc("POST /api/chat/feishu/bind", server.confirmFeishuBind)
	mux.HandleFunc("DELETE /api/chat/feishu/bind", server.deleteFeishuBind)
	mux.HandleFunc("GET /api/chat/weixin/status", server.getWeixinStatus)
	mux.HandleFunc("POST /api/chat/weixin/login/start", server.startWeixinLogin)
	mux.HandleFunc("GET /api/chat/weixin/login/status", server.getWeixinLoginStatus)
	mux.HandleFunc("POST /api/chat/weixin/login/verify", server.verifyWeixinLogin)
	mux.HandleFunc("POST /api/chat/weixin/reconnect", server.reconnectWeixin)
	mux.HandleFunc("DELETE /api/chat/weixin/account", server.deleteWeixinAccount)
	mux.HandleFunc("GET /api/chat/schedules", server.listSchedules)
	mux.HandleFunc("POST /api/chat/schedules", server.createSchedule)
	mux.HandleFunc("GET /api/chat/schedules/{id}", server.getSchedule)
	mux.HandleFunc("PUT /api/chat/schedules/{id}", server.updateSchedule)
	mux.HandleFunc("DELETE /api/chat/schedules/{id}", server.deleteSchedule)
	mux.HandleFunc("POST /api/chat/schedules/{id}/run", server.runSchedule)
	mux.HandleFunc("GET /healthz", func(w http.ResponseWriter, _ *http.Request) {
		writeJSON(w, http.StatusOK, map[string]any{"ok": true, "app": cfg.AppName})
	})
	server.handler = server.withHeaders(server.withGzipCompression(server.withInternalAuthentication(server.guardWrites(mux))))
	server.remoteHandler = server.withHeaders(server.withGzipCompression(server.withRemoteAuthentication(server.guardWrites(mux))))
	server.questionWake = make(chan struct{}, 1)
	if server.cfg.Questions != nil && server.cfg.Questions.Store != nil {
		server.cfg.Questions.AddHooks(hitl.Hooks{OnResolved: func(q hitl.PendingQuestion, res hitl.Resolution) { server.wakeQuestions() }})
	}
	return server, nil
}

// SetRemoteController attaches a live RemoteController after server construction.
func (s *Server) SetRemoteController(ctrl RemoteController) {
	s.cfg.Remote = ctrl
}

func (s *Server) runtime() RuntimeSnapshot {
	if s.cfg.Runtime != nil {
		return s.cfg.Runtime()
	}
	s.defaultModelMu.RLock()
	defer s.defaultModelMu.RUnlock()
	return RuntimeSnapshot{
		Runtimes: s.cfg.Runtimes, Models: s.cfg.Models, DefaultModel: s.cfg.DefaultModel,
		SubagentModels: s.cfg.SubagentModels,
		WorkspaceDir:   s.cfg.WorkspaceDir, OpenAIOAuthActive: s.cfg.OpenAIOAuthActive,
		BrowserTasks: s.cfg.BrowserTasks, ComputerTasks: s.cfg.ComputerTasks,
		DefaultBrowserTasks: s.cfg.DefaultBrowserTasks, DefaultComputerTasks: s.cfg.DefaultComputerTasks,
	}
}

func (s *Server) defaultModel() string { return s.runtime().DefaultModel }

func (s *Server) setDefaultModel(model string) {
	if s.cfg.Runtime == nil {
		s.defaultModelMu.Lock()
		s.cfg.DefaultModel = model
		s.defaultModelMu.Unlock()
	} else {
		model = s.defaultModel()
	}
	if s.cfg.Events != nil {
		s.cfg.Events.Publish("default_model_updated", map[string]any{"defaultModel": model})
	}
}

func (s *Server) withInternalAuthentication(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/healthz" || r.Method == http.MethodOptions {
			next.ServeHTTP(w, r)
			return
		}
		if s.cfg.Headless {
			if managed, ok := s.authorizeInstance(r, s.internalAPIKeyHash); ok {
				next.ServeHTTP(w, managed)
				return
			}
		}
		if !s.authenticateRequest(r, s.internalAPIKeyHash) {
			writeError(w, http.StatusUnauthorized, "unauthorized", "缺少有效的内部凭据")
			return
		}
		scope := ScopeLocalAdmin
		if s.cfg.Headless {
			scope = ScopeRemoteClient
		}
		next.ServeHTTP(w, r.WithContext(WithAuthScope(r.Context(), scope)))
	})
}

func (s *Server) ServeHTTP(w http.ResponseWriter, request *http.Request) {
	s.handler.ServeHTTP(w, request)
}

func (s *Server) withHeaders(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("X-Content-Type-Options", "nosniff")
		w.Header().Set("Referrer-Policy", "no-referrer")
		if origin := r.Header.Get("Origin"); origin != "" {
			if s.isOriginAllowed(origin) {
				w.Header().Set("Access-Control-Allow-Origin", origin)
				w.Header().Set("Vary", "Origin")
				w.Header().Set("Access-Control-Allow-Headers", "Authorization, Content-Type, If-None-Match, "+s.cfg.UserHeader)
				w.Header().Set("Access-Control-Allow-Methods", "GET, HEAD, POST, PUT, PATCH, DELETE, OPTIONS")
				w.Header().Set("Access-Control-Expose-Headers", "Content-Disposition, ETag")
				if strings.EqualFold(r.Header.Get("Access-Control-Request-Private-Network"), "true") {
					w.Header().Set("Access-Control-Allow-Private-Network", "true")
				}
			}
		}
		if r.Method == http.MethodOptions {
			w.WriteHeader(http.StatusNoContent)
			return
		}
		next.ServeHTTP(w, r)
	})
}

func (s *Server) userID(w http.ResponseWriter, request *http.Request) (string, bool) {
	value := strings.TrimSpace(request.Header.Get(s.cfg.UserHeader))
	// A paired client is a delegate of this daemon's owner, not an identity
	// proxy. Keep authenticated multi-user forwarding on the internal listener.
	if AuthScopeFromContext(request.Context()) == ScopeRemoteClient && s.cfg.DefaultUserID != "" && value != "" && value != s.cfg.DefaultUserID {
		writeError(w, http.StatusForbidden, "forbidden", "远程连接不能切换用户")
		return "", false
	}
	if value == "" && strings.TrimSpace(s.cfg.DefaultUserID) != "" {
		value = strings.TrimSpace(s.cfg.DefaultUserID)
	}
	if !safeIdentity.MatchString(value) {
		writeError(w, http.StatusUnauthorized, "unauthorized", "缺少有效的用户身份")
		return "", false
	}
	return value, true
}

func (s *Server) listSessions(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok {
		return
	}
	limitText := strings.TrimSpace(request.URL.Query().Get("limit"))
	queryText := strings.TrimSpace(request.URL.Query().Get("q"))
	cursorText := strings.TrimSpace(request.URL.Query().Get("cursor"))
	nav := sessioncatalog.NavigationFilter{}
	for key, target := range map[string]*bool{"unread": &nav.UnreadOnly, "archived": &nav.Archived} {
		if request.URL.Query().Has(key) {
			value, err := strconv.ParseBool(request.URL.Query().Get(key))
			if err != nil {
				writeError(w, http.StatusBadRequest, "invalid_argument", key+" 必须是 true 或 false")
				return
			}
			*target = value
		}
	}
	if request.URL.Query().Has("pinned") {
		value, err := strconv.ParseBool(request.URL.Query().Get("pinned"))
		if err != nil {
			writeError(w, http.StatusBadRequest, "invalid_argument", "pinned 必须是 true 或 false")
			return
		}
		nav.Pinned = &value
	}
	// Preserve the unpaginated response for parameter-free legacy clients.
	if len(request.URL.Query()) == 0 {
		s.listAllSessions(w, request, userID)
		return
	}

	limit := 20
	if limitText != "" {
		parsed, err := strconv.Atoi(limitText)
		if err != nil || parsed < 1 || parsed > 100 {
			writeError(w, http.StatusBadRequest, "invalid_argument", "limit 必须是 1 到 100 之间的整数")
			return
		}
		limit = parsed
	}
	if len([]rune(queryText)) > 100 {
		writeError(w, http.StatusBadRequest, "invalid_argument", "搜索标题不能超过 100 个字符")
		return
	}
	var after *sessioncatalog.Cursor
	if cursorText != "" {
		decoded, err := decodeSessionCursor(cursorText)
		if err != nil {
			writeError(w, http.StatusBadRequest, "invalid_argument", "cursor 无效")
			return
		}
		after = &decoded
	}
	if s.cfg.SessionCatalog == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "会话分页服务暂不可用")
		return
	}
	page, err := s.cfg.SessionCatalog.List(request.Context(), sessioncatalog.Query{
		AppName:       s.cfg.AppName,
		UserID:        userID,
		Title:         queryText,
		Limit:         limit,
		After:         after,
		Navigation:    &nav,
		ProjectID:     request.URL.Query().Get("projectId"),
		FilterProject: request.URL.Query().Has("projectId"),
	})
	if err != nil {
		s.internalError(w, "list session page", err)
		return
	}
	items := make([]SessionListItem, 0, len(page.Items))
	for _, item := range page.Items {
		source := strings.TrimSpace(item.Source)
		if source != sessionSourceSchedule && source != sessionSourceFeishu && source != sessionSourceWeixin {
			source = ""
		}
		items = append(items, SessionListItem{
			ID:        item.ID,
			ProjectID: item.ProjectID,
			Title:     item.Title,
			Source:    source,
			Model:     item.Model,
			UpdatedAt: formatSessionActivityTime(item.UpdatedAt),
			Running:   s.sessionRunning(userID, item.ID),
			Pinned:    item.Pinned, Archived: item.Archived, Unread: item.Unread,
		})
	}
	nextCursor := ""
	if page.HasMore && len(page.Items) > 0 {
		last := page.Items[len(page.Items)-1]
		nextCursor = encodeSessionCursor(sessioncatalog.Cursor{UpdatedAt: last.UpdatedAt, ID: last.ID, Pinned: last.Pinned})
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"sessions":   items,
		"hasMore":    page.HasMore,
		"nextCursor": nextCursor,
	})
}

func (s *Server) listAllSessions(w http.ResponseWriter, request *http.Request, userID string) {
	response, err := s.cfg.Sessions.List(request.Context(), &session.ListRequest{AppName: s.cfg.AppName, UserID: userID})
	if err != nil {
		s.internalError(w, "list sessions", err)
		return
	}
	items := make([]SessionListItem, 0, len(response.Sessions))
	for _, value := range response.Sessions {
		if extractSideChatInfo(value) != nil {
			continue
		}
		item := sessionListItem(value)
		item.Running = s.sessionRunning(userID, item.ID)
		items = append(items, item)
	}
	sort.SliceStable(items, func(i, j int) bool {
		if items[i].UpdatedAt == items[j].UpdatedAt {
			return items[i].ID > items[j].ID
		}
		return items[i].UpdatedAt > items[j].UpdatedAt
	})
	writeJSON(w, http.StatusOK, map[string]any{"sessions": items})
}

type sessionCursorPayload struct {
	Pinned    bool      `json:"pinned,omitempty"`
	UpdatedAt time.Time `json:"updatedAt"`
	ID        string    `json:"id"`
}

func encodeSessionCursor(cursor sessioncatalog.Cursor) string {
	payload, _ := json.Marshal(sessionCursorPayload{UpdatedAt: cursor.UpdatedAt, ID: cursor.ID, Pinned: cursor.Pinned})
	return base64.RawURLEncoding.EncodeToString(payload)
}

func decodeSessionCursor(value string) (sessioncatalog.Cursor, error) {
	payload, err := base64.RawURLEncoding.DecodeString(value)
	if err != nil {
		return sessioncatalog.Cursor{}, err
	}
	var decoded sessionCursorPayload
	if err := json.Unmarshal(payload, &decoded); err != nil {
		return sessioncatalog.Cursor{}, err
	}
	if decoded.UpdatedAt.IsZero() || !safeIdentity.MatchString(decoded.ID) {
		return sessioncatalog.Cursor{}, errors.New("invalid session cursor")
	}
	return sessioncatalog.Cursor{UpdatedAt: decoded.UpdatedAt, ID: decoded.ID, Pinned: decoded.Pinned}, nil
}

func (s *Server) patchSessionNavigation(w http.ResponseWriter, request *http.Request) {
	user, ok := s.userID(w, request)
	if !ok {
		return
	}
	id := request.PathValue("sessionID")
	if !safeIdentity.MatchString(id) {
		writeError(w, http.StatusNotFound, "not_found", "会话不存在")
		return
	}
	var patch sessioncatalog.NavigationPatch
	if err := decodeJSON(request.Body, 4<<10, &patch); err != nil ||
		(patch.Pinned == nil && patch.Archived == nil && patch.ReadThrough == nil && patch.Unread == nil) {
		writeError(w, http.StatusBadRequest, "invalid_argument", "请提供 pinned、archived、unread 或 readThrough")
		return
	}
	if patch.Unread != nil && patch.ReadThrough != nil {
		writeError(w, http.StatusBadRequest, "invalid_argument", "unread 与 readThrough 不能同时提供")
		return
	}
	if s.cfg.SessionCatalog == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "任务目录不可用")
		return
	}
	err := s.cfg.SessionCatalog.UpdateNavigation(request.Context(), s.cfg.AppName, user, id, patch)
	if errors.Is(err, sql.ErrNoRows) {
		writeError(w, http.StatusNotFound, "not_found", "会话不存在")
		return
	}
	if err != nil {
		s.internalError(w, "update session navigation", err)
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func (s *Server) storedSession(ctx context.Context, userID, sessionID string) (session.Session, error) {
	return s.recentSession(ctx, userID, sessionID, 0)
}

func (s *Server) recentSession(ctx context.Context, userID, sessionID string, limit int) (session.Session, error) {
	if !safeIdentity.MatchString(sessionID) {
		return nil, errInvalidSessionID
	}
	response, err := s.cfg.Sessions.Get(ctx, &session.GetRequest{
		AppName: s.cfg.AppName, UserID: userID, SessionID: sessionID, NumRecentEvents: limit,
	})
	if err != nil {
		return nil, err
	}
	return response.Session, nil
}

// SessionProvider returns the immutable provider selected when the conversation
// started. Sessions created before modelProvider was introduced are upgraded
// lazily by inspecting their provider-owned continuation envelope; histories
// without such an envelope are provider-neutral and safely use the default.
//
// The recorded provider is returned even when it is no longer configured:
// read paths keep displaying the original binding, and runSSE rejects the
// continuation explicitly instead of silently replaying provider-owned
// history on a different backend.
func SessionProvider(value session.Session, defaultProvider string) string {
	if model := sessionStateModel(value); model != "" {
		return model
	}
	return adkbridge.HistoryProvider(value.Events(), defaultProvider)
}

func (s *Server) sessionModel(value session.Session) string {
	return SessionProvider(value, s.defaultModel())
}

func (s *Server) getSession(w http.ResponseWriter, request *http.Request) {
	startedAt := time.Now()
	sessionID := request.PathValue("sessionID")
	requestID := request.Header.Get(sessionLoadRequestIDHeader)
	ctx := request.Context()
	var storedSessionTime, projectionTime, payloadTime, responseTime time.Duration
	var storedEvents, projectedEvents, visibleEvents int
	outcome := "invalid_user"
	if safeIdentity.MatchString(requestID) {
		var timing tukaruntime.SessionGetTiming
		ctx = context.WithValue(ctx, tukaruntime.SessionGetTimingKey{}, &timing)
		defer func() {
			total := time.Since(startedAt)
			level := slog.LevelInfo
			if total > slowSessionLoad {
				level = slog.LevelWarn
			}
			attrs := []slog.Attr{
				slog.String("request_id", requestID),
				slog.String("session_id", sessionID),
				slog.String("outcome", outcome),
				slog.Time("handler_started_at", startedAt),
				slog.Int64("total_ms", total.Milliseconds()),
				slog.Int64("stored_session_ms", storedSessionTime.Milliseconds()),
				slog.Int("stored_events", storedEvents),
				slog.Int64("projection_ms", projectionTime.Milliseconds()),
				slog.Int("projected_events", projectedEvents),
				slog.Int("visible_events", visibleEvents),
				slog.Int64("payload_ms", payloadTime.Milliseconds()),
				slog.Int64("response_write_ms", responseTime.Milliseconds()),
			}
			if timing.PoolBefore.MaxOpenConnections > 0 {
				attrs = append(attrs,
					slog.String("sqlite_pool", timing.Pool), slog.String("source", "detail"), slog.String("range", "full"),
					slog.Int64("session_lock_wait_ms", timing.LockWait.Milliseconds()),
					slog.Int("sqlite_pool_in_use_at_get_start", timing.PoolBefore.InUse),
					slog.Int64("sqlite_pool_wait_count_delta", timing.PoolAfter.WaitCount-timing.PoolBefore.WaitCount),
					slog.Int64("sqlite_pool_wait_ms_delta", (timing.PoolAfter.WaitDuration-timing.PoolBefore.WaitDuration).Milliseconds()),
				)
			}
			s.cfg.Logger.LogAttrs(ctx, level, "session_detail", attrs...)
		}()
	}
	writeStarted := time.Now()
	userID, ok := s.userID(w, request)
	if !ok {
		responseTime = time.Since(writeStarted)
		return
	}
	lookupStarted := time.Now()
	stored, err := s.storedSession(sessioncatalog.WithReadSource(ctx, "detail"), userID, sessionID)
	storedSessionTime = time.Since(lookupStarted)
	if err != nil {
		outcome = "lookup_error"
		writeStarted = time.Now()
		s.writeSessionLookupError(w, "get session", err)
		responseTime = time.Since(writeStarted)
		return
	}
	projectionStarted := time.Now()
	projection := s.projector()
	projection.restoreHostedSearches = true
	files := s.workFiles(request.Context(), userID, sessionID)
	history := stored.Events()
	sideChat := extractSideChatInfo(stored)
	skipUntilIdx := 0
	if sideChat != nil && sideChat.ForkAfterEventID != "" && request.URL.Query().Get("includeInherited") != "1" {
		for idx := 0; idx < history.Len(); idx++ {
			if ev := history.At(idx); ev != nil && ev.ID == sideChat.ForkAfterEventID {
				skipUntilIdx = idx + 1
				break
			}
		}
	}
	catalog := files.CatalogFromEvents(stored.ID(), history, "")
	storedEvents = history.Len()
	projection.preloadMedia(ctx, history)
	events := make([]EventView, 0, max(0, storedEvents-skipUntilIdx))
	for idx := skipUntilIdx; idx < history.Len(); idx++ {
		event := history.At(idx)
		if event == nil || isInternalEvent(event) {
			continue
		}
		view := projection.project(event)
		projectWorkMode(event, &view)
		if !files.AllowsPath() {
			hideWorkPaths(&view)
		}
		for j, p := range view.Parts {
			if raw, ok := p.Result.(map[string]any); ok && p.Type == "tool_result" && p.Name == "write_artifact" {
				view.Parts[j].Result = catalog.ProjectResult(files, event.ID, p.CallID, raw)
			}
		}
		if len(view.Parts) > 0 || view.Error != nil || view.Usage != nil {
			events = append(events, view)
		}
	}
	s.projectSubagentReceipts(userID, stored.ID(), events)
	visibleEvents = len(events)
	projectionTime = time.Since(projectionStarted)
	window, windowErr := sliceSessionEvents(events, request.URL.Query())
	if windowErr != nil {
		outcome = "invalid_argument"
		writeStarted = time.Now()
		writeError(w, http.StatusBadRequest, "invalid_argument", windowErr.Error())
		responseTime = time.Since(writeStarted)
		return
	}
	projectedEvents = len(window.Events)
	payloadStarted := time.Now()
	summary := summarizeEvents(stored, history)
	if summary.Model == "" {
		summary.Model = adkbridge.HistoryProvider(history, s.defaultModel())
	}
	running := s.sessionRunning(userID, stored.ID())
	payload := map[string]any{
		"session": summary,
		"events":  window.Events,
		"running": running,
	}
	if sideChat != nil {
		payload["sideChat"] = sideChat
	}
	if !running {
		if lastErr := s.runs.lastError(userID, sessionID); lastErr != nil {
			payload["lastRunError"] = lastErr
		}
	}
	payload["canCompact"] = s.cfg.ManualCompaction != nil && s.cfg.ManualCompaction.HasCompactableHistory(stored)
	live := s.runtime()
	if llm := live.Runtimes[summary.Model].MainLLM; llm != nil {
		if choice := SessionChatModel(stored); choice.ID != "" {
			payload["chatModel"] = s.chatModelView(ctx, live, llm, choice)
		}
	}
	if window.Windowed {
		payload["totalEvents"] = window.Total
		payload["eventsOffset"] = window.Offset
		payload["hasMoreEvents"] = window.Offset > 0
	}
	if lookup, ok := s.cfg.Images.(ImageDimensionLookup); ok {
		if urls := extractMarkdownRemoteImageURLs(window.Events); len(urls) > 0 {
			if dims := lookup.LookupDimensions(ctx, urls); len(dims) > 0 {
				payload["imageDimensions"] = dims
			}
		}
	}
	if early := s.runs.earlyToolResultsSnapshot(userID, sessionID); len(early) > 0 {
		payload["earlyToolResults"] = early
	}
	if s.cfg.Questions != nil {
		if err := s.addContinuation(request.Context(), payload, userID, stored.ID()); err != nil {
			s.internalError(w, "read pending question", err)
			return
		}
	}
	if s.cfg.Steer != nil {
		if pendingSteers := s.cfg.Steer.Pending(userID, stored.ID()); len(pendingSteers) > 0 {
			payload["pendingSteers"] = pendingSteers
		}
	}
	bodyBytes, marshalErr := json.Marshal(payload)
	if marshalErr != nil {
		outcome = "marshal_error"
		writeStarted = time.Now()
		writeError(w, http.StatusInternalServerError, "internal", "序列化会话失败")
		responseTime = time.Since(writeStarted)
		return
	}
	etag := formatWeakETag(bodyBytes)
	w.Header().Set("ETag", etag)
	w.Header().Set("Cache-Control", "no-store")
	writeStarted = time.Now()
	payloadTime = writeStarted.Sub(payloadStarted)
	if etagMatches(request.Header.Get("If-None-Match"), etag) {
		w.WriteHeader(http.StatusNotModified)
		responseTime = time.Since(writeStarted)
		outcome = "not_modified"
		return
	}
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.WriteHeader(http.StatusOK)
	_, _ = w.Write(bodyBytes)
	responseTime = time.Since(writeStarted)
	outcome = "ok"
}

// getRunEvents exposes a cursor-based snapshot of the active Runner stream.
// It is deliberately separate from durable session replay: partial events
// live only here, while a running=false response tells clients to perform one
// final getSession reconciliation against SessionService.
func (s *Server) getRunEvents(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok {
		return
	}
	sessionID := request.PathValue("sessionID")
	if !safeIdentity.MatchString(sessionID) {
		writeError(w, http.StatusNotFound, "not_found", "会话不存在")
		return
	}
	var cursor uint64
	if raw := strings.TrimSpace(request.URL.Query().Get("cursor")); raw != "" {
		parsed, err := strconv.ParseUint(raw, 10, 64)
		if err != nil {
			writeError(w, http.StatusBadRequest, "invalid_argument", "cursor 格式无效")
			return
		}
		cursor = parsed
	}
	if request.URL.Query().Has("runId") {
		s.readRunStream(w, request, userID, sessionID, cursor, false)
		return
	}
	events, nextCursor, running := s.runs.eventsAfter(userID, sessionID, cursor)
	if !s.allowWorkPaths(request.Context(), userID) {
		for i, v := range events {
			events[i].Parts = slices.Clone(v.Parts)
			hideWorkPaths(&events[i])
		}
	}
	s.projectSubagentReceipts(userID, sessionID, events)
	running = running || s.sessionRunning(userID, sessionID)
	if !running {
		var err error
		if lookup := s.cfg.SessionLookup; lookup != nil {
			err = lookup.CheckSession(request.Context(), s.cfg.AppName, userID, sessionID)
		} else {
			_, err = s.storedSession(request.Context(), userID, sessionID)
		}
		if err != nil {
			s.writeSessionLookupError(w, "get run events", err)
			return
		}
	}
	payload := map[string]any{
		"events": events, "nextCursor": nextCursor, "running": running,
	}
	if !running {
		if lastErr := s.runs.lastError(userID, sessionID); lastErr != nil {
			payload["error"] = lastErr
		}
	}
	if early := s.runs.earlyToolResultsSnapshot(userID, sessionID); len(early) > 0 {
		payload["earlyToolResults"] = early
	}
	if s.cfg.Questions != nil {
		if err := s.addContinuation(request.Context(), payload, userID, sessionID); err != nil {
			s.internalError(w, "read pending question", err)
			return
		}
	}
	if s.cfg.Steer != nil {
		if pendingSteers := s.cfg.Steer.Pending(userID, sessionID); len(pendingSteers) > 0 {
			payload["pendingSteers"] = pendingSteers
		}
	}
	writeJSON(w, http.StatusOK, payload)
}

func (s *Server) renameSession(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok {
		return
	}
	var input struct {
		Title string `json:"title"`
	}
	if err := decodeJSON(request.Body, 4<<10, &input); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_argument", "格式无效")
		return
	}
	title := compactText(input.Title, 100)
	if title == "" {
		writeError(w, http.StatusBadRequest, "invalid_argument", "标题不可为空")
		return
	}
	sessionID := request.PathValue("sessionID")
	if !safeIdentity.MatchString(sessionID) {
		writeError(w, http.StatusNotFound, "not_found", "会话不存在")
		return
	}
	stored, err := s.storedSession(request.Context(), userID, sessionID)
	if err != nil {
		s.writeSessionLookupError(w, "rename session lookup", err)
		return
	}
	if err := tukaruntime.RenameSession(request.Context(), s.cfg.Sessions, stored, title); err != nil {
		s.writeSessionLookupError(w, "rename session", err)
		return
	}
	updated := sessionSummary(stored)
	updated.Title = title
	if s.cfg.Events != nil {
		s.cfg.Events.Publish("session_title_updated", map[string]any{"sessionId": sessionID, "title": title})
	}
	writeJSON(w, http.StatusOK, map[string]any{"session": updated})
}

func (s *Server) deleteSession(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok {
		return
	}
	sessionID := request.PathValue("sessionID")
	if !safeIdentity.MatchString(sessionID) {
		writeError(w, http.StatusNotFound, "not_found", "会话不存在")
		return
	}
	query := request.URL.Query()
	if op := query.Get("operationId"); op != "" {
		if !s.runsEnabled() {
			runError(w, sessionrun.Conflict("disabled"))
			return
		}
		rev, e1 := strconv.ParseInt(query.Get("expectedRevision"), 10, 64)
		epoch, e2 := strconv.ParseInt(query.Get("historyEpoch"), 10, 64)
		issued, e3 := strconv.ParseInt(query.Get("issuedAt"), 10, 64)
		if e1 != nil || e2 != nil || e3 != nil || rev < 0 || epoch < 0 {
			runError(w, sessionrun.Conflict("invalid_argument"))
			return
		}
		k := s.runKey(userID, sessionID)
		cmd := sessionrun.Command{Action: "delete", Namespace: "client", ID: op, Epoch: epoch, Revision: rev, Issued: issued}
		rec, _, first, e := s.cfg.SessionRuns.Reserve(request.Context(), k, cmd)
		if e != nil {
			runError(w, e)
			return
		}
		if !first {
			if rec.State == "deleted" {
				w.WriteHeader(204)
			} else {
				runError(w, sessionrun.Conflict(rec.State))
			}
			return
		}
		defer func() { _ = s.cfg.SessionRuns.Resolve(context.Background(), k, cmd, rec, "rejected") }()
	} else if query.Has("expectedRevision") {
		runError(w, sessionrun.Conflict("invalid_argument"))
		return
	}
	release, acquired := s.turns.tryAcquire(userID, sessionID)
	if !acquired {
		writeError(w, http.StatusConflict, "session_busy", "会话正在处理另一项请求")
		return
	}
	defer release()
	releaseMutation, acquired := tukaruntime.TryAcquireSessionMutation(s.cfg.Sessions, s.cfg.AppName, userID, sessionID)
	if !acquired {
		writeError(w, http.StatusConflict, "session_busy", "会话正在处理另一项请求")
		return
	}
	defer releaseMutation()
	stored, lookupErr := s.storedSession(request.Context(), userID, sessionID)
	if lookupErr != nil {
		s.writeSessionLookupError(w, "delete session lookup", lookupErr)
		return
	}
	deleted := false
	if c := s.cfg.SessionRuns; c != nil {
		k := s.runKey(userID, sessionID)
		revision := int64(-1)
		var epoch int64
		if request.URL.Query().Has("expectedRevision") {
			var e error
			revision, e = strconv.ParseInt(request.URL.Query().Get("expectedRevision"), 10, 64)
			if e != nil {
				runError(w, e)
				return
			}
			epoch, e = strconv.ParseInt(request.URL.Query().Get("historyEpoch"), 10, 64)
			if e != nil {
				runError(w, e)
				return
			}
		}
		if e := c.DeleteBarrier(request.Context(), k, revision, epoch); e != nil {
			runError(w, e)
			return
		}
		defer func() {
			if e := c.ReleaseBarrier(context.Background(), k, deleted); e != nil {
				s.cfg.Logger.Error("delete barrier", "error", e)
			}
		}()
	}
	sideChat := extractSideChatInfo(stored)
	if sideChat == nil {
		if err := s.deleteSideChatsBeforeParent(request.Context(), userID, sessionID); err != nil {
			if errors.Is(err, tukaruntime.ErrSessionBusy) {
				writeError(w, http.StatusConflict, "session_busy", "存在正在运行的侧边会话，请稍后重试删除")
				return
			}
			s.internalError(w, "cascade delete side chats", err)
			return
		}
	}
	if m := s.cfg.Async; m != nil {
		if err := m.Retire(request.Context(), s.asyncOwner(userID, sessionID), nil, true); err != nil {
			writeError(w, 409, "session_busy", "后台任务尚未完成清理")
			return
		}
	}
	files := s.workFiles(request.Context(), userID, sessionID)
	_ = files.Catalog(stored)
	var err error
	if s.cfg.Memories != nil && usermemory.Eligible(userID) {
		err = s.cfg.Memories.DeleteSession(request.Context(), userID, sessionID)
	} else {
		err = s.cfg.Sessions.Delete(request.Context(), &session.DeleteRequest{AppName: s.cfg.AppName, UserID: userID, SessionID: sessionID})
	}
	if err != nil {
		s.internalError(w, "delete session", err)
		return
	}
	deleted = true
	if s.cfg.Steer != nil {
		s.cfg.Steer.ClearSession(userID, sessionID)
	}
	s.runs.clearLastError(userID, sessionID)
	if s.cfg.BrowserSessions != nil {
		s.cfg.BrowserSessions.CloseSession(userID, sessionID)
	}
	if s.cfg.Events != nil {
		payload := map[string]any{"sessionId": sessionID}
		if sideChat != nil {
			payload["parentSessionId"] = sideChat.ParentSessionID
		}
		s.cfg.Events.PublishForUser(userID, "session_deleted", payload)
	}
	w.WriteHeader(http.StatusNoContent)
}

// sessionRunning includes runs started by Feishu and scheduled tasks.
func (s *Server) sessionRunning(userID, sessionID string) bool {
	if guard, ok := s.cfg.Sessions.(interface {
		RunActive(string, string, string) bool
	}); ok {
		return guard.RunActive(s.cfg.AppName, userID, sessionID)
	}
	return s.runs.running(userID, sessionID)
}

// ObserveChannelRun keeps the SSE outcome and the recoverable session error in
// sync for Feishu, Weixin and scheduled tasks, even with no UI connected.
func (s *Server) ObserveChannelRun(userID, source string, turn *tukaruntime.ChannelRun) (func(*session.Event), func(error)) {
	sessionID := turn.SessionID
	a, queued := sessionrun.Current(turn.Context)
	appendEvent, unregister := s.observeExternalRun(userID, sessionID, turn.Cancel, a.ID)
	if s.cfg.Events != nil {
		payload := map[string]any{"sessionId": sessionID, "source": source}
		s.runMetadata(payload, a)
		s.cfg.Events.PublishForUser(userID, "run_started", payload)
	}
	return appendEvent, func(runErr error) {
		// Some runners stop yielding without returning an error on cancellation.
		// Check before Close, which cancels the context even on success.
		if runErr == nil {
			runErr = turn.Context.Err()
		}
		payload := map[string]any{"sessionId": sessionID, "source": source, "status": "completed"}
		if runErr == nil {
			if blocked, _ := s.cfg.Questions.Blocked(turn.Context, userID, sessionID); blocked {
				payload["status"] = hitl.WaitingForUser
			}
		}
		if runErr != nil {
			view := classifyError(runErr)
			if view.Code == string(contracts.ErrCancelled) {
				payload["status"] = "cancelled"
			} else {
				payload["status"] = "error"
				payload["error"] = &view
				s.runs.setLastError(userID, sessionID, view)
			}
		}
		unregister()
		if queued {
			turn.Close()
			return
		}
		// An early answer may already be queued. Publish the pause before
		// releasing its reservation so a late finish cannot hide the resumed run.
		if payload["status"] == hitl.WaitingForUser && s.cfg.Events != nil {
			s.cfg.Events.PublishForUser(userID, "run_finished", payload)
			turn.Close()
			return
		}
		turn.Close()
		if s.cfg.Events != nil {
			s.cfg.Events.PublishForUser(userID, "run_finished", payload)
		}
	}
}

// ObserveExternalRun records a channel-owned run (Feishu or a scheduled task)
// into the same cursor buffer that GET /run_events serves. HTTP runs already
// append through runSSE; channel runs otherwise only reserve the session lock,
// leaving /run_events with running=true and an empty event list.
// ADK's Agent runner path persists the user message before invoking the agent
// without yielding it; ObserveExternalRun backfills that real persisted user
// event (matching InvocationID, preserving its durable ID for client dedup) on
// the first model event so clients already viewing the session see the prompt.
// release detaches the stream when the run ends; subsequent append calls become
// no-ops and cannot pollute a later run on the same session.
func (s *Server) ObserveExternalRun(userID, sessionID string, cancel context.CancelFunc) (func(*session.Event), func()) {
	return s.observeExternalRun(userID, sessionID, cancel, "")
}
func (s *Server) observeExternalRun(userID, sessionID string, cancel context.CancelFunc, id string) (func(*session.Event), func()) {
	if s == nil {
		return func(*session.Event) {}, func() {}
	}
	if cancel == nil {
		cancel = func() {}
	}
	unregister, appendView := s.runs.registerStream(userID, sessionID, &activeRun{id: id, cancel: cancel, disallowSteer: true})
	projection := s.projector()
	var projectMu sync.Mutex
	seenUserInvocations := make(map[string]struct{})
	appendProjected := func(event *session.Event) {
		if event == nil || isInternalEvent(event) {
			return
		}
		view := projection.project(event)
		projectWork(s.workFiles(WithAuthScope(context.Background(), ScopeRemoteClient), userID, sessionID), event, &view)
		if len(view.Parts) == 0 && view.Error == nil && view.Usage == nil && !view.Reset {
			return
		}
		appendView(view)
	}
	appendEvent := func(event *session.Event) {
		if event == nil || isInternalEvent(event) {
			return
		}
		projectMu.Lock()
		defer projectMu.Unlock()
		if invID := event.InvocationID; invID != "" {
			if event.Author == "user" {
				seenUserInvocations[invID] = struct{}{}
			} else if _, seen := seenUserInvocations[invID]; !seen {
				seenUserInvocations[invID] = struct{}{}
				if userEvent := s.findInvocationUserEvent(userID, sessionID, invID); userEvent != nil {
					appendProjected(userEvent)
				}
			}
		}
		appendProjected(event)
	}
	return appendEvent, unregister
}

func (s *Server) findInvocationUserEvent(userID, sessionID, invocationID string) *session.Event {
	if s == nil || s.cfg.Sessions == nil || invocationID == "" {
		return nil
	}
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	resp, err := s.cfg.Sessions.Get(ctx, &session.GetRequest{
		AppName:         s.cfg.AppName,
		UserID:          userID,
		SessionID:       sessionID,
		NumRecentEvents: 4,
	})
	if err != nil || resp == nil || resp.Session == nil {
		return nil
	}
	events := resp.Session.Events()
	for i := events.Len() - 1; i >= 0; i-- {
		ev := events.At(i)
		if ev != nil && ev.Author == "user" && !isCompactionEvent(ev) && ev.InvocationID == invocationID {
			return ev
		}
	}
	return nil
}

// steerRun queues a live mid-run guidance message for an active session and
// immediately interrupts the in-flight turn (running tools or model stream)
// so the steering message is persisted visibly into the conversation and
// processed right away.
func (s *Server) steerRun(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok {
		return
	}
	sessionID := request.PathValue("sessionID")
	if !safeIdentity.MatchString(sessionID) {
		writeError(w, http.StatusNotFound, "not_found", "会话不存在")
		return
	}
	if s.cfg.Steer == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "当前服务不支持实时引导")
		return
	}
	var input struct {
		Message string `json:"message"`
		Target  string `json:"targetRunId"`
		Epoch   *int64 `json:"historyEpoch"`
		ID      string `json:"operationId"`
		Issued  int64  `json:"issuedAt"`
	}
	if err := decodeJSON(request.Body, maxMessageBytes+1024, &input); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_argument", "请求格式无效")
		return
	}
	message := strings.TrimSpace(input.Message)
	if message == "" || len(message) > maxMessageBytes {
		writeError(w, http.StatusBadRequest, "invalid_argument", "引导内容不能为空且不能超过 64 KiB")
		return
	}
	switch strings.Fields(message)[0] {
	case "/plan", "/approve", "/keep":
		writeError(w, 400, "invalid_work_command", "方案命令不能作为实时引导，请单独发送")
		return
	}
	if input.ID != "" || input.Target != "" || input.Epoch != nil {
		if !s.runsEnabled() || input.Epoch == nil || input.ID == "" || input.Target == "" {
			runError(w, sessionrun.Conflict("invalid_argument"))
			return
		}
		s.controlRun(w, request, s.runKey(userID, sessionID), sessionrun.Command{ID: input.ID, Issued: input.Issued, Action: "steer", Message: message, Target: input.Target, Epoch: *input.Epoch, Namespace: "client", Authority: s.runAuthority(request, userID)})
		return
	}
	// A storage reservation alone is not a steerable run. Register and remove
	// the stream under the same lock used to admit a steer, and interrupt only
	// the turn we actually queued it for.
	s.runs.mu.Lock()
	run := s.runs.runs[userID+"\x00"+sessionID]
	if input.Target != "" && (run == nil || run.id != input.Target) {
		s.runs.mu.Unlock()
		runError(w, sessionrun.Stale)
		return
	}
	if run == nil || run.steerClosed || run.disallowSteer {
		compacting := run != nil && run.disallowSteer
		s.runs.mu.Unlock()
		if !compacting {
			writeError(w, http.StatusConflict, "not_running", "当前会话未在运行")
		} else {
			writeError(w, http.StatusConflict, "compacting", "当前正在压缩上下文，请等待压缩完成后再发送消息")
		}
		return
	}
	msg, notify, err := s.cfg.Steer.EnqueueDeferred(userID, sessionID, message)
	interrupt := run.turnCancel
	s.runs.mu.Unlock()
	if err != nil {
		switch {
		case errors.Is(err, hitl.ErrSteerFull):
			writeError(w, http.StatusTooManyRequests, "too_many_requests", "待注入引导指令过多，请稍候")
		default:
			writeError(w, http.StatusBadRequest, "invalid_argument", err.Error())
		}
		return
	}
	notify()
	if interrupt != nil {
		interrupt(hitl.ErrSteerInterrupted)
	}
	writeJSON(w, http.StatusAccepted, map[string]any{"steer": msg})
}

// cancelRun stops the active run of one session, if any. It is idempotent:
// the client's stop button may arrive after the run already finished, so a
// missing run is still a 204.
func (s *Server) cancelRun(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok {
		return
	}
	sessionID := request.PathValue("sessionID")
	if !safeIdentity.MatchString(sessionID) {
		writeError(w, http.StatusNotFound, "not_found", "会话不存在")
		return
	}
	if s.cfg.SessionRuns != nil && request.ContentLength != 0 {
		s.runAction(w, request, "stop")
		return
	}
	if c := s.cfg.SessionRuns; c != nil {
		k := s.runKey(userID, sessionID)
		snap, e := c.Snapshot(request.Context(), k)
		if e != nil {
			runError(w, e)
			return
		}
		if snap.Active != nil {
			_, e = c.Act(request.Context(), k, sessionrun.Command{Action: "stop", Target: snap.Active.ID, ID: platform.NewUUID(request.Context()), Namespace: "legacy", Issued: time.Now().UnixMilli(), Epoch: snap.Epoch})
			if e != nil && e != sessionrun.Stale {
				runError(w, e)
				return
			}
			s.runChanged(k)
			w.WriteHeader(204)
			return
		}
		if q := s.cfg.Questions.PendingForSession(userID, sessionID); q != nil {
			if _, e = s.cfg.Questions.CancelQuestion(request.Context(), userID, sessionID, q.RequestID); e != nil {
				runError(w, e)
				return
			}
			s.wakeQuestions()
			w.WriteHeader(204)
			return
		}
		if s.runsEnabled() {
			w.WriteHeader(204)
			return
		}
	}
	if s.cfg.Steer != nil {
		s.cfg.Steer.ClearSession(userID, sessionID)
	}
	if _, err := s.cfg.Questions.Cancel(request.Context(), userID, sessionID); err != nil {
		s.internalError(w, "cancel question", err)
		return
	}
	if guard, ok := s.cfg.Sessions.(interface {
		CancelRun(string, string, string) bool
	}); ok {
		guard.CancelRun(s.cfg.AppName, userID, sessionID)
	} else {
		s.runs.cancel(userID, sessionID)
	}
	w.WriteHeader(http.StatusNoContent)
}

const interruptedToolCleanupTimeout = 10 * time.Second

// closeInterruptedToolCalls must run while this request holds the session's run
// reservation. Failure only leaves ADK to drop the open calls per prompt.
func (s *Server) closeInterruptedToolCalls(ctx context.Context, userID, sessionID string) {
	ctx, cancel := context.WithTimeout(context.WithoutCancel(ctx), interruptedToolCleanupTimeout)
	defer cancel()
	closed, err := tukaruntime.CloseInterruptedToolCalls(ctx, s.cfg.Sessions, s.cfg.AppName, userID, sessionID)
	if err != nil {
		s.cfg.Logger.WarnContext(ctx, "close interrupted tool calls", "session_id", sessionID, "error", err)
		return
	}
	if closed > 0 {
		s.cfg.Logger.InfoContext(ctx, "closed interrupted tool calls", "session_id", sessionID, "calls", closed)
	}
}

func (s *Server) closeSteerInterruptedToolCalls(ctx context.Context, userID, sessionID string, overrides map[string]map[string]any) *session.Event {
	ctx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 10*time.Second)
	defer cancel()
	ev, closed, err := tukaruntime.CloseInterruptedToolCallsEvent(
		ctx,
		s.cfg.Sessions,
		s.cfg.AppName,
		userID,
		sessionID,
		tukaruntime.SteerInterruptedToolCallMessage,
		map[string]any{"error_code": "cancelled", "interrupted_by": "steer"},
		overrides,
	)
	if err != nil {
		s.cfg.Logger.WarnContext(ctx, "close steer-interrupted tool calls", "session_id", sessionID, "error", err)
		return nil
	}
	if closed > 0 {
		s.cfg.Logger.InfoContext(ctx, "closed steer-interrupted tool calls", "session_id", sessionID, "calls", closed)
	}
	return ev
}

func (s *Server) runSSE(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok {
		return
	}
	var input RunInput
	if err := decodeJSON(request.Body, maxRunRequestBytes, &input); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_argument", "请求格式无效")
		return
	}
	s.executeTurn(request.Context(), userID, input, s.canUseMCP(request, userID), nil, w)
}

type RunInput struct {
	Async     bool       `json:"asyncTasksV1,omitempty"`
	SessionID string     `json:"sessionId"`
	ProjectID string     `json:"projectId"`
	Message   string     `json:"message"`
	Mode      string     `json:"mode,omitempty"`
	Model     string     `json:"model,omitempty"`
	ChatModel *ChatModel `json:"chatModel,omitempty"`
	Images    []struct {
		Name     string `json:"name"`
		MIMEType string `json:"mimeType"`
		Data     string `json:"data"`
		URL      string `json:"url"`
	} `json:"images,omitempty"`
	Files []struct {
		Name     string `json:"name"`
		MIMEType string `json:"mimeType"`
		URL      string `json:"url"`
	} `json:"files,omitempty"`
}

// executeTurn consumes an authenticated command, not a synthetic HTTP request.
// Only legacy calls have an HTTP sink. Durable runs project through runRegistry.
func (s *Server) executeTurn(ctx context.Context, userID string, input RunInput, mcp bool, attempt *sessionrun.Attempt, w http.ResponseWriter) {
	code := ""
	reject := func(status int, c, msg string) {
		code = c
		if w != nil {
			writeError(w, status, c, msg)
		}
	}
	message := strings.TrimSpace(input.Message)
	mode := strings.TrimSpace(input.Mode)
	if mode != "" && mode != "auto" && mode != "plan" {
		reject(http.StatusBadRequest, "invalid_argument", "无效工作模式")
		return
	}
	planMode := mode == "plan" || work.IsPlanMessage(message)
	if (message == "" && len(input.Images) == 0 && len(input.Files) == 0) || len(message) > maxMessageBytes ||
		len(input.Images) > maxImagesPerTurn || len(input.Files) > maxFilesPerTurn || len(input.Images)+len(input.Files) > maxAttachmentsTurn {
		reject(http.StatusBadRequest, "invalid_argument", "消息不能为空且不能超过 64 KiB")
		return
	}
	isNew := strings.TrimSpace(input.SessionID) == ""
	sessionID := strings.TrimSpace(input.SessionID)
	if attempt != nil {
		sessionID = attempt.Session
		isNew = attempt.Item.New
	} else if isNew {
		sessionID = platform.NewUUID(ctx)
	} else if !safeIdentity.MatchString(sessionID) {
		reject(http.StatusNotFound, "not_found", "会话不存在")
		return
	}
	if attempt == nil && s.cfg.SessionRuns != nil {
		a, e := s.cfg.SessionRuns.Claim(ctx, s.runKey(userID, sessionID), "legacy")
		if e != nil {
			reject(409, "session_busy", "会话存在待处理消息")
			return
		}
		attempt = &a
	}
	publishedRunStart := false
	runFinishStatus := "completed"
	var runFinishErr *ErrorView
	var sideChatParentID string
	publishFinish := func() {
		if publishedRunStart && s.cfg.Events != nil {
			payload := map[string]any{"sessionId": sessionID, "source": "desktop", "status": runFinishStatus}
			if attempt != nil {
				s.runMetadata(payload, *attempt)
			}
			if sideChatParentID != "" {
				payload["parentSessionId"] = sideChatParentID
			}
			if runFinishErr != nil {
				payload["error"] = runFinishErr
			}
			s.cfg.Events.PublishForUser(userID, "run_finished", payload)
		}
	}
	defer func() {
		if attempt != nil {
			if !publishedRunStart {
				runFinishStatus = "error"
				if code == "session_busy" || code == "rate_limited" {
					runFinishStatus = "deferred"
				}
			}
			if runFinishErr != nil {
				code = runFinishErr.Code
				attempt.PreviousModel = runFinishErr.PreviousModel
			}
			if !s.finishAttempt(*attempt, runFinishStatus, code) {
				return
			}
		}
		publishFinish()
	}()
	release, acquired := s.turns.tryAcquire(userID, sessionID)
	if !acquired {
		reject(http.StatusConflict, "session_busy", "会话正在处理另一条消息")
		return
	}
	defer release()
	runContext, cancel := context.WithCancel(context.WithoutCancel(ctx))
	defer cancel()
	if attempt != nil {
		s.cfg.SessionRuns.Handles.Store(attempt.ID, cancel)
		defer s.cfg.SessionRuns.Handles.Delete(attempt.ID)
		if attempt.Kind == "message" {
			runContext = sessionrun.WithInput(runContext, *attempt)
		}
	}
	stopDaemonCancel := context.AfterFunc(s.cfg.DaemonContext, cancel)
	defer stopDaemonCancel()
	if attempt != nil && attempt.Kind == "message" {
		stopWorker := context.AfterFunc(ctx, cancel)
		defer stopWorker()
		if lease, ok := ctx.Value(leaseKey{}).(asyncLease); ok {
			select {
			case <-lease.done:
				reject(403, "lease_expired", "授权已撤销")
				return
			default:
			}
			done := runContext.Done()
			go func() {
				select {
				case <-lease.done:
					cancel()
				case <-done:
				}
			}()
		}
	}
	runContext = hitl.WithMode(runContext, hitl.ModeInteractive)
	if guard, ok := s.cfg.Sessions.(interface {
		AcquireRun(string, string, string, context.CancelFunc) (func(), bool)
	}); ok {
		releaseRun, acquired := guard.AcquireRun(s.cfg.AppName, userID, sessionID, cancel)
		if !acquired {
			reject(http.StatusConflict, "session_busy", "会话正在处理另一条消息")
			return
		}
		defer releaseRun()
	}
	if !isNew {
		if blocked, err := s.cfg.Questions.Blocked(runContext, userID, sessionID); err != nil || blocked {
			reject(409, "session_busy", "请先回答或取消当前问题")
			return
		}
		s.closeInterruptedToolCalls(ctx, userID, sessionID)
	}
	defer func() {
		if runContext.Err() != nil {
			s.closeInterruptedToolCalls(runContext, userID, sessionID)
		}
	}()
	var existingSession session.Session
	if !isNew {
		preflight := sessioncatalog.WithReadSource(ctx, "run_preflight")
		limit := 0
		if s.cfg.RunnerRestoresWork {
			limit = 1
		}
		stored, lookupErr := s.recentSession(preflight, userID, sessionID, limit)
		if lookupErr == nil && limit > 0 && sessionStateModel(stored) == "" {
			// Legacy continuation signatures can occur arbitrarily far back.
			stored, lookupErr = s.storedSession(preflight, userID, sessionID)
		}
		if lookupErr != nil {
			if w != nil {
				s.writeSessionLookupError(w, "run session lookup", lookupErr)
			} else {
				reject(404, "not_found", "会话不存在")
			}
			return
		}
		existingSession = stored
		if sc := extractSideChatInfo(existingSession); sc != nil {
			sideChatParentID = sc.ParentSessionID
		}
	}
	reducedSource := sessioncatalog.ReducedToolSource(existingSession)
	if reducedSource == "" && mcp {
		runContext = mcpclient.WithChat(runContext, userID, sessionID)
	}
	if reducedSource != "" && planMode {
		reject(http.StatusBadRequest, "invalid_argument", "飞书、微信和定时任务会话不支持 Plan 模式，请切回 Auto 或新建普通会话。")
		return
	}
	projectID := strings.TrimSpace(input.ProjectID)
	live := s.runtime()
	roots := []string{live.WorkspaceDir}
	if isNew && projectID != "" {
		if s.cfg.Projects == nil {
			reject(503, "unavailable", "Project 服务未启用")
			return
		}
		p, err := s.cfg.Projects.Get(ctx, userID, projectID)
		if err != nil {
			reject(404, "not_found", "Project 不存在")
			return
		}
		roots = p.Roots
		if _, err := workspace.ResolveRoots(roots, s.cfg.WorkspaceLoader.Denied); err != nil {
			reject(400, "invalid_workspace", err.Error())
			return
		}
	} else if existingSession != nil {
		bound := workspace.SessionProject(existingSession.State())
		if projectID != "" && projectID != bound {
			reject(409, "project_locked", "任务开始后不能切换 Project")
			return
		}
	}
	requestedModel := strings.TrimSpace(input.Model)
	selectedModel := ""
	if isNew {
		selectedModel = requestedModel
		if selectedModel == "" {
			selectedModel = live.DefaultModel
		}
		if _, supported := live.Runtimes[selectedModel]; !supported {
			reject(http.StatusBadRequest, "invalid_argument", "不支持的模型")
			return
		}
	} else {
		selectedModel = SessionProvider(existingSession, live.DefaultModel)
		if requestedModel != "" && requestedModel != selectedModel {
			reject(http.StatusConflict, "model_locked", "对话开始后不能修改模型提供商")
			return
		}
		if _, supported := live.Runtimes[selectedModel]; !supported {
			reject(http.StatusConflict, "model_unavailable", "该会话使用的模型已下线，无法继续对话，请新建会话")
			return
		}
	}
	if len(live.Runtimes) == 0 {
		reject(http.StatusBadRequest, "no_models_configured", "尚未配置模型凭据，请先在设置中配置 DeepSeek、OpenCode Go、OpenAI、Grok、GCP Gemini 或三方 Responses API")
		return
	}
	modelRuntime := live.Runtimes[selectedModel]
	previous := SessionChatModel(existingSession)
	choice := previous
	if input.ChatModel != nil {
		choice = *input.ChatModel
	}
	dynamic := model.IsResponsesConnection(selectedModel)
	if (selectedModel == "opencode-go" || dynamic) && choice.ID != "" && choice.ThinkingLevel == "" {
		choice.ThinkingLevel = model.ThinkingAuto
	}
	if !choice.valid(runContext, modelRuntime.MainLLM) {
		reject(http.StatusBadRequest, "invalid_argument", "当前提供商不支持该模型或思考强度，请重新选择或恢复默认")
		return
	}
	turnChoice := choice
	if turnChoice.ID == "" && modelRuntime.MainLLM != nil {
		turnChoice = bridgeChatDefaults(modelRuntime.MainLLM)
	}
	var catalog modelCatalog
	var budget adkbridge.TurnBudget
	if selectedModel == "opencode-go" || dynamic {
		catalog = s.cfg.ModelCatalogs.runtimeCatalog(runContext, modelRuntime)
		budget = catalog.budgetFor(modelRuntime, turnChoice.ID)
		if dynamic && input.ChatModel != nil && choice.ID != "" && choice.ID != bridgeChatDefaults(modelRuntime.MainLLM).ID && catalog.lookup(choice.ID) == nil {
			reject(400, "invalid_argument", "当前连接的目录中不存在该模型")
			return
		}
		if input.ChatModel != nil && !budget.SupportsThinking(choice.ThinkingLevel) {
			reject(http.StatusBadRequest, "invalid_argument", "该模型不支持所选思考强度，请重新选择或使用模型默认")
			return
		}
	}
	if turnChoice.ID != "" {
		runContext = modelRuntime.MainLLM.WithTurnModel(runContext, turnChoice.ID, turnChoice.ThinkingLevel)
	}
	if (len(input.Images) > 0 && !modelSupportsImages(selectedModel)) || (len(input.Files) > 0 && !modelSupportsFiles(selectedModel)) {
		reject(http.StatusBadRequest, "unsupported_capability", "当前模型不支持附件输入")
		return
	}
	imageParts := make([]*genai.Part, 0, len(input.Images))
	if len(input.Images) > 0 {
		if budget.TextOnly {
			reject(http.StatusBadRequest, "unsupported_capability", "该模型未声明图片支持，请切换至支持图片的模型")
			return
		}
		var totalBytes int64
		for _, image := range input.Images {
			mimeType := strings.TrimSpace(image.MIMEType)
			switch mimeType {
			case "image/jpeg", "image/png", "image/webp", "image/gif":
			default:
				reject(http.StatusBadRequest, "invalid_argument", "仅支持 JPEG、PNG、WebP 或 GIF 图片")
				return
			}
			name := strings.TrimSpace(image.Name)
			if name == "" || len(name) > 200 {
				name = "image"
			}
			imageURL := strings.TrimSpace(image.URL)
			var imageData []byte
			var imageSize int64
			var storedURI string
			if imageURL != "" {
				if image.Data != "" || s.cfg.Media == nil {
					reject(http.StatusBadRequest, "invalid_argument", "图片 URL 无效")
					return
				}
				mediaID, ok := localmedia.ParseReference(imageURL)
				if !ok {
					reject(http.StatusBadRequest, "invalid_argument", "图片引用无效，请先通过本地媒体接口上传")
					return
				}
				obj, statErr := s.cfg.Media.Stat(ctx, mediaID)
				if statErr != nil {
					reject(http.StatusBadRequest, "invalid_argument", fmt.Sprintf("图片 %s：本地媒体不存在", name))
					return
				}
				metadata := imageMetadata{MIMEType: obj.MIMEType, Size: obj.Size, Width: obj.Width, Height: obj.Height}
				if validationErr := validateImageMetadata(metadata, mimeType, maxImageDimension(selectedModel)); validationErr != nil {
					reject(http.StatusBadRequest, "invalid_argument", fmt.Sprintf("图片 %s：%s", name, validationErr))
					return
				}
				imageSize = obj.Size
				storedURI = obj.URI
			} else {
				decoded, decodeErr := base64.StdEncoding.DecodeString(image.Data)
				if decodeErr != nil || len(decoded) == 0 || len(decoded) > maxImageBytes {
					reject(http.StatusBadRequest, "invalid_argument", "图片 Base64 无效或超过 10 MiB")
					return
				}
				imageData = decoded
				if _, validationErr := validateImageBytes(imageData, mimeType, maxImageDimension(selectedModel)); validationErr != nil {
					reject(http.StatusBadRequest, "invalid_argument", fmt.Sprintf("图片 %s：%s", name, validationErr))
					return
				}
				imageSize = int64(len(imageData))
				if s.cfg.Media != nil {
					if saved, saveErr := s.cfg.Media.Save(ctx, imageData, mimeType, name); saveErr == nil {
						storedURI = saved.URI
					}
				}
			}
			totalBytes += imageSize
			if totalBytes > maxImageTotalBytes {
				reject(http.StatusBadRequest, "invalid_argument", "图片内容无效或总大小超过 20 MiB")
				return
			}
			if storedURI != "" {
				imageParts = append(imageParts, &genai.Part{FileData: &genai.FileData{
					FileURI: storedURI, MIMEType: mimeType, DisplayName: name,
				}})
			} else {
				imageParts = append(imageParts, &genai.Part{InlineData: &genai.Blob{
					Data: imageData, MIMEType: mimeType, DisplayName: name,
				}})
			}
		}
	}
	fileParts := make([]*genai.Part, 0, len(input.Files))
	for _, file := range input.Files {
		name := strings.TrimSpace(file.Name)
		mimeType := strings.TrimSpace(file.MIMEType)
		if !supportedDocument(name, mimeType) {
			reject(http.StatusBadRequest, "invalid_argument", "仅支持 PDF、TXT/Markdown、JSON、CSV/TSV、HTML/XML/YAML 和常见代码文件")
			return
		}
		fileURL := strings.TrimSpace(file.URL)
		if s.cfg.Media == nil {
			reject(http.StatusBadRequest, "invalid_argument", "本地媒体存储未启用")
			return
		}
		mediaID, ok := localmedia.ParseReference(fileURL)
		if !ok {
			reject(http.StatusBadRequest, "invalid_argument", "文件引用无效，请先通过本地媒体接口上传")
			return
		}
		obj, statErr := s.cfg.Media.Stat(ctx, mediaID)
		if statErr != nil {
			reject(http.StatusBadRequest, "invalid_argument", "本地文件不存在")
			return
		}
		fileParts = append(fileParts, &genai.Part{FileData: &genai.FileData{
			FileURI: obj.URI, MIMEType: mimeType, DisplayName: name,
		}})
	}
	if w != nil {
		releaseRun, admitted := s.admit.acquireHTTP(w)
		if !admitted {
			return
		}
		defer releaseRun()
		if _, ok := w.(http.Flusher); !ok {
			reject(500, "unavailable", "当前服务器不支持流式响应")
			return
		}
	}
	title := deriveTitle(message)
	if message == "" {
		if len(input.Files) > 0 {
			title = "文件分析"
		} else {
			title = "图片分析"
		}
	}
	emptyChannel := sessioncatalog.IsEmptyChannel(existingSession)
	if existingSession != nil && !emptyChannel {
		title = sessionTitle(existingSession)
	}
	// The work toolset is part of the session's cache prefix, not a property
	// of the client that happens to be continuing it.
	if reducedSource == "" {
		files := s.workFiles(ctx, userID, sessionID)
		if s.cfg.RunnerRestoresWork {
			runContext = files.BeginPending(runContext)
		} else {
			runContext = files.Begin(runContext, existingSession)
		}
	}
	runContext = sessioncatalog.WithReadSource(runContext, "runner")
	initialState := map[string]any{
		sessionTitleKey: title, sessionModelKey: selectedModel,
		workspace.ProjectKey: projectID, workspace.RootsKey: roots,
		"createdAt": time.Now().UTC().Format(time.RFC3339Nano),
	}
	if modelRuntime.MainLLM != nil {
		initialState["lastChatModel"] = turnChoice.ID
	}
	if isNew && choice.ID != "" {
		maps.Copy(initialState, choice.stateDelta())
	}
	precreated := false
	if isNew && s.cfg.Sessions != nil {
		// Persist the new session before exposing sessionId over SSE so immediate
		// follow-up calls (workspace context, git status, session list) never race
		// with Runner.Run's lazy AutoCreateSession.
		if _, createErr := s.cfg.Sessions.Create(runContext, &session.CreateRequest{
			AppName: s.cfg.AppName, UserID: userID, SessionID: sessionID, State: initialState,
		}); createErr != nil {
			if w != nil {
				s.internalError(w, "create session", createErr)
			} else {
				reject(500, "create_failed", "建会话失败")
			}
			return
		}
		precreated = true
	}
	stream := &sseStreamWriter{gone: true}
	if w != nil {
		flusher := w.(http.Flusher)
		w.Header().Set("Content-Type", "text/event-stream; charset=utf-8")
		w.Header().Set("Cache-Control", "no-cache, no-transform")
		w.Header().Set("Connection", "keep-alive")
		w.WriteHeader(http.StatusOK)
		stream = &sseStreamWriter{w: w, flusher: flusher, timeout: s.cfg.SSEWriteTimeout}
	}
	defer stream.close()

	// The run is detached from the request context: a client that backgrounds
	// the app or loses connectivity must not kill the in-flight answer. The ADK
	// session service persists every event, so the client can realign through
	// getSession later. Runs last until completion, error, or explicit cancellation
	// through the cancel endpoint. Register before exposing the
	// session ID so an immediate reconnect cannot briefly observe running=false.

	if s.cfg.Steer != nil {
		defer s.cfg.Steer.ClearSession(userID, sessionID)
	}
	runID := ""
	if attempt != nil {
		runID = attempt.ID
	}
	unregister, _ := s.runs.registerStream(userID, sessionID, &activeRun{id: runID, cancel: cancel})
	defer unregister()
	if attempt != nil {
		if err := s.cfg.SessionRuns.Start(runContext, *attempt); err != nil {
			reject(409, "cancelled", "已停止")
			return
		}
		s.runChanged(attempt.Key)
	}
	publishedRunStart = true
	if s.cfg.Events != nil {
		startPayload := map[string]any{"sessionId": sessionID, "source": "desktop"}
		if attempt != nil {
			s.runMetadata(startPayload, *attempt)
		}
		if sideChatParentID != "" {
			startPayload["parentSessionId"] = sideChatParentID
		}
		s.cfg.Events.PublishForUser(userID, "run_started", startPayload)
	}
	if w != nil {
		if err := stream.writeEvent("session", map[string]any{
			"sessionId": sessionID, "title": title, "isNew": isNew, "model": selectedModel,
		}); err != nil {
			return
		}
	}
	var titleDone <-chan struct{}
	if isNew && modelRuntime.TitleGenerator != nil && len([]rune(compactText(message, maxMessageBytes))) >= titleGenerationMinRunes {
		titleDone = s.startAsyncTitleRewrite(userID, sessionID, title, modelRuntime.TitleGenerator, message, stream)
	}
	runInfo := telemetry.RunInfo{
		AppName: s.cfg.AppName, AgentName: s.cfg.AgentName,
		UserID: userID, SessionID: sessionID, System: modelRuntime.ModelSystem,
	}
	runContext, runSpans := telemetry.StartRunSpans(telemetry.ContextWithRunInfo(runContext, runInfo), runInfo, message)
	var runTokens int64
	var runOutput string
	var runErr error
	defer func() { runSpans.End(runTokens, runOutput, runErr) }()
	options := []runner.RunOption{runner.WithYieldUserMessage()}
	llm := modelRuntime.MainLLM
	projection := s.projector()
	var rejection adkbridge.SwitchRejection
	var turnDelta map[string]any
	if planMode {
		turnDelta = map[string]any{work.TurnModeKey: "plan"}
	} else if emptyChannel {
		turnDelta = map[string]any{reducedSource + "Empty": false, sessionTitleKey: title}
	}
	if len(turnDelta) > 0 {
		options = append(options, runner.WithStateDelta(turnDelta))
	}
	if isNew && !precreated {
		maps.Copy(initialState, turnDelta)
		options = append(options, runner.WithStateDelta(initialState))
	}
	if llm != nil && llm.ContextEstimator != nil {
		defaults := bridgeChatDefaults(llm)
		target := turnChoice.ID
		if target == "" {
			target = defaults.ID
		}
		last := ""
		if existingSession != nil {
			v, _ := existingSession.State().Get("lastChatModel")
			last, _ = v.(string)
		}
		old := cmp.Or(previous.ID, last, defaults.ID)
		if selectedModel != "opencode-go" && !dynamic {
			catalog = s.cfg.ModelCatalogs.runtimeCatalog(runContext, modelRuntime)
			budget.Limits = catalog.limitsFor(modelRuntime, target)
		}
		budget.PreviousModel = old
		budget.PreviousLimits = catalog.limitsFor(modelRuntime, old)
		budget.Rejection = &rejection
		if !isNew && (choice != previous || last != target) {
			delta := choice.stateDelta()
			maps.Copy(delta, turnDelta)
			delta[sessionModelKey] = selectedModel
			delta["lastChatModel"] = target
			if old != target && (budget.Limits.HasInputBudget() || budget.TextOnly) {
				var pending *tukaruntime.PendingInput
				runContext, pending = tukaruntime.StageInput(runContext, sessionID)
				options = nil // Publish the user event only after its atomic write with the selection.
				budget.AcceptSwitch = func(ic agent.InvocationContext) error {
					ev, err := pending.Commit(ic, s.cfg.Sessions, delta)
					if err != nil {
						return err
					}
					view := projection.project(ev)
					projectWork(s.workFiles(ctx, userID, sessionID), ev, &view)
					s.runs.appendEvent(userID, sessionID, view)
					if !stream.isGone() {
						_ = stream.writeEvent("event", view)
					}
					return nil
				}
			} else {
				options = append(options, runner.WithStateDelta(delta))
			}
		}
		runContext = llm.WithTurnBudget(runContext, budget)
	} else if !isNew && choice != previous {
		delta := choice.stateDelta()
		maps.Copy(delta, turnDelta)
		options = append(options, runner.WithStateDelta(delta))
	}
	content := genai.NewContentFromText(message, genai.RoleUser)
	content.Parts = append(content.Parts, imageParts...)
	content.Parts = append(content.Parts, fileParts...)
	// clientGone flips when the SSE connection breaks. The loop keeps draining
	// the runner's event iterator regardless: abandoning it would strand the
	// runner goroutine, drop persisted events, and hold the turn lock.
	stopKeepalive := stream.startKeepalive(s.cfg.SSEKeepaliveInterval)
	defer stopKeepalive()

	lease, _ := ctx.Value(leaseKey{}).(asyncLease)
	runContext = hitl.WithOrigin(runContext, hitl.Origin{AsyncLease: lease.ref, Async: input.Async && reducedSource == "", Remote: AuthScopeFromContext(ctx) == ScopeRemoteClient, Channel: "desktop", Provider: selectedModel, Model: turnChoice.ID, Thinking: string(turnChoice.ThinkingLevel), Plan: planMode, LocalAdmin: s.allowWorkPaths(ctx, userID), LocalMCP: reducedSource == "" && mcp})
	if m := s.cfg.Async; m != nil && reducedSource == "" {
		h, _ := hitl.TurnOrigin(runContext)
		origin := asynctask.Origin{Remote: h.Remote}
		if origin.Remote {
			origin.Revoked, origin.Lease = lease.done, lease.ref
		}
		var ar *asynctask.Run
		runContext, ar = m.Bind(runContext, s.asyncOwner(userID, sessionID), origin, input.Async, planMode)
		defer func() {
			ar.Finish(runContext.Err() != nil)
		}()
	}
	turn := desktopTurn{
		server: s, userID: userID, sessionID: sessionID, plan: planMode,
		projection: projection, files: s.workFiles(ctx, userID, sessionID), stream: stream,
	}
	for event, err := range turn.events(runContext, modelRuntime.Runner, content, options...) {
		if err != nil {
			runErr = err
			view := classifyError(err)
			if view.Code == string(contracts.ErrModelSwitchContext) {
				view.PreviousThinkingLevel = string(cmp.Or(previous.ThinkingLevel, bridgeChatDefaults(llm).ThinkingLevel))
				view.PreviousModel = rejection.Previous
				view.TargetModel = rejection.Target
				view.EstimatedInputTokens = rejection.Estimated
				view.MaxInputTokens = rejection.Limit
			}
			if view.Code == string(contracts.ErrCancelled) {
				runFinishStatus = "cancelled"
				s.runs.clearLastError(userID, sessionID)
			} else {
				runFinishStatus = "error"
				runFinishErr = &view
				s.runs.setLastError(userID, sessionID, view)
			}
			s.cfg.Logger.ErrorContext(runContext, "Agent run failed",
				"session_id", sessionID,
				"error_code", view.Code,
				"retryable", view.Retryable,
				"error", err,
			)
			stopKeepalive()
			if stream.isGone() {
				return
			}
			_ = stream.writeFinalEvent("error", view)
			return
		}
		if parked, err := s.cfg.Questions.Park(runContext, userID, sessionID, event); err != nil {
			s.cfg.Logger.Error("persist question checkpoint", "error", err)
		} else if parked {
			turn.paused = true
			runFinishStatus = hitl.WaitingForUser
		}
		if usage := event.UsageMetadata; usage != nil {
			runTokens += int64(usage.TotalTokenCount)
		}
		if !event.Partial && !continuation.Pending(event) && event.Content != nil && event.Content.Role == genai.RoleModel {
			runOutput = finalAnswerText(event.Content)
		}
	}
	if runContext.Err() == context.Canceled {
		runFinishStatus = "cancelled"
	}
	s.runs.clearLastError(userID, sessionID)
	stopKeepalive()
	s.waitForAsyncTitle(titleDone, titleApplyWait)
	if attempt == nil && runFinishStatus == hitl.WaitingForUser {
		publishFinish()
		publishedRunStart = false
	}
	if !stream.isGone() {
		_ = stream.writeFinalEvent("done", map[string]any{"sessionId": sessionID, "status": runFinishStatus})
	}
}

// listModels reports the conversation providers this process serves, in
// presentation order, so downstream BFFs and clients never hardcode the
// catalog. It is not user-specific: internal authentication still applies,
// but no user header is required.
func (s *Server) listModels(w http.ResponseWriter, r *http.Request) {
	live := s.runtime()
	names := live.Models
	if len(names) == 0 {
		names = make([]string, 0, len(live.Runtimes))
		for name := range live.Runtimes {
			names = append(names, name)
		}
		sort.Strings(names)
	}
	models := make([]map[string]any, 0, len(names))
	for _, name := range names {
		entry := map[string]any{
			"name":           name,
			"supportsImages": modelSupportsImages(name),
			"supportsFiles":  modelSupportsFiles(name),
		}
		if rt := live.Runtimes[name]; rt.MainLLM != nil {
			defaults := bridgeChatDefaults(rt.MainLLM)
			chat := s.chatModelView(r.Context(), live, rt.MainLLM, defaults)
			entry["chatModel"] = chat
			if model.IsResponsesConnection(name) {
				entry["displayName"] = rt.DisplayName
				entry["providerType"] = model.ProviderThirdPartyResponses
				entry["supportsImages"] = chat["supportsImages"]
			}
			if name == "opencode-go" {
				entry["supportsImages"] = s.cfg.ModelCatalogs.cachedCatalog(rt).openCodeImages(defaults.ID)
			}
		}
		models = append(models, entry)
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"defaultModel":   live.DefaultModel,
		"models":         models,
		"subagentModels": s.subagentModelsView(live),
	})
}

type SubagentModelStatus struct {
	Configured             localsettings.SubagentModelSpec `json:"configured"`
	EffectiveProvider      string                          `json:"effectiveProvider,omitempty"`
	EffectiveModel         string                          `json:"effectiveModel,omitempty"`
	EffectiveThinkingLevel model.ThinkingLevel             `json:"effectiveThinkingLevel,omitempty"`
	Fallback               bool                            `json:"fallback"`
}

func (s *Server) subagentModelsView(live RuntimeSnapshot) map[string]SubagentModelStatus {
	resolve := func(role string, spec localsettings.SubagentModelSpec) SubagentModelStatus {
		st := SubagentModelStatus{Configured: spec}
		if spec.Provider == "" {
			return st
		}
		rt, ok := live.Runtimes[spec.Provider]
		if !ok || rt.MainLLM == nil {
			st.Fallback = true
			return st
		}
		base := rt.MainLLM.Worker
		if role == "coding" {
			base = rt.MainLLM.CodingWorker
		}
		if base == nil {
			base = rt.MainLLM
		}
		id, thinking := spec.Resolve(base.Defaults())
		st.EffectiveProvider, st.EffectiveModel = spec.Provider, id
		if s.cfg.ModelCatalogs != nil && (spec.Provider == "opencode-go" || model.IsResponsesConnection(spec.Provider)) {
			catalog := s.cfg.ModelCatalogs.cachedCatalog(rt)
			if len(catalog.Models) > 0 {
				budget := catalog.budgetFor(rt, id)
				if role != "coding" {
					thinking.Level = budget.WorkerEffort(thinking.Level, spec.ThinkingLevel != "")
				}
				if !budget.SupportsThinking(thinking.Level) {
					thinking.Level = model.ThinkingAuto
				}
			}
		}
		st.EffectiveThinkingLevel = thinking.Level
		return st
	}
	return map[string]SubagentModelStatus{
		"coding":   resolve("coding", live.SubagentModels.Coding),
		"browser":  resolve("browser", live.SubagentModels.Browser),
		"computer": resolve("computer", live.SubagentModels.Computer),
	}
}

func modelSupportsImages(id string) bool {
	if model.IsResponsesConnection(id) {
		return true
	}
	switch id {
	case "openai", "grok", "deepseek", "gemini", "opencode-go":
		return true
	default:
		return false
	}
}

func modelSupportsFiles(model string) bool {
	return model == "openai" || model == "gemini"
}

func supportedDocument(name, mimeType string) bool {
	if name == "" || len(name) > 200 {
		return false
	}
	extension := strings.ToLower(filepath.Ext(name))
	expected, ok := documentContentTypes[extension]
	return ok && expected == mimeType
}

var documentContentTypes = map[string]string{
	".pdf": "application/pdf", ".md": "text/markdown", ".markdown": "text/markdown",
	".csv": "text/csv", ".tsv": "text/tsv", ".json": "application/json",
	".xml": "text/xml", ".html": "text/html", ".htm": "text/html",
	".yaml": "application/yaml", ".yml": "application/yaml",
	".txt": "text/plain", ".text": "text/plain", ".log": "text/plain", ".conf": "text/plain",
	".ini": "text/plain", ".toml": "text/plain", ".c": "text/plain", ".cc": "text/plain",
	".cpp": "text/plain", ".cxx": "text/plain", ".h": "text/plain", ".hpp": "text/plain",
	".java": "text/plain", ".kt": "text/plain", ".kts": "text/plain", ".go": "text/plain",
	".rs": "text/plain", ".py": "text/plain", ".rb": "text/plain", ".php": "text/plain",
	".swift": "text/plain", ".dart": "text/plain", ".lua": "text/plain", ".r": "text/plain",
	".js": "text/plain", ".mjs": "text/plain", ".jsx": "text/plain", ".ts": "text/plain",
	".tsx": "text/plain", ".css": "text/plain", ".sql": "text/plain", ".sh": "text/plain",
	".bash": "text/plain", ".zsh": "text/plain", ".ps1": "text/plain", ".tex": "text/plain",
}

// titleApplyWait bounds how long a fast finished run waits for an in-flight
// async title rewrite before emitting the done frame and letting the worker
// finish in the background. Long-running tasks normally finish title rewriting
// mid-run and experience zero wait here.
var titleApplyWait = 5 * time.Second

// startAsyncTitleRewrite runs title generation, persistence, SSE streaming, and
// global event notification concurrently with the active agent run so long
// tasks (such as browser/computer subagent runs) get their rewritten title as
// soon as the title model responds instead of waiting for the full run to end.
// The daemon context keeps generation and persistence alive after an SSE client
// disconnect or a fast run completion.
func (s *Server) startAsyncTitleRewrite(
	userID, sessionID, initialTitle string,
	generator *TitleGenerator,
	message string,
	stream *sseStreamWriter,
) <-chan struct{} {
	done := make(chan struct{})
	go func() {
		defer close(done)
		title, err := s.generateTitleWithRetry(generator, message)
		if err != nil {
			if !errors.Is(err, context.Canceled) {
				s.cfg.Logger.Warn("session title generation failed", "session", sessionID, "error", err)
			}
			return
		}
		persistCtx, cancel := context.WithTimeout(s.cfg.DaemonContext, 10*time.Second)
		defer cancel()
		persisted, err := s.persistGeneratedTitle(persistCtx, userID, sessionID, initialTitle, title)
		if err != nil {
			s.cfg.Logger.Warn("persist generated session title", "session", sessionID, "error", err)
			return
		}
		if !persisted {
			return
		}
		if stream != nil {
			_ = stream.writeEvent("session", map[string]any{
				"sessionId": sessionID, "title": title, "isNew": false,
			})
		}
		if s.cfg.Events != nil {
			s.cfg.Events.Publish("session_title_updated", map[string]any{
				"sessionId": sessionID, "title": title,
			})
		}
	}()
	return done
}

func (s *Server) generateTitleWithRetry(generator *TitleGenerator, message string) (string, error) {
	if generator == nil {
		return "", fmt.Errorf("title generator is required")
	}
	title, err := generator.Generate(s.cfg.DaemonContext, message)
	if err == nil || !shouldRetryTitle(err) || s.cfg.DaemonContext.Err() != nil {
		return title, err
	}
	s.cfg.Logger.Info("retrying session title generation", "error", err)
	return generator.Generate(s.cfg.DaemonContext, message)
}

func (s *Server) waitForAsyncTitle(done <-chan struct{}, wait time.Duration) {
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
	case <-s.cfg.DaemonContext.Done():
	case <-timer.C:
	}
}

func (s *Server) persistGeneratedTitle(ctx context.Context, userID, sessionID, expectedInitialTitle, title string) (bool, error) {
	return tukaruntime.UpdateGeneratedTitle(ctx, s.cfg.Sessions, s.cfg.AppName, userID, sessionID, expectedInitialTitle, title)
}

// finalAnswerText concatenates the non-thought text parts of a completed
// model response; it feeds the gen_ai.output attribute of the run span.
func finalAnswerText(content *genai.Content) string {
	var text strings.Builder
	for _, part := range content.Parts {
		if part != nil && !part.Thought && part.Text != "" {
			text.WriteString(part.Text)
		}
	}
	return text.String()
}

func classifyError(err error) ErrorView {
	view := ErrorView{Code: "internal", Message: "Agent 运行失败"}
	if errors.Is(err, context.DeadlineExceeded) {
		view.Code, view.Message, view.Retryable = "timeout", "模型响应超时，请稍后重试。", true
	} else if errors.Is(err, context.Canceled) {
		view.Code, view.Message = "cancelled", "请求已取消。"
	} else if isMaxLLMCallsError(err) {
		view.Code, view.Message = string(contracts.ErrBudgetExceeded), "本轮已达到配置的模型调用上限，请继续发送消息以接着执行。"
	} else if err != nil {
		code := contracts.CodeOf(err)
		if code != contracts.ErrInternal {
			view.Code = string(code)
		}
		var providerError *contracts.Error
		if errors.As(err, &providerError) {
			view.Retryable = providerError.Retryable
			if userMsg, _ := providerError.Details[contracts.ErrorDetailUserMessage].(string); strings.TrimSpace(userMsg) != "" {
				view.Message = userMsg
				return view
			}
		}
		switch code {
		case contracts.ErrUnavailable:
			view.Message = "模型上游服务暂时不可用或连接中断，请稍后重试。"
			view.Retryable = true
		case contracts.ErrRateLimited:
			view.Message = "模型上游请求过多，请稍后重试。"
			view.Retryable = true
		case contracts.ErrTimeout:
			view.Message = "模型上游响应超时，请稍后重试。"
			view.Retryable = true
		case contracts.ErrAuthRequired:
			view.Message = "模型服务鉴权失败，请联系管理员检查上游凭据。"
		case contracts.ErrPermissionDenied:
			view.Message = "模型服务拒绝了当前请求，请联系管理员检查上游权限。"
		case contracts.ErrInvalidArgument:
			view.Message = "模型服务未接受当前请求，请调整内容后重试。"
		case contracts.ErrOutputLimit:
			view.Message = "回答达到模型输出上限，请缩小问题范围后重试。"
		case contracts.ErrProviderProtocol:
			if resilience.IsRepetitionLoopError(err) {
				view.Message = "模型输出陷入重复循环，已自动中止，请重试或换个表述继续。"
				view.Retryable = true
			} else if view.Retryable {
				view.Message = "模型上游响应流意外中断，请稍后重试。"
			} else {
				view.Message = "模型上游返回了无法识别的响应。"
			}
		case contracts.ErrUnsupportedCapability:
			view.Message = "当前模型不支持这项请求能力。"
		case contracts.ErrBudgetExceeded:
			view.Message = "本次请求超出模型资源预算，请缩小问题范围后重试。"
		case contracts.ErrModelSwitchContext:
			if providerError != nil {
				view.Message = providerError.Message
			}
		case contracts.ErrCancelled:
			view.Message = "请求已取消。"
		}
	}
	return view
}

func isMaxLLMCallsError(err error) bool {
	if err == nil {
		return false
	}
	lower := strings.ToLower(err.Error())
	return strings.Contains(lower, "max number of llm calls exceeded") ||
		strings.Contains(lower, "max llm calls")
}

func (s *Server) internalError(w http.ResponseWriter, operation string, err error) {
	s.cfg.Logger.Error(operation, "error", err)
	writeError(w, http.StatusInternalServerError, "internal", "服务暂时不可用")
}

func isSessionNotFound(err error) bool {
	if err == nil {
		return false
	}
	if errors.Is(err, session.ErrNotFound) || errors.Is(err, gorm.ErrRecordNotFound) || errors.Is(err, errInvalidSessionID) {
		return true
	}
	// ADK v2.5.0 wraps Get/AppendEvent with session.ErrNotFound. Keep the
	// historical in-memory message shape as a fallback for older embeddings
	// and tests that construct the error by hand.
	message := err.Error()
	return strings.HasPrefix(message, "session ") && strings.HasSuffix(message, " not found")
}

func (s *Server) writeSessionLookupError(w http.ResponseWriter, operation string, err error) {
	if isSessionNotFound(err) {
		writeError(w, http.StatusNotFound, "not_found", "会话不存在")
		return
	}
	s.internalError(w, operation, err)
}

func decodeJSON(body io.Reader, limit int64, destination any) error {
	decoder := json.NewDecoder(io.LimitReader(body, limit+1))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(destination); err != nil {
		return err
	}
	if err := decoder.Decode(&struct{}{}); err != io.EOF {
		return fmt.Errorf("request must contain one JSON value")
	}
	return nil
}

func writeJSON(w http.ResponseWriter, status int, value any) {
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(value)
}

func writeError(w http.ResponseWriter, status int, code, message string) {
	writeJSON(w, status, ErrorView{Code: code, Message: message})
}

func writeSSE(w http.ResponseWriter, flusher http.Flusher, timeout time.Duration, event string, value any) error {
	payload, err := json.Marshal(value)
	if err != nil {
		return err
	}
	return writeSSEFrame(w, flusher, timeout, fmt.Sprintf("event: %s\ndata: %s\n\n", event, payload))
}

func writeSSEComment(w http.ResponseWriter, flusher http.Flusher, timeout time.Duration, comment string) error {
	return writeSSEFrame(w, flusher, timeout, fmt.Sprintf(": %s\n\n", comment))
}

func writeSSEFrame(w http.ResponseWriter, flusher http.Flusher, timeout time.Duration, frame string) error {
	controller := http.NewResponseController(w)
	deadlineSupported := false
	if timeout > 0 {
		err := controller.SetWriteDeadline(time.Now().Add(timeout))
		if err != nil && !errors.Is(err, http.ErrNotSupported) {
			return err
		}
		deadlineSupported = err == nil
	}
	if deadlineSupported {
		defer func() { _ = controller.SetWriteDeadline(time.Time{}) }()
	}
	if _, err := io.WriteString(w, frame); err != nil {
		return err
	}
	if err := controller.Flush(); err != nil {
		if !errors.Is(err, http.ErrNotSupported) {
			return err
		}
		flusher.Flush()
	}
	return nil
}

type sseStreamWriter struct {
	mu               sync.Mutex
	w                http.ResponseWriter
	flusher          http.Flusher
	timeout          time.Duration
	gone             bool
	keepaliveStopped bool
	closed           bool
}

func (s *sseStreamWriter) isGone() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.gone || s.closed
}

func (s *sseStreamWriter) close() {
	s.mu.Lock()
	s.keepaliveStopped = true
	s.closed = true
	s.gone = true
	s.mu.Unlock()
}

func (s *sseStreamWriter) writeEvent(event string, value any) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.gone || s.closed {
		return io.ErrClosedPipe
	}
	err := writeSSE(s.w, s.flusher, s.timeout, event, value)
	if err != nil {
		s.gone = true
	}
	return err
}

// writeFinalEvent writes the terminal SSE frame (done/error) and seals the
// writer atomically so concurrent emitters (such as async title rewriting) can
// never emit a frame after the terminal frame or after the HTTP handler returns.
func (s *sseStreamWriter) writeFinalEvent(event string, value any) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.gone || s.closed {
		s.closed = true
		s.gone = true
		return io.ErrClosedPipe
	}
	err := writeSSE(s.w, s.flusher, s.timeout, event, value)
	s.closed = true
	s.gone = true
	return err
}

func (s *sseStreamWriter) writePing() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.gone || s.keepaliveStopped || s.closed {
		return false
	}
	if err := writeSSEComment(s.w, s.flusher, s.timeout, "ping"); err != nil {
		s.gone = true
		return false
	}
	return true
}

func (s *sseStreamWriter) startKeepalive(interval time.Duration) func() {
	if interval <= 0 {
		return func() {}
	}
	stopCh := make(chan struct{})
	doneCh := make(chan struct{})
	var stopOnce sync.Once
	go func() {
		defer close(doneCh)
		ticker := time.NewTicker(interval)
		defer ticker.Stop()
		for {
			select {
			case <-stopCh:
				return
			case <-ticker.C:
				if !s.writePing() {
					return
				}
			}
		}
	}()
	return func() {
		stopOnce.Do(func() {
			s.mu.Lock()
			s.keepaliveStopped = true
			s.mu.Unlock()
			close(stopCh)
			<-doneCh
		})
	}
}
