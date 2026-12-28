use super::*;
use std::fmt::Write;
use tuka_channels::field;
use tuka_runtime::Recovery;
use tuka_store::queue::{Command, catalog::Query, channels::Route};
use tuka_tools::questions::{Answer, Question, Resolution, questions};
const OTHER: &str = "当前回复由其他客户端发起，请在发起端停止，或发送 /new 开启新会话。";
const EMPTY: &str = "当前没有正在执行的回复。";
const HELP: &str = "可用命令：\n/new - 创建并切换到新会话\n/sessions - 查看最近的飞书、微信和定时任务会话（支持 /use 序号 或 /use <ID> 切换）\n/use <序号|Session ID> - 切换到指定会话\n/model [provider] - 查看或切换模型并设为实例默认\n/memory [list|del <路径>] - 浏览或删除长期记忆\n/stop - 停止当前正在生成的回复\n/resume - 恢复待发队列\n/queue - 查看待发消息\n/queue clear - 清空本渠道待发消息\n/whoami - 查看当前微信绑定信息\n/unbind - 解除微信连接并退出登录\n/help - 查看帮助";
fn pause(reason: &str) -> String {
    let label=match reason{
        "needs_review"=>return "上次执行结果不确定，请先核对历史。可在桌面端或安卓端处理，或用 /queue clear 放弃本渠道待发消息。".into(),
        "blocked"=>return "待发消息执行前被拒绝，请在桌面端或安卓端检查并重试，或用 /queue clear 清空本渠道待发消息。".into(),
        "waiting_for_user"=>return "正在等待回答，请先处理当前提问。".into(),
        "editing"|"converting"=>return "待发消息正在编辑或转换，请先在发起端完成操作。".into(),
        "other_origin"=>return "队列包含其他来源的消息，请在发起端处理。".into(),
        "manual"=>"手动暂停","stopped"=>"上次回复已停止","restart"=>"服务已重启","edit_expired"=>"编辑超时","error"=>"上次执行出错","rollback"=>"会话已回滚",_=>"队列暂不可用",
    };
    format!("{label}。确认后发送 /resume 恢复，或用 /queue clear 清空本渠道待发消息。")
}
fn answer(q: &Question, text: &str) -> Answer {
    let mut result = Answer {
        question_id: q.id.clone(),
        ..Default::default()
    };
    if let Some(choice) = q
        .options
        .iter()
        .find(|c| c.label.trim().eq_ignore_ascii_case(text))
    {
        result.selected.push(choice.label.clone());
        return result;
    }
    let raw = text
        .split([',', '，', '、', ';', '；', ' ', '\t'])
        .filter(|s| !s.is_empty());
    let picked: Option<Vec<_>> = raw
        .map(|s| {
            q.options
                .get(s.parse::<usize>().ok()?.checked_sub(1)?)
                .map(|c| c.label.clone())
        })
        .collect();
    if let Some(list) = picked.filter(|l| !l.is_empty() && (q.multi_select || l.len() == 1)) {
        result.selected = list
    } else {
        result.custom_text = text.to_owned()
    }
    result
}
fn parse(questions: &[Question], text: &str) -> Result<Resolution> {
    let first = questions.first().ok_or(Error::Input)?;
    if matches!(
        text.to_ascii_lowercase().as_str(),
        "/skip" | "skip" | "跳过" | "暂不回答"
    ) {
        return Ok(Resolution {
            status: "dismissed".into(),
            ..Default::default()
        });
    }
    let mut out = Resolution {
        status: "answered".into(),
        ..Default::default()
    };
    if questions.len() == 1 {
        out.answers.push(answer(first, text));
        return Ok(out);
    }
    let mut replies = vec![String::new(); questions.len()];
    for line in text.lines() {
        let Some((n, body)) = line.trim().split_once([':', '：', '.', '、', ')', '）']) else {
            continue;
        };
        let Some(reply) = n
            .trim()
            .parse::<usize>()
            .ok()
            .and_then(|v| v.checked_sub(1))
            .and_then(|i| replies.get_mut(i))
        else {
            continue;
        };
        if !reply.is_empty() {
            reply.push('\n')
        }
        reply.push_str(body.trim());
    }
    for (q, reply) in questions.iter().zip(replies) {
        if !reply.trim().is_empty() {
            out.answers.push(answer(q, reply.trim()))
        }
    }
    if out.answers.is_empty() {
        out.answers.push(Answer {
            question_id: first.id.clone(),
            custom_text: text.to_owned(),
            ..Default::default()
        })
    }
    Ok(out)
}
impl Host {
    pub(super) fn channel_current(&self, r: &Route, key: &str) -> Result<String> {
        if let Some(sid) = self.queue.selected_channel(r.platform, key)? {
            match self.queue.source(&sid) {
                Ok(p) if matches!(p.as_str(), "feishu" | "weixin" | "schedule") => return Ok(sid),
                Ok(_) | Err(Error::Input) => self.queue.select_channel(r.platform, key, "")?,
                Err(e) => return Err(e),
            }
        }
        if let Some(entry) = self
            .queue
            .list_channels(
                Query {
                    limit: 1,
                    ..Default::default()
                },
                r.platform.name(),
            )?
            .first()
        {
            self.queue
                .select_channel(r.platform, key, &entry.position.id)?;
            return Ok(entry.position.id.clone());
        }
        Ok(String::new())
    }
    pub(super) fn enqueue_channel(
        self: &Arc<Self>,
        key: &str,
        sid: &str,
        r: &Route,
        mut input: Value,
    ) -> Result<String> {
        if sid.is_empty() {
            input["model"] = json!(self.profiles().default)
        }
        let q = self
            .queue
            .clone()
            .with_mcp_authority(None)
            .with_fallback_roots(&self.live_local().sources.roots);
        let receipt = match q.submit_channel(key, sid, r, input) {
            Ok(Some(v)) => v,
            Ok(None) => return Ok(String::new()),
            Err(Error::Engine(tuka_runtime::KernelError::Overloaded)) => {
                self.queue.take_channel_command(r)?;
                return Ok("待发队列已满，请稍后重试。".into());
            }
            Err(e) => return Err(e),
        };
        let lane = q.lane(&receipt.session_id)?;
        self.kick(&receipt.session_id)?;
        let depth = lane.pending();
        let reason = lane.channel_pause();
        Ok(if !reason.is_empty() {
            format!(
                "消息已排队，当前第 {depth} 条。队列已暂停，{}\n发送 /queue 查看，或用 /new 开启新会话。",
                pause(reason)
            )
        } else if lane.running() || depth > 1 {
            format!("当前回复正在生成，消息已排队，排在第 {depth} 位。发送 /queue 查看待发消息。")
        } else {
            String::new()
        })
    }
    pub(super) async fn answer_text(
        self: &Arc<Self>,
        r: &Route,
        sid: &str,
        text: &str,
    ) -> Result<Option<String>> {
        if text.is_empty() || sid.is_empty() {
            return Ok(None);
        }
        let lane = self.queue.lane(sid)?;
        if !lane.waiting_channel().is_some_and(|x| x.matches(r)) {
            return Ok(None);
        }
        let session = self.session(sid)?;
        let Recovery::Waiting(p) = session.recovery()? else {
            return Ok(None);
        };
        let qs = questions(p.calls.first().ok_or(Error::Input)?)?;
        let input = parse(&qs, text)?;
        let dismissed = input.status == "dismissed";
        self.answer_channel(sid, &p.cursor.target.0, input, Some(r))
            .await?;
        Ok(Some(
            if dismissed {
                "已跳过该提问，Agent 将继续执行…"
            } else {
                "已收到你的回复，Agent 正在继续执行…"
            }
            .into(),
        ))
    }
    pub(super) fn channel_control(
        self: &Arc<Self>,
        sid: &str,
        r: &Route,
        cmd: &str,
        args: &[&str],
    ) -> Result<String> {
        if sid.is_empty() {
            return Ok(if cmd == "/stop" {
                EMPTY
            } else {
                "当前没有会话，发送 /new 开启新会话。"
            }
            .into());
        }
        let lane = self.queue.lane(sid)?;
        let mut command = Command::fresh(cmd.trim_start_matches('/'));
        command.history_epoch = lane.epoch;
        command.expected_revision = lane.revision;
        match (cmd, args) {
            ("/resume", []) => {
                match lane.can_resume_channel(r) {
                    Ok(()) => (),
                    Err("empty") => return Ok("当前没有待发消息。".into()),
                    Err("not_paused") => return Ok("队列未暂停。".into()),
                    Err(reason) => return Ok(format!("{} 可用 /new 开启新会话。", pause(reason))),
                }
                self.queue.act(sid, command)?;
                self.kick(sid)?;
                Ok("已恢复待发队列。".into())
            }
            ("/queue", [clear]) if clear.eq_ignore_ascii_case("clear") => {
                let n = self.queue.clear_channel(sid, r)?;
                self.kick(sid)?;
                Ok(format!("已清除本渠道的 {n} 条待发消息。"))
            }
            ("/queue", []) => {
                let rows = lane.channel_messages(r);
                let mut out = format!("本渠道待发 {} 条。", rows.len());
                if !lane.channel_pause().is_empty() {
                    out += &format!("\n{}", pause(lane.channel_pause()))
                }
                for (i, (_, msg)) in rows.iter().take(5).enumerate() {
                    let msg = msg.split_whitespace().collect::<Vec<_>>().join(" ");
                    let preview = if msg.is_empty() {
                        "（附件或无正文）".into()
                    } else if msg.chars().count() > 48 {
                        msg.chars().take(48).collect::<String>() + "…"
                    } else {
                        msg
                    };
                    let _ = write!(out, "\n{}. {}", i + 1, preview);
                }
                if rows.len() > 5 {
                    out += "\n仅显示前 5 条。"
                }
                if !rows.is_empty() {
                    out += "\n发送 /queue clear 清空本渠道待发消息。"
                }
                Ok(out)
            }
            ("/stop", _) => {
                let slot = self.slot(sid)?;
                if let Some(f) = lane.active.as_ref() {
                    if !f.channel().is_some_and(|x| x.matches(r)) {
                        return Ok(OTHER.into());
                    }
                    command.target_run_id = f.run.0.clone();
                    let rec = self.queue.act(sid, command)?;
                    slot.cancel(&rec.run_id)?;
                } else if let Some(target) = lane.question() {
                    if !lane.waiting_channel().is_some_and(|x| x.matches(r)) {
                        return Ok(OTHER.into());
                    }
                    let _guard = slot.gate.try_lock().map_err(|_| Error::Conflict)?;
                    let mut session = self.session(sid)?;
                    let Recovery::Waiting(p) = session.recovery()? else {
                        return Ok(EMPTY.into());
                    };
                    if p.cursor.target.0 != target {
                        return Ok(EMPTY.into());
                    }
                    let cursor = p.cursor.clone();
                    session.cancel_question(&cursor)?;
                    self.publish(
                        "user_question_resolved",
                        json!({"sessionId":sid,"requestId":target,"status":"cancelled"}),
                    )
                } else {
                    return Ok(EMPTY.into());
                }
                self.kick(sid)?;
                Ok("已停止当前回复。".into())
            }
            _ => Ok("用法为 /resume、/queue 或 /queue clear。".into()),
        }
    }
    pub(super) fn make_channel(
        &self,
        r: &Route,
        key: &str,
        sid: &str,
        model: &str,
    ) -> Result<(String, bool)> {
        let out = self
            .queue
            .clone()
            .with_fallback_roots(&self.live_local().sources.roots)
            .channel_placeholder(r.platform, key, sid, model)?;
        self.publish(
            "session_updated",
            json!({"sessionId":out.0,"model":model,"source":r.platform.name()}),
        );
        Ok(out)
    }
    fn list_channels(&self, key: &str, sid: &str) -> Result<String> {
        let rows = self.queue.list_channels(
            Query {
                limit: 8,
                ..Default::default()
            },
            "",
        )?;
        let mut ids = Vec::new();
        let mut out = String::from("最近历史会话（飞书、微信和定时任务）：\n");
        for (i, item) in rows.into_iter().take(8).enumerate() {
            let pos = item.position;
            let time = chrono::DateTime::from_timestamp_millis(pos.updated_ms as i64)
                .map(|d| {
                    (d + chrono::Duration::hours(8))
                        .format("%m-%d %H:%M")
                        .to_string()
                })
                .unwrap_or_default();
            let title = if item.title.is_empty() {
                "新对话"
            } else {
                &item.title
            };
            let prefix = if item.source == "schedule" {
                "【定时任务】"
            } else {
                ""
            };
            let mark = if pos.id == sid { "（当前）" } else { "" };
            let _ = writeln!(
                out,
                "{}. {prefix}{title}{mark}\n   {time} · {}",
                i + 1,
                pos.id
            );
            ids.push(pos.id);
        }
        if ids.is_empty() {
            return Ok("暂无可切换的历史会话。发送 /new 创建新会话。".into());
        }
        self.channels
            .recent
            .lock()
            .map_err(|_| Error::Storage)?
            .insert(key.to_owned(), ids);
        out += "\n发送 /use <序号> 或 /use <Session ID> 切换会话。";
        Ok(out)
    }
    pub(super) fn switch_channel(&self, r: &Route, key: &str, args: &[&str]) -> Result<String> {
        let [target] = args else {
            return Ok("用法：/use <序号或 Session ID>".into());
        };
        let id = if let Ok(n) = target.parse::<usize>() {
            self.channels
                .recent
                .lock()
                .map_err(|_| Error::Storage)?
                .get(key)
                .and_then(|ids| ids.get(n.wrapping_sub(1)))
                .cloned()
                .unwrap_or_default()
        } else {
            (*target).to_owned()
        };
        if id.is_empty() {
            return Ok("未找到该会话，请发送 /sessions 查看可切换的会话。".into());
        }
        if !matches!(
            self.queue.source(&id).as_deref(),
            Ok("feishu" | "weixin" | "schedule")
        ) {
            return Ok("只能切换到飞书、微信或定时任务会话，请发送 /sessions 查看。".into());
        }
        self.queue.select_channel(r.platform, key, &id)?;
        Ok(format!(
            "已切换到：{}\nSession ID：{id}",
            self.queue.title(&id)?
        ))
    }
    pub(super) async fn channel_model(
        &self,
        r: &Route,
        key: &str,
        sid: &str,
        args: &[&str],
        global: bool,
    ) -> Result<String> {
        let _guard = self.settings_gate.lock().await;
        let p = self.profiles();
        let global = global && p.settings.is_some();
        let current = if sid.is_empty() {
            String::new()
        } else {
            self.connection_name(sid)?
        };
        if p.entries.is_empty() {
            return Ok("尚未配置可用模型。".into());
        }
        if args.is_empty() {
            let cur = if current.is_empty() {
                &p.default
            } else {
                &current
            };
            let mut b = format!("当前会话模型：{cur}\n");
            if global {
                let _ = writeln!(b, "实例默认模型：{}", p.default);
            }
            b += "\n可用模型：\n";
            for name in p.entries.keys() {
                let _ = writeln!(b, "- {name}{}", if name == cur { "（当前）" } else { "" });
            }
            b += "\n发送 /model <供应商> 切换模型。";
            if global {
                b += "所选供应商也会设为实例默认。"
            }
            return Ok(b);
        }
        let [name] = args else {
            return Ok("用法：/model [provider]".into());
        };
        let Some(name) = p.entries.keys().find(|n| n.eq_ignore_ascii_case(name)) else {
            return Ok(format!(
                "不支持的模型 {name:?}，请发送 /model 查看可用列表。"
            ));
        };
        let mut reply = if name == &current {
            format!("当前会话已使用：{name}")
        } else {
            let (id, reused) = self.make_channel(r, key, sid, name)?;
            if reused {
                format!("已将新会话模型切换为：{name}")
            } else {
                format!("已切换到模型 {name} 的新会话，Session ID：{id}")
            }
        };
        if global {
            if self.save_choice(&p, p.select(name)?, name).is_err() {
                reply += &format!("\n保存实例默认模型失败，请重试 /model {name}")
            } else {
                reply += "\n已设为实例默认模型。"
            }
        }
        Ok(reply)
    }
    fn channel_memory(&self, args: &[&str]) -> Result<String> {
        let local = self.live_local();
        if !local.permissions.memory {
            return Ok("长期记忆功能暂未启用。".into());
        }
        let m = tuka_agent::memory::Memory::new(&self.queue.scope("notes"), self.store.clone())
            .with_directory(local.notebook, true);
        if args.is_empty() || args.len() == 1 && args[0].eq_ignore_ascii_case("list") {
            let page = m.page("", 10)?;
            let Some(notes) = page["notes"].as_array().filter(|n| !n.is_empty()) else {
                return Ok("还没有长期记忆。直接对我说「记住……」即可添加。".into());
            };
            let mut b = String::from("长期记忆（最近 10 条）：\n");
            for (i, n) in notes.iter().enumerate() {
                let _ = writeln!(
                    b,
                    "{}. [{}] {}\n   路径：{}\n   摘要：{}",
                    i + 1,
                    field(n, "category"),
                    field(n, "name"),
                    field(n, "path"),
                    field(n, "summary")
                );
            }
            b += "\n发送 /memory del <路径> 可删除指定记忆。";
            return Ok(b);
        }
        if let [verb, path] = args
            && verb.eq_ignore_ascii_case("del")
        {
            let Ok(file) = m.read(path, 0, 0) else {
                return Ok(format!("未找到该记忆路径：{path}"));
            };
            return Ok(match m.edit(path, field(&file, "revision"), None) {
                Ok(_) => format!("已删除记忆：{path}"),
                Err(Error::Conflict) => "该记忆刚被更新，请重新发送 /memory 查看后再删除。".into(),
                Err(_) => "删除记忆失败，请稍后重试。".into(),
            });
        }
        Ok("用法：/memory 或 /memory del <路径>".into())
    }
    pub(super) async fn channel_command(
        self: &Arc<Self>,
        r: &Route,
        key: &str,
        sid: &str,
        body: &str,
    ) -> Result<Option<String>> {
        let mut input = body.split_whitespace();
        let cmd = input.next().unwrap_or_default().to_ascii_lowercase();
        let args = input.collect::<Vec<_>>();
        let cmd = cmd.as_str();
        if !matches!(
            cmd,
            "/help"
                | "/menu"
                | "/whoami"
                | "/resume"
                | "/queue"
                | "/stop"
                | "/new"
                | "/sessions"
                | "/plan"
                | "/use"
                | "/model"
                | "/memory"
        ) {
            return self.answer_text(r, sid, body).await;
        }
        if !self.queue.take_channel_command(r)? {
            return Ok(Some(String::new()));
        }
        let reply=match cmd{
            "/help"|"/menu"=>HELP.into(),
            "/whoami"=>format!("当前微信已绑定本机 Tuka 桌面端。\n账号 ID：{}\n用户 ID：{}",r.account,r.peer),
            "/resume"|"/queue"|"/stop"=>self.channel_control(sid,r,cmd,&args).unwrap_or_else(|_|"队列操作失败，请发送 /queue 查看最新状态后重试。".into()),
            "/new"=>{
                let (id,reused)=self.make_channel(r,key,sid,&self.profiles().default)?;
                if reused{format!("当前已是新会话，Session ID：{id}")}else{format!("已创建新会话，Session ID：{id}")}
            },
            "/sessions"=>self.list_channels(key,sid)?,
            "/plan"=>"飞书、微信和定时任务会话不支持 Plan 模式。需要方案时可直接要求文字回复，或在桌面端新建普通会话。".into(),
            "/use"=>self.switch_channel(r,key,&args)?,
            "/model"=>self.channel_model(r,key,sid,&args,self.queue.weixin()?.is_some_and(|a|a.id==r.account&&a.peer==r.peer)).await?,
            _=>self.channel_memory(&args)?,
        };
        Ok(Some(reply))
    }
}
