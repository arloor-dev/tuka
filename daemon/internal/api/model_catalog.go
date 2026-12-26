package api

import (
	"cmp"
	"context"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"
	"weak"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/model/provider/deepseek"
	"github.com/arloor/tuka/daemon/internal/model/provider/gemini"
	"github.com/arloor/tuka/daemon/internal/model/provider/grok"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
	"github.com/arloor/tuka/daemon/internal/openaioauth"
	"google.golang.org/genai"
)

type catalogOption struct {
	CatalogTools              model.CatalogTools    `json:"hostedTools,omitzero"`
	AdvertisedDefaultThinking model.ThinkingLevel   `json:"advertisedDefaultThinking,omitempty"`
	SupportsImages            *bool                 `json:"supportsImages,omitempty"`
	Aliases                   []string              `json:"aliases,omitempty"`
	ID                        string                `json:"id"`
	Name                      string                `json:"name,omitempty"`
	Levels                    []model.ThinkingLevel `json:"thinkingLevels,omitempty"`
	Default                   model.ThinkingLevel   `json:"defaultThinking"`
	Inferred                  bool                  `json:"inferred"`
	Limits                    model.TokenLimits     `json:"tokenLimits,omitzero"`
}

type modelCatalog struct {
	cached       bool
	Models       []catalogOption `json:"models"`
	Source       string          `json:"source"`
	Default      string          `json:"defaultModel"`
	RefreshAfter int64           `json:"refreshAfterSeconds"`
}

type cachedCatalog struct {
	Version  int
	Identity string
	Updated  time.Time
	Catalog  modelCatalog
}

const (
	catalogTTL     = 6 * time.Hour
	catalogVersion = 4 // v3 discarded Vertex publisher token limits.
)

type CatalogProfile struct {
	source   string
	identity string
	official bool
	private  bool
	revision uint64 // Transient OAuth probe guard, not part of the disk cache key.
}

// NewCatalogProfile identifies the effective connection. Only the hash is
// retained; draft credentials never enter the shared cache.
func NewCatalogProfile(source, credential, baseURL, project, location, credentialsFile string) CatalogProfile {
	var vertexOfficial bool
	switch source {
	case "openai", "openaiOAuth":
		baseURL = cmp.Or(baseURL, openairesponses.DefaultBaseURL)
	case "opencode-go":
		baseURL = openairesponses.OpenCodeGoBaseURL
	case "grok":
		baseURL = cmp.Or(baseURL, grok.DefaultBaseURL)
	case "googleAiStudio":
		baseURL = cmp.Or(baseURL, gemini.DeveloperBaseURL)
	case "gemini":
		// Keep the actual endpoint in the cache identity, including for regional hosts.
		vertexOfficial = baseURL == "" || strings.TrimRight(baseURL, "/") == strings.TrimRight(gemini.DefaultBaseURLForLocation(location), "/")
		if credential == "" && project != "" && credentialsFile == "" {
			// The implicit ADC identity may change across launches. Let each
			// runtime discover privately rather than share a disk snapshot.
			return CatalogProfile{official: vertexOfficial, source: "gemini", private: true}
		}
		location = cmp.Or(location, gemini.DefaultLocation)
	case "deepseek":
		baseURL = cmp.Or(baseURL, deepseek.DefaultBaseURL)
	default:
		if !model.IsResponsesConnection(source) {
			return CatalogProfile{}
		} // Never turn arbitrary strings into cache paths.
	}
	var credentialVersion string
	if credentialsFile != "" {
		credPath := credentialsFile
		if rel, ok := strings.CutPrefix(credPath, "~/"); ok {
			if home, err := os.UserHomeDir(); err == nil {
				credPath = filepath.Join(home, rel)
			}
		}
		if info, err := os.Stat(credPath); err == nil {
			credentialVersion = info.ModTime().String()
		} else {
			return CatalogProfile{}
		}
	}
	key, _ := json.Marshal([]string{source, strings.TrimSpace(credential), strings.TrimRight(strings.TrimSpace(baseURL), "/"), project, location, credentialsFile, credentialVersion})
	official := map[string]string{"openai": openairesponses.DefaultBaseURL, "deepseek": deepseek.DefaultBaseURL, "googleAiStudio": gemini.DeveloperBaseURL}
	endpoint, known := official[source]
	return CatalogProfile{official: vertexOfficial || known && strings.TrimRight(baseURL, "/") == endpoint, source: source, identity: fmt.Sprintf("%x", sha256.Sum256(key))}
}

// OAuthCatalogProfile scopes discovery to the selected ChatGPT account.
func OAuthCatalogProfile(status openaioauth.Status) CatalogProfile {
	if !status.PlanUsageGranted || status.ActiveAccountID == "" {
		return CatalogProfile{source: "openaiOAuth"}
	}
	credential := status.ActiveAccountID
	for _, acct := range status.Accounts {
		if acct.ID == status.ActiveAccountID {
			credential += "\x00" + acct.Sub + "\x00" + acct.ChatGPTAccountID
			break
		}
	}
	profile := NewCatalogProfile("openaiOAuth", credential, "", "", "", "")
	profile.revision = status.AccountSelection
	return profile
}

// WithCatalogURL scopes a connection's catalog cache identity to its custom
// catalog URL so changing the URL retires snapshots from the previous endpoint.
func (p CatalogProfile) WithCatalogURL(catalogURL string, sendKey bool) CatalogProfile {
	catalogURL = strings.TrimSpace(catalogURL)
	if p.identity == "" || catalogURL == "" || !model.IsResponsesConnection(p.source) {
		return p
	}
	key, _ := json.Marshal([]any{p.identity, catalogURL, sendKey, "hosted_tools_v1"})
	p.identity = fmt.Sprintf("%x", sha256.Sum256(key))
	return p
}

