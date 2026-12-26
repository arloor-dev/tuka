package api

import (
	"cmp"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"maps"
	"net/http"
	"os"
	"slices"
	"strings"
	"time"

	"github.com/arloor/tuka/daemon/internal/localsettings"
	"github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
	"github.com/arloor/tuka/daemon/internal/workspace"
)

// UpdateDefaultModel is shared by the settings endpoint and bound IM accounts.
// Keep persistence, live routing and the client notification in the same order.
func (s *Server) UpdateDefaultModel(ctx context.Context, provider string) error {
	s.modelChoiceMu.Lock()
	defer s.modelChoiceMu.Unlock()
	provider = strings.ToLower(strings.TrimSpace(provider))
	if _, ok := s.runtime().Runtimes[provider]; !ok || provider == "" {
		return localsettings.ErrInvalidDefaultModel
	}
	if err := s.persistDefaultModel(ctx, provider); err != nil {
		return err
	}
	s.setDefaultModel(provider)
	return nil
}

func (s *Server) persistDefaultModel(ctx context.Context, provider string) error {
	if s.cfg.Settings == nil {
		return errors.New("local settings unavailable")
	}
	if s.cfg.PrepareSettings != nil {
		return s.cfg.Settings.Select(ctx, "", localsettings.ModelChoice{}, provider, s.cfg.Headless, s.cfg.PrepareSettings)
	}
	if s.cfg.Headless {
		return s.cfg.Settings.SetDefaultModelOnly(ctx, provider)
	}
	return s.cfg.Settings.SetDefaultModel(ctx, provider)
}

func (s *Server) getSettings(w http.ResponseWriter, request *http.Request) {
	if _, ok := s.userID(w, request); !ok {
		return
	}
	if s.cfg.Settings == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "本地设置未启用")
		return
	}
	view, err := s.settingsView(request)
	if err != nil {
		s.internalError(w, "load local settings", err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"settings": view})
}

func (s *Server) settingsView(request *http.Request) (localsettings.PublicView, error) {
	live := s.runtime()
	view, err := s.cfg.Settings.Public(request.Context(), live.WorkspaceDir, live.DefaultModel)
	if err != nil {
		return view, err
	}
	if s.cfg.Runtime != nil {
		live = s.runtime()
		view.DefaultModel, view.WorkspaceDir = live.DefaultModel, live.WorkspaceDir
	}
	if manage(request) {
		// Display the exact policy that was resolved for this generation,
		// including injected legacy environment overrides.
		if len(live.WebSearch.Sources) != 0 {
			view.WebSearch = live.WebSearch
		}
		for _, id := range []string{"deepseek", "openai", "gemini", "grok"} {
			if _, ok := live.Runtimes[id]; ok {
				if id == "deepseek" {
					id = localsettings.DeepSeekWebSearchModeNative
				}
				view.WebSearch.Available = append(view.WebSearch.Available, id)
			}
		}
		view.WebSearch.Active = view.WebSearch.First(view.WebSearch.Available)
		for _, key := range s.cfg.EnvironmentOverrides {
			if view.WebSearch.Unified && (key == "DEEPSEEK_WEB_SEARCH_MODE" || key == "DEEPSEEK_WEB_SEARCH_PRIORITY") {
				continue
			}
			view.EnvironmentOverrides = append(view.EnvironmentOverrides, key)
		}
		if !s.cfg.Headless && s.cfg.OpenAIOAuth != nil {
			st := s.cfg.OpenAIOAuth.Status()
			st.RestartRequired = s.cfg.PrepareSettings == nil && !live.OpenAIOAuthActive && st.Connected && st.PlanUsageGranted && !st.NeedsReauth
			view.OpenAIOAuth = &st
		}
	}
	if !manage(request) {
		view.ThirdPartyResponses = nil
	}
	s.populateTunnelView(request, &view)
	return view, nil
}

func (s *Server) populateTunnelView(request *http.Request, view *localsettings.PublicView) {
	if !manage(request) || s.cfg.Headless {
		view.RemoteAccess.Tunnel = nil
		return
	}
	if AuthScopeFromContext(request.Context()) == ScopeLocalAdmin && view.RemoteAccess.Tunnel != nil {
		s.paired.mu.Lock()
		defer s.paired.mu.Unlock()
		if s.loadGrants() == nil {
			view.RemoteAccess.Tunnel.Devices = maps.Clone(s.paired.grants)
		}
	}
}

