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
)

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
	HTTPClient   *http.Client
	Logger       *slog.Logger
	Now          func() time.Time
	// OnChange is invoked asynchronously whenever the OAuth status transitions
	// (callback completed/failed, refresh invalid_grant, logout, etc.).
	OnChange func(Status)
}

// Status is the secret-redacted OAuth state returned to desktop UI and SSE subscribers.
type Status struct {
	Connected        bool   `json:"connected"`
	PlanUsageGranted bool   `json:"planUsageGranted"`
	Email            string `json:"email,omitempty"`
	Name             string `json:"name,omitempty"`
	PlanType         string `json:"planType,omitempty"`
	ExpiresAt        string `json:"expiresAt,omitempty"`
	NeedsReauth      bool   `json:"needsReauth"`
	Pending          bool   `json:"pending"`
	FlowID           string `json:"flowId,omitempty"`
	FlowExpiresAt    string `json:"flowExpiresAt,omitempty"`
	LastError        string `json:"lastError,omitempty"`
	RestartRequired  bool   `json:"restartRequired,omitempty"`
}

// StartResult is returned by POST /api/chat/auth/openai/start.
type StartResult struct {
	FlowID       string `json:"flowId"`
	AuthorizeURL string `json:"authorizeUrl"`
	ExpiresAt    string `json:"expiresAt"`
}

var safeClientIDPattern = regexp.MustCompile(`^[a-zA-Z0-9_-]{1,200}$`)