// ModelCatalogs shares validated catalog snapshots between settings, chat and
// background runs. At most one persisted entry per provider profile is kept.
type ModelCatalogs struct {
	active   map[string]string
	dir      string
	mu       sync.Mutex
	entries  map[any]cachedCatalog
	pending  map[probeKey]chan struct{}
	failures map[weak.Pointer[adkbridge.Bridge]]catalogFailure
}

type probeKey struct {
	key     any
	profile CatalogProfile
}
type catalogFailure struct {
	profile CatalogProfile
	retryAt time.Time
}

func NewModelCatalogs(configPath string) *ModelCatalogs {
	var dir string
	if configPath != "" {
		dir = filepath.Join(filepath.Dir(configPath), "model-catalogs")
	}
	return &ModelCatalogs{dir: dir, pending: make(map[probeKey]chan struct{}), entries: make(map[any]cachedCatalog), failures: make(map[weak.Pointer[adkbridge.Bridge]]catalogFailure)}
}

// Activate retires credentials at publication, not preparation. A late probe
// from an old runner can finish its turn but cannot repopulate shared storage.
func (c *ModelCatalogs) Activate(runtimes map[string]ModelRuntime) {
	if c == nil {
		return
	}
	next := map[string]string{}
	for id, rt := range runtimes {
		if model.IsResponsesConnection(id) && rt.CatalogProfile != nil {
			next[id] = rt.CatalogProfile().identity
		}
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	for id, identity := range c.active {
		if next[id] != identity {
			delete(c.entries, id)
			if c.dir != "" {
				_ = os.Remove(filepath.Join(c.dir, id+".json"))
			}
		}
	}
	c.active = next
}
func (c *ModelCatalogs) retired(p CatalogProfile) bool {
	return c.active != nil && model.IsResponsesConnection(p.source) && c.active[p.source] != p.identity
}
func (c *ModelCatalogs) loadLocked(key any, profile CatalogProfile) (cachedCatalog, bool) {
	if c.retired(profile) {
		return cachedCatalog{}, false
	}
	if entry, ok := c.entries[key]; ok && entry.Identity == profile.identity {
		return entry, true
	}
	if c.dir == "" || profile.private || profile.source == "" {
		return cachedCatalog{}, false
	}
	var entry cachedCatalog
	if raw, err := os.ReadFile(filepath.Join(c.dir, profile.source+".json")); err == nil &&
		json.Unmarshal(raw, &entry) == nil && entry.Identity == profile.identity && len(entry.Catalog.Models) > 0 {
		c.entries[key] = entry
		return entry, true
	}
	return cachedCatalog{}, false
}

func (c *ModelCatalogs) storeLocked(key any, profile CatalogProfile, entry cachedCatalog) {
	if c.retired(profile) {
		return
	}
	c.entries[key] = entry
	if c.dir != "" && !profile.private && profile.source != "" {
		saveCatalog(filepath.Join(c.dir, profile.source+".json"), entry)
	}
}

func (e cachedCatalog) refreshAfter() int64 {
	if age := time.Since(e.Updated); e.Version == catalogVersion && age >= 0 && age < catalogTTL {
		return int64((catalogTTL - age) / time.Second)
	}
	return 0
}

func projectCatalog(source, defaultID string, models []model.ModelDescriptor) modelCatalog {
	options := make([]catalogOption, 0, len(models))
	for _, m := range models {
		options = append(options, catalogOption{
			ID: m.ID, Aliases: m.Aliases, Name: m.DisplayName, Levels: m.Capabilities.ThinkingLevels,
			AdvertisedDefaultThinking: m.AdvertisedDefaultThinking, Default: cmp.Or(m.DefaultThinking, model.ThinkingHigh), Inferred: m.InferredLevels,
			Limits: m.TokenLimits, SupportsImages: m.SupportsImages, CatalogTools: m.CatalogTools,
		})
	}
	return modelCatalog{Models: options, Source: source, Default: defaultID, RefreshAfter: int64(catalogTTL / time.Second)}
}

// RuntimeBudget discovers against the inference backend if no matching fresh
// settings or runtime snapshot is available. OAuth's active account is read
// again after discovery so an account switch can't cache mismatched limits.
func (c *ModelCatalogs) RuntimeBudget(ctx context.Context, runtime ModelRuntime, modelID string) adkbridge.TurnBudget {
	return c.runtimeCatalog(ctx, runtime).budgetFor(runtime, modelID)
}

func (catalog modelCatalog) budgetFor(runtime ModelRuntime, id string) adkbridge.TurnBudget {
	budget := adkbridge.TurnBudget{Limits: catalog.limitsFor(runtime, id)}
	if llm := runtime.MainLLM; llm != nil && llm.Backend != nil && model.IsResponsesConnection(llm.Backend.ID()) {
		budget.TextOnly = true
		budget.ThinkingLevels = []model.ThinkingLevel{}
		if opt := catalog.lookup(id); opt != nil {
			budget.CatalogTools = opt.CatalogTools
			budget.TextOnly = opt.SupportsImages == nil || !*opt.SupportsImages
			budget.ThinkingLevels = append(budget.ThinkingLevels, opt.Levels...)
		}
		return budget
	}
	if llm := runtime.MainLLM; llm != nil && llm.Backend != nil && llm.Backend.ID() == "opencode-go" {
		budget.TextOnly = !catalog.openCodeImages(id)
		budget.ThinkingLevels = catalog.openCodeLevels(id)
		// Offline hints can validate a user's choice, but never opt a worker
		// into an explicit effort without a declaration from this model.
		if option := catalog.lookup(id); option != nil && !option.Inferred && slices.Contains(option.Levels, model.ThinkingLow) {
			budget.WorkerThinking = model.ThinkingLow
		}
	}
	return budget
}

// Only use published specifications for exact IDs on their own endpoint.
// In particular a compatible gateway can advertise a smaller account limit.
func (catalog modelCatalog) limitsFor(runtime ModelRuntime, id string) model.TokenLimits {
	limits := catalog.tokenLimits(id)
	if limits.HasInputBudget() {
		limits.Source = "remote"
		if catalog.cached {
			limits.Source = "cached"
		}
		return limits
	}
	if runtime.CatalogProfile != nil {
		limits = runtime.CatalogProfile().fallback(id, limits)
		if limits.HasInputBudget() {
			limits.Source = "builtin"
			return limits
		}
	}
	if llm := runtime.MainLLM; llm != nil {
		limits.Input = llm.InputLimitOverride
		limits.Source = "configured"
		if limits.Input <= 0 {
			limits.Input = llm.FallbackInput
			limits.Source = "fallback"
		}
	}
	return limits
}

func (p CatalogProfile) fallback(id string, l model.TokenLimits) model.TokenLimits {
	if !p.official || l.HasInputBudget() {
		return l
	}
	switch p.source {
	case "deepseek":
		if id == deepseek.DefaultModel {
			l.Context = 1048576
			if l.Output <= 0 {
				l.Output = 393216
			}
		}
	case "openai":
		switch id {
		case "gpt-5.4":
			l.Context = 1050000
		case "gpt-5", "gpt-5-mini", "gpt-5-nano", "gpt-5.1", "gpt-5.2":
			l.Context = 400000
		case "gpt-4.1", "gpt-4.1-mini", "gpt-4.1-nano":
			l.Context = 1047576
		case "gpt-4o", "gpt-4o-mini":
			l.Context = 128000
		}
		if l.Output <= 0 {
			switch l.Context {
			case 1050000, 400000:
				l.Output = 128000
			case 1047576:
				l.Output = 32768
			case 128000:
				l.Output = 16384
			}
		}
	case "gemini", "googleAiStudio":
		switch id {
		case "gemini-4-hydrogen", "gemini-4-neon", "gemini-4-neon-cyber-permissive", "gemini-4-carbon", "gemini-4-argon":
			// Gemini 4 shares one window between input, thinking and output.
			l.Context = 1048576
		case "gemini-3.1-pro-preview", "gemini-3-flash-preview", "gemini-3.1-flash-lite", "gemini-3.5-flash-lite",
			"gemini-3.5-flash", "gemini-3.6-flash", "gemini-3.7-flash", "gemini-3.8-flash":
			l.Input = 1048576
			if l.Output <= 0 {
				l.Output = 65536
			}
		case "gemini-2.5-pro", "gemini-2.5-flash", "gemini-2.5-flash-lite":
			l.Input = 1048576
			if l.Output <= 0 {
				l.Output = 65535
			}
		}
	}
	return l
}

// Keep the provider list offline. A chat turn uses its own catalog snapshot.
func (c *ModelCatalogs) cachedCatalog(runtime ModelRuntime) modelCatalog {
	if runtime.CatalogProfile == nil {
		return modelCatalog{}
	}
	profile := runtime.CatalogProfile()
	c.mu.Lock()
	defer c.mu.Unlock()
	entry, ok := c.loadLocked(profile.source, profile)
	if !ok || entry.Version != catalogVersion {
		return modelCatalog{}
	}
	return entry.Catalog
}

func (catalog modelCatalog) openCodeLevels(id string) []model.ThinkingLevel {
	if option := catalog.lookup(id); option != nil {
		// An advertised model with no effort list only accepts the provider default.
		if option.Levels == nil {
			return []model.ThinkingLevel{}
		}
		return option.Levels
	}
	return openairesponses.InferredLevels("opencode-go", id)
}

func (catalog modelCatalog) openCodeImages(id string) bool {
	if option := catalog.lookup(id); option != nil && option.SupportsImages != nil {
		return *option.SupportsImages
	}
	return id == openairesponses.OpenCodeGoModel
}

func (catalog modelCatalog) tokenLimits(id string) model.TokenLimits {
	if option := catalog.lookup(id); option != nil {
		return option.Limits
	}
	return model.TokenLimits{}
}

func (catalog modelCatalog) lookup(id string) *catalogOption {
	// An explicit entry always beats an alias, regardless of list order.
	for i := range catalog.Models {
		if catalog.Models[i].ID == id {
			return &catalog.Models[i]
		}
	}
	for i := range catalog.Models {
		if slices.Contains(catalog.Models[i].Aliases, id) {
			return &catalog.Models[i]
		}
	}
	return nil
}

func (c *ModelCatalogs) runtimeCatalog(ctx context.Context, runtime ModelRuntime) modelCatalog {
	llm := runtime.MainLLM
	if llm == nil || llm.Backend == nil {
		return modelCatalog{}
	}
	var profile CatalogProfile
	if runtime.CatalogProfile != nil {
		profile = runtime.CatalogProfile()
	}
	if profile.source != "" && !profile.private && profile.identity == "" {
		return modelCatalog{} // No active OAuth account.
	}
	var key any = weak.Make(llm) // Embedders without a known connection only get a private memory cache.
	if profile.source != "" && !profile.private {
		key = profile.source
	}
	c.mu.Lock()
	// Retired generations must not keep credentials alive via catalog caches.
	for id, failure := range c.failures {
		if id.Value() == nil || time.Now().After(failure.retryAt) {
			delete(c.failures, id)
		}
	}
	for k := range c.entries {
		if id, ok := k.(weak.Pointer[adkbridge.Bridge]); ok && id.Value() == nil {
			delete(c.entries, k)
		}
	}
	entry, ok := c.loadLocked(key, profile)
	entry.Catalog.cached = true
	if ok && entry.refreshAfter() > 0 {
		c.mu.Unlock()
		return entry.Catalog
	}
	if entry.Version != catalogVersion {
		entry = cachedCatalog{}
		ok = false
	}
	failure := c.failures[weak.Make(llm)]
	if failure.profile == profile && time.Now().Before(failure.retryAt) {
		c.mu.Unlock()
		return entry.Catalog
	}
	id := probeKey{key, profile}
	done, busy := c.pending[id]
	if !busy {
		done = make(chan struct{})
		c.pending[id] = done
	}
	c.mu.Unlock()
	if !busy {
		refresh := func(ctx context.Context) modelCatalog {
			defer func() { c.mu.Lock(); delete(c.pending, id); close(done); c.mu.Unlock() }()
			return c.refresh(ctx, runtime, key, profile, entry.Catalog)
		}
		if !ok {
			return refresh(ctx)
		}
		go refresh(context.WithoutCancel(ctx))
	} else if !ok {
		select {
		case <-ctx.Done():
			return modelCatalog{}
		case <-done:
		}
		if runtime.CatalogProfile != nil && runtime.CatalogProfile() != profile {
			return modelCatalog{}
		}
		c.mu.Lock()
		entry, _ = c.loadLocked(key, profile)
		c.mu.Unlock()
		if entry.Version != catalogVersion {
			return modelCatalog{}
		}
		entry.Catalog.cached = true
	}
	return entry.Catalog
}

func (c *ModelCatalogs) refresh(ctx context.Context, runtime ModelRuntime, key any, profile CatalogProfile, stale modelCatalog) modelCatalog {
	llm := runtime.MainLLM
	probe, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	models, err := llm.Backend.DiscoverModels(probe)
	if ctx.Err() != nil || (runtime.CatalogProfile != nil && runtime.CatalogProfile() != profile) {
		return modelCatalog{}
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	// A concurrent settings refresh may have filled the cache while probing.
	if entry, ok := c.loadLocked(key, profile); ok && entry.refreshAfter() > 0 {
		return entry.Catalog
	}
	if err != nil || len(models) == 0 {
		if llm.Logger != nil {
			llm.Logger.WarnContext(ctx, "model_catalog_refresh_failed", "provider", profile.source, "using_stale_cache", len(stale.Models) > 0)
		}
		c.failures[weak.Make(llm)] = catalogFailure{profile, time.Now().Add(30 * time.Second)}
		return stale
	}
	delete(c.failures, weak.Make(llm))
	source := cmp.Or(profile.source, llm.Backend.ID())
	catalog := projectCatalog(source, bridgeChatDefaults(llm).ID, models)
	c.storeLocked(key, profile, cachedCatalog{catalogVersion, profile.identity, time.Now(), catalog})
	return catalog
}

// A single replaceable file per source bounds disk usage. Never store credentials,
// raw upstream responses or draft catalogs. Cache failures are non-fatal.
func saveCatalog(path string, entry cachedCatalog) {
	dir := filepath.Dir(path)
	if os.MkdirAll(dir, 0700) != nil {
		return
	}
	f, err := os.CreateTemp(dir, ".catalog-*")
	if err != nil {
		return
	}
	defer func() { _ = os.Remove(f.Name()) }()
	err = json.NewEncoder(f).Encode(entry)
	if closeErr := f.Close(); err == nil && closeErr == nil {
		_ = os.Rename(f.Name(), path)
	}
}

var catalogFamilyPattern = regexp.MustCompile(`^(gpt-|gemini-|grok-|o)([0-9]+)(?:\.([0-9]+))?`)
var catalogSnapshotPattern = regexp.MustCompile(`-(?:202[0-9]|001(?:-|$)|exp(?:-|$)|preview(?:-|$))`)

func catalogModelRank(id string) (family, major, minor int, snapshot bool) {
	id = strings.ToLower(id)
	snapshot = catalogSnapshotPattern.MatchString(id)
	if strings.HasPrefix(id, "ft:") || strings.HasPrefix(id, "babbage") || strings.HasPrefix(id, "davinci") {
		return -1, 0, 0, snapshot
	}
	parts := catalogFamilyPattern.FindStringSubmatch(id)
	if parts == nil {
		return 0, 0, 0, snapshot
	}
	major, _ = strconv.Atoi(parts[2])
	minor, _ = strconv.Atoi(parts[3])
	switch parts[1] {
	case "gpt-":
		switch {
		case major >= 5:
			family = 4
		case major == 4:
			family = 2
		default:
			family = -1
		}
	case "o":
		family = 3
	default:
		family = 4
	}
	return
}

// Unlike /api/chat/models (configured runtimes), discovery contacts one
// upstream on cache miss or refresh. Never accept a destination for a stored credential.
// Never write inferred values back into the raw catalog used by runtime probes.
func (catalog modelCatalog) forPicker(p CatalogProfile) modelCatalog {
	catalog.Models = append([]catalogOption(nil), catalog.Models...)
	for i, m := range catalog.Models {
		catalog.Models[i].CatalogTools = nil // Provider parameters are private to the runtime cache.
		catalog.Models[i].Limits = p.fallback(m.ID, m.Limits)
	}
	slices.SortStableFunc(catalog.Models, func(a, b catalogOption) int {
		recommended := func(m catalogOption) int {
			if catalog.Default != "" && (m.ID == catalog.Default || slices.Contains(m.Aliases, catalog.Default)) {
				return 1
			}
			return 0
		}
		if order := cmp.Compare(recommended(b), recommended(a)); order != 0 {
			return order
		}
		af, am, an, as := catalogModelRank(a.ID)
		bf, bm, bn, bs := catalogModelRank(b.ID)
		if order := cmp.Or(cmp.Compare(bf, af), cmp.Compare(bm, am), cmp.Compare(bn, an)); order != 0 {
			return order
		}
		switch {
		case as && !bs:
			return 1
		case bs && !as:
			return -1
		default:
			return 0
		}
	})
	return catalog
}

func catalogErrorMessage(err error) string {
	if errors.Is(err, context.DeadlineExceeded) {
		return "拉取模型列表超时，请检查网络连接或代理设置"
	}
	if err == nil || errors.Is(err, model.ErrNoCatalogModels) {
		return "未发现可用对话模型，请手动填写模型名"
	}
	if contracts.CodeOf(err) == contracts.ErrInvalidArgument {
		return "Base URL 或连接参数格式无效（Grok/DeepSeek 仅支持 HTTPS 地址），请检查后重试"
	}
	var status *openairesponses.CatalogHTTPError
	var geminiError genai.APIError
	var geminiErrorPtr *genai.APIError
	var code int
	switch {
	case errors.As(err, &status) && status != nil:
		code = status.StatusCode
	case errors.As(err, &geminiError):
		code = geminiError.Code
	case errors.As(err, &geminiErrorPtr) && geminiErrorPtr != nil:
		code = geminiErrorPtr.Code
	}
	switch code {
	case http.StatusUnauthorized:
		return "鉴权失败（401），请检查 API Key 或重新登录"
	case http.StatusForbidden:
		return "访问被拒绝（403），请检查密钥权限或区域设置"
	case http.StatusNotFound:
		return "当前端点不支持 /models 接口（404），请手动填写模型名"
	default:
		return "未能获取可用模型，请检查凭据、地址和网络，或手动填写模型名"
	}
}

func (s *Server) discoverModels(w http.ResponseWriter, r *http.Request) {
	if _, ok := s.userID(w, r); !ok {
		return
	}
	if !manage(r) || (s.cfg.Headless && !directManagement(r)) {
		writeError(w, http.StatusForbidden, "forbidden", "仅允许在本机桌面端拉取模型")
		return
	}
	if s.cfg.Settings == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "本地设置未启用")
		return
	}
	var req struct {
		Provider       string `json:"provider"`
		APIKey         string `json:"apiKey"`
		BaseURL        string `json:"baseUrl"`
		CatalogURL     string `json:"catalogUrl"`
		CatalogSendKey bool   `json:"catalogSendKey"`
		PreferCache    bool   `json:"preferCache"`
	}
	if decodeJSON(r.Body, 64<<10, &req) != nil {
		writeError(w, http.StatusBadRequest, "invalid_argument", "模型列表请求格式无效")
		return
	}
	draftBase := strings.TrimSpace(req.BaseURL)
	draftKey := strings.TrimSpace(req.APIKey)
	draftCatalog := strings.TrimSpace(req.CatalogURL)
	if (draftCatalog != "" || req.CatalogSendKey) && req.Provider != model.ProviderThirdPartyResponses {
		writeError(w, http.StatusBadRequest, "invalid_argument", "仅三方 Responses 草稿连接支持指定模型目录 URL")
		return
	}
	if req.Provider == model.ProviderThirdPartyResponses {
		var err error
		draftBase, err = model.ResponsesBaseURL(draftBase)
		if err != nil {
			writeError(w, 400, "invalid_argument", "请填写有效 API 根地址和新密钥")
			return
		}
		draftCatalog, err = model.ResponsesCatalogURL(draftCatalog)
		if err != nil {
			writeError(w, 400, "invalid_argument", err.Error())
			return
		}
		if draftKey == "" && model.CatalogUsesKey(draftBase, draftCatalog, req.CatalogSendKey) {
			writeError(w, 400, "invalid_argument", "预览需要鉴权的目录时请填写 API Key")
			return
		}
	} else if draftBase != "" && draftKey == "" && req.Provider != "deepseek" {
		writeError(w, http.StatusBadRequest, "invalid_argument", "修改 Base URL 后，需填写新 API Key 或先保存设置才能拉取模型")
		return
	}
	ctx, cancel := context.WithTimeout(r.Context(), 16*time.Second)
	defer cancel()
	cfg, err := s.cfg.Settings.Load(ctx)
	if err != nil {
		s.internalError(w, "load local settings", err)
		return
	}
	client := &http.Client{CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
	env := func(k string) string { return strings.TrimSpace(os.Getenv(k)) }
	key := draftKey
	resolve := func(context.Context) (string, error) { return key, nil }
	var backend model.BackendDescriptor
	var models []model.ModelDescriptor
	var baseURL, project, location, credentialsFile string
	var profile CatalogProfile
	var grokBaseURL string
	var defaultID string
	switch req.Provider {
	case model.ProviderThirdPartyResponses:
		// Only the explicit draft type accepts a destination. No cache profile.
		p := openairesponses.ThirdPartyResponsesProfile("responses-00000000000000000000000000000000")
		backend, err = openairesponses.New(openairesponses.Config{Profile: &p, BaseURL: draftBase, CatalogURL: draftCatalog, CatalogSendKey: req.CatalogSendKey, APIKey: resolve, Model: "discovery", HTTPClient: client})
	case "deepseek":
		defaultID = deepseek.DefaultModel
		key = cmp.Or(key, env("DEEPSEEK_API_KEY"), cfg.DeepSeek.APIKey)
		baseURL = cmp.Or(env("DEEPSEEK_BASE_URL"), cfg.DeepSeek.BaseURL, deepseek.DefaultBaseURL)
		if key == "" {
			writeJSON(w, http.StatusOK, modelCatalog{Source: "deepseek", Default: defaultID, RefreshAfter: int64(catalogTTL.Seconds()), Models: []catalogOption{{ID: defaultID, Levels: []model.ThinkingLevel{model.ThinkingOff, model.ThinkingLow, model.ThinkingHigh, model.ThinkingMax}, Default: model.ThinkingHigh, Inferred: true}}})
			return
		}
		backend, err = deepseek.New(deepseek.Config{BaseURL: baseURL, HTTPClient: client, APIKey: resolve})
	case "opencode-go":
		key = cmp.Or(key, env("OPENCODE_API_KEY"), cfg.OpenCodeGo.APIKey)
		if key == "" {
			writeError(w, http.StatusBadRequest, "invalid_argument", "请先填写 OpenCode Go API Key")
			return
		}
		defaultID = cmp.Or(env("OPENCODE_MODEL"), openairesponses.OpenCodeGoModel)
		profile := openairesponses.OpenCodeGoProfile()
		backend, err = openairesponses.New(openairesponses.Config{Profile: &profile, HTTPClient: client, APIKey: resolve})
	case "grok":
		key = cmp.Or(key, env("GROK_API_KEY"), cfg.Grok.APIKey)
		defaultID = cmp.Or(env("GROK_MODEL"), grok.DefaultModel)
		if key == "" {
			writeError(w, http.StatusBadRequest, "invalid_argument", "请先填写 Grok API Key")
			return
		}
		grokBaseURL = cmp.Or(draftBase, env("GROK_BASE_URL"), cfg.Grok.BaseURL, grok.DefaultBaseURL)
		baseURL = grokBaseURL
	case "openai", "openaiOAuth":
		oa := openairesponses.Config{HTTPClient: client, APIKey: resolve}
		if req.Provider == "openaiOAuth" {
			if s.cfg.OpenAIOAuth == nil {
				writeError(w, http.StatusServiceUnavailable, "unavailable", "请先登录 ChatGPT")
				return
			}
			oa.APIKey = s.cfg.OpenAIOAuth.Token
			profile = OAuthCatalogProfile(s.cfg.OpenAIOAuth.Status())
			oa.BaseURL = openairesponses.DefaultBaseURL
			defaultID = openaioauth.DefaultModel
		} else {
			key = cmp.Or(key, env("OPENAI_API_KEY"), cfg.OpenAI.APIKey)
			oa.BaseURL = cmp.Or(draftBase, env("OPENAI_BASE_URL"), cfg.OpenAI.BaseURL)
			defaultID = cmp.Or(env("OPENAI_MODEL"), openairesponses.DefaultModel)
		}
		baseURL = oa.BaseURL
		backend, err = openairesponses.New(oa)
	case "gemini", "googleAiStudio":
		g := gemini.Config{HTTPClient: client, APIKey: resolve, UseDeveloperAPI: req.Provider == "googleAiStudio"}
		defaultID = gemini.DefaultModel
		if g.UseDeveloperAPI {
			key = cmp.Or(key, cfg.GoogleAIStudio.APIKey)
		} else {
			key = cmp.Or(key, env("VERTEX_API_KEY"), env("GEMINI_API_KEY"), env("GOOGLE_API_KEY"), cfg.Gemini.APIKey)
			g.BaseURL = cmp.Or(draftBase, env("GOOGLE_VERTEX_BASE_URL"), env("GEMINI_BASE_URL"), cfg.Gemini.BaseURL)
			g.Project = cmp.Or(env("GOOGLE_CLOUD_PROJECT"), env("GCP_PROJECT"), cfg.Gemini.Project)
			g.Location = cmp.Or(env("GOOGLE_CLOUD_LOCATION"), env("GOOGLE_CLOUD_REGION"), cfg.Gemini.Location)
			g.CredentialsFile = cmp.Or(env("GOOGLE_APPLICATION_CREDENTIALS"), cfg.Gemini.CredentialsFile)
			defaultID = cmp.Or(env("GEMINI_MODEL"), defaultID)
		}
		baseURL, project, location, credentialsFile = g.BaseURL, g.Project, g.Location, g.CredentialsFile
		backend, err = gemini.New(g)
	default:
		rt, ok := s.runtime().Runtimes[req.Provider]
		if !model.IsResponsesConnection(req.Provider) || !ok || rt.MainLLM == nil || rt.CatalogProfile == nil || draftKey != "" || draftBase != "" || draftCatalog != "" {
			writeError(w, http.StatusBadRequest, "invalid_argument", "连接不可用；使用新密钥拉取时请使用草稿类型")
			return
		}
		backend = rt.MainLLM.Backend
		defaultID = bridgeChatDefaults(rt.MainLLM).ID
		profile = rt.CatalogProfile()
	}
	if req.Provider != "openaiOAuth" && !model.IsResponsesConnection(req.Provider) {
		profile = NewCatalogProfile(req.Provider, key, baseURL, project, location, credentialsFile)
	}
	cacheable := draftKey == "" && draftBase == "" && draftCatalog == "" && profile.identity != ""
	if cacheable && req.PreferCache && err == nil {
		catalogs := s.cfg.ModelCatalogs
		catalogs.mu.Lock()
		entry, ok := catalogs.loadLocked(profile.source, profile)
		catalogs.mu.Unlock()
		if ok && entry.Version == catalogVersion {
			entry.Catalog.RefreshAfter = entry.refreshAfter()
			entry.Catalog.Default = defaultID
			writeJSON(w, http.StatusOK, entry.Catalog.forPicker(profile))
			return
		}
	}
	if req.Provider == "grok" {
		models, err = grok.DiscoverModels(ctx, grokBaseURL, key, client)
	} else if err == nil && backend != nil {
		models, err = backend.DiscoverModels(ctx)
	}
	if req.Provider == "openaiOAuth" && OAuthCatalogProfile(s.cfg.OpenAIOAuth.Status()) != profile {
		writeError(w, http.StatusConflict, "conflict", "ChatGPT 账号已切换，请重新拉取模型")
		return
	}
	if err != nil || len(models) == 0 {
		// Upstream errors (including SDK URLs) may contain credentials.
		writeError(w, http.StatusBadGateway, "unavailable", catalogErrorMessage(err))
		return
	}
	catalog := projectCatalog(req.Provider, defaultID, models)
	if cacheable {
		catalogs := s.cfg.ModelCatalogs
		catalogs.mu.Lock()
		if catalogs.retired(profile) {
			catalogs.mu.Unlock()
			writeError(w, http.StatusConflict, "conflict", "连接已变更，请重新拉取模型")
			return
		}
		catalogs.storeLocked(profile.source, profile, cachedCatalog{catalogVersion, profile.identity, time.Now(), catalog})
		catalogs.mu.Unlock()
	}
	writeJSON(w, http.StatusOK, catalog.forPicker(profile))
}

// configuredModelCatalog exposes read-only model discovery for clients that
// cannot pass draft credentials (Web, Android and headless BFF users). It uses
// only server-saved provider settings and the shared catalog cache.
func (s *Server) configuredModelCatalog(w http.ResponseWriter, r *http.Request) {
	if _, ok := s.userID(w, r); !ok {
		return
	}
	if s.cfg.Settings == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "本地设置未启用")
		return
	}
	provider := strings.ToLower(strings.TrimSpace(r.URL.Query().Get("provider")))
	if provider == "" {
		writeError(w, http.StatusBadRequest, "invalid_argument", "缺少模型提供商")
		return
	}
	ctx, cancel := context.WithTimeout(r.Context(), 16*time.Second)
	defer cancel()
	cfg, err := s.cfg.Settings.Load(ctx)
	if err != nil {
		s.internalError(w, "load local settings", err)
		return
	}
	live := s.runtime()
	logical := provider
	switch provider {
	case "openaioauth":
		logical = "openai"
	case "googleaistudio":
		logical = "gemini"
	}
	if _, ok := live.Runtimes[logical]; !ok {
		writeError(w, http.StatusBadRequest, "invalid_argument", "不支持的模型提供商")
		return
	}
	if model.IsResponsesConnection(logical) {
		rt := live.Runtimes[logical]
		catalog := s.cfg.ModelCatalogs.runtimeCatalog(ctx, rt)
		if len(catalog.Models) == 0 || rt.CatalogProfile == nil {
			writeError(w, 502, "unavailable", "连接目录不可用，请检查地址、密钥或手动设置默认模型")
			return
		}
		current := s.runtime().Runtimes[logical]
		if current.CatalogProfile == nil || current.CatalogProfile() != rt.CatalogProfile() {
			writeError(w, http.StatusConflict, "conflict", "连接已变更，请重新拉取模型")
			return
		}
		catalog.Default = bridgeChatDefaults(rt.MainLLM).ID
		writeJSON(w, 200, catalog.forPicker(rt.CatalogProfile()))
		return
	}
	source := logical
	if logical == "openai" && (provider == "openaioauth" || live.OpenAIOAuthActive) {
		source = "openaiOAuth"
	} else if logical == "gemini" && (provider == "googleaistudio" || cfg.UseGoogleAIStudio) {
		source = "googleAiStudio"
	}
	if source == "deepseek" {
		levels := openairesponses.DeepSeekProfile().ThinkingLevels
		catalog := modelCatalog{
			Source: "deepseek", Default: deepseek.DefaultModel,
			RefreshAfter: int64(catalogTTL.Seconds()),
			Models: []catalogOption{{
				ID: deepseek.DefaultModel, Levels: levels,
				Default: model.ThinkingHigh, Inferred: true,
			}},
		}
		writeJSON(w, http.StatusOK, catalog.forPicker(CatalogProfile{official: true, source: "deepseek"}))
		return
	}
	client := &http.Client{CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
	env := func(k string) string { return strings.TrimSpace(os.Getenv(k)) }
	key := ""
	resolve := func(context.Context) (string, error) { return key, nil }
	var backend model.BackendDescriptor
	var models []model.ModelDescriptor
	var baseURL, project, location, credentialsFile string
	var profile CatalogProfile
	var grokBaseURL string
	var defaultID string
	switch source {
	case "opencode-go":
		key = cmp.Or(env("OPENCODE_API_KEY"), cfg.OpenCodeGo.APIKey)
		if key == "" {
			writeError(w, http.StatusBadRequest, "invalid_argument", "请先填写 OpenCode Go API Key")
			return
		}
		defaultID = cmp.Or(env("OPENCODE_MODEL"), openairesponses.OpenCodeGoModel)
		profile := openairesponses.OpenCodeGoProfile()
		backend, err = openairesponses.New(openairesponses.Config{Profile: &profile, HTTPClient: client, APIKey: resolve})
	case "grok":
		key = cmp.Or(env("GROK_API_KEY"), cfg.Grok.APIKey)
		defaultID = cmp.Or(env("GROK_MODEL"), grok.DefaultModel)
		if key == "" {
			writeError(w, http.StatusBadRequest, "invalid_argument", "Grok 未配置 API Key")
			return
		}
		grokBaseURL = cmp.Or(env("GROK_BASE_URL"), cfg.Grok.BaseURL, grok.DefaultBaseURL)
		baseURL = grokBaseURL
	case "openai", "openaiOAuth":
		oa := openairesponses.Config{HTTPClient: client, APIKey: resolve}
		if source == "openaiOAuth" {
			if s.cfg.OpenAIOAuth == nil {
				writeError(w, http.StatusServiceUnavailable, "unavailable", "请先登录 ChatGPT")
				return
			}
			oa.APIKey = s.cfg.OpenAIOAuth.Token
			profile = OAuthCatalogProfile(s.cfg.OpenAIOAuth.Status())
			oa.BaseURL = openairesponses.DefaultBaseURL
			defaultID = openaioauth.DefaultModel
		} else {
			key = cmp.Or(env("OPENAI_API_KEY"), cfg.OpenAI.APIKey)
			oa.BaseURL = cmp.Or(env("OPENAI_BASE_URL"), cfg.OpenAI.BaseURL)
			defaultID = cmp.Or(env("OPENAI_MODEL"), openairesponses.DefaultModel)
		}
		baseURL = oa.BaseURL
		backend, err = openairesponses.New(oa)
	case "gemini", "googleAiStudio":
		g := gemini.Config{HTTPClient: client, APIKey: resolve, UseDeveloperAPI: source == "googleAiStudio"}
		defaultID = gemini.DefaultModel
		if g.UseDeveloperAPI {
			key = cmp.Or(cfg.GoogleAIStudio.APIKey)
		} else {
			key = cmp.Or(env("VERTEX_API_KEY"), env("GEMINI_API_KEY"), env("GOOGLE_API_KEY"), cfg.Gemini.APIKey)
			g.BaseURL = cmp.Or(env("GOOGLE_VERTEX_BASE_URL"), env("GEMINI_BASE_URL"), cfg.Gemini.BaseURL)
			g.Project = cmp.Or(env("GOOGLE_CLOUD_PROJECT"), env("GCP_PROJECT"), cfg.Gemini.Project)
			g.Location = cmp.Or(env("GOOGLE_CLOUD_LOCATION"), env("GOOGLE_CLOUD_REGION"), cfg.Gemini.Location)
			g.CredentialsFile = cmp.Or(env("GOOGLE_APPLICATION_CREDENTIALS"), cfg.Gemini.CredentialsFile)
			defaultID = cmp.Or(env("GEMINI_MODEL"), defaultID)
		}
		baseURL, project, location, credentialsFile = g.BaseURL, g.Project, g.Location, g.CredentialsFile
		backend, err = gemini.New(g)
	default:
		writeError(w, http.StatusBadRequest, "invalid_argument", "不支持的模型提供商")
		return
	}
	if llm := live.Runtimes[logical].MainLLM; llm != nil {
		if effective := bridgeChatDefaults(llm).ID; effective != "" {
			defaultID = effective
		}
	}
	if source != "openaiOAuth" {
		profile = NewCatalogProfile(source, key, baseURL, project, location, credentialsFile)
	}
	if profile.identity != "" {
		catalogs := s.cfg.ModelCatalogs
		catalogs.mu.Lock()
		entry, ok := catalogs.loadLocked(profile.source, profile)
		catalogs.mu.Unlock()
		if ok {
			refresh := entry.refreshAfter()
			if refresh > 0 {
				entry.Catalog.RefreshAfter = refresh
				entry.Catalog.Default = defaultID
				writeJSON(w, http.StatusOK, entry.Catalog.forPicker(profile))
				return
			}
		}
	}
	if source == "grok" {
		models, err = grok.DiscoverModels(ctx, grokBaseURL, key, client)
	} else if err == nil && backend != nil {
		models, err = backend.DiscoverModels(ctx)
	}
	if source == "openaiOAuth" && OAuthCatalogProfile(s.cfg.OpenAIOAuth.Status()) != profile {
		writeError(w, http.StatusConflict, "conflict", "ChatGPT 账号已切换，请重新拉取模型")
		return
	}
	if err != nil || len(models) == 0 {
		writeError(w, http.StatusBadGateway, "unavailable", catalogErrorMessage(err))
		return
	}
	catalog := projectCatalog(source, defaultID, models)
	if profile.identity != "" {
		catalogs := s.cfg.ModelCatalogs
		catalogs.mu.Lock()
		catalogs.storeLocked(profile.source, profile, cachedCatalog{catalogVersion, profile.identity, time.Now(), catalog})
		catalogs.mu.Unlock()
	}
	writeJSON(w, http.StatusOK, catalog.forPicker(profile))
}

