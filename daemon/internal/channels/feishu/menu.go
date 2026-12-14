package feishu

import (
	"context"
	"encoding/json"
	"fmt"
	"strings"
	"time"

	channeltypes "github.com/larksuite/oapi-sdk-go/v3/channel/types"
)

type commandMenuSection struct {
	title    string
	commands []commandMenuItem
}

type commandMenuItem struct {
	command        string
	triggerCommand string
	buttonLabel    string
	buttonType     string
	description    string
	confirmTitle   string
	confirmText    string
}

const menuActionCommand = "menu_command"

var commandMenuSections = []commandMenuSection{
	{
		title: "会话管理",
		commands: []commandMenuItem{
			{
				command: "/new", triggerCommand: "/new", buttonLabel: "新建",
				description:  "创建并切换到新会话",
				confirmTitle: "新建会话", confirmText: "确认创建并切换到一个新会话？",
			},
			{
				command: "/sessions", triggerCommand: "/sessions", buttonLabel: "浏览",
				buttonType: "primary_filled", description: "浏览最近的飞书、微信和定时任务会话",
			},
			{
				command: "/use <Session ID>", triggerCommand: "/sessions", buttonLabel: "选择",
				description: "打开会话列表并选择要切换的会话",
			},
			{
				command: "/model", triggerCommand: "/model", buttonLabel: "选择",
				description: "选择模型 Provider 并开始新会话",
			},
		},
	},
	{
		title: "运行控制",
		commands: []commandMenuItem{
			{
				command: "/stop", triggerCommand: "/stop", buttonLabel: "停止",
				buttonType: "danger", description: "停止当前正在生成的回复",
			},
		},
	},
	{
		title: "账号绑定（仅私聊）",
		commands: []commandMenuItem{
			{
				command: "/bind", triggerCommand: "/bind", buttonLabel: "绑定",
				description: "生成网页账号绑定链接",
			},
			{
				command: "/unbind", triggerCommand: "/unbind", buttonLabel: "解绑",
				buttonType: "danger", description: "解除网页账号绑定",
				confirmTitle: "解除绑定", confirmText: "确认解除当前网页账号绑定？",
			},
			{
				command: "/whoami", triggerCommand: "/whoami", buttonLabel: "查看",
				description: "查看当前绑定状态",
			},
		},
	},
	{
		title: "长期记忆（仅绑定账号的私聊）",
		commands: []commandMenuItem{
			{
				command: "/memory", triggerCommand: "/memory", buttonLabel: "浏览",
				description: "查看或删除跨网页、App 和飞书共享的长期记忆",
			},
		},
	},
	{
		title: "帮助",
		commands: []commandMenuItem{
			{
				command: "/menu", triggerCommand: "/menu", buttonLabel: "刷新",
				description: "重新显示命令菜单",
			},
		},
	},
}

func (p *Plugin) showMenu(eventContext context.Context, message *channeltypes.NormalizedMessage, args []string) error {
	ctx, cancel := context.WithTimeout(context.WithoutCancel(eventContext), 30*time.Second)
	defer cancel()
	if len(args) != 0 {
		return p.sendNotice(ctx, message, "用法：/menu")
	}
	card, fallback, err := commandMenuContent(p.resolveScope(ctx, message))
	if err != nil {
		return fmt.Errorf("build Feishu command menu: %w", err)
	}
	_, err = p.Send(ctx, &channeltypes.SendInput{
		ChatID: message.ChatID, ReplyMessageID: message.MessageID,
		Card: card, Markdown: fallback, Title: "Tuke 命令菜单",
	})
	return err
}

