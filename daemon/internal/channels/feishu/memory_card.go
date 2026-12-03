package feishu

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/arloor/tuka/daemon/internal/usermemory"
	channeltypes "github.com/larksuite/oapi-sdk-go/v3/channel/types"
)

// MemoryManager is the part of the long-term memory service exposed to bound
// private chats. Creating and editing notes stays conversational through the
// Agent's memory tools; the channel only browses and forgets.
type MemoryManager interface {
	Catalog(ctx context.Context, userID, cursor string, limit int) (usermemory.CatalogPage, error)
	Read(ctx context.Context, userID, name string, offset, limit int) (usermemory.File, error)
	Delete(ctx context.Context, userID, name, expected string) error
}

const (
	memoryActionPage   = "memory_page"
	memoryActionView   = "memory_view"
	memoryActionDelete = "memory_delete"

	memoryPageSize = 10
	// Card JSON is limited to roughly 30 KiB; the full note stays readable in
	// the web/App memory manager.
	memoryBodyPreviewBytes = 4 << 10
)

var memoryDisplayZone = time.FixedZone("Asia/Shanghai", 8*60*60)

var memoryCategoryLabels = map[string]string{
	"preference": "偏好",
	"feedback":   "反馈",
	"fact":       "事实",
	"project":    "项目",
}

func memoryCategoryLabel(category string) string {
	if label, ok := memoryCategoryLabels[category]; ok {
		return label
	}
	return category
}

// memoryOwner returns the product user whose memory this conversation may
// manage. Memory is disabled for every feishu:* identity, so only bound
// private chats qualify.
func (p *Plugin) memoryOwner(scope conversationScope) (string, string) {
	switch {
	case p.cfg.Memories == nil:
		return "", "长期记忆功能暂未启用。"
	case scope.kind != conversationPrivate:
		return "", "长期记忆只在私聊中可用，请私聊机器人发送 /memory。"
	case !scope.bound:
		return "", "长期记忆属于网页账号，请先私聊发送 /bind 绑定账号后再使用 /memory。"
	}
	return scope.userID, ""
}

func (p *Plugin) showMemories(eventContext context.Context, message *channeltypes.NormalizedMessage, args []string) error {
	ctx, cancel := context.WithTimeout(context.WithoutCancel(eventContext), 30*time.Second)
	defer cancel()
	if len(args) != 0 {
		return p.sendNotice(ctx, message, "用法：/memory")
	}
	scope := p.resolveScope(ctx, message)
	userID, notice := p.memoryOwner(scope)
	if userID == "" {
		return p.sendNotice(ctx, message, notice)
	}
	page, err := p.cfg.Memories.Catalog(ctx, userID, "", memoryPageSize)
	if err != nil {
		p.cfg.Logger.Error("list Feishu memories", "message_id", message.MessageID, "error", err)
		return p.sendNotice(ctx, message, "查询长期记忆失败，请稍后重试。")
	}
	card, fallback, err := buildMemoryListCard(scope, page, false, "")
	if err != nil {
		return fmt.Errorf("build Feishu memory card: %w", err)
	}
	_, err = p.Send(ctx, &channeltypes.SendInput{
		ChatID: message.ChatID, ReplyMessageID: message.MessageID,
		Card: card, Markdown: fallback, Title: "长期记忆",
	})
	return err
}

func (p *Plugin) handleMemoryCardAction(eventContext context.Context, event *channeltypes.CardActionEvent) error {
	if event == nil {
		return nil
	}
	ctx, cancel := context.WithTimeout(context.WithoutCancel(eventContext), 30*time.Second)
	defer cancel()
	message, scope, err := p.scopeForCardAction(ctx, event)
	if err != nil {
		p.cfg.Logger.Warn("reject Feishu memory card action", "message_id", event.MessageID, "error", err)
		return nil
	}
	userID, notice := p.memoryOwner(scope)
	if userID == "" {
		return p.sendNotice(ctx, message, notice)
	}
	action, _ := event.Action.Value["action"].(string)
	path, _ := event.Action.Value["path"].(string)
	path = strings.TrimSpace(path)

	var card string
	switch action {
	case memoryActionPage:
		cursor, _ := event.Action.Value["cursor"].(string)
		card, err = p.memoryListCard(ctx, scope, userID, strings.TrimSpace(cursor), "")
	case memoryActionView:
		card, err = p.memoryViewCard(ctx, scope, userID, path)
	case memoryActionDelete:
		revision, _ := event.Action.Value["revision"].(string)
		name, _ := event.Action.Value["name"].(string)
		if err = p.cfg.Memories.Delete(ctx, userID, path, strings.TrimSpace(revision)); err == nil {
			card, err = p.memoryListCard(ctx, scope, userID, "", fmt.Sprintf("已删除「%s」，下一轮对话起不再使用。", strings.TrimSpace(name)))
		}
	default:
		return nil
	}
	if err != nil {
		return p.sendNotice(ctx, message, p.memoryErrorNotice(event.MessageID, action, err))
	}
	if err := p.patchInteractiveCard(ctx, event, card); err != nil {
		p.cfg.Logger.Error("patch Feishu memory card", "message_id", event.MessageID, "error", err)
		return p.sendNotice(ctx, message, "更新记忆卡片失败，请重新发送 /memory。")
	}
	return nil
}

