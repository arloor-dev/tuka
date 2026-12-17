package harness

import (
	"encoding/json"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/contextcompact"
	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/tool"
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

func TestPlanWireReplayAfterTrackedSave(t *testing.T) {
	root := t.TempDir()
	t.Setenv("HOME", root)
	t.Setenv("USERPROFILE", root)
	var calls, observed atomic.Int32
	var prefix atomic.Value
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != "POST" {
			http.NotFound(w, r)
			return
		}
		var req struct {
			Input []json.RawMessage `json:"input"`
			Tools json.RawMessage   `json:"tools"`
			Key   string            `json:"prompt_cache_key"`
		}
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			t.Error(err)
			return
		}
		output := `[{"type":"message","id":"msg-test","role":"assistant","status":"completed","content":[{"type":"output_text","text":"plan-finished"}]}]`
		if len(req.Tools) > 2 {
			n := calls.Add(1)
			if n == 1 {
				prefix.Store(req)
				output = `[{"type":"function_call","id":"fc-1","call_id":"call-1","name":"write_artifact","arguments":"{\"title\":\"fixture\",\"content\":\"body\"}","status":"completed"}]`
			} else {
				prev, _ := json.Marshal(prefix.Load())
				wire, _ := json.Marshal(req)
				if !strings.Contains(string(wire), `\"revision\":0`) || strings.Contains(string(wire), "file_path") {
					t.Error("missing zero revision or path leaked to provider")
				}
				if len(req.Input) < 2 {
					t.Error("missing replay")
					return
				}
				req.Input = req.Input[:len(req.Input)-2]
				replay, _ := json.Marshal(req)
				if string(prev) != string(replay) || req.Key == "" {
					t.Error("wire prefix or cache key changed")
				}
			}
		}
		w.Header().Set("Content-Type", "text/event-stream")
		fmt.Fprintf(w, "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-test\",\"model\":\"gpt-test\",\"status\":\"completed\",\"output\":%s}}\n\n", output)
	}))
	defer upstream.Close()
	key := strings.Repeat("k", 32)
	app, err := Bootstrap(t.Context(), Config{AppName: "plan-test", DataDir: filepath.Join(root, "data"), Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
		Isolation: IsolationConfig{DatabasePath: filepath.Join(root, "data", "test.db"), WorkspaceDir: filepath.Join(root, "workspace")},
		HTTP:      HTTPConfig{InternalAPIKey: key, DefaultModel: ProviderOpenAI}, Models: []ModelConfig{{ID: ProviderOpenAI, Provider: ProviderOpenAI, Model: "gpt-test", APIKey: "fixture", BaseURL: upstream.URL}},
		NewAgent: func(cfg agentapp.Config) (agent.Agent, error) {
			cfg.AfterToolCallbacks = append(cfg.AfterToolCallbacks, func(ctx agent.Context, called tool.Tool, _ map[string]any, _ map[string]any, _ error) (map[string]any, error) {
				if called.Name() == "write_artifact" {
					observed.Add(1)
					if !hitl.TurnInterruptSteer(ctx) || hitl.TurnToolResult(ctx, ctx.FunctionCallID()) != nil {
						t.Error("provisional save exposed to interrupt recovery")
					}
				}
				return nil, nil
			})
			return agentapp.New(cfg)
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	defer app.Close(t.Context())
	r := httptest.NewRequest("POST", "/api/chat/run_sse", strings.NewReader(`{"message":"test","mode":"plan"}`))
	r.Header.Set("Authorization", "Bearer "+key)
	rec := httptest.NewRecorder()
	app.Handler.ServeHTTP(rec, r)
	body := rec.Body.String()
	if calls.Load() != 2 || observed.Load() != 1 || !strings.Contains(body, `"revision":0`) || !strings.Contains(body, "file_path") || !strings.Contains(body, "plan-finished") {
		t.Fatalf("status %d runs=%d writes=%d err=%v", rec.Code, calls.Load(), observed.Load(), strings.Contains(body, "event: error"))
	}
}
