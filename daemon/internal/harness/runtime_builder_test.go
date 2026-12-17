package harness

import (
	"io"
	"log/slog"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/contextcompact"
	"github.com/arloor/tuka/daemon/internal/localsettings"
)

func TestRuntimeReuseAndSearchDependencies(t *testing.T) {
	root := t.TempDir()
	t.Setenv("HOME", root)
	t.Setenv("USERPROFILE", root)
	cfg := Config{AppName: "test", Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
		Isolation: IsolationConfig{DatabasePath: filepath.Join(root, "data", "test.db"), WorkspaceDir: filepath.Join(root, "workspace")},
		HTTP:      HTTPConfig{InternalAPIKey: strings.Repeat("t", 40)},
	}
	cfg.ResolveSettings = func(file localsettings.FileConfig) (Config, error) {
		out := Config{Isolation: cfg.Isolation}
		out.Feishu = FeishuConfig{AppID: file.Feishu.AppID, AppSecret: file.Feishu.AppSecret, AllowUnboundDM: file.Feishu.AllowUnboundDM, AllowedGroupChatIDs: file.Feishu.AllowedGroupChatIDs}
		mode := contextcompact.ModeLegacy
		if file.Context.UseCacheSafeFork() {
			mode = contextcompact.ModeCacheSafeFork
		}
		out.Models = []ModelConfig{
			{Provider: ProviderDeepSeek, APIKey: "fixture", WebSearchModel: ProviderOpenAI},
			{Provider: ProviderGrok, APIKey: "fixture", Model: "grok-4.6"},
			{Provider: ProviderOpenAI, APIKey: file.OpenAI.APIKey, Model: "gpt-test", MaxInputTokens: file.OpenAI.MaxInputTokens, MaxOutputTokens: file.OpenAI.MaxOutputTokens, EnableLocalCompaction: true, CompactionMode: mode, TriggerRatio: file.Context.TriggerRatio, EventRetentionSize: &file.Context.EventRetentionSize},
		}
		return out, nil
	}
	app, err := Bootstrap(t.Context(), cfg)
	if err != nil {
		t.Fatal(err)
	}
	defer app.Close(nil)
	save := func(body string) *generation {
		t.Helper()
		req := httptest.NewRequest("PUT", "/api/chat/settings", strings.NewReader(body))
		req.Header.Set("Authorization", "Bearer "+cfg.HTTP.InternalAPIKey)
		w := httptest.NewRecorder()
		app.Handler.ServeHTTP(w, req)
		if w.Code != 200 || !strings.Contains(w.Body.String(), `"restartRequired":false`) {
			t.Fatalf("unexpected settings response: HTTP %d", w.Code)
		}
		return app.live.Load()
	}
	first := save(`{"openai":{"apiKey":"first","maxInputTokens":100000},"feishu":{"appId":"fixture","appSecret":"first"}}`)
	if first.feishu == nil || first.idleTargets[ProviderOpenAI] == nil {
		t.Fatal("first provider did not enable Feishu and compaction")
	}
	const acl = `{"feishu":{"allowUnboundDm":true,"hasAllowedGroups":true,"allowedGroupChatIds":["group"]}}`
	second := save(acl)
	if second.feishu != first.feishu || !second.channel.AllowUnboundDM || len(second.channel.AllowedGroupChatIDs) != 1 || first.channel.AllowUnboundDM {
		t.Fatal("ACL change reconnected or mutated a live bot")
	}
	unchanged := save(acl)
	if unchanged != second {
		t.Fatal("no-op replaced the active generation")
	}
	for _, id := range first.Models {
		if first.Runtimes[id].Runner != unchanged.Runtimes[id].Runner {
			t.Fatalf("ACL/no-op replaced %s runner", id)
		}
	}
	third := save(`{"openai":{"apiKey":"second"}}`)
	if third.Runtimes[ProviderGrok].Runner != first.Runtimes[ProviderGrok].Runner || third.feishu != first.feishu {
		t.Fatal("unrelated runner or channel was replaced")
	}
	if third.Runtimes[ProviderDeepSeek].Runner == first.Runtimes[ProviderDeepSeek].Runner || third.Runtimes[ProviderDeepSeek].MainLLM != first.Runtimes[ProviderDeepSeek].MainLLM {
		t.Fatal("borrowed search must be rebound without replacing borrower bridge")
	}
	if third.Runtimes[ProviderOpenAI].MainLLM == first.Runtimes[ProviderOpenAI].MainLLM || third.weixinModels[ProviderOpenAI].Runner != third.Runtimes[ProviderOpenAI].Runner || third.feishuModels[ProviderOpenAI].Runner != third.Runtimes[ProviderOpenAI].Runner {
		t.Fatal("key rotation not reflected in all channels")
	}
	fourth := save(`{"openai":{"maxInputTokens":120000,"maxOutputTokens":2000},"context":{"cacheSafeForkEnabled":false,"eventRetentionSize":3,"triggerRatio":0.8},"feishu":{"appSecret":"second"}}`)
	stack := fourth.stacks[ProviderOpenAI]
	if stack.LLM.CacheSafeForkCompaction || stack.Compaction.EventRetentionSize != 3 || stack.Compaction.TokenThreshold != 96000 || stack.MaxOutputTokens != 2000 || !first.stacks[ProviderOpenAI].LLM.CacheSafeForkCompaction {
		t.Fatal("compaction mode, limits or retention not isolated by generation")
	}
	if fourth.feishu == nil || fourth.feishu == third.feishu {
		t.Fatal("credential change did not replace Feishu bot")
	}
	if save(`{"feishu":{"clearAppSecret":true}}`).feishu != nil {
		t.Fatal("clearing secret did not disable Feishu")
	}
}
