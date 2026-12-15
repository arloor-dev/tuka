package harness

import (
	"context"
	"fmt"
	"strings"
	"sync"
	"time"

	"github.com/arloor/tuka/daemon/internal/api"
	"github.com/arloor/tuka/daemon/internal/channels/feishu"
	"github.com/arloor/tuka/daemon/internal/channels/weixin"
	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/platform"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

// hybridScheduleRunner executes scheduled tasks via Feishu CardKit when Feishu
// is configured and the user is bound, or runs locally into the SQLite session
// list when Feishu is absent or unbound, optionally forwarding finished output
// to a bound desktop Weixin session.
type hybridScheduleRunner struct {
	appName      string
	sessions     session.Service
	runtimes     map[string]api.ModelRuntime
	defaultModel string
	settings     *localsettings.Store
	feishu       *feishu.Plugin
	weixin       *weixin.Plugin
	events       *api.EventHub
	observeMu    sync.RWMutex
	observeRun   feishu.RunObserver
}

func (r *hybridScheduleRunner) SetRunObserver(observer feishu.RunObserver) {
	if r == nil {
		return
	}
	r.observeMu.Lock()
	r.observeRun = observer
	r.observeMu.Unlock()
}

func (r *hybridScheduleRunner) runObserver() feishu.RunObserver {
	if r == nil {
		return nil
	}
	r.observeMu.RLock()
	defer r.observeMu.RUnlock()
	return r.observeRun
}

func (r *hybridScheduleRunner) RunScheduled(ctx context.Context, ownerUserID, openID, taskName, sessionTitle, prompt string) (string, error) {
	if strings.TrimSpace(sessionTitle) == "" {
		sessionTitle = taskName
	}
	if r.feishu != nil && strings.TrimSpace(openID) != "" {
		sessionID, err := r.feishu.RunScheduled(ctx, ownerUserID, openID, taskName, sessionTitle, prompt)
		if err == nil && r.weixin != nil {
			r.pushWeixinFromSession(ctx, ownerUserID, sessionTitle, sessionID)
		}
		return sessionID, err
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
			"title":         sessionTitle,
			"source":        "schedule",
			"scheduleName":  taskName,
			"modelProvider": modelName,
			"createdAt":     platform.Now(ctx).UTC().Format(time.RFC3339Nano),
		},
	})
	if err != nil {
		return "", fmt.Errorf("create local scheduled session: %w", err)
	}
	publishedRunStart := false
	defer func() {
		if publishedRunStart && r.events != nil {
			r.events.Publish("run_finished", map[string]any{"sessionId": sessionID, "source": "schedule"})
		}
	}()
	runCtx, cancel := context.WithCancel(hitl.WithMode(ctx, hitl.ModeNonInteractive))
	defer cancel()
	if guard, ok := r.sessions.(interface {
		AcquireRun(string, string, string, context.CancelFunc) (func(), bool)
	}); ok {
		release, acquired := guard.AcquireRun(r.appName, ownerUserID, sessionID, cancel)
		if !acquired {
			return sessionID, fmt.Errorf("会话正在处理另一条消息，请稍后再试")
		}
		defer release()
	}
	var appendLive func(*session.Event)
	if observer := r.runObserver(); observer != nil {
		appendEvent, releaseObserver := observer(ownerUserID, sessionID, cancel)
		if releaseObserver != nil {
			defer releaseObserver()
		}
		appendLive = appendEvent
	}
	if r.events != nil {
		publishedRunStart = true
		r.events.Publish("run_started", map[string]any{"sessionId": sessionID, "source": "schedule"})
	}
	runPrompt := fmt.Sprintf("这是定时任务「%s」的自动执行。请按下面的指令完成，并把结果整理成清晰易读的 Markdown。\n\n%s", taskName, prompt)
	input := genai.NewContentFromText(runPrompt, genai.RoleUser)
	runCtx = rt.MainLLM.BindDefault(runCtx)
	var finalAnswer, lastAnswer string
	for event, runErr := range rt.Runner.Run(runCtx, ownerUserID, sessionID, input, agent.RunConfig{
		StreamingMode: agent.StreamingModeSSE,
		MaxLLMCalls:   300,
	}, runner.WithYieldUserMessage()) {
		if runErr != nil {
			return sessionID, runErr
		}
		if event != nil {
			if appendLive != nil {
				appendLive(event)
			}
			if !event.Partial && event.Content != nil && event.Content.Role == genai.RoleModel {
				if txt := extractScheduledAnswerText(event.Content); txt != "" {
					lastAnswer = txt
					if event.IsFinalResponse() {
						finalAnswer = txt
					}
				}
			}
		}
	}
	if finalAnswer == "" {
		finalAnswer = lastAnswer
	}
	if r.weixin != nil && finalAnswer != "" {
		pushCtx, cancelPush := context.WithTimeout(context.WithoutCancel(ctx), 30*time.Second)
		_ = r.weixin.PushScheduled(pushCtx, ownerUserID, sessionTitle, finalAnswer)
		cancelPush()
	}
	return sessionID, nil
}

func (r *hybridScheduleRunner) pushWeixinFromSession(ctx context.Context, ownerUserID, sessionTitle, sessionID string) {
	if r.weixin == nil || r.sessions == nil || strings.TrimSpace(sessionID) == "" {
		return
	}
	stored, err := r.sessions.Get(ctx, &session.GetRequest{
		AppName: r.appName, UserID: ownerUserID, SessionID: sessionID,
	})
	if err != nil || stored == nil || stored.Session == nil {
		return
	}
	var finalAnswer string
	for ev := range stored.Session.Events().All() {
		if ev == nil || ev.Partial || ev.Content == nil || ev.Content.Role != genai.RoleModel {
			continue
		}
		if txt := extractScheduledAnswerText(ev.Content); txt != "" {
			finalAnswer = txt
		}
	}
	if finalAnswer != "" {
		pushCtx, cancelPush := context.WithTimeout(context.WithoutCancel(ctx), 30*time.Second)
		_ = r.weixin.PushScheduled(pushCtx, ownerUserID, sessionTitle, finalAnswer)
		cancelPush()
	}
}

func extractScheduledAnswerText(content *genai.Content) string {
	if content == nil {
		return ""
	}
	var b strings.Builder
	for _, part := range content.Parts {
		if part != nil && !part.Thought && part.Text != "" {
			b.WriteString(part.Text)
		}
	}
	return strings.TrimSpace(b.String())
}
