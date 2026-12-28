package harness

import (
	"context"
	"fmt"
	"log/slog"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/arloor/tuka/daemon/internal/api"
	"github.com/arloor/tuka/daemon/internal/channels/feishu"
	"github.com/arloor/tuka/daemon/internal/channels/weixin"
	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/platform"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge/continuation"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

// hybridScheduleRunner executes scheduled tasks via Feishu CardKit when Feishu
// is configured and the user is bound, or runs locally into the SQLite session
// list when Feishu is absent or unbound, optionally forwarding finished output
// to a bound desktop Weixin session.
type hybridScheduleRunner struct {
	live         *atomic.Pointer[generation]
	appName      string
	sessions     session.Service
	runtimes     map[string]api.ModelRuntime
	defaultModel string
	settings     *localsettings.Store
	feishu       *feishu.Plugin
	weixin       *weixin.Plugin
	observeMu    sync.RWMutex
	observeRun   tukaruntime.ChannelRunObserver
}

func (r *hybridScheduleRunner) SetRunObserver(observer tukaruntime.ChannelRunObserver) {
	if r == nil {
		return
	}
	r.observeMu.Lock()
	r.observeRun = observer
	r.observeMu.Unlock()
}

func (r *hybridScheduleRunner) runObserver() tukaruntime.ChannelRunObserver {
	if r == nil {
		return nil
	}
	r.observeMu.RLock()
	defer r.observeMu.RUnlock()
	return r.observeRun
}

func (r *hybridScheduleRunner) RunScheduled(ctx context.Context, occurrenceID, ownerUserID, openID, taskName, sessionTitle, prompt string) (sessionID string, runErr error) {
	if strings.TrimSpace(sessionTitle) == "" {
		sessionTitle = taskName
	}
	bot, runtimes, modelName := r.feishu, r.runtimes, r.defaultModel
	var roots []string
	if r.live != nil {
		active := r.live.Load()
		bot, runtimes, modelName = active.feishu, active.Runtimes, active.DefaultModel
		roots = []string{active.WorkspaceDir}
	}
	if bot != nil && strings.TrimSpace(openID) != "" {
		sessionID, err := bot.RunScheduled(ctx, ownerUserID, openID, taskName, sessionTitle, prompt, occurrenceID)
		if err == nil && r.weixin != nil {
			r.pushWeixinFromSession(ctx, ownerUserID, sessionTitle, sessionID)
		}
		return sessionID, err
	}
	if len(runtimes) == 0 {
		return "", fmt.Errorf("尚未配置模型 API Key，无法执行定时任务")
	}

	if r.settings != nil && r.live == nil {
		if pref, err := r.settings.DefaultModel(ctx, ownerUserID); err == nil && pref != "" {
			if _, ok := runtimes[pref]; ok {
				modelName = pref
			}
		}
	}
	rt, ok := runtimes[modelName]
	if !ok {
		for k, v := range runtimes {
			modelName = k
			rt = v
			break
		}
	}
	turn, err := tukaruntime.BeginChannelRun(hitl.WithMode(ctx, hitl.ModeNonInteractive), r.sessions, r.appName, ownerUserID, nil)
	if err != nil {
		return "", err
	}
	defer turn.Close()
	sessionID = turn.SessionID
	runCtx := turn.Context
	_, err = r.sessions.Create(runCtx, &session.CreateRequest{
		AppName:   r.appName,
		UserID:    ownerUserID,
		SessionID: sessionID,
		State: map[string]any{
			workspace.RootsKey:   roots,
			"title":              sessionTitle,
			"source":             "schedule",
			"scheduleOccurrence": occurrenceID, "scheduleName": taskName,
			"modelProvider": modelName,
			"createdAt":     platform.Now(ctx).UTC().Format(time.RFC3339Nano),
		},
	})
	if err != nil {
		return "", fmt.Errorf("create local scheduled session: %w", err)
	}
	var appendLive func(*session.Event)
	if observer := r.runObserver(); observer != nil {
		var finish func(error)
		appendLive, finish = observer(ownerUserID, "schedule", turn)
		defer func() { finish(runErr) }()
	}
	runPrompt := fmt.Sprintf("这是定时任务「%s」的自动执行。请按下面的指令完成，并把结果整理成清晰易读的 Markdown。\n\n%s", taskName, prompt)
	input := genai.NewContentFromText(runPrompt, genai.RoleUser)
	runCtx = rt.MainLLM.BindDefault(runCtx)
	var finalAnswer, lastAnswer string
	for event, eventErr := range rt.Runner.Run(runCtx, ownerUserID, sessionID, input, agent.RunConfig{
		StreamingMode: agent.StreamingModeSSE,
	}, runner.WithYieldUserMessage()) {
		if eventErr != nil {
			return sessionID, eventErr
		}
		if event != nil {
			if appendLive != nil {
				appendLive(event)
			}
			if !event.Partial && !continuation.Pending(event) && event.Content != nil && event.Content.Role == genai.RoleModel {
				if txt := extractScheduledAnswerText(event.Content); txt != "" {
					lastAnswer = txt
					if continuation.IsFinalResponse(event) {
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
		err := r.weixin.PushScheduled(pushCtx, ownerUserID, sessionTitle, finalAnswer)
		cancelPush()
		if err != nil {
			return sessionID, err
		}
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
		slog.WarnContext(ctx, "cannot read scheduled session for auxiliary Weixin push", "error", err)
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
		defer cancelPush()
		if err := r.weixin.PushScheduled(pushCtx, ownerUserID, sessionTitle, finalAnswer); err != nil {
			slog.WarnContext(ctx, "auxiliary Weixin push failed after Feishu delivery", "error", err)
		}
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
