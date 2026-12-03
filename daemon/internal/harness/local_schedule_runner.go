package harness

import (
	"context"
	"fmt"
	"strings"
	"time"

	"github.com/arloor/tuka/daemon/internal/api"
	"github.com/arloor/tuka/daemon/internal/channels/feishu"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/platform"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

// hybridScheduleRunner executes scheduled tasks via Feishu CardKit when Feishu
// is configured and the user is bound, or runs locally into the SQLite session
// list when Feishu is absent or unbound.
type hybridScheduleRunner struct {
	appName      string
	sessions     session.Service
	runtimes     map[string]api.ModelRuntime
	defaultModel string
	settings     *localsettings.Store
	feishu       *feishu.Plugin
	events       *api.EventHub
	bashSessions interface{ EndRun(userID, sessionID string) }
}

func (r *hybridScheduleRunner) RunScheduled(ctx context.Context, ownerUserID, openID, taskName, prompt string) (string, error) {
	if r.feishu != nil && strings.TrimSpace(openID) != "" {
		return r.feishu.RunScheduled(ctx, ownerUserID, openID, taskName, prompt)
	}
	if len(r.runtimes) == 0 {
		return "", fmt.Errorf("尚未配置模型 API Key，无法执行定时任务")
	}
	modelName := r.defaultModel
	if r.settings != nil {
		if pref, err := r.settings.DefaultModel(ctx, ownerUserID); err == nil && pref != "" {
			if _, ok := r.runtimes[pref]; ok {
				modelName = pref
			}
		}
	}
	rt, ok := r.runtimes[modelName]
	if !ok {
		for k, v := range r.runtimes {
			modelName = k
			rt = v
			break
		}
	}
	sessionID := platform.NewUUID(ctx)
	_, err := r.sessions.Create(ctx, &session.CreateRequest{
		AppName:   r.appName,
		UserID:    ownerUserID,
		SessionID: sessionID,
		State: map[string]any{
			"title":         taskName,
			"source":        "schedule",
			"scheduleName":  taskName,
			"modelProvider": modelName,
			"createdAt":     platform.Now(ctx).UTC().Format(time.RFC3339Nano),
		},
	})
	if err != nil {
		return "", fmt.Errorf("create local scheduled session: %w", err)
	}
	if r.events != nil {
		r.events.Publish("run_started", map[string]any{"sessionId": sessionID, "source": "schedule"})
		defer r.events.Publish("run_finished", map[string]any{"sessionId": sessionID, "source": "schedule"})
	}
	if r.bashSessions != nil {
		defer r.bashSessions.EndRun(ownerUserID, sessionID)
	}
	runPrompt := fmt.Sprintf("这是定时任务「%s」的自动执行。请按下面的指令完成，并把结果整理成清晰易读的 Markdown。\n\n%s", taskName, prompt)
	input := genai.NewContentFromText(runPrompt, genai.RoleUser)
	for _, runErr := range rt.Runner.Run(ctx, ownerUserID, sessionID, input, agent.RunConfig{
		StreamingMode: agent.StreamingModeSSE,
		MaxLLMCalls:   -1,
	}) {
		if runErr != nil {
			return sessionID, runErr
		}
	}
	return sessionID, nil
}
