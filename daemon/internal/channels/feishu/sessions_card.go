package feishu

import (
	"context"
	"encoding/json"
	"fmt"
	"strconv"
	"strings"
	"time"

	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	channeltypes "github.com/larksuite/oapi-sdk-go/v3/channel/types"
	larkcore "github.com/larksuite/oapi-sdk-go/v3/core"
	larkim "github.com/larksuite/oapi-sdk-go/v3/service/im/v1"
)

const (
	sessionActionNext = "sessions_next"
	sessionActionPrev = "sessions_prev"
	sessionActionUse  = "sessions_use"
)

func buildSessionsCard(
	scope conversationScope,
	page sessioncatalog.Page,
	currentID string,
	hasNewer, hasOlder bool,
) (card, fallback string, err error) {
	elements := make([]map[string]any, 0, len(page.Items)*2+2)
	var markdown strings.Builder
	markdown.WriteString("**历史会话（飞书、微信和定时任务）**\n")
	for index, item := range page.Items {
		if index > 0 {
			elements = append(elements, map[string]any{"tag": "hr"})
		}
		title := strings.TrimSpace(item.Title)
		if title == "" {
			title = "新对话"
		}
		if item.Source == sessioncatalog.SourceSchedule {
			title = "【定时任务】" + title
		}
		isCurrent := item.ID == currentID
		label := ""
		if isCurrent {
			label = " · 当前"
		}
		elements = append(elements, sessionCardRow(scope, item, title, isCurrent))
		fmt.Fprintf(&markdown, "\n%s%s\nSession ID：%s\n", title, label, item.ID)
	}
	elements = append(elements,
		map[string]any{"tag": "hr"},
		sessionCardNavigation(scope, page.Items, hasNewer, hasOlder),
	)
	markdown.WriteString("\n请在飞书卡片中使用上一页、下一页或切换按钮。也可发送 `/use <Session ID>`。")

	cardJSON, err := json.Marshal(map[string]any{
		"schema": "2.0",
		"config": map[string]any{
			"enable_forward": false,
			"update_multi":   true,
			"width_mode":     "default",
			"summary":        map[string]string{"content": "Tuka 历史会话"},
		},
		"header": map[string]any{
			"title":    map[string]string{"tag": "plain_text", "content": "历史会话"},
			"subtitle": map[string]string{"tag": "plain_text", "content": "仅展示飞书、微信和定时任务会话"},
			"template": "blue",
		},
		"body": map[string]any{"elements": elements},
	})
	if err != nil {
		return "", "", err
	}
	return string(cardJSON), strings.TrimSpace(markdown.String()), nil
}

func sessionCardRow(
	scope conversationScope,
	item sessioncatalog.Item,
	title string,
	isCurrent bool,
) map[string]any {
	button := map[string]any{
		"tag":      "button",
		"text":     map[string]string{"tag": "plain_text", "content": "切换"},
		"type":     "primary",
		"size":     "medium",
		"disabled": false,
		"behaviors": []map[string]any{{
			"type": "callback",
			"value": mergeCardActionValue(scope, map[string]any{
				"action":     sessionActionUse,
				"session_id": item.ID,
			}),
		}},
	}
	if isCurrent {
		button["text"] = map[string]string{"tag": "plain_text", "content": "当前"}
		button["type"] = "default"
		button["disabled"] = true
		delete(button, "behaviors")
	}
	content := fmt.Sprintf(
		"**%s**\n<font color='grey'>%s · `%s`</font>",
		escapeCardMarkdown(title),
		item.UpdatedAt.Format("2006-01-02 15:04"),
		item.ID,
	)
	return map[string]any{
		"tag":                "column_set",
		"flex_mode":          "none",
		"horizontal_spacing": "small",
		"columns": []map[string]any{
			{
				"tag": "column", "width": "weighted", "weight": 4,
				"elements": []map[string]any{{"tag": "markdown", "content": content}},
			},
			{
				"tag": "column", "width": "auto", "vertical_align": "center",
				"elements": []map[string]any{button},
			},
		},
	}
}

func sessionCardNavigation(
	scope conversationScope,
	items []sessioncatalog.Item,
	hasNewer, hasOlder bool,
) map[string]any {
	previous := sessionNavigationButton("上一页", sessionActionPrev, scope, nil, hasNewer)
	next := sessionNavigationButton("下一页", sessionActionNext, scope, nil, hasOlder)
	if len(items) > 0 {
		first := items[0]
		last := items[len(items)-1]
		previous = sessionNavigationButton("上一页", sessionActionPrev, scope, &first, hasNewer)
		next = sessionNavigationButton("下一页", sessionActionNext, scope, &last, hasOlder)
	}
	return map[string]any{
		"tag":                "column_set",
		"flex_mode":          "none",
		"horizontal_spacing": "small",
		"columns": []map[string]any{
			{
				"tag": "column", "width": "weighted", "weight": 1,
				"elements": []map[string]any{previous},
			},
			{
				"tag": "column", "width": "weighted", "weight": 1,
				"elements": []map[string]any{next},
			},
		},
	}
}

