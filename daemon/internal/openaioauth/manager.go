package openaioauth

import (
	"context"
	"crypto/rsa"
	"crypto/subtle"
	"encoding/json"
	"errors"
	"fmt"
	"html"
	"io"
	"log/slog"
	"net"
	"net/http"
	"net/url"
	"regexp"
	"strings"
	"sync"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/hostenv"
	"github.com/google/uuid"
)

const (
	defaultFlowTimeout  = 5 * time.Minute
	defaultRefreshLead  = 5 * time.Minute
	minExpiryBuffer     = 15 * time.Second
	discoveryCacheTTL   = 30 * time.Minute
	jwksCacheTTL        = 15 * time.Minute
	maxTokenRespBytes   = 1 << 20
	callbackPath        = "/auth/callback"
	defaultAppNameHint  = "Tuka"
	defaultCallbackAddr = "127.0.0.1:0"

	// DefaultBackgroundRefreshInterval is the default low-frequency sweep interval
	// for keeping active and idle/backup ChatGPT OAuth accounts fresh.
	// Sweeps check in-memory expiry/age first and only make network calls for due accounts.
	DefaultBackgroundRefreshInterval = 30 * time.Minute
	defaultBackgroundInitialDelay    = 15 * time.Second
	defaultBackgroundMaxRefreshAge   = 3 * 24 * time.Hour

	PendingModeAdd    = "add"
	PendingModeReauth = "reauth"
)

// ErrAccountNotFound is returned when an operation targets a ChatGPT account ID that does not exist.
var ErrAccountNotFound = errors.New("未找到指定的 ChatGPT 账号")

// Config configures the local Sign in with ChatGPT OAuth manager.
type Config struct {
	DataDir      string
	StorePath    string
	AppName      string
	Issuer       string
	Resource     string
	CallbackAddr string
	FlowTimeout  time.Duration
	RefreshLead  time.Duration
	// BackgroundRefreshInterval enables a low-frequency background sweep that refreshes
	// due/stale tokens across all signed-in accounts (including idle backup accounts).
	// Zero or negative disables the background loop.
	BackgroundRefreshInterval time.Duration
	// BackgroundRefreshInitialDelay waits before the first background sweep after startup.
	// Defaults to 15 seconds when BackgroundRefreshInterval > 0.
	BackgroundRefreshInitialDelay time.Duration
	// BackgroundRefreshMaxAge proactively rotates an idle account's refresh token once
	// its UpdatedAt exceeds this age (while still honoring earliest_refresh_at).
	// Defaults to 3 days when BackgroundRefreshInterval > 0.
	BackgroundRefreshMaxAge time.Duration
	HTTPClient              *http.Client
	Logger                  *slog.Logger
	Now                     func() time.Time
	// ApplyAccount runs after credential persistence, outside the manager lock.
	// Only a login or explicit switch may activate OAuth over an API key.
	ApplyAccount func(Status, bool) error
	// OnChange is invoked synchronously whenever the OAuth status transitions
	// (callback completed/failed, account switch, refresh invalid_grant, logout, etc.).
	OnChange func(Status)
}

// AccountSummary is the secret-redacted state of one signed-in ChatGPT account.
type AccountSummary struct {
	ID               string `json:"id"`
	Active           bool   `json:"active"`
	PlanUsageGranted bool   `json:"planUsageGranted"`
	Sub              string `json:"sub,omitempty"`
	ChatGPTAccountID string `json:"chatgptAccountId,omitempty"`
	Email            string `json:"email,omitempty"`
	Name             string `json:"name,omitempty"`
	PlanType         string `json:"planType,omitempty"`
	ExpiresAt        string `json:"expiresAt,omitempty"`
	NeedsReauth      bool   `json:"needsReauth"`
	LastError        string `json:"lastError,omitempty"`
	UpdatedAt        string `json:"updatedAt,omitempty"`
}

// Status is the secret-redacted OAuth state returned to desktop UI and SSE subscribers.
// Top-level account fields mirror the currently active account for backward compatibility.
type Status struct {
	RemoteCallback   bool             `json:"-"`
	Connected        bool             `json:"connected"`
	PlanUsageGranted bool             `json:"planUsageGranted"`
	ActiveAccountID  string           `json:"activeAccountId,omitempty"`
	Email            string           `json:"email,omitempty"`
	Name             string           `json:"name,omitempty"`
	PlanType         string           `json:"planType,omitempty"`
	ExpiresAt        string           `json:"expiresAt,omitempty"`
	NeedsReauth      bool             `json:"needsReauth"`
	Pending          bool             `json:"pending"`
	PendingMode      string           `json:"pendingMode,omitempty"`
	PendingAccountID string           `json:"pendingAccountId,omitempty"`
	FlowID           string           `json:"flowId,omitempty"`
	FlowExpiresAt    string           `json:"flowExpiresAt,omitempty"`
	LastError        string           `json:"lastError,omitempty"`
	RestartRequired  bool             `json:"restartRequired,omitempty"`
	Silent           bool             `json:"silent,omitempty"`
	Accounts         []AccountSummary `json:"accounts,omitempty"`
	// AccountSelection changes on login, logout and account switches, including
	// A → B → A while a catalog request is using B's token.
	AccountSelection uint64 `json:"-"`
}

// StartOptions customizes how an OAuth authorization flow is initiated.
type StartOptions struct {
	CallbackPort uint16
	// AccountID re-authorizes a specific stored account (reusing its client_id and login_hint).
	AccountID string
	// AddAccount registers a fresh dynamic client to add another ChatGPT account.
	AddAccount bool
}

// StartResult is returned by POST /api/chat/auth/openai/start.
type StartResult struct {
	FlowID       string `json:"flowId"`
	AuthorizeURL string `json:"authorizeUrl"`
	ExpiresAt    string `json:"expiresAt"`
}

var safeClientIDPattern = regexp.MustCompile(`^[a-zA-Z0-9_-]{1,200}$`)

type pendingFlow struct {
	remote          bool
	id              string
	mode            string
	targetAccountID string
	state           string
	nonce           string
	verifier        string
	boundAddr       string
	redirectURI     string
	initialClientID string
	expiresAt       time.Time
	server          *http.Server
	cancel          context.CancelFunc
}

type Manager struct {
	cfg        Config
	storePath  string
	httpClient *http.Client
	logger     *slog.Logger
	now        func() time.Time

	mu               sync.Mutex
	record           Record
	flowError        string
	pending          *pendingFlow
	discovery        *cachedDiscovery
	jwks             *cachedJWKS
	accountVersions  map[string]uint64
	accountSelection uint64

	// accountLocks serializes token refresh/logout per account ID so concurrent LLM calls
	// and background sweeps never reuse a rotated token on the same account, while a slow
	// backup-account refresh never blocks the active account and lock waits honor ctx cancellation.
	accountLocks map[string]chan struct{}

	bgCancel context.CancelFunc
	bgDone   chan struct{}
}

type cachedDiscovery struct {
	doc       discoveryDocument
	fetchedAt time.Time
}

type cachedJWKS struct {
	byKid     map[string]*rsa.PublicKey
	all       []*rsa.PublicKey
	fetchedAt time.Time
}

