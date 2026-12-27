package weixin

import (
	"context"
	"errors"
	"fmt"
	"os"
	"sort"
	"strconv"
	"strings"

	"github.com/arloor/tuka/daemon/internal/channels"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
	"github.com/arloor/tuka/daemon/internal/usermemory"
	"github.com/arloor/tuka/daemon/internal/weixinstate"
	"google.golang.org/adk/v2/platform"
	"google.golang.org/adk/v2/session"
)

const weixinSessionsPageSize = 8

func (p *Plugin) handleSlashCommand(ctx context.Context, acct weixinstate.Account, peerUserID, contextToken, content string) (bool, error) {
	fields := strings.Fields(strings.TrimSpace(content))
	if len(fields) == 0 || !strings.HasPrefix(fields[0], "/") {
		return false, nil
	}
	cmd := strings.ToLower(fields[0])
	args := fields[1:]

	switch cmd {
	case "/help", "/menu":
		return true, p.sendText(ctx, acct, peerUserID, contextToken,
			"可用命令：\n"+
				"/new - 创建并切换到新会话\n"+
				"/sessions - 查看最近的飞书、微信和定时任务会话（支持 /use 序号 或 /use <ID> 切换）\n"+
				"/use <序号|Session ID> - 切换到指定会话\n"+
				"/model [provider] - 查看或切换模型并设为实例默认\n"+
				"/memory [list|del <路径>] - 浏览或删除长期记忆\n"+
				"/stop - 停止当前正在生成的回复\n"+
				"/resume - 恢复待发队列\n/queue - 查看待发消息\n/queue clear - 清空本渠道待发消息\n"+
				"/whoami - 查看当前微信绑定信息\n"+
				"/unbind - 解除微信连接并退出登录\n"+
				"/help - 查看帮助")
	case "/whoami":
		return true, p.sendText(ctx, acct, peerUserID, contextToken,
			fmt.Sprintf("当前微信已绑定本机 Tuka 桌面端。\n账号 ID：%s\n用户 ID：%s", acct.AccountID, acct.ILinkUserID))
	case "/unbind":
		if _, err := p.Logout(ctx); err != nil {
			p.cfg.Logger.Warn("logout weixin via /unbind", "error", err)
		}
		// Best effort final notice using the credentials in hand (Logout already called notifyStop).
		_ = p.sendText(ctx, acct, peerUserID, contextToken, "已解除当前微信连接。如需再次使用，请在 Tuka 桌面端「设置 → 微信」重新扫码。")
		return true, nil
	case "/resume", "/queue":
		cur, err := p.currentSession(ctx, acct)
		if err != nil {
			return true, err
		}
		k := sessionrun.Key{App: p.cfg.AppName, User: acct.OwnerUserID}
		if cur != nil {
			k.Session = cur.ID()
		}
		in := sessionrun.ChannelInput{Account: acct.AccountID, Peer: peerUserID}
		return true, p.sendText(ctx, acct, peerUserID, contextToken, channels.QueueCommand(ctx, p.cfg.SessionRuns, k, "weixin", in, fields))
	case "/stop":
		return true, p.stopCommand(ctx, acct, peerUserID, contextToken)
	case "/new":
		return true, p.newSessionCommand(ctx, acct, peerUserID, contextToken)
	case "/sessions":
		return true, p.listSessionsCommand(ctx, acct, peerUserID, contextToken)
	case "/plan":
		return true, p.sendText(ctx, acct, peerUserID, contextToken, "飞书、微信和定时任务会话不支持 Plan 模式。需要方案时可直接要求文字回复，或在桌面端新建普通会话。")
	case "/use":
		return true, p.useSessionCommand(ctx, acct, peerUserID, contextToken, args)
	case "/model":
		return true, p.modelCommand(ctx, acct, peerUserID, contextToken, args)
	case "/memory":
		return true, p.memoryCommand(ctx, acct, peerUserID, contextToken, args)
	default:
		return false, nil
	}
}

