package usermemory

import (
	"strings"

	"github.com/arloor/tuka/daemon/internal/turncontext"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

const snapshotKey = "tuke_memory_invocation"

const Instruction = `

长期记忆仅作参考，当前用户指令优先；项目笔记仅在对应 scope 生效。快照可能有截断，按需用 memory_list/memory_read 查阅。除用户要求外，也可主动用 memory_write/memory_delete 维护值得跨会话保留的偏好、纠正、决策与经验（须工具成功后再确认已保存/遗忘）；禁存密钥、猜测或临时任务进度。`

func IsSnapshot(event *session.Event) bool {
	if event == nil {
		return false
	}
	_, ok := event.CustomMetadata[snapshotKey]
	return ok || strings.HasPrefix(event.InvocationID, "metadata-memory-")
}

// snapshotDue loads memory once per session and again after a compaction may
// have folded the previous snapshot into a summary. Note changes within a
// session are left to the memory tools, keeping replayed history stable.
func snapshotDue(events session.Events) bool {
	due := true
	for e := range events.All() {
		if IsSnapshot(e) {
			due = false
		} else if e.Actions.Compaction != nil {
			due = true
		}
	}
	return due
}

func scheduled(sess session.Session) bool {
	source, _ := sess.State().Get("source")
	return source == "schedule"
}

func (s *Service) Plugin() (*plugin.Plugin, error) {
	return plugin.New(plugin.Config{Name: "tuke_user_memory", BeforeRunCallback: s.beforeRun})
}

func (s *Service) beforeRun(ctx agent.InvocationContext) (*genai.Content, error) {
	sess := ctx.Session()
	if sess.AppName() != s.cfg.AppName || !Eligible(sess.UserID()) {
		return nil, nil
	}
	if !snapshotDue(sess.Events()) {
		return nil, nil
	}
	snapshot, err := s.Snapshot(ctx, sess.UserID())
	if err != nil {
		s.metrics.readFailures.Add(ctx, 1)
		s.cfg.Logger.Warn("memory snapshot failed", "error", err)
		return nil, nil
	}
	event := session.NewEvent(ctx, "metadata-memory-"+ctx.InvocationID())
	event.Author = ctx.Agent().Name()
	event.Content = turncontext.BeforeInput(ctx.InvocationID(), snapshot)
	event.CustomMetadata = map[string]any{snapshotKey: ctx.InvocationID()}
	if err := s.cfg.Sessions.AppendEvent(ctx, sess, event); err != nil {
		s.cfg.Logger.Warn("memory snapshot append failed", "error", err)
	}
	return nil, nil
}
