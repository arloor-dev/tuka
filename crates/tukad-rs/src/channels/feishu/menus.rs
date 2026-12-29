use super::*;
use tuka_agent::memory::Memory;
use tuka_channels::feishu::Target;

pub(super) fn plain(s: &str) -> Value {
    json!({"tag":"plain_text","content":s})
}
pub(super) fn md(s: &str) -> Value {
    json!({"tag":"markdown","content":s})
}
pub(super) fn escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('*', "\\*")
        .replace('_', "\\_")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
fn header(title: &str, subtitle: &str, elements: Vec<Value>) -> Value {
    json!({"schema":"2.0",
        "config":{"enable_forward":false,"update_multi":true,"width_mode":"default","summary":{"content":format!("Tuka {title}")}},
        "header":{"title":plain(title),"subtitle":plain(subtitle),"template":"blue"},
        "body":{"elements":elements}})
}
pub(super) fn button(route: &Route, title: &str, style: &str, mut action: Value) -> Value {
    let mut b = json!({"tag":"button","text":plain(title),"type":style,"size":"medium"});
    if action.is_null() {
        b["disabled"] = json!(true)
    } else {
        action["scope_kind"] = json!(if route.chat_type == "p2p" {
            "private"
        } else if route.thread.is_empty() {
            "group"
        } else {
            "topic"
        });
        if !route.thread.is_empty() {
            action["thread_id"] = json!(route.thread)
        }
        b["behaviors"] = json!([{"type":"callback","value":action}]);
    }
    b
}
fn row(content: Value, action: Value) -> Value {
    json!({"tag":"column_set","flex_mode":"none","horizontal_spacing":"small",
        "columns":[{"tag":"column","width":"weighted","weight":4,"vertical_align":"center","elements":[content]},
        {"tag":"column","width":"auto","vertical_align":"center","elements":[action]}]})
}
pub(super) fn buttons(a: Value, b: Value) -> Value {
    json!({"tag":"column_set","flex_mode":"none","horizontal_spacing":"small",
        "columns":[{"tag":"column","width":"weighted","weight":1,"elements":[a]},
                   {"tag":"column","width":"weighted","weight":1,"elements":[b]}]})
}
fn menu(r: &Route) -> Value {
    let mut elements = vec![];
    for (section, cmd, trigger, label, desc) in [
        ("会话管理", "/new", "/new", "新建", "创建并切换到新会话"),
        (
            "",
            "/sessions",
            "/sessions",
            "浏览",
            "浏览最近的飞书、微信和定时任务会话",
        ),
        (
            "",
            "/use <Session ID>",
            "/sessions",
            "选择",
            "打开会话列表并选择要切换的会话",
        ),
        (
            "",
            "/model",
            "/model",
            "选择",
            "选择模型 Provider 并开始新会话",
        ),
        (
            "运行控制",
            "/stop",
            "/stop",
            "停止",
            "停止当前正在生成的回复",
        ),
        (
            "账号绑定（仅私聊）",
            "/bind",
            "/bind",
            "绑定",
            "生成网页账号绑定链接",
        ),
        ("", "/unbind", "/unbind", "解绑", "解除网页账号绑定"),
        ("", "/whoami", "/whoami", "查看", "查看当前绑定状态"),
        (
            "长期记忆（仅绑定账号的私聊）",
            "/memory",
            "/memory",
            "浏览",
            "查看或删除跨网页、App 和飞书共享的长期记忆",
        ),
        ("帮助", "/menu", "/menu", "刷新", "重新显示命令菜单"),
    ] {
        if !section.is_empty() {
            elements.push(md(&format!("**{section}**")))
        }
        let style = match cmd {
            "/stop" | "/unbind" => "danger",
            "/sessions" => "primary_filled",
            _ => "default",
        };
        let mut b = button(
            r,
            label,
            style,
            json!({"action":"menu_command","command":trigger,"display_command":cmd}),
        );
        if cmd == "/new" {
            b["confirm"] =
                json!({"title":plain("新建会话"),"text":plain("确认创建并切换到一个新会话？")})
        }
        if cmd == "/unbind" {
            b["confirm"] =
                json!({"title":plain("解除绑定"),"text":plain("确认解除当前网页账号绑定？")})
        }
        elements.push(row(md(&format!("`{cmd}`\n{desc}")), b));
    }
    header("命令菜单", "Tuka", elements)
}
fn display_time(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| {
            (d + chrono::Duration::hours(8))
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}
impl Host {
    fn model_card(&self, r: &Route, sid: &str) -> Result<Value> {
        let p = self.profiles();
        let mut elements = vec![];
        let cur = if sid.is_empty() {
            p.default.clone()
        } else {
            self.connection_name(sid)?
        };
        let global =
            self.runs.queue.owner() == "local" && r.chat_type == "p2p" && p.settings.is_some();
        let subtitle = if global {
            format!("实例默认：{}。切换将开启新会话并更新实例默认。", p.default)
        } else {
            "切换后将进入对应模型的新会话".into()
        };
        for name in p.entries.keys() {
            let current = &cur == name;
            let label = if current {
                format!("**{}** · 当前", escape(name))
            } else {
                escape(name)
            };
            let b = if current && (!global || p.default == cur) {
                button(r, "当前", "default", Value::Null)
            } else {
                button(
                    r,
                    if current { "设为默认" } else { "切换" },
                    "primary",
                    json!({"action":"model_use","provider":name}),
                )
            };
            elements.push(row(md(&label), b));
        }
        Ok(header("选择模型 Provider", &subtitle, elements))
    }
    fn session_card(&self, r: &Route, sid: &str, action: &Value) -> Result<Value> {
        let verb = field(action, "action");
        let cursor = if matches!(verb, "sessions_next" | "sessions_prev") {
            let at = field(action, "cursor_ms")
                .parse()
                .map_err(|_| Error::Input)?;
            let id = field(action, "cursor_id");
            if id.is_empty() {
                return Err(Error::Input);
            }
            Some((at, id))
        } else {
            None
        };
        let (items, more) = self
            .runs
            .queue
            .channel_page(cursor, verb == "sessions_prev")?;
        let mut rows = vec![];
        for it in &items {
            let current = it.id == sid;
            let prefix = if it.source == "schedule" {
                "【定时任务】"
            } else {
                ""
            };
            let title = if it.title.is_empty() {
                "新对话".into()
            } else {
                escape(&it.title)
            };
            let label = format!(
                "**{prefix}{title}**{}\n<font color='grey'>{} · {}</font>",
                if current { " · 当前" } else { "" },
                display_time(it.at),
                it.id
            );
            let btn = if current {
                button(r, "当前", "default", Value::Null)
            } else {
                button(
                    r,
                    "切换",
                    "primary",
                    json!({"action":"sessions_use","session_id":it.id}),
                )
            };
            if !rows.is_empty() {
                rows.push(json!({"tag":"hr"}))
            }
            rows.push(row(md(&label), btn));
        }
        if rows.is_empty() {
            rows.push(md("暂无可切换的历史会话。发送 /new 创建新会话。"))
        } else {
            let nav = |label: &str,
                       key: &str,
                       enabled: bool,
                       anchor: &tuka_store::queue::channels::ChannelItem| {
                button(
                    r,
                    label,
                    "default",
                    if enabled {
                        json!({"action":key,"cursor_ms":anchor.at.to_string(),"cursor_id":anchor.id})
                    } else {
                        Value::Null
                    },
                )
            };
            rows.push(buttons(
                nav(
                    "上一页",
                    "sessions_prev",
                    verb == "sessions_next" || verb == "sessions_prev" && more,
                    &items[0],
                ),
                nav(
                    "下一页",
                    "sessions_next",
                    verb == "sessions_prev" || more,
                    items.last().unwrap(),
                ),
            ));
        }
        Ok(header("历史会话", "仅展示飞书、微信和定时任务会话", rows))
    }
    fn memory_card(&self, r: &Route, action: &Value) -> Result<Value> {
        let local = self.live_local();
        if !local.permissions.memory
            || self.runs.queue.owner() != "local"
            || r.chat_type != "p2p"
            || self.feishu_client(r).is_err()
        {
            return Err(Error::Denied);
        }
        let book = Memory::new(&self.runs.queue.scope("notes"), self.store.clone())
            .with_directory(local.notebook, true);
        let verb = field(action, "action");
        let mut elements = vec![];
        let path = field(action, "path");
        if verb == "memory_view" {
            let page = book.list()?;
            let entry = page["notes"]
                .as_array()
                .and_then(|notes| notes.iter().find(|n| n["path"] == path))
                .ok_or(Error::Input)?;
            let note = book.read(path, 0, 0)?;
            if entry["revision"] != note["revision"] {
                return Err(Error::Conflict);
            }
            let name = field(entry, "name");
            let raw = field(&note, "content");
            let body = raw
                .split_once("\n---\n")
                .map(|(_, s)| s.trim())
                .unwrap_or(raw);
            let mut display = body.chars().take(5000).collect::<String>();
            if body.len() > display.len() {
                display += "\n\n<font color='grey'>……内容较长，完整内容请在网页或 App 的设置页查看。</font>"
            }
            let mut remove = button(
                r,
                "删除",
                "danger",
                json!({"action":"memory_delete","path":path,"revision":note["revision"],"name":name}),
            );
            remove["confirm"] = json!({"title":plain("删除记忆"),"text":plain(&format!("确认删除「{name}」？已有聊天记录不受影响，从下一轮对话开始不再使用。"))});
            let back = button(
                r,
                "返回列表",
                "default",
                json!({"action":"memory_page","cursor":""}),
            );
            return Ok(header(
                name,
                &format!("{} · {}", category(entry), field(entry, "scope")),
                vec![
                    md(&format!(
                        "<font color='grey'>{}</font>",
                        escape(field(entry, "summary"))
                    )),
                    json!({"tag":"hr"}),
                    md(&display),
                    json!({"tag":"hr"}),
                    buttons(back, remove),
                ],
            ));
        }
        if verb == "memory_delete" {
            let rev = field(action, "revision");
            if rev.is_empty() {
                return Err(Error::Input);
            }
            book.edit(path, rev, None)?;
            elements.push(md(&format!(
                "已删除记忆：{}",
                escape(field(action, "name"))
            )));
        }
        let mut cursor = field(action, "cursor");
        let page = match book.page(cursor, 10) {
            Ok(v) => v,
            Err(Error::Conflict) if !cursor.is_empty() => {
                elements.push(md("记忆列表已变化，已回到第一页。"));
                cursor = "";
                book.page("", 10)?
            }
            Err(e) => return Err(e),
        };
        for note in page["notes"].as_array().into_iter().flatten() {
            let label = format!(
                "**{}**\n<font color='grey'>{} · {}</font>\n{}",
                escape(field(note, "name")),
                category(note),
                escape(field(note, "scope")),
                escape(field(note, "summary"))
            );
            let act = button(
                r,
                "查看",
                "primary",
                json!({"action":"memory_view","path":note["path"]}),
            );
            if !elements.is_empty() {
                elements.push(json!({"tag":"hr"}))
            }
            elements.push(row(md(&label), act))
        }
        if elements.is_empty() {
            elements.push(md("还没有长期记忆。直接对我说「记住……」即可添加。"))
        }
        let next = field(&page, "nextCursor");
        if !next.is_empty() || !cursor.is_empty() {
            let nav = |label: &str, c: &str, enabled: bool| {
                button(
                    r,
                    label,
                    "default",
                    if enabled {
                        json!({"action":"memory_page","cursor":c})
                    } else {
                        Value::Null
                    },
                )
            };
            elements.push(buttons(
                nav("第一页", "", !cursor.is_empty()),
                nav("下一页", next, !next.is_empty()),
            ));
        }
        Ok(header(
            "长期记忆",
            &format!("共 {} 条 · 网页、App 和飞书共享", page["total"]),
            elements,
        ))
    }
    pub(super) async fn feishu_command(
        self: &Arc<Self>,
        client: &Client,
        r: &Route,
        key: &str,
        sid: &str,
        verb: &str,
        args: &[&str],
    ) -> Result<String> {
        let card=match verb{
            "/stop"|"/resume"|"/queue"=>return self.channel_control(sid,r,verb,args).await,
            "/new"=>{
                let (id,again)=self.make_channel(r,key,sid,&self.profiles().default)?;
                return Ok(if again{format!("当前已是新会话，Session ID：{id}")}else{format!("已创建新会话，Session ID：{id}")})
            }
            "/use"=>return self.switch_channel(r,key,args),
            "/plan"=>return Ok("飞书、微信和定时任务会话不支持 Plan 模式。需要方案时可直接要求文字回复，或在桌面端新建普通会话。".into()),
            "/bind"|"/unbind"|"/whoami"=>return self.account_notice(r,verb),
            _ if !args.is_empty()=>return Ok(format!("用法：{verb}")),
            "/model"=>self.model_card(r,sid)?,
            "/sessions"=>self.session_card(r,sid,&Value::Null)?,
            "/memory"=>{
                if !self.live_local().permissions.memory{return Ok("长期记忆功能暂未启用。".into())}
                if r.chat_type!="p2p"{return Ok("长期记忆只在私聊中可用，请私聊机器人发送 /memory。".into())}
                if self.runs.queue.owner()!="local"{return Ok("长期记忆属于网页账号，请先私聊发送 /bind 绑定账号后再使用 /memory。".into())}
                self.memory_card(r,&Value::Null)?
            },
            "/menu"=>menu(r),
            _=>return Err(Error::Input)
        };
        self.feishu_client(r)?;
        if client
            .send(
                &Target::Reply(r.source_id.clone()),
                "interactive",
                card.clone(),
            )
            .await
            .is_err()
        {
            let mut texts = vec![];
            fallback(&card["body"]["elements"], &mut texts);
            return Ok(texts.join("\n"));
        }
        Ok(String::new())
    }
    pub(super) async fn card_action(
        self: &Arc<Self>,
        client: &Client,
        head: &Value,
        v: &Value,
    ) -> Result<Option<Value>> {
        let action = &v["action"]["value"];
        let token = field(v, "token");
        let (chat_type, thread) = match field(action, "scope_kind") {
            "private" => ("p2p", ""),
            "group" => ("group", ""),
            "topic" if !field(action, "thread_id").is_empty() => {
                ("group", field(action, "thread_id"))
            }
            _ => return Ok(None),
        };
        let mut route = Route {
            platform: Platform::Feishu,
            account: client.config().app.clone(),
            peer: field(&v["operator"], "open_id").into(),
            chat: field(&v["context"], "open_chat_id").into(),
            chat_type: chat_type.into(),
            thread: thread.into(),
            source_id: field(&v["context"], "open_message_id").into(),
            workspace_file: String::new(),
            file_digest: String::new(),
        };
        if route.peer.is_empty() || route.chat.is_empty() || route.source_id.is_empty() {
            return Ok(None);
        }
        let (user, key) = match self.feishu_scope(&route) {
            Ok(pair) => pair,
            Err(Error::Denied) => return Ok(None),
            Err(e) => return Err(e),
        };
        let h = self.owner_host(&user)?;
        let id = std::mem::take(&mut route.source_id);
        let event = field(head, "event_id");
        route.source_id = if event.is_empty() {
            format!("card:{:x}", Sha256::digest(v.to_string()))
        } else {
            format!("card:{event}")
        };
        if field(action, "action") == "ask_user" {
            // claim_channel_answer reserves the event itself. Do not consume
            // it here or redirect an old card to the current /use selection.
            return h.question_action(&route, &id, &v["action"]).await.map(Some);
        }
        if !h.runs.queue.take_channel_command(&route)? {
            return Ok(None);
        }
        route.source_id = id;
        let r = &route;
        let sid = h.channel_current(r, &key)?;
        let mut notice = String::new();
        let next = match field(action, "action") {
            "menu_command" => {
                let verb = field(action, "command");
                if !matches!(
                    verb,
                    "/new"
                        | "/sessions"
                        | "/model"
                        | "/stop"
                        | "/bind"
                        | "/unbind"
                        | "/whoami"
                        | "/memory"
                        | "/menu"
                ) {
                    return Ok(None);
                }
                notice = h.feishu_command(client, r, &key, &sid, verb, &[]).await?;
                None
            }
            "sessions_use" => {
                notice = h.switch_channel(r, &key, &[field(action, "session_id")])?;
                None
            }
            "sessions_next" | "sessions_prev" => Some(h.session_card(r, &sid, action)?),
            "model_use" => {
                let chosen = field(action, "provider");
                if h.profiles().entries.contains_key(chosen) {
                    let result = h
                        .channel_model(
                            r,
                            &key,
                            &sid,
                            &[chosen],
                            user == "local" && r.chat_type == "p2p",
                        )
                        .await?;
                    if result.contains("失败") {
                        notice = result;
                    }
                    Some(h.model_card(r, &h.channel_current(r, &key)?)?)
                } else {
                    notice = "该模型 Provider 不可用，请重新发送 /model 刷新菜单。".into();
                    None
                }
            }
            "memory_page" | "memory_view" | "memory_delete" => match h.memory_card(r, action) {
                Ok(card) => Some(card),
                Err(Error::Conflict) => {
                    notice = "这条记忆已被修改，请重新发送 /memory 查看最新内容。".into();
                    None
                }
                Err(_) => {
                    notice = "这条记忆不存在或已被删除，请重新发送 /memory。".into();
                    None
                }
            },
            _ => None,
        };
        if let Some(card) = next {
            h.feishu_client(r)?;
            client
                .replace(&r.source_id, token, card)
                .await
                .map_err(|_| Error::Transport)?;
        }
        if !notice.is_empty() {
            client
                .notice(&r.source_id, &notice)
                .await
                .map_err(|_| Error::Transport)?;
        }
        Ok(None)
    }
}
fn category(n: &Value) -> &str {
    match field(n, "category") {
        "preference" => "偏好",
        "feedback" => "反馈",
        "fact" => "事实",
        "project" => "项目",
        other => other,
    }
}
fn fallback(v: &Value, lines: &mut Vec<String>) {
    match v {
        Value::Array(items) => {
            for item in items {
                fallback(item, lines)
            }
        }
        Value::Object(_) => {
            if v["tag"] == "markdown" {
                lines.push(field(v, "content").into())
            }
            for key in ["columns", "elements"] {
                fallback(&v[key], lines)
            }
        }
        _ => (),
    }
}