// memoryListCard restarts from the first page when a catalog cursor went
// stale, because the cursor is bound to the full set of note revisions.
func (p *Plugin) memoryListCard(ctx context.Context, scope conversationScope, userID, cursor, notice string) (string, error) {
	page, err := p.cfg.Memories.Catalog(ctx, userID, cursor, memoryPageSize)
	if cursor != "" && errors.Is(err, usermemory.ErrConflict) {
		cursor, notice = "", "记忆列表已变化，已回到第一页。"
		page, err = p.cfg.Memories.Catalog(ctx, userID, "", memoryPageSize)
	}
	if err != nil {
		return "", err
	}
	card, _, err := buildMemoryListCard(scope, page, cursor != "", notice)
	return card, err
}

func (p *Plugin) memoryViewCard(ctx context.Context, scope conversationScope, userID, path string) (string, error) {
	file, err := p.cfg.Memories.Read(ctx, userID, path, 0, 0)
	if err != nil {
		return "", err
	}
	note, err := usermemory.ParseNote(file.Path, file.Content)
	if err != nil {
		return "", err
	}
	note.Revision = file.Revision
	return buildMemoryViewCard(scope, note)
}

func (p *Plugin) memoryErrorNotice(messageID, action string, err error) string {
	switch {
	case errors.Is(err, usermemory.ErrConflict):
		return "这条记忆已被修改，请重新发送 /memory 查看最新内容。"
	case errors.Is(err, usermemory.ErrPath), errors.Is(err, os.ErrNotExist):
		return "这条记忆不存在或已被删除，请重新发送 /memory。"
	}
	p.cfg.Logger.Error("handle Feishu memory card action", "message_id", messageID, "action", action, "error", err)
	return "操作长期记忆失败，请稍后重试。"
}

func buildMemoryListCard(
	scope conversationScope,
	page usermemory.CatalogPage,
	paged bool,
	notice string,
) (card, fallback string, err error) {
	elements := make([]map[string]any, 0, len(page.Notes)*2+4)
	var markdown strings.Builder
	markdown.WriteString("**长期记忆**\n")
	if notice != "" {
		elements = append(elements, map[string]any{
			"tag": "markdown", "content": "<font color='green'>" + escapeCardMarkdown(notice) + "</font>",
		})
		markdown.WriteString("\n" + notice + "\n")
	}
	if len(page.Notes) == 0 {
		empty := "还没有长期记忆。对我说「记住……」即可添加。"
		elements = append(elements, map[string]any{"tag": "markdown", "content": empty})
		markdown.WriteString("\n" + empty + "\n")
	}
	for index, entry := range page.Notes {
		if index > 0 {
			elements = append(elements, map[string]any{"tag": "hr"})
		}
		elements = append(elements, memoryCardRow(scope, entry))
		fmt.Fprintf(&markdown, "\n%s（%s · %s）\n%s\n", entry.Name, memoryCategoryLabel(entry.Category), entry.Scope, entry.Summary)
	}
	if paged || page.NextCursor != "" {
		elements = append(elements, map[string]any{"tag": "hr"}, memoryCardNavigation(scope, paged, page.NextCursor))
	}
	elements = append(elements, map[string]any{
		"tag":     "markdown",
		"content": "<font color='grey'>新增或修改：直接对我说「记住……」或「忘掉……」；也可在网页、App 的设置页编辑。</font>",
	})
	markdown.WriteString("\n请在飞书卡片中查看或删除记忆。")

	cardJSON, err := json.Marshal(map[string]any{
		"schema": "2.0",
		"config": map[string]any{
			"enable_forward": false,
			"update_multi":   true,
			"width_mode":     "default",
			"summary":        map[string]string{"content": "Tuke 长期记忆"},
		},
		"header": map[string]any{
			"title":    map[string]string{"tag": "plain_text", "content": "长期记忆"},
			"subtitle": map[string]string{"tag": "plain_text", "content": fmt.Sprintf("共 %d 条 · 网页、App 与飞书私聊共享", page.Total)},
			"template": "blue",
		},
		"body": map[string]any{"elements": elements},
	})
	if err != nil {
		return "", "", err
	}
	return string(cardJSON), strings.TrimSpace(markdown.String()), nil
}