// NewManager creates an OAuth manager backed by <dataDir>/openai-oauth.json.
func NewManager(cfg Config) (*Manager, error) {
	storePath := strings.TrimSpace(cfg.StorePath)
	if storePath == "" {
		if strings.TrimSpace(cfg.DataDir) == "" {
			return nil, fmt.Errorf("openaioauth requires DataDir or StorePath")
		}
		storePath = DefaultStorePath(cfg.DataDir)
	}
	if strings.TrimSpace(cfg.AppName) == "" {
		cfg.AppName = defaultAppNameHint
	}
	if strings.TrimSpace(cfg.Issuer) == "" {
		cfg.Issuer = DefaultIssuer
	}
	if strings.TrimSpace(cfg.Resource) == "" {
		cfg.Resource = DefaultResource
	}
	if strings.TrimSpace(cfg.CallbackAddr) == "" {
		cfg.CallbackAddr = defaultCallbackAddr
	}
	if cfg.FlowTimeout <= 0 {
		cfg.FlowTimeout = defaultFlowTimeout
	}
	if cfg.RefreshLead <= 0 {
		cfg.RefreshLead = defaultRefreshLead
	}
	if cfg.BackgroundRefreshInterval > 0 {
		if cfg.BackgroundRefreshInitialDelay < 0 {
			cfg.BackgroundRefreshInitialDelay = 0
		} else if cfg.BackgroundRefreshInitialDelay == 0 {
			cfg.BackgroundRefreshInitialDelay = defaultBackgroundInitialDelay
		}
		if cfg.BackgroundRefreshMaxAge <= 0 {
			cfg.BackgroundRefreshMaxAge = defaultBackgroundMaxRefreshAge
		}
	}
	client := cfg.HTTPClient
	if client == nil {
		var transport http.RoundTripper
		if defaultTr, ok := http.DefaultTransport.(*http.Transport); ok && defaultTr != nil {
			cloned := defaultTr.Clone()
			cloned.Proxy = hostenv.ProxyFromEnvironment
			hostenv.RegisterProxyTransport(cloned)
			transport = cloned
		}
		client = &http.Client{Transport: transport, Timeout: 30 * time.Second}
	} else {
		copied := *client
		client = &copied
	}
	// Never forward Authorization or OAuth secrets across redirects.
	client.CheckRedirect = func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }
	logger := cfg.Logger
	if logger == nil {
		logger = slog.Default()
	}
	nowFn := cfg.Now
	if nowFn == nil {
		nowFn = time.Now
	}

	rec, err := LoadRecord(storePath)
	if err != nil {
		return nil, err
	}
	mgr := &Manager{
		cfg:             cfg,
		storePath:       storePath,
		httpClient:      client,
		logger:          logger,
		now:             nowFn,
		record:          rec,
		accountVersions: make(map[string]uint64),
		accountLocks:    make(map[string]chan struct{}),
	}
	if cfg.BackgroundRefreshInterval > 0 {
		mgr.startBackgroundRefresh()
	}
	return mgr, nil
}

// Status returns a secret-redacted snapshot of the current OAuth state.
func (m *Manager) Status() Status {
	m.mu.Lock()
	defer m.mu.Unlock()
	return m.statusLocked()
}

func (m *Manager) statusLocked() Status {
	m.record.Normalize()
	rec := m.record

	accounts := make([]AccountSummary, 0, len(rec.Accounts))
	for _, acct := range rec.Accounts {
		summary := AccountSummary{
			ID:               acct.ID,
			Active:           acct.ID == rec.ActiveAccountID,
			PlanUsageGranted: acct.IsConnected() && HasPlanUsageScope(acct.GrantedScopes),
			Sub:              acct.Account.Sub,
			ChatGPTAccountID: acct.Account.ChatGPTAccountID,
			Email:            acct.Account.Email,
			Name:             acct.Account.Name,
			PlanType:         acct.Account.PlanType,
			NeedsReauth:      acct.NeedsReauth,
			LastError:        acct.LastError,
		}
		if !acct.ExpiresAt.IsZero() {
			summary.ExpiresAt = acct.ExpiresAt.UTC().Format(time.RFC3339)
		}
		if !acct.UpdatedAt.IsZero() {
			summary.UpdatedAt = acct.UpdatedAt.UTC().Format(time.RFC3339)
		}
		accounts = append(accounts, summary)
	}

	st := Status{
		Accounts:         accounts,
		AccountSelection: m.accountSelection,
	}
	if active, ok := rec.ActiveAccount(); ok {
		connected := active.IsConnected()
		st.Connected = connected
		st.PlanUsageGranted = connected && HasPlanUsageScope(active.GrantedScopes)
		st.ActiveAccountID = active.ID
		st.Email = active.Account.Email
		st.Name = active.Account.Name
		st.PlanType = active.Account.PlanType
		st.NeedsReauth = active.NeedsReauth
		st.LastError = active.LastError
		if !active.ExpiresAt.IsZero() {
			st.ExpiresAt = active.ExpiresAt.UTC().Format(time.RFC3339)
		}
	} else {
		st.LastError = rec.LastError
	}
	if strings.TrimSpace(m.flowError) != "" {
		st.LastError = m.flowError
	}
	if m.pending != nil {
		st.Pending = true
		st.PendingMode = m.pending.mode
		st.PendingAccountID = m.pending.targetAccountID
		st.FlowID = m.pending.id
		st.FlowExpiresAt = m.pending.expiresAt.UTC().Format(time.RFC3339)
	}
	return st
}

// HasUsableCredentials reports whether the active local OAuth account can authenticate plan requests.
func (m *Manager) HasUsableCredentials() bool {
	m.mu.Lock()
	defer m.mu.Unlock()
	return IsUsable(m.record)
}

// Start launches a temporary loopback callback server using default options
// (re-authorizing the active account if one exists, or registering a new account otherwise).
func (m *Manager) Start(ctx context.Context) (StartResult, error) {
	return m.StartWithOptions(ctx, StartOptions{})
}

// StartWithOptions launches a temporary loopback callback server and returns the OpenAI authorization URL.
func (m *Manager) StartWithOptions(ctx context.Context, opts StartOptions) (StartResult, error) {
	doc := m.getDiscovery(ctx)

	verifier, challenge, err := generatePKCE()
	if err != nil {
		return StartResult{}, fmt.Errorf("generate PKCE verifier: %w", err)
	}
	state, err := randomBase64URL(24)
	if err != nil {
		return StartResult{}, fmt.Errorf("generate OAuth state: %w", err)
	}
	nonce, err := randomBase64URL(24)
	if err != nil {
		return StartResult{}, fmt.Errorf("generate OIDC nonce: %w", err)
	}

	// A remote login listens on the initiating desktop, never on the target.
	var ln net.Listener
	boundAddr := fmt.Sprintf("127.0.0.1:%d", opts.CallbackPort)
	if opts.CallbackPort == 0 {
		ln, err = net.Listen("tcp", m.cfg.CallbackAddr)
		if err != nil {
			return StartResult{}, fmt.Errorf("listen loopback callback: %w", err)
		}
		boundAddr = ln.Addr().String()
	}
	redirectURI := "http://" + boundAddr + callbackPath

	m.mu.Lock()
	m.record.Normalize()
	var (
		mode             string
		targetAccountID  string
		existingClientID string
		existingEmail    string
		needsReconsent   bool
		forceLoginPrompt bool
	)
	targetReq := strings.TrimSpace(opts.AccountID)
	switch {
	case opts.AddAccount:
		mode = PendingModeAdd
		forceLoginPrompt = len(m.record.Accounts) > 0
	case targetReq != "":
		acct, idx := m.record.FindAccount(targetReq)
		if idx < 0 {
			m.mu.Unlock()
			if ln != nil {
				_ = ln.Close()
			}
			return StartResult{}, ErrAccountNotFound
		}
		mode = PendingModeReauth
		targetAccountID = acct.ID
		existingClientID = strings.TrimSpace(acct.ClientID)
		existingEmail = strings.TrimSpace(acct.Account.Email)
		needsReconsent = existingClientID != "" && (!HasPlanUsageScope(acct.GrantedScopes) || acct.NeedsReauth)
	default:
		if active, ok := m.record.ActiveAccount(); ok {
			mode = PendingModeReauth
			targetAccountID = active.ID
			existingClientID = strings.TrimSpace(active.ClientID)
			existingEmail = strings.TrimSpace(active.Account.Email)
			needsReconsent = existingClientID != "" && (!HasPlanUsageScope(active.GrantedScopes) || active.NeedsReauth)
		} else {
			mode = PendingModeAdd
			existingClientID = strings.TrimSpace(m.record.ClientID)
		}
	}

	if m.pending != nil {
		m.stopPendingLocked(m.pending)
	}
	if strings.TrimSpace(m.record.HostID) == "" {
		m.record.HostID = "urn:uuid:" + uuid.NewString()
		m.record.UpdatedAt = m.now().UTC()
		if saveErr := SaveRecord(m.storePath, m.record); saveErr != nil {
			m.mu.Unlock()
			if ln != nil {
				_ = ln.Close()
			}
			return StartResult{}, saveErr
		}
	}
	hostID := m.record.HostID
	flowID := uuid.NewString()
	expiresAt := m.now().UTC().Add(m.cfg.FlowTimeout)

	flowCtx, flowCancel := context.WithTimeout(context.Background(), m.cfg.FlowTimeout)
	mux := http.NewServeMux()
	srv := &http.Server{
		Handler:           mux,
		ReadHeaderTimeout: 10 * time.Second,
	}
	flow := &pendingFlow{
		remote:          opts.CallbackPort != 0,
		id:              flowID,
		mode:            mode,
		targetAccountID: targetAccountID,
		state:           state,
		nonce:           nonce,
		verifier:        verifier,
		boundAddr:       boundAddr,
		redirectURI:     redirectURI,
		initialClientID: existingClientID,
		expiresAt:       expiresAt,
		server:          srv,
		cancel:          flowCancel,
	}
	m.pending = flow
	m.flowError = ""
	if len(m.record.Accounts) == 0 {
		m.record.LastError = ""
	}
	m.mu.Unlock()

	mux.HandleFunc("GET "+callbackPath, func(w http.ResponseWriter, r *http.Request) {
		m.handleCallback(flow, w, r)
	})

	go func() {
		if flow.remote {
			return
		}
		if serveErr := srv.Serve(ln); serveErr != nil && !errors.Is(serveErr, http.ErrServerClosed) {
			m.logger.Warn("openai oauth callback server stopped", "error", serveErr)
		}
	}()
	go func() {
		<-flowCtx.Done()
		m.expireFlow(flow)
	}()

	q := url.Values{}
	q.Set("response_type", "code")
	q.Set("redirect_uri", redirectURI)
	q.Set("scope", strings.Join(defaultScopes, " "))
	q.Set("resource", m.cfg.Resource)
	q.Set("code_challenge", challenge)
	q.Set("code_challenge_method", "S256")
	q.Set("state", state)
	q.Set("nonce", nonce)
	q.Set("ext_agent_host_id", hostID)
	if existingClientID == "" {
		q.Set("client_id", DynamicAgentClientID)
		q.Set("agent_name_hint", m.cfg.AppName)
		if forceLoginPrompt {
			q.Set("prompt", "login")
		}
	} else {
		q.Set("client_id", existingClientID)
		if existingEmail != "" {
			q.Set("login_hint", existingEmail)
		}
		if needsReconsent {
			q.Set("prompt", "consent")
		}
	}

	authorizeURL := doc.AuthorizationEndpoint + "?" + q.Encode()
	return StartResult{
		FlowID:       flowID,
		AuthorizeURL: authorizeURL,
		ExpiresAt:    expiresAt.Format(time.RFC3339),
	}, nil
}