func (s *Server) updateSettings(w http.ResponseWriter, request *http.Request) {
	if _, ok := s.userID(w, request); !ok {
		return
	}
	if s.cfg.Settings == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "本地设置未启用")
		return
	}
	var req localsettings.UpdateRequest
	if err := decodeJSON(request.Body, 64<<10, &req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_argument", "设置请求格式无效")
		return
	}
	// Web and Android use the ordinary Bearer operation to select just a default
	// model. Never downgrade a conditional write or a broader settings patch.
	legacyDefault := viaRelay(request) && len(request.Header.Values("If-Match")) == 0 &&
		req.DefaultModel != nil && !req.HasNonDefaultModelFields()
	if directManagement(request) && !legacyDefault {
		req.RemoteEdit = true
		req.ExpectedRevision = request.Header.Get("If-Match")
		if s.cfg.Headless && req.OpenAI != nil && req.OpenAI.AuthMode != nil && localsettings.NormalizeOpenAIAuthMode(*req.OpenAI.AuthMode) == localsettings.OpenAIAuthModeChatGPTOAuth {
			writeError(w, 403, "forbidden", "无头实例不支持桌面 OAuth")
			return
		}
		if req.WorkspaceDir != nil {
			root, err := workspace.BrowseRoot(*req.WorkspaceDir, s.cfg.WorkspaceLoader.Denied)
			if err != nil {
				writeError(w, 400, "invalid_argument", "工作目录不可用")
				return
			}
			req.WorkspaceDir = &root
		}
	}
	isLocalAdmin := manage(request)
	if req.RemoteAccess != nil && (!isLocalAdmin || s.cfg.Headless) {
		writeError(w, http.StatusForbidden, "forbidden", "此连接无权修改远程访问配置")
		return
	}
	// Managed edits always use the conditional store path, even for a single default.
	hasOtherFields := req.HasNonDefaultModelFields() || req.RemoteEdit
	if hasOtherFields && !isLocalAdmin {
		writeError(w, http.StatusForbidden, "forbidden", "此连接无权修改该设置")
		return
	}
	if req.RemoteAccess != nil {
		s.remoteOpsMu.Lock()
		defer s.remoteOpsMu.Unlock()
	}
	var (
		restartRequired bool
		err             error
	)
	if !hasOtherFields && req.DefaultModel != nil {
		candidate := strings.ToLower(strings.TrimSpace(*req.DefaultModel))
		if candidate == "" {
			writeError(w, http.StatusBadRequest, "invalid_argument", "默认模型不能为空")
			return
		}
		err = s.UpdateDefaultModel(request.Context(), candidate)
		if errors.Is(err, localsettings.ErrInvalidDefaultModel) {
			writeError(w, http.StatusBadRequest, "invalid_argument", "不支持的默认模型")
			return
		}
		if err != nil {
			s.internalError(w, "update default model", err)
			return
		}
	} else if hasOtherFields {
		s.modelChoiceMu.Lock()
		defer s.modelChoiceMu.Unlock()
		prevDefault := s.defaultModel()
		// Validate explicit changes against the active connection only. Never
		// probe while saving, or validate a replacement key with the old catalog.
		if edits := req.ThirdPartyResponses; edits != nil {
			for _, patch := range edits.Update {
				if patch.ThinkingLevel == nil || patch.ClearAPIKey || (patch.APIKey != nil && strings.TrimSpace(*patch.APIKey) != "") {
					continue
				}
				rt := s.runtime().Runtimes[patch.ID]
				if !model.IsResponsesConnection(patch.ID) || rt.MainLLM == nil {
					continue
				}
				id := bridgeChatDefaults(rt.MainLLM).ID
				if patch.Model != nil {
					id = strings.TrimSpace(*patch.Model)
				}
				catalog := s.cfg.ModelCatalogs.cachedCatalog(rt)
				if len(catalog.Models) > 0 && !catalog.budgetFor(rt, id).SupportsThinking(*patch.ThinkingLevel) {
					writeError(w, http.StatusBadRequest, "invalid_argument", "该连接的模型不支持所选思考强度，请改为自动")
					return
				}
			}
		}
		if patch := req.OpenCodeGo; patch != nil && patch.ThinkingLevel != nil && *patch.ThinkingLevel != "" && *patch.ThinkingLevel != model.ThinkingAuto {
			rt := s.runtime().Runtimes["opencode-go"]
			id := bridgeChatDefaults(rt.MainLLM).ID
			if patch.Model != nil {
				id = strings.TrimSpace(*patch.Model)
			}
			if id == "" {
				id = cmp.Or(strings.TrimSpace(os.Getenv("OPENCODE_MODEL")), openairesponses.OpenCodeGoModel)
			}
			// Keep credential updates offline. The first turn resolves a fresh
			// catalog for a new connection.
			var catalog modelCatalog
			if !patch.ClearAPIKey && (patch.APIKey == nil || strings.TrimSpace(*patch.APIKey) == "") {
				catalog = s.cfg.ModelCatalogs.cachedCatalog(rt)
			}
			if levels := catalog.openCodeLevels(id); levels != nil && !slices.Contains(levels, *patch.ThinkingLevel) {
				writeError(w, http.StatusBadRequest, "invalid_argument", "该模型不支持所选思考强度，请重新选择或使用模型默认")
				return
			}
		}
		restartRequired, err = s.cfg.Settings.UpdatePrepared(request.Context(), req, func(candidate string) bool {
			_, ok := s.runtime().Runtimes[candidate]
			return ok
		}, s.cfg.PrepareSettings)
		if err == localsettings.ErrSettingsConflict || err == localsettings.ErrSearchConflict {
			writeError(w, 409, "settings_conflict", err.Error())
			return
		}
		if err == localsettings.ErrRemoteSecret || err == localsettings.ErrConnection {
			writeError(w, 400, "invalid_argument", err.Error())
			return
		}
		if err == localsettings.ErrRuntimeConfig || err == localsettings.ErrInvalidThinking || err == localsettings.ErrInvalidDefaultModel || err == localsettings.ErrInvalidSubagentModel || err == localsettings.ErrInvalidWebSearch || errors.Is(err, localsettings.ErrInvalidRemoteAccess) {
			writeError(w, http.StatusBadRequest, "invalid_argument", err.Error())
			return
		}
		if err != nil {
			s.internalError(w, "update local settings", err)
			return
		}
		if s.cfg.PrepareSettings != nil && prevDefault != s.defaultModel() {
			s.setDefaultModel(s.defaultModel())
		}
	}

	// Apply the terminal policy before the deferred listener reconfiguration.
	if req.RemoteAccess != nil && req.RemoteAccess.AllowRemoteTerminal != nil {
		s.SetRemoteTerminalEnabled(*req.RemoteAccess.AllowRemoteTerminal)
	}
	var remoteStatus *RemoteStatus
	if req.RemoteAccess != nil {
		if remoteCfg, cfgErr := s.cfg.Settings.RemoteAccess(request.Context()); cfgErr == nil {
			if s.cfg.Remote != nil {
				if directManagement(request) {
					defer s.applyAfterResponse(w)
				} else {
					st := s.cfg.Remote.Apply(request.Context(), remoteCfg)
					remoteStatus = &st
				}
			} else {
				s.SetRemoteRuntime(remoteCfg.Token, remoteCfg.AllowedOrigins)
			}
		}
	}
	if s.cfg.PrepareSettings == nil && req.Context != nil && s.cfg.IdleCompaction != nil {
		if ctxCfg, cfgErr := s.cfg.Settings.Context(request.Context()); cfgErr == nil {
			s.cfg.IdleCompaction.Apply(
				ctxCfg.IdleCompactionEnabled,
				time.Duration(ctxCfg.IdleCompactionMinutes)*time.Minute,
				ctxCfg.IdleCompactionMinTokens,
			)
		}
	}
	if s.cfg.PrepareSettings == nil && hasOtherFields && req.DefaultModel != nil && !restartRequired {
		candidate := strings.ToLower(strings.TrimSpace(*req.DefaultModel))
		if _, ok := s.runtime().Runtimes[candidate]; ok {
			s.setDefaultModel(candidate)
		}
	}
	view, err := s.settingsView(request)
	if err != nil {
		s.internalError(w, "reload local settings", err)
		return
	}
	payload := map[string]any{
		"settings":        view,
		"restartRequired": restartRequired,
	}
	if remoteStatus != nil {
		payload["remote"] = remoteStatus
	}
	if s.cfg.Events != nil {
		s.cfg.Events.Publish("instance_settings_changed", nil)
	}
	writeJSON(w, http.StatusOK, payload)
}