func (p *Plugin) stopCommand(ctx context.Context, acct weixinstate.Account, peerUserID, contextToken string) error {
	if c := p.cfg.SessionRuns; c != nil {
		cur, err := p.currentSession(ctx, acct)
		if err != nil {
			return err
		}
		stopped := false
		if cur != nil {
			k := sessionrun.Key{App: p.cfg.AppName, User: acct.OwnerUserID, Session: cur.ID()}
			in := sessionrun.ChannelInput{Account: acct.AccountID, Peer: peerUserID}
			var questionID string
			if p.cfg.Questions != nil && p.cfg.Questions.Store != nil {
				if q := p.cfg.Questions.PendingForSession(k.User, k.Session); q != nil {
					questionID = q.RequestID
				}
			}
			if questionID == "" {
				result, err := c.StopChannel(ctx, k, "weixin", in)
				if err != nil {
					return err
				}
				if result == sessionrun.StopResultOtherOrigin {
					return p.sendText(ctx, acct, peerUserID, contextToken, channels.OtherOrigin)
				}
				stopped = result == sessionrun.StopResultStopped
			} else {
				if q := p.cfg.Questions.PendingForSession(k.User, k.Session); q != nil && q.RequestID == questionID {
					record, e := p.cfg.Questions.Store.Lookup(ctx, k.User, k.Session, q.RequestID)
					if e != nil {
						return e
					}
					o := record.Origin
					if o.Channel == "weixin" && o.Account == in.Account && o.Peer == in.Peer && o.Chat == in.Chat && o.Thread == in.Thread {
						stopped, err = p.cfg.Questions.CancelQuestion(ctx, k.User, k.Session, q.RequestID)
						if err != nil {
							return err
						}
					} else {
						return p.sendText(ctx, acct, peerUserID, contextToken, channels.OtherOrigin)
					}
				}
			}
		}
		if !stopped {
			return p.sendText(ctx, acct, peerUserID, contextToken, "当前没有正在执行的回复。")
		}
		return p.sendText(ctx, acct, peerUserID, contextToken, "已停止当前回复。")
	}
	stopped := p.stopRun(acct.OwnerUserID)
	if p.cfg.Questions != nil && p.cfg.Questions.Store != nil {
		if cur, e := p.currentSession(ctx, acct); e == nil && cur != nil {
			q, e := p.cfg.Questions.Cancel(ctx, acct.OwnerUserID, cur.ID())
			if e != nil {
				return e
			}
			stopped = q || stopped
		}
	}
	if guard, ok := p.cfg.Sessions.(interface {
		CancelRun(string, string, string) bool
	}); ok {
		if current, err := p.currentSession(ctx, acct); err == nil && current != nil {
			stopped = guard.CancelRun(p.cfg.AppName, acct.OwnerUserID, current.ID()) || stopped
		}
	}
	if !stopped {
		return p.sendText(ctx, acct, peerUserID, contextToken, "当前没有正在执行的回复。")
	}
	return p.sendText(ctx, acct, peerUserID, contextToken, "已停止当前回复。")
}

func (p *Plugin) newSessionCommand(ctx context.Context, acct weixinstate.Account, peerUserID, contextToken string) error {
	if p.cfg.SessionRuns == nil && p.hasActiveRun(acct.OwnerUserID) {
		return p.sendText(ctx, acct, peerUserID, contextToken, "当前回复仍在执行，请先发送 /stop 或等待完成后再创建新会话。")
	}
	current, err := p.currentSession(ctx, acct)
	if err == nil && current != nil && sessioncatalog.IsEmptyChannel(current) && p.cfg.SessionRuns.ReusablePlaceholder(ctx, sessionrun.Key{App: p.cfg.AppName, User: acct.OwnerUserID, Session: current.ID()}) {
		modelName := p.defaultModelForUser(ctx, acct.OwnerUserID)
		if err := tukaruntime.SetEmptyChannelModel(ctx, p.cfg.Sessions, current, modelName); err != nil {
			if errors.Is(err, tukaruntime.ErrSessionBusy) {
				return p.sendText(ctx, acct, peerUserID, contextToken, userFacingError(err))
			}
			return p.sendText(ctx, acct, peerUserID, contextToken, "更新新会话模型失败，请稍后重试。")
		}
		if err := p.selectSession(ctx, acct, current.ID()); err != nil {
			return p.sendText(ctx, acct, peerUserID, contextToken, "选择新会话失败，请稍后重试。")
		}
		return p.sendText(ctx, acct, peerUserID, contextToken, "当前已是新会话，Session ID："+current.ID())
	}
	modelName := p.defaultModelForUser(ctx, acct.OwnerUserID)
	sessionID := platform.NewUUID(ctx)
	state := p.newSessionState(ctx, "", modelName)
	state[sessionStateWeixinEmpty] = true
	if _, err := p.cfg.Sessions.Create(ctx, &session.CreateRequest{
		AppName:   p.cfg.AppName,
		UserID:    acct.OwnerUserID,
		SessionID: sessionID,
		State:     state,
	}); err != nil {
		return p.sendText(ctx, acct, peerUserID, contextToken, "创建新会话失败，请稍后重试。")
	}
	if err := p.selectSession(ctx, acct, sessionID); err != nil {
		return p.sendText(ctx, acct, peerUserID, contextToken, "新会话已创建，但选择失败，请稍后重试。")
	}
	return p.sendText(ctx, acct, peerUserID, contextToken, "已创建新会话，Session ID："+sessionID)
}