// SwitchAccount sets the active ChatGPT account used for subsequent OpenAI API calls.
func (m *Manager) SwitchAccount(accountID string, remote bool) (Status, error) {
	targetID := strings.TrimSpace(accountID)
	if targetID == "" {
		return Status{}, contracts.E(contracts.ErrInvalidArgument, "accountId 不能为空", nil)
	}

	m.mu.Lock()
	m.record.Normalize()
	_, idx := m.record.FindAccount(targetID)
	if idx < 0 {
		m.mu.Unlock()
		return Status{}, ErrAccountNotFound
	}
	if m.record.ActiveAccountID != targetID || m.flowError != "" {
		prevActive := m.record.ActiveAccountID
		prevUpdated := m.record.UpdatedAt
		m.record.ActiveAccountID = targetID
		m.record.UpdatedAt = m.now().UTC()
		m.record.Normalize()
		if err := SaveRecord(m.storePath, m.record); err != nil {
			m.record.ActiveAccountID = prevActive
			m.record.UpdatedAt = prevUpdated
			m.record.Normalize()
			m.mu.Unlock()
			return Status{}, err
		}
		if prevActive != targetID {
			m.accountSelection++
		}
		m.flowError = ""
	}
	status := m.statusLocked()
	m.mu.Unlock()

	status.RemoteCallback = remote
	return status, m.accountChanged(status, true)
}

// Cancel aborts any active authorization flow and closes its temporary listener.
func (m *Manager) Cancel(remote bool) bool {
	m.mu.Lock()
	if m.pending == nil {
		m.mu.Unlock()
		return false
	}
	flow := m.pending
	m.stopPendingLocked(flow)
	status := m.statusLocked()
	m.mu.Unlock()
	status.RemoteCallback = remote || flow.remote
	m.notifyChange(status)
	return true
}

// Close shuts down any active callback listener and background refresh worker on daemon exit.
func (m *Manager) Close() {
	m.mu.Lock()
	if m.pending != nil {
		m.stopPendingLocked(m.pending)
	}
	bgCancel := m.bgCancel
	bgDone := m.bgDone
	m.bgCancel = nil
	m.bgDone = nil
	m.mu.Unlock()

	if bgCancel != nil {
		bgCancel()
	}
	if bgDone != nil {
		select {
		case <-bgDone:
		case <-time.After(3 * time.Second):
		}
	}
}

func (m *Manager) startBackgroundRefresh() {
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan struct{})
	m.bgCancel = cancel
	m.bgDone = done

	interval := m.cfg.BackgroundRefreshInterval
	initialDelay := m.cfg.BackgroundRefreshInitialDelay
	go func() {
		defer close(done)
		if initialDelay > 0 {
			timer := time.NewTimer(initialDelay)
			select {
			case <-ctx.Done():
				timer.Stop()
				return
			case <-timer.C:
			}
		}
		m.RefreshDueAccounts(ctx)

		ticker := time.NewTicker(interval)
		defer ticker.Stop()
		for {
			select {
			case <-ctx.Done():
				return
			case <-ticker.C:
				m.RefreshDueAccounts(ctx)
			}
		}
	}()
}

// RefreshDueAccounts sweeps all signed-in accounts (active and idle backup accounts)
// and refreshes any account whose access token is expired/expiring or whose idle age
// exceeds BackgroundRefreshMaxAge, while honoring earliest_refresh_at.
// Returns the number of accounts successfully refreshed.
func (m *Manager) RefreshDueAccounts(ctx context.Context) int {
	if ctx.Err() != nil {
		return 0
	}
	now := m.now().UTC()
	maxAge := m.cfg.BackgroundRefreshMaxAge
	if maxAge <= 0 {
		maxAge = defaultBackgroundMaxRefreshAge
	}

	m.mu.Lock()
	m.record.Normalize()
	candidates := make([]AccountRecord, 0, len(m.record.Accounts))
	for _, acct := range m.record.Accounts {
		if needsBackgroundRefresh(acct, now, m.cfg.RefreshLead, maxAge) {
			candidates = append(candidates, acct)
		}
	}
	m.mu.Unlock()

	refreshed := 0
	for _, acct := range candidates {
		if ctx.Err() != nil {
			break
		}
		_, didRefresh, err := m.refreshAccountLocked(ctx, acct.ID, "", false, true)
		if err != nil {
			m.logger.Warn("background openai oauth refresh failed",
				"account_id", acct.ID,
				"email", acct.Account.Email,
				"error", err,
			)
			continue
		}
		if didRefresh {
			refreshed++
			m.logger.Info("background openai oauth token refreshed",
				"account_id", acct.ID,
				"email", acct.Account.Email,
			)
		}
	}
	if refreshed > 0 {
		st := m.Status()
		st.Silent = true
		m.notifyChange(st)
	}
	return refreshed
}

func needsBackgroundRefresh(acct AccountRecord, now time.Time, refreshLead, maxAge time.Duration) bool {
	if acct.NeedsReauth || !HasPlanUsageScope(acct.GrantedScopes) {
		return false
	}
	if strings.TrimSpace(acct.RefreshToken) == "" || strings.TrimSpace(acct.ClientID) == "" {
		return false
	}
	// Never proactively refresh in the background before server-advised earliest_refresh_at
	// while the access token still has safety margin.
	if !acct.EarliestRefreshAt.IsZero() && now.Before(acct.EarliestRefreshAt) &&
		(acct.ExpiresAt.IsZero() || now.Before(acct.ExpiresAt.Add(-minExpiryBuffer))) {
		return false
	}
	if _, usable := usableCachedToken(acct, now, refreshLead); !usable {
		return true
	}
	if maxAge > 0 && !acct.UpdatedAt.IsZero() && now.Sub(acct.UpdatedAt) >= maxAge {
		return true
	}
	return false
}

// Logout revokes the active account's refresh token (best-effort) and removes it locally.
func (m *Manager) Logout(ctx context.Context, resetClient bool) error {
	return m.LogoutAccount(ctx, "", resetClient, false)
}