func memoryCardRow(scope conversationScope, entry usermemory.CatalogEntry) map[string]any {
	content := fmt.Sprintf(
		"**%s**\n<font color='grey'>%s · %s</font>\n%s",
		escapeCardMarkdown(entry.Name),
		memoryCategoryLabel(entry.Category),
		escapeCardMarkdown(entry.Scope),
		escapeCardMarkdown(entry.Summary),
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
				"elements": []map[string]any{memoryButton(scope, "查看", "primary", map[string]any{
					"action": memoryActionView, "path": entry.Path,
				})},
			},
		},
	}
}

func memoryCardNavigation(scope conversationScope, paged bool, nextCursor string) map[string]any {
	first := memoryButton(scope, "第一页", "default", map[string]any{"action": memoryActionPage, "cursor": ""})
	next := memoryButton(scope, "下一页", "default", map[string]any{"action": memoryActionPage, "cursor": nextCursor})
	if !paged {
		first["disabled"] = true
		delete(first, "behaviors")
	}
	if nextCursor == "" {
		next["disabled"] = true
		delete(next, "behaviors")
	}
	first["width"], next["width"] = "fill", "fill"
	return map[string]any{
		"tag":                "column_set",
		"flex_mode":          "none",
		"horizontal_spacing": "small",
		"columns": []map[string]any{
			{"tag": "column", "width": "weighted", "weight": 1, "elements": []map[string]any{first}},
			{"tag": "column", "width": "weighted", "weight": 1, "elements": []map[string]any{next}},
		},
	}
}

func buildMemoryViewCard(scope conversationScope, note usermemory.Note) (string, error) {
	body := note.Body
	if len(body) > memoryBodyPreviewBytes {
		body = body[:memoryBodyPreviewBytes]
		for !utf8.ValidString(body) {
			body = body[:len(body)-1]
		}
		body += "\n\n<font color='grey'>……内容较长，完整内容请在网页或 App 的设置页查看。</font>"
	}
	meta := fmt.Sprintf("%s · %s", memoryCategoryLabel(note.Category), note.Scope)
	if !note.UpdatedAt.IsZero() {
		meta += " · 更新于 " + note.UpdatedAt.In(memoryDisplayZone).Format("2006-01-02 15:04")
	}
	remove := memoryButton(scope, "删除", "danger", map[string]any{
		"action": memoryActionDelete, "path": note.Path, "revision": note.Revision, "name": note.Name,
	})
	remove["confirm"] = map[string]any{
		"title": map[string]string{"tag": "plain_text", "content": "删除记忆"},
		"text": map[string]string{
			"tag":     "plain_text",
			"content": fmt.Sprintf("确认删除「%s」？已有聊天记录不受影响，从下一轮对话开始不再使用。", note.Name),
		},
	}
	back := memoryButton(scope, "返回列表", "default", map[string]any{"action": memoryActionPage, "cursor": ""})
	remove["width"], back["width"] = "fill", "fill"
	cardJSON, err := json.Marshal(map[string]any{
		"schema": "2.0",
		"config": map[string]any{
			"enable_forward": false,
			"update_multi":   true,
			"width_mode":     "default",
			"summary":        map[string]string{"content": "Tuke 长期记忆"},
		},
		"header": map[string]any{
			"title":    map[string]string{"tag": "plain_text", "content": note.Name},
			"subtitle": map[string]string{"tag": "plain_text", "content": meta},
			"template": "blue",
		},
		"body": map[string]any{"elements": []map[string]any{
			{"tag": "markdown", "content": "<font color='grey'>" + escapeCardMarkdown(note.Summary) + "</font>"},
			{"tag": "hr"},
			{"tag": "markdown", "content": body},
			{"tag": "hr"},
			{
				"tag":                "column_set",
				"flex_mode":          "none",
				"horizontal_spacing": "small",
				"columns": []map[string]any{
					{"tag": "column", "width": "weighted", "weight": 1, "elements": []map[string]any{back}},
					{"tag": "column", "width": "weighted", "weight": 1, "elements": []map[string]any{remove}},
				},
			},
		}},
	})
	if err != nil {
		return "", err
	}
	return string(cardJSON), nil
}

func memoryButton(scope conversationScope, label, buttonType string, value map[string]any) map[string]any {
	return map[string]any{
		"tag":  "button",
		"text": map[string]string{"tag": "plain_text", "content": label},
		"type": buttonType,
		"size": "medium",
		"behaviors": []map[string]any{{
			"type":  "callback",
			"value": mergeCardActionValue(scope, value),
		}},
	}
}