func (p *Plugin) listSessionsCommand(ctx context.Context, acct weixinstate.Account, peerUserID, contextToken string) error {
	if p.cfg.SessionCatalog == nil {
		return p.sendText(ctx, acct, peerUserID, contextToken, "会话目录暂不可用。")
	}
	page, err := p.cfg.SessionCatalog.List(ctx, sessioncatalog.Query{
		AppName:            p.cfg.AppName,
		UserID:             acct.OwnerUserID,
		Limit:              weixinSessionsPageSize,
		ReducedToolsOnly:   true,
		IncludeEmptyFeishu: true,
	})
	if err != nil {
		return p.sendText(ctx, acct, peerUserID, contextToken, "查询历史会话失败，请稍后重试。")
	}
	if len(page.Items) == 0 {
		return p.sendText(ctx, acct, peerUserID, contextToken, "暂无可切换的历史会话。发送 /new 创建新会话。")
	}
	current, _ := p.currentSession(ctx, acct)
	currentID := ""
	if current != nil {
		currentID = current.ID()
	}

	var b strings.Builder
	b.WriteString("最近历史会话（飞书、微信和定时任务）：\n")
	ids := make([]string, 0, len(page.Items))
	for i, item := range page.Items {
		ids = append(ids, item.ID)
		title := strings.TrimSpace(item.Title)
		if title == "" {
			title = "新对话"
		}
		if item.Source == sessioncatalog.SourceSchedule {
			title = "【定时任务】" + title
		}
		mark := ""
		if item.ID == currentID {
			mark = "（当前）"
		}
		fmt.Fprintf(&b, "%d. %s%s\n   %s · %s\n", i+1, title, mark, item.UpdatedAt.In(displayZone).Format("01-02 15:04"), item.ID)
	}
	p.setRecentSessionList(acct.OwnerUserID, ids)
	b.WriteString("\n发送 /use <序号> 或 /use <Session ID> 切换会话。")
	return p.sendText(ctx, acct, peerUserID, contextToken, strings.TrimSpace(b.String()))
}

func (p *Plugin) useSessionCommand(ctx context.Context, acct weixinstate.Account, peerUserID, contextToken string, args []string) error {
	if len(args) != 1 {
		return p.sendText(ctx, acct, peerUserID, contextToken, "用法：/use <序号或 Session ID>")
	}
	if p.cfg.SessionRuns == nil && p.hasActiveRun(acct.OwnerUserID) {
		return p.sendText(ctx, acct, peerUserID, contextToken, "当前回复仍在执行，请先发送 /stop 或等待完成后再切换会话。")
	}
	target := strings.TrimSpace(args[0])
	if idx, err := strconv.Atoi(target); err == nil && idx >= 1 {
		if mapped := p.resolveSessionIndex(acct.OwnerUserID, idx); mapped != "" {
			target = mapped
		}
	}
	stored, err := p.cfg.Sessions.Get(ctx, &session.GetRequest{
		AppName: p.cfg.AppName, UserID: acct.OwnerUserID, SessionID: target, NumRecentEvents: 1,
	})
	if err != nil {
		if errors.Is(err, session.ErrNotFound) {
			return p.sendText(ctx, acct, peerUserID, contextToken, "未找到该会话，请发送 /sessions 查看可切换的会话。")
		}
		return p.sendText(ctx, acct, peerUserID, contextToken, "读取会话失败，请稍后重试。")
	}
	if sessioncatalog.ReducedToolSource(stored.Session) == "" {
		return p.sendText(ctx, acct, peerUserID, contextToken, "只能切换到飞书、微信或定时任务会话，请发送 /sessions 查看。")
	}
	if err := p.selectSession(ctx, acct, stored.Session.ID()); err != nil {
		return p.sendText(ctx, acct, peerUserID, contextToken, "切换会话失败，请稍后重试。")
	}
	title := sessionTitle(stored.Session)
	if title == "" {
		title = "新对话"
	}
	return p.sendText(ctx, acct, peerUserID, contextToken, "已切换到："+title+"\nSession ID："+stored.Session.ID())
}