// LogoutAccount revokes the specified account's refresh token (best-effort) and removes it locally.
// When accountID is empty, the currently active account is logged out.
func (m *Manager) LogoutAccount(ctx context.Context, accountID string, resetClient, remote bool) error {
	targetReq := strings.TrimSpace(accountID)

	var targetID string
	for {
		m.mu.Lock()
		m.record.Normalize()
		if len(m.record.Accounts) == 0 {
			if targetReq != "" {
				m.mu.Unlock()
				return ErrAccountNotFound
			}
			if m.pending != nil {
				m.stopPendingLocked(m.pending)
			}
			next := Record{
				HostID:    m.record.HostID,
				UpdatedAt: m.now().UTC(),
			}
			if !resetClient {
				next.ClientID = m.record.ClientID
			}
			if err := SaveRecord(m.storePath, next); err != nil {
				m.mu.Unlock()
				return err
			}
			m.record = next
			m.flowError = ""
			status := m.statusLocked()
			m.mu.Unlock()
			status.RemoteCallback = remote
			return m.accountChanged(status, false)
		}

		candidateID := targetReq
		if candidateID == "" {
			candidateID = m.record.ActiveAccountID
		}
		if _, idx := m.record.FindAccount(candidateID); idx < 0 {
			m.mu.Unlock()
			return ErrAccountNotFound
		}
		m.mu.Unlock()

		unlock, err := m.acquireAccountLock(ctx, candidateID)
		if err != nil {
			return err
		}

		m.mu.Lock()
		m.record.Normalize()
		if targetReq == "" && m.record.ActiveAccountID != "" && m.record.ActiveAccountID != candidateID {
			m.mu.Unlock()
			unlock()
			continue
		}
		targetID = candidateID
		targetAcct, idx := m.record.FindAccount(targetID)
		if idx < 0 {
			m.mu.Unlock()
			unlock()
			return ErrAccountNotFound
		}
		if m.pending != nil && (m.pending.targetAccountID == targetID || len(m.record.Accounts) <= 1) {
			m.stopPendingLocked(m.pending)
		}
		refreshToken := targetAcct.RefreshToken
		clientID := targetAcct.ClientID
		m.mu.Unlock()

		defer unlock()

		if refreshToken != "" && clientID != "" {
			doc := m.getDiscovery(ctx)
			if doc.RevocationEndpoint != "" {
				if err := m.revokeToken(ctx, doc.RevocationEndpoint, clientID, refreshToken); err != nil {
					m.logger.Warn("best-effort openai oauth token revocation failed", "error", err)
				}
			}
		}

		m.mu.Lock()
		m.record.Normalize()
		_, curIdx := m.record.FindAccount(targetID)
		if curIdx < 0 {
			status := m.statusLocked()
			m.mu.Unlock()
			status.RemoteCallback = remote
			return m.accountChanged(status, false)
		}
		removed := m.record.Accounts[curIdx]
		remaining := make([]AccountRecord, 0, len(m.record.Accounts)-1)
		remaining = append(remaining, m.record.Accounts[:curIdx]...)
		remaining = append(remaining, m.record.Accounts[curIdx+1:]...)

		next := Record{
			HostID:          m.record.HostID,
			ActiveAccountID: m.record.ActiveAccountID,
			Accounts:        remaining,
			UpdatedAt:       m.now().UTC(),
		}
		if len(remaining) == 0 {
			next.ActiveAccountID = ""
			if !resetClient {
				next.ClientID = removed.ClientID
			}
		} else if next.ActiveAccountID == targetID {
			next.ActiveAccountID = ""
			for _, candidate := range remaining {
				if candidate.IsUsable() {
					next.ActiveAccountID = candidate.ID
					break
				}
			}
			if next.ActiveAccountID == "" {
				next.ActiveAccountID = remaining[0].ID
			}
		}
		next.Normalize()
		if err := SaveRecord(m.storePath, next); err != nil {
			m.mu.Unlock()
			return err
		}
		m.record = next
		m.accountSelection++
		m.bumpAccountVersionLocked(targetID)
		m.flowError = ""
		status := m.statusLocked()
		m.mu.Unlock()

		status.RemoteCallback = remote
		return m.accountChanged(status, false)
	}
}

// AccountCredentials pins a runner to one account while allowing its tokens
// to rotate. After logout, fail closed instead of charging a different account.
func (m *Manager) AccountCredentials(id string) (func(context.Context) (string, error), func(context.Context, string) (string, error)) {
	resolve := func(ctx context.Context, rejected string, force bool) (string, error) {
		if id == "" {
			return "", ErrAccountNotFound
		}
		token, _, err := m.refreshAccountLocked(ctx, id, rejected, force, false)
		return token, err
	}
	token := func(ctx context.Context) (string, error) { return resolve(ctx, "", false) }
	refresh := func(ctx context.Context, rejected string) (string, error) {
		return resolve(ctx, strings.TrimSpace(rejected), true)
	}
	return token, refresh
}

// Token returns a valid OAuth access token for calling https://api.openai.com/v1,
// transparently refreshing and persisting rotated refresh tokens when needed.
func (m *Manager) Token(ctx context.Context) (string, error) {
	now := m.now().UTC()
	m.mu.Lock()
	active, ok := m.record.ActiveAccount()
	m.mu.Unlock()

	if !ok {
		return "", contracts.E(contracts.ErrAuthRequired, "尚未登录 ChatGPT 账号，请在桌面端设置中完成登录", nil)
	}
	if active.NeedsReauth {
		return "", contracts.E(contracts.ErrAuthRequired, "当前 ChatGPT 订阅授权已失效，请在桌面端设置中重新登录或切换其他账号", nil)
	}
	if !HasPlanUsageScope(active.GrantedScopes) {
		if strings.TrimSpace(active.AccessToken) == "" && strings.TrimSpace(active.RefreshToken) == "" {
			return "", contracts.E(contracts.ErrAuthRequired, "尚未登录 ChatGPT 账号，请在桌面端设置中完成登录", nil)
		}
		return "", contracts.E(contracts.ErrPermissionDenied, "当前 ChatGPT 登录未授予订阅额度使用权限，请在设置中重新授权", nil)
	}

	if token, usable := usableCachedToken(active, now, m.cfg.RefreshLead); usable {
		return token, nil
	}
	token, _, err := m.refreshAccountLocked(ctx, "", "", false, false)
	return token, err
}

// ForceRefresh forces a refresh after an HTTP 401 from OpenAI, bypassing earliest_refresh_at.
// If another goroutine already rotated away from rejectedToken (or the user switched accounts),
// the fresh token is returned directly.
func (m *Manager) ForceRefresh(ctx context.Context, rejectedToken string) (string, error) {
	token, _, err := m.refreshAccountLocked(ctx, "", strings.TrimSpace(rejectedToken), true, false)
	return token, err
}

func usableCachedToken(acct AccountRecord, now time.Time, refreshLead time.Duration) (string, bool) {
	token := strings.TrimSpace(acct.AccessToken)
	if token == "" {
		return "", false
	}
	if acct.ExpiresAt.IsZero() {
		return token, true
	}
	// Still comfortably before proactive refresh lead time.
	if now.Before(acct.ExpiresAt.Add(-refreshLead)) {
		return token, true
	}
	// Respect server-advised earliest_refresh_at while the token still has a small safety margin.
	if !acct.EarliestRefreshAt.IsZero() && now.Before(acct.EarliestRefreshAt) && now.Before(acct.ExpiresAt.Add(-minExpiryBuffer)) {
		return token, true
	}
	return "", false
}

func (m *Manager) bumpAccountVersionLocked(accountID string) {
	if accountID == "" {
		return
	}
	if m.accountVersions == nil {
		m.accountVersions = make(map[string]uint64)
	}
	m.accountVersions[accountID]++
}

func (m *Manager) acquireAccountLock(ctx context.Context, accountID string) (func(), error) {
	if err := ctx.Err(); err != nil {
		return nil, contracts.ContextError("openai oauth refresh", err)
	}
	m.mu.Lock()
	if m.accountLocks == nil {
		m.accountLocks = make(map[string]chan struct{})
	}
	ch, ok := m.accountLocks[accountID]
	if !ok {
		ch = make(chan struct{}, 1)
		m.accountLocks[accountID] = ch
	}
	m.mu.Unlock()

	select {
	case ch <- struct{}{}:
		return func() { <-ch }, nil
	case <-ctx.Done():
		return nil, contracts.ContextError("openai oauth refresh", ctx.Err())
	}
}