// openCodeUsage is deliberately local-only and independent of catalog caching.
// Forward only the three percentages, never arbitrary upstream response data.
func (s *Server) openCodeUsage(w http.ResponseWriter, r *http.Request) {
	if _, ok := s.userID(w, r); !ok {
		return
	}
	if !manage(r) || (s.cfg.Headless && !directManagement(r)) || s.cfg.Settings == nil {
		writeError(w, http.StatusForbidden, "forbidden", "仅允许在本机桌面端查询套餐用量")
		return
	}
	cfg, err := s.cfg.Settings.Load(r.Context())
	if err != nil {
		s.internalError(w, "load local settings", err)
		return
	}
	key := cmp.Or(strings.TrimSpace(os.Getenv("OPENCODE_API_KEY")), strings.TrimSpace(cfg.OpenCodeGo.APIKey))
	if key == "" {
		writeError(w, http.StatusBadRequest, "invalid_argument", "请先保存 OpenCode Go API Key")
		return
	}
	req, err := http.NewRequestWithContext(r.Context(), http.MethodGet, openairesponses.OpenCodeGoEndpoint+"/v1/usage", nil)
	if err != nil {
		s.internalError(w, "create usage request", err)
		return
	}
	req.Header.Set("Authorization", "Bearer "+key)
	req.Header.Set("User-Agent", openairesponses.OpenCodeUserAgent)
	client := http.Client{Timeout: 10 * time.Second, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
	resp, err := client.Do(req)
	if err != nil {
		writeError(w, http.StatusBadGateway, "unavailable", "查询 OpenCode Go 用量失败，请检查网络")
		return
	}
	defer resp.Body.Close()
	var data struct {
		Usage map[string]struct {
			Percent  *int
			ResetsAt string `json:"resetsAt"`
		}
	}
	if resp.StatusCode != http.StatusOK || json.NewDecoder(io.LimitReader(resp.Body, 64<<10)).Decode(&data) != nil {
		writeError(w, http.StatusBadGateway, "unavailable", "查询 OpenCode Go 用量失败，请检查密钥与订阅")
		return
	}
	meters := map[string]int{}
	resetsAt := map[string]string{}
	for _, name := range []string{"rolling", "weekly", "monthly"} {
		entry := data.Usage[name]
		if entry.Percent == nil || *entry.Percent < 0 || *entry.Percent > 100 {
			writeError(w, http.StatusBadGateway, "unavailable", "套餐用量格式无效")
			return
		}
		meters[name] = *entry.Percent
		if reset, err := time.Parse(time.RFC3339, entry.ResetsAt); err == nil {
			resetsAt[name] = reset.UTC().Format(time.RFC3339)
		}
	}
	w.Header().Set("Cache-Control", "no-store")
	writeJSON(w, http.StatusOK, struct {
		Rolling  int               `json:"rolling"`
		Weekly   int               `json:"weekly"`
		Monthly  int               `json:"monthly"`
		ResetsAt map[string]string `json:"resetsAt,omitempty"`
	}{meters["rolling"], meters["weekly"], meters["monthly"], resetsAt})
}