func (s *Server) getFeishuStatus(w http.ResponseWriter, request *http.Request) {
	if _, ok := s.userID(w, request); !ok {
		return
	}
	state, errMsg := "disabled", ""
	if s.cfg.FeishuStatus != nil {
		state, errMsg = s.cfg.FeishuStatus()
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"state": state,
		"error": errMsg,
	})
}

func (s *Server) exportSession(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok {
		return
	}
	current, err := s.storedSession(request.Context(), userID, request.PathValue("sessionID"))
	if err != nil {
		s.writeSessionLookupError(w, "export session", err)
		return
	}
	title := sessionTitle(current)
	proj := s.projector()
	var md strings.Builder
	fmt.Fprintf(&md, "# %s\n\n", title)
	for event := range current.Events().All() {
		view := proj.project(event)
		if view.ID == "" || view.Partial {
			continue
		}
		if view.Author == "user" {
			md.WriteString("## 用户\n\n")
		} else {
			md.WriteString("## Tuka\n\n")
		}
		for _, part := range view.Parts {
			switch part.Type {
			case "text":
				md.WriteString(part.Text)
				md.WriteString("\n\n")
			case "thinking":
				md.WriteString("<details><summary>思考过程</summary>\n\n")
				md.WriteString(part.Text)
				md.WriteString("\n\n</details>\n\n")
			case "tool_call":
				fmt.Fprintf(&md, "> 调用工具: `%s`\n\n", part.Name)
			case "image":
				fmt.Fprintf(&md, "![%s](%s)\n\n", part.Name, part.URL)
			}
		}
	}
	w.Header().Set("Content-Type", "text/markdown; charset=utf-8")
	w.WriteHeader(http.StatusOK)
	_, _ = w.Write([]byte(md.String()))
}