func (m *Manager) refreshAccountLocked(ctx context.Context, accountID, rejectedToken string, force, background bool) (string, bool, error) {
	requestedID := strings.TrimSpace(accountID)

	var (
		target          AccountRecord
		expectedVersion uint64
		unlock          func()
	)
	for {
		m.mu.Lock()
		var (
			candidate AccountRecord
			ok        bool
		)
		if requestedID != "" {
			var idx int
			candidate, idx = m.record.FindAccount(requestedID)
			ok = idx >= 0
		} else {
			candidate, ok = m.record.ActiveAccount()
		}
		m.mu.Unlock()

		if !ok {
			if background {
				return "", false, nil
			}
			return "", false, contracts.E(contracts.ErrAuthRequired, "尚未登录 ChatGPT 账号，请在桌面端设置中完成登录", nil)
		}

		var lockErr error
		unlock, lockErr = m.acquireAccountLock(ctx, candidate.ID)
		if lockErr != nil {
			return "", false, lockErr
		}

		m.mu.Lock()
		var idx int
		if requestedID != "" {
			target, idx = m.record.FindAccount(requestedID)
			ok = idx >= 0
		} else {
			target, ok = m.record.ActiveAccount()
			if ok && target.ID != candidate.ID {
				// Active account switched while waiting for the lock; lock the newly active account instead.
				m.mu.Unlock()
				unlock()
				continue
			}
		}
		if ok {
			expectedVersion = m.accountVersions[target.ID]
		}
		m.mu.Unlock()

		if !ok {
			unlock()
			if background {
				return "", false, nil
			}
			return "", false, contracts.E(contracts.ErrAuthRequired, "尚未登录 ChatGPT 账号，请在桌面端设置中完成登录", nil)
		}
		break
	}
	defer unlock()

	now := m.now().UTC()
	if target.NeedsReauth {
		if background {
			return "", false, nil
		}
		return "", false, contracts.E(contracts.ErrAuthRequired, "当前 ChatGPT 订阅授权已失效，请在桌面端设置中重新登录或切换其他账号", nil)
	}
	if !HasPlanUsageScope(target.GrantedScopes) {
		if background {
			return "", false, nil
		}
		return "", false, contracts.E(contracts.ErrPermissionDenied, "当前 ChatGPT 登录未授予订阅额度使用权限，请在设置中重新授权", nil)
	}
	if force {
		if cur := strings.TrimSpace(target.AccessToken); cur != "" && cur != rejectedToken && (target.ExpiresAt.IsZero() || now.Before(target.ExpiresAt.Add(-minExpiryBuffer))) {
			return cur, false, nil
		}
	} else if background {
		maxAge := m.cfg.BackgroundRefreshMaxAge
		if maxAge <= 0 {
			maxAge = defaultBackgroundMaxRefreshAge
		}
		if !needsBackgroundRefresh(target, now, m.cfg.RefreshLead, maxAge) {
			return strings.TrimSpace(target.AccessToken), false, nil
		}
	} else if token, usable := usableCachedToken(target, now, m.cfg.RefreshLead); usable {
		return token, false, nil
	}

	targetID := target.ID
	if strings.TrimSpace(target.RefreshToken) == "" || strings.TrimSpace(target.ClientID) == "" {
		if background {
			return "", false, nil
		}
		m.markAccountReauthRequired(targetID, "缺少刷新令牌，请重新登录 ChatGPT", expectedVersion, true, false)
		return "", false, contracts.E(contracts.ErrAuthRequired, "ChatGPT 登录已过期且无可用刷新令牌，请重新登录", nil)
	}

	if err := ctx.Err(); err != nil {
		return "", false, contracts.ContextError("openai oauth refresh", err)
	}

	// Finish and persist refresh_token rotation even if the calling chat turn is
	// cancelled mid-flight; aborting after OpenAI rotates would lose the sole
	// valid replacement refresh token.
	refreshCtx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	doc := m.getDiscovery(refreshCtx)
	form := url.Values{}
	form.Set("grant_type", "refresh_token")
	form.Set("refresh_token", target.RefreshToken)
	form.Set("client_id", target.ClientID)
	form.Set("resource", m.cfg.Resource)

	tok, oauthErr, statusCode, err := m.exchangeToken(refreshCtx, doc.TokenEndpoint, form, true)
	if err != nil {
		m.logger.Warn("openai oauth token refresh failed",
			"account_id", targetID,
			"endpoint", doc.TokenEndpoint,
			"status_code", statusCode,
			"oauth_error", strings.TrimSpace(oauthErr.Error),
			"error", err,
		)
		if isTerminalRefreshError(oauthErr, statusCode) {
			msg := formatOAuthExchangeError("刷新授权失败，请重新登录 ChatGPT", oauthErr, statusCode, err)
			updatedByReauth, currentToken, usable := m.markAccountReauthRequired(targetID, msg, expectedVersion, true, background)
			if updatedByReauth {
				if background {
					return "", false, nil
				}
				if usable && currentToken != "" {
					if ctxErr := ctx.Err(); ctxErr != nil {
						return "", false, contracts.ContextError("openai oauth refresh", ctxErr)
					}
					return currentToken, false, nil
				}
			}
			return "", false, contracts.E(contracts.ErrAuthRequired, msg, err)
		}
		return "", false, &contracts.Error{
			Code:      contracts.ErrUnavailable,
			Message:   "刷新 ChatGPT 登录令牌失败，请稍后重试",
			Retryable: true,
			Cause:     err,
		}
	}

	updated := target
	updated.AccessToken = tok.AccessToken
	if strings.TrimSpace(tok.RefreshToken) != "" {
		updated.RefreshToken = tok.RefreshToken
	}
	if tok.ExpiresIn > 0 {
		updated.ExpiresAt = now.Add(time.Duration(tok.ExpiresIn) * time.Second)
	}
	if earliest, hasEarliest := parseEarliestRefreshAt(tok.EarliestRefreshAt); hasEarliest {
		updated.EarliestRefreshAt = earliest
	} else {
		updated.EarliestRefreshAt = time.Time{}
	}
	if scopes := parseScopeList(tok.Scope); len(scopes) > 0 {
		updated.GrantedScopes = scopes
	}
	if strings.TrimSpace(tok.IDToken) != "" {
		if acct, verifyErr := m.verifyIDToken(refreshCtx, doc, tok.IDToken, updated.ClientID, ""); verifyErr == nil {
			if updated.Account.Sub != "" && acct.Sub != "" && acct.Sub != updated.Account.Sub {
				updatedByReauth, currentToken, usable := m.markAccountReauthRequired(targetID, "刷新返回的 ChatGPT 账号身份不一致，请重新登录原账号", expectedVersion, true, background)
				if updatedByReauth {
					if background {
						return "", false, nil
					}
					if usable && currentToken != "" {
						if ctxErr := ctx.Err(); ctxErr != nil {
							return "", false, contracts.ContextError("openai oauth refresh", ctxErr)
						}
						return currentToken, false, nil
					}
				}
				return "", false, contracts.E(contracts.ErrAuthRequired, "刷新返回的 ChatGPT 账号身份不一致，请重新登录", nil)
			}
			if acct.ChatGPTAccountID == "" {
				acct.ChatGPTAccountID = updated.Account.ChatGPTAccountID
			}
			updated.Account = acct
		}
	}
	updated.NeedsReauth = false
	updated.LastError = ""
	updated.UpdatedAt = now

	// Merge rotated credentials back into the target account only if its credential
	// version has not changed while the network refresh was in flight (e.g. concurrent
	// re-authorization reusing the same account ID).
	m.mu.Lock()
	m.record.Normalize()
	current, idx := m.record.FindAccount(targetID)
	if idx < 0 {
		m.mu.Unlock()
		if background {
			return "", false, nil
		}
		return "", false, contracts.E(contracts.ErrAuthRequired, "当前 ChatGPT 账号已退出登录，请重新登录", nil)
	}
	if m.accountVersions[targetID] != expectedVersion {
		curToken := strings.TrimSpace(current.AccessToken)
		curUsable := current.IsUsable() && curToken != ""
		m.mu.Unlock()
		if err := ctx.Err(); err != nil {
			return "", false, contracts.ContextError("openai oauth refresh", err)
		}
		if curUsable {
			return curToken, false, nil
		}
		if background {
			return "", false, nil
		}
		return "", false, contracts.E(contracts.ErrAuthRequired, "当前 ChatGPT 订阅授权已变更，请重新登录或重试", nil)
	}
	next := m.record
	next.Accounts = append([]AccountRecord(nil), m.record.Accounts...)
	next.Accounts[idx] = updated
	next.Normalize()
	if err := SaveRecord(m.storePath, next); err != nil {
		m.mu.Unlock()
		return "", false, fmt.Errorf("persist refreshed openai oauth token: %w", err)
	}
	m.record = next
	m.bumpAccountVersionLocked(targetID)
	m.mu.Unlock()

	if err := ctx.Err(); err != nil {
		return "", true, contracts.ContextError("openai oauth refresh", err)
	}
	return updated.AccessToken, true, nil
}