func (p *Plugin) modelCommand(ctx context.Context, acct weixinstate.Account, peerUserID, contextToken string, args []string) error {
	providers := configuredModelProviders(p.runtime().Models)
	if len(providers) == 0 {
		return p.sendText(ctx, acct, peerUserID, contextToken, "尚未配置可用模型。")
	}
	canSetDefault := p.cfg.SetDefaultModel != nil && acct.ILinkUserID != "" && peerUserID == acct.ILinkUserID
	if len(args) == 0 {
		current, _ := p.currentSession(ctx, acct)
		defaultModel := p.defaultModelForUser(ctx, acct.OwnerUserID)
		curModel := sessionModel(current)
		if curModel == "" {
			curModel = defaultModel
		}
		var b strings.Builder
		fmt.Fprintf(&b, "当前会话模型：%s\n", curModel)
		if canSetDefault {
			fmt.Fprintf(&b, "实例默认模型：%s\n", defaultModel)
		}
		b.WriteString("\n可用模型：\n")
		for _, prov := range providers {
			mark := ""
			if prov == curModel {
				mark = "（当前）"
			}
			fmt.Fprintf(&b, "- %s%s\n", prov, mark)
		}
		b.WriteString("\n发送 /model <供应商> 切换模型。")
		if canSetDefault {
			b.WriteString("所选供应商也会设为实例默认。")
		}
		return p.sendText(ctx, acct, peerUserID, contextToken, strings.TrimSpace(b.String()))
	}
	if len(args) != 1 {
		return p.sendText(ctx, acct, peerUserID, contextToken, "用法：/model [provider]")
	}
	if p.cfg.SessionRuns == nil && p.hasActiveRun(acct.OwnerUserID) {
		return p.sendText(ctx, acct, peerUserID, contextToken, "当前回复仍在执行，请先发送 /stop 或等待完成后再切换模型。")
	}
	provider := strings.ToLower(strings.TrimSpace(args[0]))
	if _, err := p.runtime().modelRuntime(provider); err != nil {
		return p.sendText(ctx, acct, peerUserID, contextToken, fmt.Sprintf("不支持的模型 %q，请发送 /model 查看可用列表。", provider))
	}
	current, err := p.currentSession(ctx, acct)
	if err != nil {
		return p.sendText(ctx, acct, peerUserID, contextToken, "查询当前会话失败，请稍后重试。")
	}
	var reply string
	switch {
	case sessionModel(current) == provider:
		reply = "当前会话已使用：" + provider
	case current != nil && sessioncatalog.IsEmptyChannel(current) && p.cfg.SessionRuns.ReusablePlaceholder(ctx, sessionrun.Key{App: p.cfg.AppName, User: acct.OwnerUserID, Session: current.ID()}):
		if err := tukaruntime.SetEmptyChannelModel(ctx, p.cfg.Sessions, current, provider); err != nil {
			if errors.Is(err, tukaruntime.ErrSessionBusy) {
				return p.sendText(ctx, acct, peerUserID, contextToken, userFacingError(err))
			}
			return p.sendText(ctx, acct, peerUserID, contextToken, "切换模型失败，请稍后重试。")
		}
		reply = "已将新会话模型切换为：" + provider
	default:
		sessionID := platform.NewUUID(ctx)
		state := p.newSessionState(ctx, "", provider)
		state[sessionStateWeixinEmpty] = true
		if _, err := p.cfg.Sessions.Create(ctx, &session.CreateRequest{
			AppName:   p.cfg.AppName,
			UserID:    acct.OwnerUserID,
			SessionID: sessionID,
			State:     state,
		}); err != nil {
			return p.sendText(ctx, acct, peerUserID, contextToken, "创建模型会话失败，请稍后重试。")
		}
		if err := p.selectSession(ctx, acct, sessionID); err != nil {
			return p.sendText(ctx, acct, peerUserID, contextToken, "切换模型失败，请稍后重试。")
		}
		reply = fmt.Sprintf("已切换到模型 %s 的新会话，Session ID：%s", provider, sessionID)
	}
	if canSetDefault {
		if err := p.cfg.SetDefaultModel(ctx, provider); err != nil {
			p.cfg.Logger.Error("save Weixin default model", "provider", provider, "error", err)
			reply += "\n保存实例默认模型失败，请重试 /model " + provider
		} else {
			reply += "\n已设为实例默认模型。"
		}
	}
	return p.sendText(ctx, acct, peerUserID, contextToken, reply)
}

