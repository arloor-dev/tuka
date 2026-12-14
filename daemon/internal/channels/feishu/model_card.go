package feishu

import (
	"context"
	"encoding/json"
	"fmt"
	"sort"
	"strings"
	"time"

	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	channeltypes "github.com/larksuite/oapi-sdk-go/v3/channel/types"
	"google.golang.org/adk/v2/platform"
	"google.golang.org/adk/v2/session"
)

const modelActionUse = "model_use"

func (p *Plugin) showModelMenu(
	eventContext context.Context,
	message *channeltypes.NormalizedMessage,
	args []string,
) error {
	ctx, cancel := context.WithTimeout(context.WithoutCancel(eventContext), 30*time.Second)
	defer cancel()
	if len(args) != 0 {
		return p.sendNotice(ctx, message, "用法：/model")
	}
	scope := p.resolveScope(ctx, message)
	current, err := p.currentSession(ctx, scope)
	if err != nil {
		p.cfg.Logger.Error("resolve current Feishu model", "message_id", message.MessageID, "error", err)
		return p.sendNotice(ctx, message, "查询当前模型失败，请稍后重试。")
	}
	modelName := sessionModel(current)
	if modelName == "" {
		modelName = p.defaultModelForScope(ctx, scope)
	}
	card, fallback, err := buildModelCard(scope, configuredModelProviders(p.cfg.Runtimes), modelName)
	if err != nil {
		return fmt.Errorf("build Feishu model menu: %w", err)
	}
	_, err = p.Send(ctx, &channeltypes.SendInput{
		ChatID: message.ChatID, ReplyMessageID: message.MessageID,
		Card: card, Markdown: fallback, Title: "选择模型",
	})
	return err
}

func configuredModelProviders(runtimes map[string]ModelRuntime) []string {
	providers := make([]string, 0, len(runtimes))
	for name, runtime := range runtimes {
		name = strings.ToLower(strings.TrimSpace(name))
		if name != "" && runtime.Runner != nil {
			providers = append(providers, name)
		}
	}
	sort.Strings(providers)
	return providers
}

func buildModelCard(
	scope conversationScope,
	providers []string,
	current string,
) (card, fallback string, err error) {
	if len(providers) == 0 {
		return "", "", fmt.Errorf("no model provider is configured")
	}
	current = strings.ToLower(strings.TrimSpace(current))
	elements := make([]map[string]any, 0, len(providers))
	var markdown strings.Builder
	fmt.Fprintf(&markdown, "**当前模型：%s**\n\n", current)
	markdown.WriteString("可用 Provider：\n")
	for _, provider := range providers {
		provider = strings.ToLower(strings.TrimSpace(provider))
		isCurrent := provider == current
		elements = append(elements, modelCardRow(scope, provider, isCurrent))
		label := ""
		if isCurrent {
			label = "（当前）"
		}
		fmt.Fprintf(&markdown, "- %s%s\n", provider, label)
	}

	cardJSON, err := json.Marshal(map[string]any{
		"schema": "2.0",
		"config": map[string]any{
			"enable_forward": false,
			"update_multi":   true,
			"width_mode":     "default",
			"summary":        map[string]string{"content": "Tuke 模型选择"},
		},
		"header": map[string]any{
			"title":    map[string]string{"tag": "plain_text", "content": "选择模型 Provider"},
			"subtitle": map[string]string{"tag": "plain_text", "content": "切换后将进入对应模型的新会话"},
			"template": "blue",
		},
		"body": map[string]any{"elements": elements},
	})
	if err != nil {
		return "", "", err
	}
	return string(cardJSON), strings.TrimSpace(markdown.String()), nil
}