func (m *Manager) handleCallback(flow *pendingFlow, w http.ResponseWriter, r *http.Request) {
	if r.Host != flow.boundAddr {
		writeCallbackHTML(w, http.StatusNotFound, false, "无效的本地回调请求。")
		return
	}
	q := r.URL.Query()
	states := q["state"]
	if len(states) != 1 || subtle.ConstantTimeCompare([]byte(states[0]), []byte(flow.state)) != 1 {
		writeCallbackHTML(w, http.StatusBadRequest, false, "授权状态校验失败（state 不匹配），请回到 Tuka 重新发起登录。")
		return
	}

	// Claim this flow atomically so duplicate browser requests cannot double-redeem the code.
	m.mu.Lock()
	if m.pending != flow || !m.now().Before(flow.expiresAt) {
		m.mu.Unlock()
		writeCallbackHTML(w, http.StatusGone, false, "此次登录请求已结束，请回到 Tuka 查看最新状态。")
		return
	}
	m.pending = nil
	flow.cancel()
	m.mu.Unlock()

	defer func() {
		go func() {
			shutCtx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
			defer cancel()
			_ = flow.server.Shutdown(shutCtx)
		}()
	}()

	if errCode := strings.TrimSpace(q.Get("error")); errCode != "" {
		desc := strings.TrimSpace(q.Get("error_description"))
		msg := desc
		if msg == "" {
			msg = errCode
		}
		m.recordFailure(flow, "ChatGPT 授权未完成: "+msg)
		writeCallbackHTML(w, http.StatusOK, false, "授权未完成："+msg+"。请关闭此页面并返回 Tuka。")
		return
	}

	codes := q["code"]
	if len(codes) != 1 || strings.TrimSpace(codes[0]) == "" {
		m.recordFailure(flow, "回调缺少授权码（code）")
		writeCallbackHTML(w, http.StatusBadRequest, false, "回调缺少授权码，请回到 Tuka 重新登录。")
		return
	}
	code := strings.TrimSpace(codes[0])

	clientIDs := q["client_id"]
	if len(clientIDs) > 1 {
		m.recordFailure(flow, "回调包含多个 client_id")
		writeCallbackHTML(w, http.StatusBadRequest, false, "回调参数无效，请回到 Tuka 重新登录。")
		return
	}
	issuedClientID := ""
	if len(clientIDs) == 1 {
		issuedClientID = strings.TrimSpace(clientIDs[0])
	}
	if flow.initialClientID != "" && issuedClientID != "" && issuedClientID != flow.initialClientID {
		m.recordFailure(flow, "回调返回的 client_id 与已注册客户端不一致")
		writeCallbackHTML(w, http.StatusBadRequest, false, "客户端注册标识不一致，请回到 Tuka 重试。")
		return
	}
	effectiveClientID := issuedClientID
	if effectiveClientID == "" {
		effectiveClientID = flow.initialClientID
	}
	if effectiveClientID == "" || effectiveClientID == DynamicAgentClientID || !safeClientIDPattern.MatchString(effectiveClientID) {
		m.recordFailure(flow, "OpenAI 回调未返回有效的动态注册 client_id")
		writeCallbackHTML(w, http.StatusBadRequest, false, "未能获取有效的客户端标识，请回到 Tuka 重试。")
		return
	}

	// Persist newly issued dynamic client_id before exchanging the one-time code
	// when updating a known target account or bootstrapping the first account,
	// so a transient token exchange failure does not register duplicate apps on retry.
	m.mu.Lock()
	m.record.Normalize()
	if flow.targetAccountID != "" {
		if _, idx := m.record.FindAccount(flow.targetAccountID); idx >= 0 && m.record.Accounts[idx].ClientID == "" {
			m.record.Accounts[idx].ClientID = effectiveClientID
			m.record.Accounts[idx].UpdatedAt = m.now().UTC()
			m.record.Normalize()
			_ = SaveRecord(m.storePath, m.record)
		}
	} else if len(m.record.Accounts) == 0 && m.record.ClientID == "" {
		m.record.ClientID = effectiveClientID
		m.record.UpdatedAt = m.now().UTC()
		_ = SaveRecord(m.storePath, m.record)
	}
	m.mu.Unlock()

	exchangeCtx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	doc := m.getDiscovery(exchangeCtx)

	form := url.Values{}
	form.Set("grant_type", "authorization_code")
	form.Set("code", code)
	form.Set("redirect_uri", flow.redirectURI)
	form.Set("client_id", effectiveClientID)
	form.Set("code_verifier", flow.verifier)
	form.Set("resource", m.cfg.Resource)

	tok, oauthErr, statusCode, err := m.exchangeToken(exchangeCtx, doc.TokenEndpoint, form, false)
	if err != nil {
		m.logger.Warn("openai oauth token exchange failed",
			"endpoint", doc.TokenEndpoint,
			"status_code", statusCode,
			"oauth_error", strings.TrimSpace(oauthErr.Error),
			"error", err,
		)
		msg := formatOAuthExchangeError("换取 ChatGPT 访问令牌失败", oauthErr, statusCode, err)
		m.recordFailure(flow, msg)
		writeCallbackHTML(w, http.StatusOK, false, msg+"。请关闭此页面并返回 Tuka 重试。")
		return
	}

	var account Account
	if strings.TrimSpace(tok.IDToken) != "" {
		verifiedAccount, verifyErr := m.verifyIDToken(exchangeCtx, doc, tok.IDToken, effectiveClientID, flow.nonce)
		if verifyErr != nil {
			m.recordFailure(flow, "校验 ChatGPT 身份令牌失败: "+verifyErr.Error())
			writeCallbackHTML(w, http.StatusOK, false, "身份令牌校验失败，请回到 Tuka 重试。")
			return
		}
		account = verifiedAccount
	}

	now := m.now().UTC()
	scopes := parseScopeList(tok.Scope)
	hasPlanUsage := HasPlanUsageScope(scopes)
	if hasPlanUsage && strings.TrimSpace(tok.AccessToken) == "" {
		m.recordFailure(flow, "OpenAI 未返回访问令牌（access_token）")
		writeCallbackHTML(w, http.StatusOK, false, "未能获取访问令牌，请回到 Tuka 重新登录。")
		return
	}
	var expiresAt time.Time
	if tok.ExpiresIn > 0 {
		expiresAt = now.Add(time.Duration(tok.ExpiresIn) * time.Second)
	}
	earliest, _ := parseEarliestRefreshAt(tok.EarliestRefreshAt)

	entry := AccountRecord{
		ClientID:          effectiveClientID,
		AccessToken:       tok.AccessToken,
		RefreshToken:      tok.RefreshToken,
		ExpiresAt:         expiresAt,
		EarliestRefreshAt: earliest,
		GrantedScopes:     scopes,
		Account:           account,
		NeedsReauth:       false,
		LastError:         "",
		UpdatedAt:         now,
	}
	if !hasPlanUsage {
		entry.LastError = "已完成登录，但未授予 ChatGPT 订阅额度使用权限（chatgpt.tokens.use.direct）"
	}

	m.mu.Lock()
	m.record.Normalize()
	next := m.record
	next.Accounts = append([]AccountRecord(nil), m.record.Accounts...)

	matchedIdx := findMatchingAccountIndex(next.Accounts, account, effectiveClientID)
	if matchedIdx >= 0 {
		entry.ID = next.Accounts[matchedIdx].ID
		if entry.Account.ChatGPTAccountID == "" {
			entry.Account.ChatGPTAccountID = next.Accounts[matchedIdx].Account.ChatGPTAccountID
		}
		next.Accounts[matchedIdx] = entry
		next.ActiveAccountID = entry.ID
	} else if flow.targetAccountID != "" {
		if _, targetIdx := next.FindAccount(flow.targetAccountID); targetIdx >= 0 {
			entry.ID = next.Accounts[targetIdx].ID
			next.Accounts[targetIdx] = entry
			next.ActiveAccountID = entry.ID
		} else {
			entry.ID = uuid.NewString()
			next.Accounts = append(next.Accounts, entry)
			next.ActiveAccountID = entry.ID
		}
	} else {
		entry.ID = uuid.NewString()
		next.Accounts = append(next.Accounts, entry)
		next.ActiveAccountID = entry.ID
	}
	next.UpdatedAt = now
	next.Normalize()

	if saveErr := SaveRecord(m.storePath, next); saveErr != nil {
		m.mu.Unlock()
		m.logger.Error("save openai oauth record failed", "error", saveErr)
		writeCallbackHTML(w, http.StatusInternalServerError, false, "保存本地凭据失败，请检查 Tuka 数据目录权限。")
		return
	}
	m.record = next
	m.accountSelection++
	m.bumpAccountVersionLocked(entry.ID)
	m.flowError = ""
	status := m.statusLocked()
	m.mu.Unlock()

	status.RemoteCallback = flow.remote
	if err := m.accountChanged(status, true); err != nil {
		writeCallbackHTML(w, http.StatusInternalServerError, false, ErrApplyAccount.Error())
		return
	}

	if !status.PlanUsageGranted {
		writeCallbackHTML(w, http.StatusOK, false, "已完成 ChatGPT 登录，但未授予订阅额度权限。请返回 Tuka 点击「重新授权」并勾选允许使用订阅额度。")
		return
	}
	writeCallbackHTML(w, http.StatusOK, true, "已成功连接 ChatGPT 订阅额度，可以关闭此页面并返回 Tuka。")
}