type pendingFlow struct {
	id              string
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

	mu        sync.Mutex
	record    Record
	pending   *pendingFlow
	discovery *cachedDiscovery
	jwks      *cachedJWKS

	// refreshMu serializes refresh_token rotation so concurrent LLM calls
	// (main agent, title generator, subagents) never reuse a rotated token.
	refreshMu sync.Mutex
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
	client := cfg.HTTPClient
	if client == nil {
		client = &http.Client{Timeout: 30 * time.Second}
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
	return &Manager{
		cfg:        cfg,
		storePath:  storePath,
		httpClient: client,
		logger:     logger,
		now:        nowFn,
		record:     rec,
	}, nil
}

// Status returns a secret-redacted snapshot of the current OAuth state.
func (m *Manager) Status() Status {
	m.mu.Lock()
	defer m.mu.Unlock()
	return m.statusLocked()
}

func (m *Manager) statusLocked() Status {
	rec := m.record
	connected := strings.TrimSpace(rec.AccessToken) != "" ||
		strings.TrimSpace(rec.RefreshToken) != "" ||
		strings.TrimSpace(rec.Account.Sub) != ""
	st := Status{
		Connected:        connected,
		PlanUsageGranted: connected && HasPlanUsageScope(rec.GrantedScopes),
		Email:            rec.Account.Email,
		Name:             rec.Account.Name,
		PlanType:         rec.Account.PlanType,
		NeedsReauth:      rec.NeedsReauth,
		LastError:        rec.LastError,
	}
	if !rec.ExpiresAt.IsZero() {
		st.ExpiresAt = rec.ExpiresAt.UTC().Format(time.RFC3339)
	}
	if m.pending != nil {
		st.Pending = true
		st.FlowID = m.pending.id
		st.FlowExpiresAt = m.pending.expiresAt.UTC().Format(time.RFC3339)
	}
	return st
}

// HasUsableCredentials reports whether local OAuth tokens can authenticate plan requests.
func (m *Manager) HasUsableCredentials() bool {
	m.mu.Lock()
	defer m.mu.Unlock()
	return IsUsable(m.record)
}

// Start launches a temporary loopback callback server and returns the OpenAI authorization URL.
func (m *Manager) Start(ctx context.Context) (StartResult, error) {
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

	ln, err := net.Listen("tcp", m.cfg.CallbackAddr)
	if err != nil {
		return StartResult{}, fmt.Errorf("listen loopback callback: %w", err)
	}
	boundAddr := ln.Addr().String()
	redirectURI := "http://" + boundAddr + callbackPath

	m.mu.Lock()
	if m.pending != nil {
		m.stopPendingLocked(m.pending)
	}
	if strings.TrimSpace(m.record.HostID) == "" {
		m.record.HostID = "urn:uuid:" + uuid.NewString()
		m.record.UpdatedAt = m.now().UTC()
		if saveErr := SaveRecord(m.storePath, m.record); saveErr != nil {
			m.mu.Unlock()
			_ = ln.Close()
			return StartResult{}, saveErr
		}
	}
	hostID := m.record.HostID
	existingClientID := strings.TrimSpace(m.record.ClientID)
	existingEmail := strings.TrimSpace(m.record.Account.Email)
	needsReconsent := existingClientID != "" && (!HasPlanUsageScope(m.record.GrantedScopes) || m.record.NeedsReauth)
	flowID := uuid.NewString()
	expiresAt := m.now().UTC().Add(m.cfg.FlowTimeout)

	flowCtx, flowCancel := context.WithTimeout(context.Background(), m.cfg.FlowTimeout)
	mux := http.NewServeMux()
	srv := &http.Server{
		Handler:           mux,
		ReadHeaderTimeout: 10 * time.Second,
	}
	flow := &pendingFlow{
		id:              flowID,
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
	m.record.LastError = ""
	m.mu.Unlock()

	mux.HandleFunc("GET "+callbackPath, func(w http.ResponseWriter, r *http.Request) {
		m.handleCallback(flow, w, r)
	})

	go func() {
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

// Cancel aborts any active authorization flow and closes its temporary listener.
func (m *Manager) Cancel() bool {
	m.mu.Lock()
	if m.pending == nil {
		m.mu.Unlock()
		return false
	}
	m.stopPendingLocked(m.pending)
	status := m.statusLocked()
	m.mu.Unlock()
	m.notifyChange(status)
	return true
}

// Close shuts down any active callback listener on daemon exit.
func (m *Manager) Close() {
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.pending != nil {
		m.stopPendingLocked(m.pending)
	}
}

// Logout revokes the refresh token (best-effort) and erases local OAuth tokens.
func (m *Manager) Logout(ctx context.Context, resetClient bool) error {
	m.refreshMu.Lock()
	defer m.refreshMu.Unlock()

	m.mu.Lock()
	if m.pending != nil {
		m.stopPendingLocked(m.pending)
	}
	refreshToken := m.record.RefreshToken
	clientID := m.record.ClientID
	m.mu.Unlock()

	if refreshToken != "" && clientID != "" {
		doc := m.getDiscovery(ctx)
		if doc.RevocationEndpoint != "" {
			if err := m.revokeToken(ctx, doc.RevocationEndpoint, clientID, refreshToken); err != nil {
				m.logger.Warn("best-effort openai oauth token revocation failed", "error", err)
			}
		}
	}

	m.mu.Lock()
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
	status := m.statusLocked()
	m.mu.Unlock()

	m.notifyChange(status)
	return nil
}

// Token returns a valid OAuth access token for calling https://api.openai.com/v1,
// transparently refreshing and persisting rotated refresh tokens when needed.
func (m *Manager) Token(ctx context.Context) (string, error) {
	now := m.now().UTC()
	m.mu.Lock()
	rec := m.record
	m.mu.Unlock()

	if rec.NeedsReauth {
		return "", contracts.E(contracts.ErrAuthRequired, "ChatGPT 订阅授权已失效，请在桌面端设置中重新登录", nil)
	}
	if !HasPlanUsageScope(rec.GrantedScopes) {
		if strings.TrimSpace(rec.AccessToken) == "" && strings.TrimSpace(rec.RefreshToken) == "" {
			return "", contracts.E(contracts.ErrAuthRequired, "尚未登录 ChatGPT 账号，请在桌面端设置中完成登录", nil)
		}
		return "", contracts.E(contracts.ErrPermissionDenied, "当前 ChatGPT 登录未授予订阅额度使用权限，请在设置中重新授权", nil)
	}

	if token, ok := usableCachedToken(rec, now, m.cfg.RefreshLead); ok {
		return token, nil
	}
	return m.refreshLocked(ctx, "", false)
}

// ForceRefresh forces a refresh after an HTTP 401 from OpenAI, bypassing earliest_refresh_at.
// If another goroutine already rotated away from rejectedToken, the fresh token is returned directly.
func (m *Manager) ForceRefresh(ctx context.Context, rejectedToken string) (string, error) {
	return m.refreshLocked(ctx, strings.TrimSpace(rejectedToken), true)
}

func usableCachedToken(rec Record, now time.Time, refreshLead time.Duration) (string, bool) {
	token := strings.TrimSpace(rec.AccessToken)
	if token == "" {
		return "", false
	}
	if rec.ExpiresAt.IsZero() {
		return token, true
	}
	// Still comfortably before proactive refresh lead time.
	if now.Before(rec.ExpiresAt.Add(-refreshLead)) {
		return token, true
	}
	// Respect server-advised earliest_refresh_at while the token still has a small safety margin.
	if !rec.EarliestRefreshAt.IsZero() && now.Before(rec.EarliestRefreshAt) && now.Before(rec.ExpiresAt.Add(-minExpiryBuffer)) {
		return token, true
	}
	return "", false
}

func (m *Manager) refreshLocked(ctx context.Context, rejectedToken string, force bool) (string, error) {
	m.refreshMu.Lock()
	defer m.refreshMu.Unlock()

	now := m.now().UTC()
	m.mu.Lock()
	rec := m.record
	m.mu.Unlock()

	if rec.NeedsReauth {
		return "", contracts.E(contracts.ErrAuthRequired, "ChatGPT 订阅授权已失效，请在桌面端设置中重新登录", nil)
	}
	if !HasPlanUsageScope(rec.GrantedScopes) {
		return "", contracts.E(contracts.ErrPermissionDenied, "当前 ChatGPT 登录未授予订阅额度使用权限，请在设置中重新授权", nil)
	}
	if force {
		if cur := strings.TrimSpace(rec.AccessToken); cur != "" && cur != rejectedToken && (rec.ExpiresAt.IsZero() || now.Before(rec.ExpiresAt.Add(-minExpiryBuffer))) {
			return cur, nil
		}
	} else if token, ok := usableCachedToken(rec, now, m.cfg.RefreshLead); ok {
		return token, nil
	}

	if strings.TrimSpace(rec.RefreshToken) == "" || strings.TrimSpace(rec.ClientID) == "" {
		m.markReauthRequired("缺少刷新令牌，请重新登录 ChatGPT")
		return "", contracts.E(contracts.ErrAuthRequired, "ChatGPT 登录已过期且无可用刷新令牌，请重新登录", nil)
	}

	if err := ctx.Err(); err != nil {
		return "", contracts.ContextError("openai oauth refresh", err)
	}

	// Finish and persist refresh_token rotation even if the calling chat turn is
	// cancelled mid-flight; aborting after OpenAI rotates would lose the sole
	// valid replacement refresh token.
	refreshCtx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	doc := m.getDiscovery(refreshCtx)
	form := url.Values{}
	form.Set("grant_type", "refresh_token")
	form.Set("refresh_token", rec.RefreshToken)
	form.Set("client_id", rec.ClientID)
	form.Set("resource", m.cfg.Resource)

	tok, oauthErr, statusCode, err := m.exchangeToken(refreshCtx, doc.TokenEndpoint, form, true)
	if err != nil {
		if isTerminalRefreshError(oauthErr, statusCode) {
			msg := formatOAuthError("刷新授权失败，请重新登录 ChatGPT", oauthErr)
			m.markReauthRequired(msg)
			return "", contracts.E(contracts.ErrAuthRequired, msg, err)
		}
		return "", &contracts.Error{
			Code:      contracts.ErrUnavailable,
			Message:   "刷新 ChatGPT 登录令牌失败，请稍后重试",
			Retryable: true,
			Cause:     err,
		}
	}

	updated := rec
	updated.AccessToken = tok.AccessToken
	if strings.TrimSpace(tok.RefreshToken) != "" {
		updated.RefreshToken = tok.RefreshToken
	}
	if tok.ExpiresIn > 0 {
		updated.ExpiresAt = now.Add(time.Duration(tok.ExpiresIn) * time.Second)
	}
	if earliest, ok := parseEarliestRefreshAt(tok.EarliestRefreshAt); ok {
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
				m.markReauthRequired("刷新返回的 ChatGPT 账号身份不一致，请重新登录原账号")
				return "", contracts.E(contracts.ErrAuthRequired, "刷新返回的 ChatGPT 账号身份不一致，请重新登录", nil)
			}
			updated.Account = acct
		}
	}
	updated.NeedsReauth = false
	updated.LastError = ""
	updated.UpdatedAt = now

	// Persist rotated refresh_token before returning to callers.
	if err := SaveRecord(m.storePath, updated); err != nil {
		return "", fmt.Errorf("persist refreshed openai oauth token: %w", err)
	}
	m.mu.Lock()
	m.record = updated
	m.mu.Unlock()

	if err := ctx.Err(); err != nil {
		return "", contracts.ContextError("openai oauth refresh", err)
	}
	return updated.AccessToken, nil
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
	if m.pending != flow {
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
		m.recordFailure("ChatGPT 授权未完成: " + msg)
		writeCallbackHTML(w, http.StatusOK, false, "授权未完成："+msg+"。请关闭此页面并返回 Tuka。")
		return
	}

	codes := q["code"]
	if len(codes) != 1 || strings.TrimSpace(codes[0]) == "" {
		m.recordFailure("回调缺少授权码（code）")
		writeCallbackHTML(w, http.StatusBadRequest, false, "回调缺少授权码，请回到 Tuka 重新登录。")
		return
	}
	code := strings.TrimSpace(codes[0])

	clientIDs := q["client_id"]
	if len(clientIDs) > 1 {
		m.recordFailure("回调包含多个 client_id")
		writeCallbackHTML(w, http.StatusBadRequest, false, "回调参数无效，请回到 Tuka 重新登录。")
		return
	}
	issuedClientID := ""
	if len(clientIDs) == 1 {
		issuedClientID = strings.TrimSpace(clientIDs[0])
	}
	if flow.initialClientID != "" && issuedClientID != "" && issuedClientID != flow.initialClientID {
		m.recordFailure("回调返回的 client_id 与已注册客户端不一致")
		writeCallbackHTML(w, http.StatusBadRequest, false, "客户端注册标识不一致，请回到 Tuka 重试。")
		return
	}
	effectiveClientID := issuedClientID
	if effectiveClientID == "" {
		effectiveClientID = flow.initialClientID
	}
	if effectiveClientID == "" || effectiveClientID == DynamicAgentClientID || !safeClientIDPattern.MatchString(effectiveClientID) {
		m.recordFailure("OpenAI 回调未返回有效的动态注册 client_id")
		writeCallbackHTML(w, http.StatusBadRequest, false, "未能获取有效的客户端标识，请回到 Tuka 重试。")
		return
	}

	// Persist newly issued dynamic client_id before exchanging the one-time code
	// so a transient token exchange failure does not register duplicate apps on retry.
	m.mu.Lock()
	if m.record.ClientID == "" {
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

	tok, oauthErr, _, err := m.exchangeToken(exchangeCtx, doc.TokenEndpoint, form, false)
	if err != nil {
		msg := formatOAuthError("换取 ChatGPT 访问令牌失败", oauthErr)
		m.recordFailure(msg)
		writeCallbackHTML(w, http.StatusOK, false, msg+"。请关闭此页面并返回 Tuka 重试。")
		return
	}

	var account Account
	if strings.TrimSpace(tok.IDToken) != "" {
		verifiedAccount, verifyErr := m.verifyIDToken(exchangeCtx, doc, tok.IDToken, effectiveClientID, flow.nonce)
		if verifyErr != nil {
			m.recordFailure("校验 ChatGPT 身份令牌失败: " + verifyErr.Error())
			writeCallbackHTML(w, http.StatusOK, false, "身份令牌校验失败，请回到 Tuka 重试。")
			return
		}
		account = verifiedAccount
	}

	now := m.now().UTC()
	scopes := parseScopeList(tok.Scope)
	hasPlanUsage := HasPlanUsageScope(scopes)
	if hasPlanUsage && strings.TrimSpace(tok.AccessToken) == "" {
		m.recordFailure("OpenAI 未返回访问令牌（access_token）")
		writeCallbackHTML(w, http.StatusOK, false, "未能获取访问令牌，请回到 Tuka 重新登录。")
		return
	}
	var expiresAt time.Time
	if tok.ExpiresIn > 0 {
		expiresAt = now.Add(time.Duration(tok.ExpiresIn) * time.Second)
	}
	earliest, _ := parseEarliestRefreshAt(tok.EarliestRefreshAt)

	m.mu.Lock()
	next := Record{
		HostID:            m.record.HostID,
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
		next.LastError = "已完成登录，但未授予 ChatGPT 订阅额度使用权限（chatgpt.tokens.use.direct）"
	}
	if saveErr := SaveRecord(m.storePath, next); saveErr != nil {
		m.mu.Unlock()
		m.logger.Error("save openai oauth record failed", "error", saveErr)
		writeCallbackHTML(w, http.StatusInternalServerError, false, "保存本地凭据失败，请检查 Tuka 数据目录权限。")
		return
	}
	m.record = next
	status := m.statusLocked()
	m.mu.Unlock()

	m.notifyChange(status)

	if !status.PlanUsageGranted {
		writeCallbackHTML(w, http.StatusOK, false, "已完成 ChatGPT 登录，但未授予订阅额度权限。请返回 Tuka 点击「重新授权」并勾选允许使用订阅额度。")
		return
	}
	writeCallbackHTML(w, http.StatusOK, true, "已成功连接 ChatGPT 订阅额度，可以关闭此页面并返回 Tuka。")
}

func (m *Manager) expireFlow(flow *pendingFlow) {
	m.mu.Lock()
	if m.pending != flow {
		m.mu.Unlock()
		return
	}
	m.stopPendingLocked(flow)
	if m.record.LastError == "" {
		m.record.LastError = "登录超时，请重新发起授权"
	}
	status := m.statusLocked()
	m.mu.Unlock()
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

func (m *Manager) recordFailure(msg string) {
	m.mu.Lock()
	m.record.LastError = msg
	m.record.UpdatedAt = m.now().UTC()
	_ = SaveRecord(m.storePath, m.record)
	status := m.statusLocked()
	m.mu.Unlock()
	m.notifyChange(status)
}

func (m *Manager) markReauthRequired(msg string) {
	m.mu.Lock()
	m.record.NeedsReauth = true
	m.record.LastError = msg
	m.record.UpdatedAt = m.now().UTC()
	_ = SaveRecord(m.storePath, m.record)
	status := m.statusLocked()
	m.mu.Unlock()
	m.notifyChange(status)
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
	defer resp.Body.Close()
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
			resp.Body.Close()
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

func formatOAuthError(prefix string, oerr oauthErrorResponse) string {
	detail := strings.TrimSpace(oerr.ErrorDescription)
	if detail == "" {
		detail = strings.TrimSpace(oerr.Error)
	}
	if detail == "" {
		return prefix
	}
	return prefix + ": " + detail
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