func modelCardRow(scope conversationScope, provider string, isCurrent bool) map[string]any {
	button := map[string]any{
		"tag":      "button",
		"text":     map[string]string{"tag": "plain_text", "content": "切换"},
		"type":     "primary",
		"size":     "medium",
		"disabled": false,
		"behaviors": []map[string]any{{
			"type": "callback",
			"value": mergeCardActionValue(scope, map[string]any{
				"action":   modelActionUse,
				"provider": provider,
			}),
		}},
	}
	if isCurrent {
		button["text"] = map[string]string{"tag": "plain_text", "content": "当前"}
		button["type"] = "default"
		button["disabled"] = true
		delete(button, "behaviors")
	}
	return map[string]any{
		"tag":                "column_set",
		"flex_mode":          "none",
		"horizontal_spacing": "small",
		"columns": []map[string]any{
			{
				"tag": "column", "width": "weighted", "weight": 4, "vertical_align": "center",
				"elements": []map[string]any{{
					"tag": "markdown", "content": "**" + escapeCardMarkdown(provider) + "**",
				}},
			},
			{
				"tag": "column", "width": "auto", "vertical_align": "center",
				"elements": []map[string]any{button},
			},
		},
	}
}

func (p *Plugin) handleModelCardAction(
	eventContext context.Context,
	event *channeltypes.CardActionEvent,
) error {
	if event == nil {
		return nil
	}
	action, _ := event.Action.Value["action"].(string)
	if action != modelActionUse {
		return nil
	}

	ctx, cancel := context.WithTimeout(context.WithoutCancel(eventContext), 30*time.Second)
	defer cancel()
	message, scope, err := p.scopeForCardAction(ctx, event)
	if err != nil {
		p.cfg.Logger.Warn("reject Feishu model card action", "message_id", event.MessageID, "error", err)
		return nil
	}
	if p.hasActiveRun(scope.userID) {
		return p.sendNotice(ctx, message, "当前回复仍在执行，请先发送 /stop 或等待完成后再切换模型。")
	}
	provider, _ := event.Action.Value["provider"].(string)
	provider = strings.ToLower(strings.TrimSpace(provider))
	if _, err := p.modelRuntime(provider); err != nil {
		p.cfg.Logger.Warn("reject unavailable Feishu model provider",
			"message_id", event.MessageID, "provider", provider, "error", err)
		return p.sendNotice(ctx, message, "该模型 Provider 不可用，请重新发送 /model 刷新菜单。")
	}
	if err := p.selectModelProvider(ctx, scope, provider); err != nil {
		p.cfg.Logger.Error("select Feishu model provider",
			"message_id", event.MessageID, "provider", provider, "error", err)
		return p.sendNotice(ctx, message, "切换模型失败，请稍后重试。")
	}
	card, _, err := buildModelCard(scope, configuredModelProviders(p.cfg.Runtimes), provider)
	if err != nil {
		return fmt.Errorf("build selected Feishu model card: %w", err)
	}
	if err := p.patchInteractiveCard(ctx, event, card); err != nil {
		p.cfg.Logger.Error("patch Feishu model card", "message_id", event.MessageID, "error", err)
		return p.sendNotice(ctx, message, "模型已切换，但更新卡片失败。请重新发送 /model 查看当前模型。")
	}
	return nil
}

func (p *Plugin) selectModelProvider(
	ctx context.Context,
	scope conversationScope,
	provider string,
) error {
	current, err := p.currentSession(ctx, scope)
	if err != nil {
		return fmt.Errorf("resolve current session: %w", err)
	}
	if current != nil && sessioncatalog.IsEmptyChannel(current) {
		if err := p.setEmptyFeishuSessionModel(ctx, current, provider); err != nil {
			return fmt.Errorf("update existing empty session model: %w", err)
		}
		if err := p.selectSession(ctx, scope, current.ID()); err != nil {
			return fmt.Errorf("select existing empty session: %w", err)
		}
		return nil
	}

	sessionID := platform.NewUUID(ctx)
	state := p.newSessionState(ctx, scope.kind, "", provider)
	state[sessionStateFeishuEmpty] = true
	if _, err := p.cfg.Sessions.Create(ctx, &session.CreateRequest{
		AppName:   p.cfg.AppName,
		UserID:    scope.userID,
		SessionID: sessionID,
		State:     state,
	}); err != nil {
		return fmt.Errorf("create model session: %w", err)
	}
	if err := p.selectSession(ctx, scope, sessionID); err != nil {
		return fmt.Errorf("select model session: %w", err)
	}
	return nil
}