func findMatchingAccountIndex(accounts []AccountRecord, incoming Account, incomingClientID string) int {
	inSub := strings.TrimSpace(incoming.Sub)
	inAcctID := strings.TrimSpace(incoming.ChatGPTAccountID)
	inEmail := strings.TrimSpace(incoming.Email)
	inClientID := strings.TrimSpace(incomingClientID)

	// 1. Exact workspace match when both have chatgpt_account_id.
	if inAcctID != "" {
		for i, existing := range accounts {
			exAcctID := strings.TrimSpace(existing.Account.ChatGPTAccountID)
			if exAcctID != "" && exAcctID == inAcctID {
				exSub := strings.TrimSpace(existing.Account.Sub)
				if inSub == "" || exSub == "" || exSub == inSub {
					return i
				}
			}
		}
	}
	// 2. Match by sub when workspace ID isn't differentiating two workspaces of the same user.
	if inSub != "" {
		for i, existing := range accounts {
			if strings.TrimSpace(existing.Account.Sub) != inSub {
				continue
			}
			exAcctID := strings.TrimSpace(existing.Account.ChatGPTAccountID)
			if inAcctID != "" && exAcctID != "" && exAcctID != inAcctID {
				continue
			}
			return i
		}
	}
	// 3. Fallback to email when sub is unavailable.
	if inSub == "" && inEmail != "" {
		for i, existing := range accounts {
			if strings.EqualFold(strings.TrimSpace(existing.Account.Email), inEmail) {
				exAcctID := strings.TrimSpace(existing.Account.ChatGPTAccountID)
				if inAcctID != "" && exAcctID != "" && exAcctID != inAcctID {
					continue
				}
				return i
			}
		}
	}
	// 4. Fallback to client_id when ID token profile metadata is absent.
	if inSub == "" && inEmail == "" && inClientID != "" {
		for i, existing := range accounts {
			if strings.TrimSpace(existing.ClientID) == inClientID {
				return i
			}
		}
	}
	return -1
}

func (m *Manager) expireFlow(flow *pendingFlow) {
	m.mu.Lock()
	if m.pending != flow {
		m.mu.Unlock()
		return
	}
	m.stopPendingLocked(flow)
	if m.flowError == "" {
		m.flowError = "登录超时，请重新发起授权"
	}
	status := m.statusLocked()
	m.mu.Unlock()
	status.RemoteCallback = flow.remote
	m.notifyChange(status)
}

func (m *Manager) stopPendingLocked(flow *pendingFlow) {
	if m.pending == flow {
		m.pending = nil
	}
	flow.cancel()
	go func(srv *http.Server) {
		shutCtx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
		defer cancel()
		_ = srv.Shutdown(shutCtx)
	}(flow.server)
}

func (m *Manager) recordFailure(flow *pendingFlow, msg string) {
	m.mu.Lock()
	m.flowError = msg
	if len(m.record.Accounts) == 0 {
		m.record.LastError = msg
		m.record.UpdatedAt = m.now().UTC()
		_ = SaveRecord(m.storePath, m.record)
	}
	status := m.statusLocked()
	m.mu.Unlock()
	status.RemoteCallback = flow.remote
	m.notifyChange(status)
}

func (m *Manager) markAccountReauthRequired(accountID, msg string, expectedVersion uint64, checkVersion, silent bool) (versionChanged bool, currentToken string, usable bool) {
	m.mu.Lock()
	m.record.Normalize()
	acct, idx := m.record.FindAccount(accountID)
	if idx < 0 {
		m.mu.Unlock()
		return true, "", false
	}
	if checkVersion && m.accountVersions[accountID] != expectedVersion {
		token := strings.TrimSpace(acct.AccessToken)
		isUsable := acct.IsUsable() && token != ""
		m.mu.Unlock()
		return true, token, isUsable
	}
	m.record.Accounts[idx].NeedsReauth = true
	m.record.Accounts[idx].LastError = msg
	m.record.Accounts[idx].UpdatedAt = m.now().UTC()
	m.record.Normalize()
	m.bumpAccountVersionLocked(accountID)
	_ = SaveRecord(m.storePath, m.record)
	status := m.statusLocked()
	status.Silent = silent
	m.mu.Unlock()
	m.notifyChange(status)
	return false, "", false
}

var ErrApplyAccount = errors.New("账号状态已更新，但无法应用模型设置，请检查配置后重试")

func (m *Manager) accountChanged(status Status, activate bool) error {
	if m.cfg.ApplyAccount != nil {
		if err := m.cfg.ApplyAccount(status, activate); err != nil {
			status.LastError = ErrApplyAccount.Error()
			m.notifyChange(status)
			return ErrApplyAccount
		}
	}
	m.notifyChange(status)
	return nil
}

func (m *Manager) notifyChange(status Status) {
	if m.cfg.OnChange != nil {
		m.cfg.OnChange(status)
	}
}

func (m *Manager) getDiscovery(ctx context.Context) discoveryDocument {
	now := m.now()
	m.mu.Lock()
	cached := m.discovery
	m.mu.Unlock()
	if cached != nil && now.Sub(cached.fetchedAt) < discoveryCacheTTL {
		return cached.doc
	}
	doc, err := fetchDiscovery(ctx, m.httpClient, m.cfg.Issuer)
	if err != nil {
		m.logger.Warn("openai oidc discovery failed; using default endpoints", "error", err)
		return doc
	}
	m.mu.Lock()
	m.discovery = &cachedDiscovery{doc: doc, fetchedAt: now}
	m.mu.Unlock()
	return doc
}

func (m *Manager) verifyIDToken(ctx context.Context, doc discoveryDocument, rawToken, expectedClientID, expectedNonce string) (Account, error) {
	now := m.now()
	byKid, all, err := m.getJWKS(ctx, doc.JWKSURI, false)
	if err != nil {
		return Account{}, err
	}
	acct, verifyErr := verifyIDToken(rawToken, byKid, all, doc.Issuer, expectedClientID, expectedNonce, now)
	if verifyErr != nil && strings.Contains(verifyErr.Error(), "unknown id_token kid") {
		// Force-refresh JWKS once on key rotation.
		byKid, all, err = m.getJWKS(ctx, doc.JWKSURI, true)
		if err != nil {
			return Account{}, err
		}
		acct, verifyErr = verifyIDToken(rawToken, byKid, all, doc.Issuer, expectedClientID, expectedNonce, now)
	}
	return acct, verifyErr
}

func (m *Manager) getJWKS(ctx context.Context, jwksURI string, force bool) (map[string]*rsa.PublicKey, []*rsa.PublicKey, error) {
	now := m.now()
	if !force {
		m.mu.Lock()
		cached := m.jwks
		m.mu.Unlock()
		if cached != nil && now.Sub(cached.fetchedAt) < jwksCacheTTL {
			return cached.byKid, cached.all, nil
		}
	}
	byKid, all, err := fetchJWKS(ctx, m.httpClient, jwksURI)
	if err != nil {
		return nil, nil, err
	}
	m.mu.Lock()
	m.jwks = &cachedJWKS{byKid: byKid, all: all, fetchedAt: now}
	m.mu.Unlock()
	return byKid, all, nil
}