func sessionNavigationButton(
	label, action string,
	scope conversationScope,
	anchor *sessioncatalog.Item,
	enabled bool,
) map[string]any {
	button := map[string]any{
		"tag":      "button",
		"text":     map[string]string{"tag": "plain_text", "content": label},
		"type":     "default",
		"width":    "fill",
		"disabled": !enabled,
	}
	if enabled && anchor != nil {
		button["behaviors"] = []map[string]any{{
			"type": "callback",
			"value": mergeCardActionValue(scope, map[string]any{
				"action":    action,
				"cursor_ms": strconv.FormatInt(anchor.UpdatedAt.UnixMilli(), 10),
				"cursor_id": anchor.ID,
			}),
		}}
	}
	return button
}

func mergeCardActionValue(scope conversationScope, value map[string]any) map[string]any {
	value["scope_kind"] = string(scope.kind)
	if scope.kind == conversationTopic {
		value["thread_id"] = scope.threadID
	}
	return value
}

func escapeCardMarkdown(value string) string {
	replacer := strings.NewReplacer(
		`\`, `\\`,
		"`", "\\`",
		"*", "\\*",
		"_", "\\_",
		"~", "\\~",
		"[", "\\[",
		"]", "\\]",
	)
	return replacer.Replace(value)
}

func (p *Plugin) handleCardAction(
	eventContext context.Context,
	event *channeltypes.CardActionEvent,
) error {
	if event == nil {
		return nil
	}
	action, _ := event.Action.Value["action"].(string)
	switch action {
	case sessionActionNext, sessionActionPrev, sessionActionUse:
		return p.handleSessionCardAction(eventContext, event)
	case modelActionUse:
		return p.handleModelCardAction(eventContext, event)
	case menuActionCommand:
		return p.handleMenuCardAction(eventContext, event)
	case memoryActionPage, memoryActionView, memoryActionDelete:
		return p.handleMemoryCardAction(eventContext, event)
	default:
		return nil
	}
}

func (p *Plugin) handleSessionCardAction(
	eventContext context.Context,
	event *channeltypes.CardActionEvent,
) error {
	if event == nil {
		return nil
	}
	action, _ := event.Action.Value["action"].(string)
	switch action {
	case sessionActionNext, sessionActionPrev, sessionActionUse:
	default:
		return nil
	}

	ctx, cancel := context.WithTimeout(context.WithoutCancel(eventContext), 30*time.Second)
	defer cancel()
	message, scope, err := p.scopeForCardAction(ctx, event)
	if err != nil {
		p.cfg.Logger.Warn("reject Feishu session card action", "message_id", event.MessageID, "error", err)
		return nil
	}
	if action == sessionActionUse {
		if p.cfg.SessionRuns == nil && p.hasActiveRun(scope.userID) {
			return p.sendNotice(ctx, message, "当前回复仍在执行，请先发送 /stop 或等待完成后再切换会话。")
		}
		sessionID, _ := event.Action.Value["session_id"].(string)
		return p.selectSessionByID(ctx, message, scope, strings.TrimSpace(sessionID))
	}

	cursor, err := sessionCursorFromAction(event.Action.Value)
	if err != nil {
		p.cfg.Logger.Warn("reject Feishu session page cursor", "message_id", event.MessageID, "error", err)
		return nil
	}
	var after, before *sessioncatalog.Cursor
	if action == sessionActionNext {
		after = cursor
	} else {
		before = cursor
	}
	page, err := p.sessionPage(ctx, scope, after, before)
	if err != nil {
		p.cfg.Logger.Error("page Feishu sessions from card", "message_id", event.MessageID, "error", err)
		return p.sendNotice(ctx, message, "查询历史会话失败，请稍后重试。")
	}
	if len(page.Items) == 0 {
		return p.sendNotice(ctx, message, "这一方向已没有更多历史会话。请重新发送 /sessions 刷新列表。")
	}
	current, err := p.currentSession(ctx, scope)
	if err != nil {
		p.cfg.Logger.Error("resolve selected Feishu session", "message_id", event.MessageID, "error", err)
		return p.sendNotice(ctx, message, "查询当前会话失败，请稍后重试。")
	}
	hasNewer := action == sessionActionNext || page.HasMore
	hasOlder := action == sessionActionPrev || page.HasMore
	card, _, err := buildSessionsCard(scope, page, currentSessionID(current), hasNewer, hasOlder)
	if err != nil {
		return fmt.Errorf("build Feishu sessions card page: %w", err)
	}
	if err := p.patchInteractiveCard(ctx, event, card); err != nil {
		p.cfg.Logger.Error("patch Feishu sessions card", "message_id", event.MessageID, "error", err)
		return p.sendNotice(ctx, message, "更新历史会话卡片失败，请重新发送 /sessions。")
	}
	return nil
}

func (p *Plugin) scopeForCardAction(ctx context.Context, event *channeltypes.CardActionEvent) (*channeltypes.NormalizedMessage, conversationScope, error) {
	msg, scope, err := p.cardScope(ctx, event)
	if err == nil && !p.allowed(scope, msg.ChatID) {
		return nil, conversationScope{}, fmt.Errorf("card access denied")
	}
	return msg, scope, err
}

func (p *Plugin) cardScope(
	ctx context.Context,
	event *channeltypes.CardActionEvent,
) (*channeltypes.NormalizedMessage, conversationScope, error) {
	chatID := strings.TrimSpace(event.ChatID)
	messageID := strings.TrimSpace(event.MessageID)
	openID := strings.TrimSpace(event.Operator.OpenID)
	if chatID == "" || messageID == "" || openID == "" {
		return nil, conversationScope{}, fmt.Errorf("card action chat, message, and operator are required")
	}
	kind, _ := event.Action.Value["scope_kind"].(string)
	message := &channeltypes.NormalizedMessage{
		ChatID: chatID, MessageID: messageID, UserID: openID,
	}
	switch conversationKind(kind) {
	case conversationPrivate:
		message.ChatType = "p2p"
		return message, p.resolveScope(ctx, message), nil
	case conversationGroup:
		message.ChatType = "group"
		return message, conversationScope{
			kind: conversationGroup, key: "group:" + chatID, userID: "feishu:group:" + chatID,
		}, nil
	case conversationTopic:
		threadID, _ := event.Action.Value["thread_id"].(string)
		threadID = strings.TrimSpace(threadID)
		if threadID == "" {
			return nil, conversationScope{}, fmt.Errorf("topic card action thread is required")
		}
		message.ChatType = "group"
		return message, conversationScope{
			kind: conversationTopic, key: "topic:" + chatID + ":" + threadID,
			userID: "feishu:topic:" + chatID + ":" + threadID, threadID: threadID,
		}, nil
	default:
		return nil, conversationScope{}, fmt.Errorf("unsupported card scope %q", kind)
	}
}

func sessionCursorFromAction(value map[string]any) (*sessioncatalog.Cursor, error) {
	rawMillis, _ := value["cursor_ms"].(string)
	id, _ := value["cursor_id"].(string)
	millis, err := strconv.ParseInt(strings.TrimSpace(rawMillis), 10, 64)
	if err != nil || strings.TrimSpace(id) == "" {
		return nil, fmt.Errorf("invalid session cursor")
	}
	return &sessioncatalog.Cursor{UpdatedAt: time.UnixMilli(millis).UTC(), ID: id}, nil
}

func (p *Plugin) patchInteractiveCard(
	ctx context.Context,
	event *channeltypes.CardActionEvent,
	card string,
) error {
	if event == nil {
		return fmt.Errorf("feishu card action event is required")
	}
	if token := strings.TrimSpace(event.Token); token != "" {
		if err := p.updateInteractiveCard(ctx, token, card); err == nil {
			return nil
		} else {
			p.cfg.Logger.Warn("update Feishu card with callback token failed; falling back to message patch",
				"message_id", event.MessageID,
				"error", err,
			)
		}
	}
	messageID := strings.TrimSpace(event.MessageID)
	if messageID == "" {
		return fmt.Errorf("feishu card message ID is required")
	}
	if p.patchCard != nil {
		return p.patchCard(ctx, messageID, card)
	}
	if p.apiClient == nil {
		return fmt.Errorf("feishu API client is not configured")
	}
	resp, err := p.apiClient.Im.Message.Patch(ctx,
		larkim.NewPatchMessageReqBuilder().
			MessageId(messageID).
			Body(larkim.NewPatchMessageReqBodyBuilder().Content(card).Build()).
			Build(),
	)
	if err != nil {
		return err
	}
	if resp == nil {
		return fmt.Errorf("patch Feishu card: empty response")
	}
	if !resp.Success() {
		return fmt.Errorf("patch Feishu card API error: %d - %s", resp.Code, resp.Msg)
	}
	return nil
}

func (p *Plugin) updateInteractiveCard(ctx context.Context, token, card string) error {
	if p.updateCard != nil {
		return p.updateCard(ctx, token, card)
	}
	if p.apiClient == nil {
		return fmt.Errorf("feishu API client is not configured")
	}
	var document any
	if err := json.Unmarshal([]byte(card), &document); err != nil {
		return fmt.Errorf("decode Feishu card document: %w", err)
	}
	resp, err := p.apiClient.Post(
		ctx,
		"/open-apis/interactive/v1/card/update",
		map[string]any{"token": token, "card": document},
		larkcore.AccessTokenTypeTenant,
	)
	if err != nil {
		return err
	}
	if resp == nil {
		return fmt.Errorf("update Feishu card: empty response")
	}
	var codeError larkcore.CodeError
	if err := json.Unmarshal(resp.RawBody, &codeError); err != nil {
		return fmt.Errorf("decode Feishu card update response: %w", err)
	}
	if codeError.Code != 0 {
		return fmt.Errorf("update Feishu card API error: %d - %s", codeError.Code, codeError.Msg)
	}
	return nil
}
