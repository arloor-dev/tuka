// Package channels shares queue commands and notices between chat transports.
package channels

import (
	"context"
	"encoding/json"
	"fmt"
	"strings"

	"github.com/arloor/tuka/daemon/internal/sessionrun"
)

const OtherOrigin = "当前回复由其他客户端发起，请在发起端停止，或发送 /new 开启新会话。"

func pauseNotice(reason string) string {
	switch reason {
	case "needs_review":
		return "上次执行结果不确定，请先核对历史。可在桌面端或安卓端处理，或用 /queue clear 放弃本渠道待发消息。"
	case "blocked":
		return "待发消息执行前被拒绝，请在桌面端或安卓端检查并重试，或用 /queue clear 清空本渠道待发消息。"
	case "waiting_for_user":
		return "正在等待回答，请先处理当前提问。"
	case "editing", "converting":
		return "待发消息正在编辑或转换，请先在发起端完成操作。"
	case "other_origin":
		return "队列包含其他来源的消息，请在发起端处理。"
	}
	reasonText := map[string]string{"manual": "手动暂停", "stopped": "上次回复已停止", "restart": "服务已重启", "edit_expired": "编辑超时", "error": "上次执行出错", "rollback": "会话已回滚"}[reason]
	if reasonText == "" {
		reasonText = "队列暂不可用"
	}
	return reasonText + "。确认后发送 /resume 恢复，或用 /queue clear 清空本渠道待发消息。"
}

func EnqueueNotice(r sessionrun.ChannelEnqueueResult) string {
	if r.Deduplicated {
		return ""
	}
	if r.Paused {
		return fmt.Sprintf("消息已排队，当前第 %d 条。队列已暂停，%s\n发送 /queue 查看，或用 /new 开启新会话。", r.QueueDepth, pauseNotice(r.PauseReason))
	}
	if r.Running {
		return fmt.Sprintf("当前回复正在生成，消息已排队，排在第 %d 位。发送 /queue 查看待发消息。", r.QueueDepth)
	}
	return ""
}

func QueueCommand(ctx context.Context, c *sessionrun.Controller, k sessionrun.Key, origin string, in sessionrun.ChannelInput, fields []string) string {
	if c == nil {
		return "当前未启用共享队列。"
	}
	if k.Session == "" {
		return "当前没有会话，发送 /new 开启新会话。"
	}
	const failed = "队列操作失败，请发送 /queue 查看最新状态后重试。"
	switch {
	case len(fields) == 1 && strings.EqualFold(fields[0], "/resume"):
		ok, reason, err := c.ResumeChannel(ctx, k, origin, in)
		if err != nil {
			return failed
		}
		if ok {
			return "已恢复待发队列。"
		}
		switch reason {
		case "empty":
			return "当前没有待发消息。"
		case "not_paused":
			return "队列未暂停。"
		default:
			return pauseNotice(reason) + " 可用 /new 开启新会话。"
		}
	case len(fields) == 2 && strings.EqualFold(fields[0], "/queue") && strings.EqualFold(fields[1], "clear"):
		n, err := c.ClearChannelQueue(ctx, k, origin, in)
		if err != nil {
			return failed
		}
		return fmt.Sprintf("已清除本渠道的 %d 条待发消息。", n)
	case len(fields) == 1 && strings.EqualFold(fields[0], "/queue"):
		s, err := c.ChannelQueueSummary(ctx, k, origin, in)
		if err != nil {
			return failed
		}
		var b strings.Builder
		fmt.Fprintf(&b, "本渠道待发 %d 条。", len(s.Queue))
		if s.Pause != "" {
			b.WriteString("队列已暂停，" + pauseNotice(s.Pause))
		}
		for i, item := range s.Queue[:min(5, len(s.Queue))] {
			var v sessionrun.ChannelInput
			_ = json.Unmarshal(item.Payload, &v)
			msg := strings.Join(strings.Fields(v.Message), " ")
			if msg == "" {
				msg = "（附件或无正文）"
			}
			if r := []rune(msg); len(r) > 48 {
				msg = string(r[:48]) + "…"
			}
			fmt.Fprintf(&b, "\n%d. %s", i+1, msg)
		}
		if len(s.Queue) > 5 {
			b.WriteString("\n仅显示前 5 条。")
		}
		if len(s.Queue) > 0 {
			b.WriteString("\n发送 /queue clear 清空本渠道待发消息。")
		}
		return b.String()
	default:
		return "用法为 /resume、/queue 或 /queue clear。"
	}
}
