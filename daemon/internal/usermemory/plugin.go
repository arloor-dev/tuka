package usermemory

import (
	"context"
	"encoding/json"
	"strings"
	"time"

	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/tools"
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
	return plugin.New(plugin.Config{Name: "tuke_user_memory", BeforeRunCallback: s.beforeRun, AfterRunCallback: s.afterRun})
}

func (s *Service) beforeRun(ctx agent.InvocationContext) (*genai.Content, error) {
	sess := ctx.Session()
	if sess.AppName() != s.cfg.AppName || !Eligible(sess.UserID()) {
		return nil, nil
	}
	if !scheduled(sess) {
		if err := s.register(ctx); err != nil {
			s.cfg.Logger.Warn("memory register failed", "error", err)
		}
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
	event.Content = genai.NewContentFromText(snapshot, genai.RoleUser)
	event.CustomMetadata = map[string]any{snapshotKey: ctx.InvocationID()}
	if err := s.cfg.Sessions.AppendEvent(ctx, sess, event); err != nil {
		s.cfg.Logger.Warn("memory snapshot append failed", "error", err)
	}
	return nil, nil
}

func (s *Service) register(ctx agent.InvocationContext) error {
	u, err := s.user(ctx.Session().UserID())
	if err != nil {
		return err
	}
	u.mu.Lock()
	defer u.mu.Unlock()
	if err := u.recover(); err != nil {
		return err
	}
	sessionID := ctx.Session().ID()
	invocationID := ctx.InvocationID()
	if u.state.DeletedSessions[sessionID] {
		return nil
	}
	if u.state.Completed[invocationID] {
		return nil
	}
	now := time.Now().UTC()
	u.active[invocationID] = sessionID
	if _, ok := u.state.Jobs[invocationID]; !ok {
		u.state.Jobs[invocationID] = job{InvocationID: invocationID, SessionID: sessionID, CreatedAt: now}
	}
	u.state.LastActivity = now
	u.state.SessionLastActivity[sessionID] = now
	return u.saveFast()
}

func (s *Service) afterRun(ctx agent.InvocationContext) {
	if ctx.Session().AppName() != s.cfg.AppName || !Eligible(ctx.Session().UserID()) || scheduled(ctx.Session()) {
		return
	}
	u, err := s.user(ctx.Session().UserID())
	if err != nil {
		return
	}
	u.mu.Lock()
	defer u.mu.Unlock()
	delete(u.active, ctx.InvocationID())
	if err := u.recover(); err != nil {
		s.cfg.Logger.Warn("memory release recovery failed", "error", err)
		return
	}
	if j, ok := u.state.Jobs[ctx.InvocationID()]; ok {
		j.Ready = true
		u.state.Jobs[ctx.InvocationID()] = j
		now := time.Now().UTC()
		u.state.LastActivity = now
		u.state.SessionLastActivity[j.SessionID] = now
		if err := u.saveFast(); err != nil {
			s.cfg.Logger.Warn("memory release failed", "error", err)
		}
	}
	s.notify()
}

// DeleteSession serializes cancellation against the extraction commit. Memories
// already committed remain independent of their source conversation.
func (s *Service) DeleteSession(ctx context.Context, userID, sessionID string) error {
	u, err := s.user(userID)
	if err != nil {
		return err
	}
	u.mu.Lock()
	defer u.mu.Unlock()
	if err := u.recover(); err != nil {
		return err
	}
	state := u.cloneState()
	state.DeletedSessions[sessionID] = true
	state.DeletedSessionAt[sessionID] = time.Now().UTC()
	delete(state.SessionLastActivity, sessionID)
	state.Generation++
	for id, j := range state.Jobs {
		if j.SessionID == sessionID {
			delete(state.Jobs, id)
		}
	}
	if err := u.commit(state, nil); err != nil {
		return err
	}
	s.notify()
	return s.cfg.Sessions.Delete(ctx, &session.DeleteRequest{AppName: s.cfg.AppName, UserID: userID, SessionID: sessionID})
}

func plainText(content *genai.Content) string {
	if content == nil {
		return ""
	}
	var text strings.Builder
	for _, p := range content.Parts {
		if p != nil && !p.Thought && len(p.ThoughtSignature) == 0 && p.FunctionCall == nil && p.FunctionResponse == nil {
			text.WriteString(p.Text)
		}
	}
	return text.String()
}

func askUserAnswerText(content *genai.Content) string {
	if content == nil {
		return ""
	}
	var blocks []string
	for _, p := range content.Parts {
		if p == nil || p.Thought || len(p.ThoughtSignature) != 0 || p.FunctionResponse == nil || p.FunctionResponse.Name != tools.AskUserToolName {
			continue
		}
		response := p.FunctionResponse.Response
		if _, failed := response["error"]; failed {
			continue
		}
		data, err := json.Marshal(response)
		if err != nil {
			continue
		}
		var out tools.AskUserOutput
		if err := json.Unmarshal(data, &out); err != nil || out.Status != hitl.StatusAnswered {
			continue
		}
		for _, answer := range out.Answers {
			var selected []string
			for _, item := range answer.Selected {
				if item = strings.TrimSpace(item); item != "" {
					selected = append(selected, item)
				}
			}
			customText := strings.TrimSpace(answer.CustomText)
			text := strings.Join(selected, "、")
			switch {
			case text == "" && customText == "":
				continue
			case text == "":
				text = customText
			case customText != "":
				text += "（补充：" + customText + "）"
			}
			block := "回答：" + text
			if question := strings.TrimSpace(answer.Question); question != "" {
				block = "问题：" + question + "\n" + block
			}
			blocks = append(blocks, block)
		}
	}
	if len(blocks) == 0 {
		return ""
	}
	return "[问答确认]\n" + strings.Join(blocks, "\n")
}

// CancelSessionLearning invalidates queued/in-flight extraction before truncation.
// Already committed memories remain independent of chat history.
func (s *Service) CancelSessionLearning(ctx context.Context, userID, sessionID string) error {
	if !Eligible(userID) {
		return nil
	}
	u, err := s.user(userID)
	if err != nil {
		return err
	}
	u.mu.Lock()
	defer u.mu.Unlock()
	if err := u.recover(); err != nil {
		return err
	}
	state := u.cloneState()
	state.Generation++
	for id, j := range state.Jobs {
		if j.SessionID == sessionID {
			delete(state.Jobs, id)
		}
	}
	if err := u.commit(state, nil); err != nil {
		return err
	}
	s.notify()
	return nil
}
