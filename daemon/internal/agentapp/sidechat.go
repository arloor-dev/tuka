package agentapp

import (
	"strings"

	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"github.com/arloor/tuka/daemon/internal/turncontext"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

const sideChatBoundaryKey = "tuka_side_chat_boundary"

const (
	// SideChatForkBoundaryNotice is injected once right after inherited parent
	// history and immediately before the first user input in a forked side chat.
	SideChatForkBoundaryNotice = "[侧边会话边界 — 以上历史继承自主会话，仅作背景参考；主会话仍在独立推进其原有任务。请仅处理此后用户在本侧边会话中新提出的问题或任务，完成后即停止，不要接续、推进或重复执行主会话中未完成的诉求、计划或待办，也不要在未获侧边会话明确要求时修改工作区或外部状态。]"

	// SideChatReminderNotice is injected after a side chat compacts (or when a
	// side chat was forked from an empty parent with no inherited history).
	SideChatReminderNotice = "[侧边会话提醒 — 当前会话是从主会话分叉出的侧边会话，主会话仍在独立推进其原有任务。请仅处理本侧边会话中用户明确提出的问题或任务，完成后即停止，不要接续主会话未完成的工作，也不要在未获侧边会话明确要求时修改工作区或外部状态。]"
)

// IsSideChatBoundary reports whether event is an internal side-chat boundary or
// reminder event that should stay hidden from chat timelines and activity counts.
func IsSideChatBoundary(event *session.Event) bool {
	if event == nil {
		return false
	}
	_, ok := event.CustomMetadata[sideChatBoundaryKey]
	return ok || strings.HasPrefix(event.InvocationID, "metadata-sidechat-")
}

// SideChatPlugin appends a hidden fork-boundary notice before the first user
// turn of a forked side chat (and a reminder after any post-fork compaction).
// Keeping it as an immutable history event preserves both cross-session prefix
// caching with the parent session and intra-session Prompt Cache stability.
func SideChatPlugin(sessions session.Service) (*plugin.Plugin, error) {
	return plugin.New(plugin.Config{
		Name: "tuka_side_chat_boundary",
		BeforeRunCallback: func(ctx agent.InvocationContext) (*genai.Content, error) {
			if ctx == nil || sessions == nil {
				return nil, nil
			}
			sess := ctx.Session()
			if sess == nil {
				return nil, nil
			}
			_, forkAfterEventID, ok := sideChatMetadata(sess)
			if !ok {
				return nil, nil
			}
			if isControlOrToolContent(ctx.UserContent()) {
				return nil, nil
			}
			notice, due := sideChatNoticeNeeded(sess.Events(), forkAfterEventID)
			if !due {
				return nil, nil
			}
			event := session.NewEvent(ctx, "metadata-sidechat-"+ctx.InvocationID())
			event.Author = "system"
			if ctx.Agent() != nil && ctx.Agent().Name() != "" {
				event.Author = ctx.Agent().Name()
			}
			event.Content = turncontext.BeforeInput(ctx.InvocationID(), notice)
			event.CustomMetadata = map[string]any{sideChatBoundaryKey: ctx.InvocationID()}
			if err := sessions.AppendEvent(ctx, sess, event); err != nil {
				return nil, err
			}
			return nil, nil
		},
	})
}

func sideChatMetadata(sess session.Session) (parentID, forkAfterEventID string, ok bool) {
	if sess == nil || sess.State() == nil {
		return "", "", false
	}
	raw, err := sess.State().Get(sessioncatalog.SideChatStateKey)
	if err != nil || raw == nil {
		return "", "", false
	}
	m, ok := raw.(map[string]any)
	if !ok {
		return "", "", false
	}
	parentID, _ = m["parentSessionId"].(string)
	parentID = strings.TrimSpace(parentID)
	if parentID == "" {
		return "", "", false
	}
	forkAfterEventID, _ = m["forkAfterEventId"].(string)
	return parentID, strings.TrimSpace(forkAfterEventID), true
}

func isControlOrToolContent(msg *genai.Content) bool {
	if msg == nil {
		return false
	}
	for _, p := range msg.Parts {
		if p != nil && (p.FunctionResponse != nil || p.FunctionCall != nil) {
			return true
		}
	}
	return false
}

func sideChatNoticeNeeded(events session.Events, forkAfterEventID string) (string, bool) {
	forkIdx := -1
	if events != nil && forkAfterEventID != "" {
		for i := 0; i < events.Len(); i++ {
			if e := events.At(i); e != nil && e.ID == forkAfterEventID {
				forkIdx = i
				break
			}
		}
	}

	hasInherited := false
	start := 0
	if forkIdx >= 0 {
		for i := 0; i <= forkIdx; i++ {
			e := events.At(i)
			if e == nil {
				continue
			}
			if (e.Content != nil && len(e.Content.Parts) > 0) || e.Actions.Compaction != nil {
				hasInherited = true
				break
			}
		}
		start = forkIdx + 1
	}

	due := true
	hasPostForkCompaction := false
	if events != nil {
		for i := start; i < events.Len(); i++ {
			e := events.At(i)
			if e == nil {
				continue
			}
			if IsSideChatBoundary(e) {
				due = false
			} else if e.Actions.Compaction != nil {
				due = true
				hasPostForkCompaction = true
			}
		}
	}
	if !due {
		return "", false
	}
	if hasInherited && !hasPostForkCompaction {
		return SideChatForkBoundaryNotice, true
	}
	return SideChatReminderNotice, true
}