func commandMenuContent(scope conversationScope) (card, fallback string, err error) {
	elements := make([]map[string]any, 0, len(commandMenuSections))
	var markdown strings.Builder
	for sectionIndex, section := range commandMenuSections {
		sectionElements := make([]map[string]any, 0, len(section.commands)+1)
		sectionElements = append(sectionElements, map[string]any{
			"tag":       "markdown",
			"content":   "**" + section.title + "**",
			"text_size": "heading-4",
		})
		if sectionIndex > 0 {
			markdown.WriteString("\n\n")
		}
		fmt.Fprintf(&markdown, "**%s**\n", section.title)
		for _, item := range section.commands {
			sectionElements = append(sectionElements, commandMenuRow(scope, item))
			line := fmt.Sprintf("`%s`  %s", item.command, item.description)
			markdown.WriteString(line + "\n")
		}
		elements = append(elements, map[string]any{
			"tag":                "column_set",
			"flex_mode":          "none",
			"horizontal_spacing": "small",
			"margin":             "0px 0px 12px 0px",
			"columns": []map[string]any{{
				"tag":              "column",
				"width":            "weighted",
				"weight":           1,
				"background_style": "blue-50",
				"padding":          "12px",
				"vertical_spacing": "8px",
				"elements":         sectionElements,
			}},
		})
	}
	if len(elements) > 0 {
		delete(elements[len(elements)-1], "margin")
	}
	cardJSON, err := json.Marshal(map[string]any{
		"schema": "2.0",
		"config": map[string]any{
			"enable_forward": false,
			"update_multi":   true,
			"width_mode":     "default",
			"summary":        map[string]string{"content": "Tuke 命令菜单"},
		},
		"header": map[string]any{
			"title":    map[string]string{"tag": "plain_text", "content": "Tuke 命令菜单"},
			"subtitle": map[string]string{"tag": "plain_text", "content": "点击按钮直接执行，也可以发送文字命令"},
			"template": "blue",
			"icon":     map[string]string{"tag": "standard_icon", "token": "ai-common_colorful"},
		},
		"body": map[string]any{
			"direction":        "vertical",
			"padding":          "12px 12px 20px 12px",
			"vertical_spacing": "0px",
			"elements":         elements,
		},
	})
	if err != nil {
		return "", "", err
	}
	return string(cardJSON), strings.TrimSpace(markdown.String()), nil
}

func commandMenuRow(scope conversationScope, item commandMenuItem) map[string]any {
	buttonType := item.buttonType
	if buttonType == "" {
		buttonType = "default"
	}
	button := map[string]any{
		"tag":   "button",
		"text":  map[string]string{"tag": "plain_text", "content": item.buttonLabel},
		"type":  buttonType,
		"size":  "medium",
		"width": "100px",
		"behaviors": []map[string]any{{
			"type": "callback",
			"value": mergeCardActionValue(scope, map[string]any{
				"action":          menuActionCommand,
				"command":         item.triggerCommand,
				"display_command": item.command,
			}),
		}},
	}
	if item.confirmTitle != "" {
		button["confirm"] = map[string]any{
			"title": map[string]string{"tag": "plain_text", "content": item.confirmTitle},
			"text":  map[string]string{"tag": "plain_text", "content": item.confirmText},
		}
	}
	return map[string]any{
		"tag":                "column_set",
		"flex_mode":          "none",
		"horizontal_spacing": "medium",
		"columns": []map[string]any{
			{
				"tag": "column", "width": "weighted", "weight": 4, "vertical_align": "center",
				"elements": []map[string]any{{
					"tag": "markdown",
					"content": fmt.Sprintf(
						"`%s`\n<font color='grey'>%s</font>",
						escapeCardMarkdown(item.command),
						escapeCardMarkdown(item.description),
					),
				}},
			},
			{
				"tag": "column", "width": "100px", "vertical_align": "center",
				"elements": []map[string]any{button},
			},
		},
	}
}

func (p *Plugin) handleMenuCardAction(
	eventContext context.Context,
	event *channeltypes.CardActionEvent,
) error {
	if event == nil {
		return nil
	}
	command, _ := event.Action.Value["command"].(string)
	command = strings.TrimSpace(command)
	switch command {
	case "/new", "/sessions", "/model", "/stop", "/bind", "/unbind", "/whoami", "/memory", "/menu":
	default:
		p.cfg.Logger.Warn("reject unsupported Feishu menu command",
			"message_id", event.MessageID,
			"command", command,
		)
		return nil
	}

	ctx, cancel := context.WithTimeout(context.WithoutCancel(eventContext), 30*time.Second)
	defer cancel()
	message, scope, err := p.scopeForCardAction(ctx, event)
	if err != nil {
		p.cfg.Logger.Warn("reject Feishu menu card action", "message_id", event.MessageID, "error", err)
		return nil
	}
	if scope.kind == conversationTopic {
		message.RawEvent = cardActionThreadContext{threadID: scope.threadID}
	}
	message.Content = command
	return p.handleMessage(ctx, message)
}