// updateModelChoice updates the instance-wide concrete model and thinking level
// for one configured provider, optionally switching the default provider. It is
// intentionally narrow: credentials and connections require separate instance management permission.
func (s *Server) updateModelChoice(w http.ResponseWriter, request *http.Request) {
	if _, ok := s.userID(w, request); !ok {
		return
	}
	if s.cfg.Settings == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "本地设置未启用")
		return
	}
	s.modelChoiceMu.Lock()
	defer s.modelChoiceMu.Unlock()
	var raw map[string]json.RawMessage
	if err := decodeJSON(request.Body, 64<<10, &raw); err != nil || raw == nil {
		writeError(w, http.StatusBadRequest, "invalid_argument", "模型设置请求格式无效")
		return
	}
	for key := range raw {
		switch key {
		case "provider", "model", "thinkingLevel", "defaultProvider":
		default:
			writeError(w, http.StatusBadRequest, "invalid_argument", "仅允许修改模型、思考强度和默认提供商")
			return
		}
	}
	var req struct {
		Provider        string `json:"provider"`
		Model           string `json:"model"`
		ThinkingLevel   string `json:"thinkingLevel"`
		DefaultProvider string `json:"defaultProvider"`
	}
	encoded, _ := json.Marshal(raw)
	if err := json.Unmarshal(encoded, &req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_argument", "模型设置请求格式无效")
		return
	}
	provider := strings.ToLower(strings.TrimSpace(req.Provider))
	if provider == "" {
		writeError(w, http.StatusBadRequest, "invalid_argument", "缺少模型提供商")
		return
	}
	runtimeProvider := provider
	switch provider {
	case "openaioauth":
		runtimeProvider = "openai"
	case "googleaistudio":
		runtimeProvider = "gemini"
	}
	live := s.runtime()
	modelRuntime, ok := live.Runtimes[runtimeProvider]
	if !ok || modelRuntime.MainLLM == nil {
		writeError(w, http.StatusBadRequest, "invalid_argument", "不支持的模型提供商")
		return
	}
	defaults := bridgeChatDefaults(modelRuntime.MainLLM)
	modelID := strings.TrimSpace(req.Model)
	if modelID == "" {
		modelID = defaults.ID
	}
	requestedLevel := model.ThinkingLevel(strings.TrimSpace(req.ThinkingLevel))
	level := cmp.Or(requestedLevel, defaults.ThinkingLevel, model.ThinkingHigh)
	dynamic := model.IsResponsesConnection(runtimeProvider)
	if (runtimeProvider == "opencode-go" || dynamic) && requestedLevel == "" && (modelID != defaults.ID || defaults.ThinkingLevel == "") {
		level = model.ThinkingAuto
	}
	choice := ChatModel{ID: modelID, ThinkingLevel: level}
	if !choice.valid(request.Context(), modelRuntime.MainLLM) {
		writeError(w, http.StatusBadRequest, "invalid_argument", "当前提供商不支持该模型或思考强度")
		return
	}
	if choice.ID != defaults.ID || runtimeProvider == "opencode-go" || dynamic {
		catalog := s.cfg.ModelCatalogs.runtimeCatalog(request.Context(), modelRuntime)
		matched := catalog.lookup(choice.ID)
		if matched == nil && choice.ID != defaults.ID {
			writeError(w, http.StatusBadRequest, "invalid_argument", "当前提供商模型目录中不存在该模型")
			return
		}
		var levels []model.ThinkingLevel
		if dynamic {
			levels = catalog.budgetFor(modelRuntime, choice.ID).ThinkingLevels
		} else if runtimeProvider == "opencode-go" {
			levels = catalog.openCodeLevels(choice.ID)
		} else if matched != nil && len(matched.Levels) > 0 {
			levels = matched.Levels
		}
		if levels != nil && choice.ThinkingLevel != model.ThinkingAuto && !slices.Contains(levels, choice.ThinkingLevel) {
			if runtimeProvider != "opencode-go" && !dynamic || requestedLevel != "" {
				writeError(w, http.StatusBadRequest, "invalid_argument", "该模型不支持所选思考强度，请重新选择或使用模型默认")
				return
			}
			choice.ThinkingLevel = model.ThinkingAuto
		}
	}
	defaultProvider := strings.ToLower(strings.TrimSpace(req.DefaultProvider))
	if defaultProvider != "" {
		if _, ok := live.Runtimes[defaultProvider]; !ok {
			writeError(w, http.StatusBadRequest, "invalid_argument", "不支持的默认模型")
			return
		}
	}
	source := live.catalogProviderName(request.Context(), modelRuntime.MainLLM)
	if s.cfg.PrepareSettings != nil {
		if err := s.cfg.Settings.Select(request.Context(), source, localsettings.ModelChoice{Model: choice.ID, ThinkingLevel: choice.ThinkingLevel}, defaultProvider, s.cfg.Headless, s.cfg.PrepareSettings); err != nil {
			s.internalError(w, "update model choice", err)
			return
		}
	} else {
		previousChoice, hadPreviousChoice, _ := s.cfg.Settings.ModelChoice(request.Context(), source)
		if err := s.cfg.Settings.SetModelChoice(request.Context(), source, localsettings.ModelChoice{
			Model: choice.ID, ThinkingLevel: choice.ThinkingLevel,
		}); err != nil {
			s.internalError(w, "update model choice", err)
			return
		}
		if defaultProvider != "" {
			if err := s.persistDefaultModel(request.Context(), defaultProvider); err != nil {
				rollback := localsettings.ModelChoice{}
				if hadPreviousChoice {
					rollback = previousChoice
				}
				_ = s.cfg.Settings.SetModelChoice(request.Context(), source, rollback)
				s.internalError(w, "update default model", err)
				return
			}
		}
		modelRuntime.MainLLM.SetDefaults(choice.ID, choice.ThinkingLevel)
	}
	if defaultProvider != "" {
		s.setDefaultModel(defaultProvider)
	}
	if s.cfg.Events != nil {
		payload := map[string]any{
			"provider":        runtimeProvider,
			"catalogProvider": source,
			"model":           choice.ID,
			"thinkingLevel":   choice.ThinkingLevel,
			"defaultModel":    s.defaultModel(),
		}
		if defaultProvider != "" {
			payload["defaultProvider"] = defaultProvider
		}
		s.cfg.Events.Publish("chat_model_updated", payload)
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"defaultModel": s.defaultModel(),
		"provider":     runtimeProvider,
		"chatModel":    s.chatModelView(request.Context(), live, modelRuntime.MainLLM, choice),
	})
}

// Do not disconnect a relay or listener until the caller has its receipt. A
// later save may have superseded this one, so read the latest snapshot.
func (s *Server) applyAfterResponse(w http.ResponseWriter) {
	_ = http.NewResponseController(w).Flush()
	time.AfterFunc(150*time.Millisecond, func() {
		s.remoteOpsMu.Lock()
		defer s.remoteOpsMu.Unlock()
		ctx := s.cfg.DaemonContext
		if ctx.Err() != nil {
			return
		}
		if latest, e := s.cfg.Settings.RemoteAccess(ctx); e == nil {
			s.cfg.Remote.Apply(ctx, latest)
		}
	})
}
