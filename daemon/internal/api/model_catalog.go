package api

import (
	"cmp"
	"context"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/provider/deepseek"
	"github.com/arloor/tuka/daemon/internal/model/provider/gemini"
	"github.com/arloor/tuka/daemon/internal/model/provider/grok"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
	"github.com/arloor/tuka/daemon/internal/openaioauth"
)

type catalogOption struct {
	ID       string                `json:"id"`
	Name     string                `json:"name,omitempty"`
	Levels   []model.ThinkingLevel `json:"thinkingLevels,omitempty"`
	Default  model.ThinkingLevel   `json:"defaultThinking"`
	Inferred bool                  `json:"inferred"`
}

type modelCatalog struct {
	Models       []catalogOption `json:"models"`
	Source       string          `json:"source"`
	Default      string          `json:"defaultModel"`
	RefreshAfter int64           `json:"refreshAfterSeconds"`
}

type cachedCatalog struct {
	Identity string
	Updated  time.Time
	Catalog  modelCatalog
}

const catalogTTL = 6 * time.Hour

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
	defer os.Remove(f.Name())
	err = json.NewEncoder(f).Encode(entry)
	if closeErr := f.Close(); err == nil && closeErr == nil {
		_ = os.Rename(f.Name(), path)
	}
}

// Unlike /api/chat/models (configured runtimes), discovery contacts one
// upstream on cache miss or refresh. Never accept a destination for a stored credential.
func (s *Server) discoverModels(w http.ResponseWriter, r *http.Request) {
	if _, ok := s.userID(w, r); !ok {
		return
	}
	if s.cfg.Headless || AuthScopeFromContext(r.Context()) != ScopeLocalAdmin {
		writeError(w, http.StatusForbidden, "forbidden", "仅允许在本机桌面端拉取模型")
		return
	}
	if s.cfg.Settings == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "本地设置未启用")
		return
	}
	var req struct {
		Provider    string `json:"provider"`
		APIKey      string `json:"apiKey"`
		PreferCache bool   `json:"preferCache"`
	}
	if decodeJSON(r.Body, 64<<10, &req) != nil {
		writeError(w, http.StatusBadRequest, "invalid_argument", "模型列表请求格式无效")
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
	key := strings.TrimSpace(req.APIKey)
	resolve := func(context.Context) (string, error) { return key, nil }
	var backend model.BackendDescriptor
	var models []model.ModelDescriptor
	var connection []string
	var grokBaseURL string
	var defaultID string
	switch req.Provider {
	case "deepseek":
		defaultID = deepseek.DefaultModel
		backend, err = deepseek.New(deepseek.Config{APIKey: resolve})
	case "grok":
		key = cmp.Or(key, env("GROK_API_KEY"), cfg.Grok.APIKey)
		defaultID = cmp.Or(env("GROK_MODEL"), grok.DefaultModel)
		if key == "" {
			writeError(w, http.StatusBadRequest, "invalid_argument", "请先填写 Grok API Key")
			return
		}
		grokBaseURL = cmp.Or(env("GROK_BASE_URL"), cfg.Grok.BaseURL, grok.DefaultBaseURL)
		connection = []string{grokBaseURL}
	case "openai", "openaiOAuth":
		oa := openairesponses.Config{HTTPClient: client, APIKey: resolve}
		if req.Provider == "openaiOAuth" {
			if s.cfg.OpenAIOAuth == nil {
				writeError(w, http.StatusServiceUnavailable, "unavailable", "请先登录 ChatGPT")
				return
			}
			oa.APIKey = s.cfg.OpenAIOAuth.Token
			connection = []string{s.cfg.OpenAIOAuth.Status().ActiveAccountID}
			oa.BaseURL = openairesponses.DefaultBaseURL
			defaultID = openaioauth.DefaultModel
		} else {
			key = cmp.Or(key, env("OPENAI_API_KEY"), cfg.OpenAI.APIKey)
			oa.BaseURL = cmp.Or(env("OPENAI_BASE_URL"), cfg.OpenAI.BaseURL)
			connection = []string{oa.BaseURL}
			defaultID = cmp.Or(env("OPENAI_MODEL"), openairesponses.DefaultModel)
		}
		backend, err = openairesponses.New(oa)
	case "gemini", "googleAiStudio":
		g := gemini.Config{HTTPClient: client, APIKey: resolve, UseDeveloperAPI: req.Provider == "googleAiStudio"}
		defaultID = gemini.DefaultModel
		if g.UseDeveloperAPI {
			key = cmp.Or(key, cfg.GoogleAIStudio.APIKey)
		} else {
			key = cmp.Or(key, env("VERTEX_API_KEY"), env("GEMINI_API_KEY"), env("GOOGLE_API_KEY"), cfg.Gemini.APIKey)
			g.BaseURL = cmp.Or(env("GOOGLE_VERTEX_BASE_URL"), env("GEMINI_BASE_URL"), cfg.Gemini.BaseURL)
			g.Project = cmp.Or(env("GOOGLE_CLOUD_PROJECT"), env("GCP_PROJECT"), cfg.Gemini.Project)
			g.Location = cmp.Or(env("GOOGLE_CLOUD_LOCATION"), env("GOOGLE_CLOUD_REGION"), cfg.Gemini.Location)
			g.CredentialsFile = cmp.Or(env("GOOGLE_APPLICATION_CREDENTIALS"), cfg.Gemini.CredentialsFile)
			defaultID = cmp.Or(env("GEMINI_MODEL"), defaultID)
		}
		connection = []string{g.BaseURL, g.Project, g.Location, g.CredentialsFile}
		if info, statErr := os.Stat(g.CredentialsFile); statErr == nil {
			connection = append(connection, info.ModTime().String())
		}
		backend, err = gemini.New(g)
	default:
		writeError(w, http.StatusBadRequest, "invalid_argument", "不支持的模型提供商")
		return
	}
	cacheable := strings.TrimSpace(req.APIKey) == "" && req.Provider != "deepseek" && s.cfg.Settings.ConfigPath() != ""
	path := filepath.Join(filepath.Dir(s.cfg.Settings.ConfigPath()), "model-catalogs", req.Provider+".json")
	identityBytes, _ := json.Marshal(append(connection, req.Provider, key))
	identity := fmt.Sprintf("%x", sha256.Sum256(identityBytes))
	if cacheable && req.PreferCache && err == nil {
		var entry cachedCatalog
		if raw, readErr := os.ReadFile(path); readErr == nil && json.Unmarshal(raw, &entry) == nil && entry.Identity == identity && len(entry.Catalog.Models) > 0 {
			age := time.Since(entry.Updated)
			entry.Catalog.RefreshAfter = 0
			if age >= 0 && age < catalogTTL {
				entry.Catalog.RefreshAfter = int64((catalogTTL - age) / time.Second)
			}
			entry.Catalog.Default = defaultID
			writeJSON(w, http.StatusOK, entry.Catalog)
			return
		}
	}
	if req.Provider == "grok" {
		models, err = grok.DiscoverModels(ctx, grokBaseURL, key, client)
	} else if err == nil && backend != nil {
		models, err = backend.DiscoverModels(ctx)
	}
	if err != nil || len(models) == 0 {
		// Upstream errors (including SDK URLs) may contain credentials.
		writeError(w, http.StatusBadGateway, "unavailable", "未能获取可用模型，请检查凭据、地址和网络，或手动填写模型名")
		return
	}
	options := make([]catalogOption, 0, len(models))
	for _, m := range models {
		options = append(options, catalogOption{m.ID, m.DisplayName, m.Capabilities.ThinkingLevels, cmp.Or(m.DefaultThinking, model.ThinkingHigh), m.InferredLevels})
	}
	catalog := modelCatalog{Models: options, Source: req.Provider, Default: defaultID, RefreshAfter: int64(catalogTTL / time.Second)}
	if cacheable {
		saveCatalog(path, cachedCatalog{identity, time.Now(), catalog})
	}
	writeJSON(w, http.StatusOK, catalog)
}