func (p *Plugin) memoryCommand(ctx context.Context, acct weixinstate.Account, peerUserID, contextToken string, args []string) error {
	if p.cfg.Memories == nil {
		return p.sendText(ctx, acct, peerUserID, contextToken, "长期记忆功能暂未启用。")
	}
	if len(args) == 0 || (len(args) == 1 && strings.EqualFold(args[0], "list")) {
		page, err := p.cfg.Memories.Catalog(ctx, acct.OwnerUserID, "", 10)
		if err != nil {
			return p.sendText(ctx, acct, peerUserID, contextToken, "查询长期记忆失败，请稍后重试。")
		}
		if len(page.Notes) == 0 {
			return p.sendText(ctx, acct, peerUserID, contextToken, "还没有长期记忆。直接对我说「记住……」即可添加。")
		}
		var b strings.Builder
		b.WriteString("长期记忆（最近 10 条）：\n")
		for i, n := range page.Notes {
			fmt.Fprintf(&b, "%d. [%s] %s\n   路径：%s\n   摘要：%s\n", i+1, n.Category, n.Name, n.Path, n.Summary)
		}
		b.WriteString("\n发送 /memory del <路径> 可删除指定记忆。")
		return p.sendText(ctx, acct, peerUserID, contextToken, strings.TrimSpace(b.String()))
	}
	if len(args) == 2 && strings.EqualFold(args[0], "del") {
		notePath := strings.TrimSpace(args[1])
		file, err := p.cfg.Memories.Read(ctx, acct.OwnerUserID, notePath, 0, 0)
		if err != nil {
			if errors.Is(err, usermemory.ErrPath) || errors.Is(err, os.ErrNotExist) {
				return p.sendText(ctx, acct, peerUserID, contextToken, "未找到该记忆路径："+notePath)
			}
			return p.sendText(ctx, acct, peerUserID, contextToken, "读取记忆失败，请稍后重试。")
		}
		if err := p.cfg.Memories.Delete(ctx, acct.OwnerUserID, file.Path, file.Revision); err != nil {
			if errors.Is(err, usermemory.ErrConflict) {
				return p.sendText(ctx, acct, peerUserID, contextToken, "该记忆刚被更新，请重新发送 /memory 查看后再删除。")
			}
			return p.sendText(ctx, acct, peerUserID, contextToken, "删除记忆失败，请稍后重试。")
		}
		return p.sendText(ctx, acct, peerUserID, contextToken, "已删除记忆："+file.Path)
	}
	return p.sendText(ctx, acct, peerUserID, contextToken, "用法：/memory 或 /memory del <路径>")
}

func configuredModelProviders(runtimes map[string]ModelRuntime) []string {
	providers := make([]string, 0, len(runtimes))
	for name, rt := range runtimes {
		name = strings.ToLower(strings.TrimSpace(name))
		if name != "" && rt.Runner != nil {
			providers = append(providers, name)
		}
	}
	sort.Strings(providers)
	return providers
}