type tokenResponse struct {
	AccessToken       string          `json:"access_token"`
	RefreshToken      string          `json:"refresh_token"`
	IDToken           string          `json:"id_token"`
	TokenType         string          `json:"token_type"`
	ExpiresIn         int64           `json:"expires_in"`
	Scope             string          `json:"scope"`
	EarliestRefreshAt json.RawMessage `json:"earliest_refresh_at"`
}

type oauthErrorResponse struct {
	Error            string `json:"error"`
	ErrorDescription string `json:"error_description"`
}

func (m *Manager) exchangeToken(ctx context.Context, endpoint string, form url.Values, requireAccessToken bool) (tokenResponse, oauthErrorResponse, int, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, endpoint, strings.NewReader(form.Encode()))
	if err != nil {
		return tokenResponse{}, oauthErrorResponse{}, 0, err
	}
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	req.Header.Set("Accept", "application/json")

	resp, err := m.httpClient.Do(req)
	if err != nil {
		return tokenResponse{}, oauthErrorResponse{}, 0, err
	}
	defer func() { _ = resp.Body.Close() }()
	raw, err := io.ReadAll(io.LimitReader(resp.Body, maxTokenRespBytes))
	if err != nil {
		return tokenResponse{}, oauthErrorResponse{}, resp.StatusCode, err
	}
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		var oerr oauthErrorResponse
		_ = json.Unmarshal(raw, &oerr)
		return tokenResponse{}, oerr, resp.StatusCode, fmt.Errorf("oauth token endpoint returned %d (%s)", resp.StatusCode, oerr.Error)
	}
	var tok tokenResponse
	if err := json.Unmarshal(raw, &tok); err != nil {
		return tokenResponse{}, oauthErrorResponse{}, resp.StatusCode, fmt.Errorf("parse oauth token response: %w", err)
	}
	if requireAccessToken && strings.TrimSpace(tok.AccessToken) == "" {
		return tokenResponse{}, oauthErrorResponse{}, resp.StatusCode, errors.New("oauth token response missing access_token")
	}
	if !requireAccessToken && strings.TrimSpace(tok.AccessToken) == "" && strings.TrimSpace(tok.IDToken) == "" {
		return tokenResponse{}, oauthErrorResponse{}, resp.StatusCode, errors.New("oauth token response missing both access_token and id_token")
	}
	return tok, oauthErrorResponse{}, resp.StatusCode, nil
}

func (m *Manager) revokeToken(ctx context.Context, endpoint, clientID, token string) error {
	var lastErr error
	for attempt := 0; attempt < 2; attempt++ {
		form := url.Values{}
		form.Set("token", token)
		form.Set("token_type_hint", "refresh_token")
		form.Set("client_id", clientID)
		req, err := http.NewRequestWithContext(ctx, http.MethodPost, endpoint, strings.NewReader(form.Encode()))
		if err != nil {
			return err
		}
		req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
		resp, err := m.httpClient.Do(req)
		if err != nil {
			lastErr = err
		} else {
			_, _ = io.Copy(io.Discard, io.LimitReader(resp.Body, 4096))
			_ = resp.Body.Close()
			if resp.StatusCode >= 200 && resp.StatusCode < 300 {
				return nil
			}
			lastErr = fmt.Errorf("revocation endpoint returned status %d", resp.StatusCode)
			if resp.StatusCode < 500 {
				return lastErr
			}
		}
		if attempt == 0 {
			select {
			case <-ctx.Done():
				return ctx.Err()
			case <-time.After(300 * time.Millisecond):
			}
		}
	}
	return lastErr
}

func parseScopeList(raw string) []string {
	fields := strings.Fields(raw)
	if len(fields) == 0 {
		return nil
	}
	seen := make(map[string]struct{}, len(fields))
	out := make([]string, 0, len(fields))
	for _, f := range fields {
		if _, ok := seen[f]; ok {
			continue
		}
		seen[f] = struct{}{}
		out = append(out, f)
	}
	return out
}

func parseEarliestRefreshAt(raw json.RawMessage) (time.Time, bool) {
	trimmed := strings.TrimSpace(string(raw))
	if trimmed == "" || trimmed == "null" {
		return time.Time{}, false
	}
	var unixSec float64
	if json.Unmarshal(raw, &unixSec) == nil && unixSec > 0 {
		sec := int64(unixSec)
		nsec := int64((unixSec - float64(sec)) * float64(time.Second))
		return time.Unix(sec, nsec).UTC(), true
	}
	var str string
	if json.Unmarshal(raw, &str) == nil {
		if parsed, err := time.Parse(time.RFC3339, strings.TrimSpace(str)); err == nil {
			return parsed.UTC(), true
		}
	}
	return time.Time{}, false
}

func isTerminalRefreshError(oerr oauthErrorResponse, statusCode int) bool {
	switch strings.ToLower(strings.TrimSpace(oerr.Error)) {
	case "invalid_grant",
		"invalid_client",
		"unauthorized_client",
		"access_denied",
		"invalid_refresh_token",
		"token_expired",
		"refresh_token_expired",
		"refresh_token_invalidated",
		"refresh_token_reused":
		return true
	}
	return statusCode == http.StatusUnauthorized
}

func formatOAuthExchangeError(prefix string, oerr oauthErrorResponse, statusCode int, err error) string {
	detail := strings.TrimSpace(oerr.ErrorDescription)
	if detail == "" {
		detail = strings.TrimSpace(oerr.Error)
	}
	if detail != "" {
		return prefix + ": " + detail
	}
	if statusCode == http.StatusForbidden {
		return prefix + "（HTTP 403，请检查本机网络或代理设置）"
	}
	if statusCode > 0 {
		return fmt.Sprintf("%s（HTTP %d）", prefix, statusCode)
	}
	if err != nil {
		if errors.Is(err, context.DeadlineExceeded) {
			return prefix + "（请求超时，请检查本机网络或代理设置）"
		}
		var netErr net.Error
		if errors.As(err, &netErr) && netErr.Timeout() {
			return prefix + "（网络超时，请检查本机网络或代理设置）"
		}
		return prefix + "（网络请求失败，请检查本机网络或代理设置）"
	}
	return prefix
}

func writeCallbackHTML(w http.ResponseWriter, statusCode int, success bool, message string) {
	title := "Tuka · ChatGPT 授权失败"
	accent := "#dc2626"
	badge := "授权未完成"
	if success {
		title = "Tuka · ChatGPT 授权成功"
		accent = "#16a34a"
		badge = "授权成功"
	}
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	w.Header().Set("Cache-Control", "no-store")
	w.Header().Set("Referrer-Policy", "no-referrer")
	w.WriteHeader(statusCode)
	_, _ = fmt.Fprintf(w, `<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<title>%s</title>
<style>
body{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif;background:#f8fafc;color:#0f172a}
.card{max-width:440px;margin:24px;padding:28px 32px;border-radius:16px;background:#fff;box-shadow:0 10px 30px rgba(15,23,42,.08);border:1px solid #e2e8f0}
.badge{display:inline-block;padding:4px 10px;border-radius:999px;font-size:12px;font-weight:600;color:#fff;background:%s;margin-bottom:12px}
h1{margin:0 0 10px;font-size:20px}
p{margin:0;line-height:1.6;color:#475569;font-size:14px}
</style>
</head>
<body>
<div class="card">
  <div class="badge">%s</div>
  <h1>Sign in with ChatGPT</h1>
  <p>%s</p>
</div>
<script>history.replaceState(null,"","/auth/complete");</script>
</body>
</html>`, html.EscapeString(title), accent, html.EscapeString(badge), html.EscapeString(message))
}

// CompleteRemote reuses provider validation and the same single-use claim as loopback.
func (m *Manager) CompleteRemote(w http.ResponseWriter, r *http.Request, id string, q url.Values) {
	m.mu.Lock()
	flow := m.pending
	m.mu.Unlock()
	if flow == nil || !flow.remote || flow.id != id || !m.now().Before(flow.expiresAt) {
		http.Error(w, "expired flow", 410)
		return
	}
	for k, values := range q {
		switch k {
		case "state", "code", "client_id", "iss", "error", "error_description":
			if len(values) == 1 {
				continue
			}
		}
		http.Error(w, "invalid callback", http.StatusBadRequest)
		return
	}
	// Do not persist untrusted provider descriptions or echo arbitrary input.
	if q.Has("error") {
		q.Set("error", "access_denied")
		q.Del("error_description")
	}
	callback := r.Clone(r.Context())
	callback.Host = flow.boundAddr
	callback.URL.RawQuery = q.Encode()
	m.handleCallback(flow, w, callback)
}
