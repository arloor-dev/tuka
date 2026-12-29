//! Single projection for reconnect, live SSE, session history and children.
//! Do not serialize raw provider items, snapshots, or uncommitted results.
mod citations;
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, SecondsFormat};
use serde_json::{Value, json};
use tuka_agent::main_agent::PRIMARY;
use tuka_runtime::{
    Change, Entry, Outcome, Preview, Recovery, Session, Usage,
    message::{Content, Media, MessageId},
};
use tuka_tools::questions::questions;

pub fn stamp(ms: u64) -> String {
    DateTime::from_timestamp_millis(ms as i64)
        .unwrap_or_default()
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}
pub fn usage(u: Usage) -> Value {
    let mut out = json!({});
    for (name, n) in [
        ("inputTokens", u.input),
        ("outputTokens", u.output),
        (
            "totalTokens",
            u.total.or_else(|| Some(u.input?.saturating_add(u.output?))),
        ),
        ("thinkingTokens", u.reasoning),
        ("cachedTokens", u.cache_read),
        ("cacheWriteTokens", u.cache_write),
    ] {
        if let Some(n) = n {
            out[name] = json!(n)
        }
    }
    out
}
fn media(m: &Media) -> Option<Value> {
    let kind = if m.mime.starts_with("image/") {
        "image"
    } else {
        "file"
    };
    let mut v = json!({"type":kind,"name":m.name,"mimeType":m.mime});
    if let Some(id) = m.uri.strip_prefix("tuka-media://") {
        v["url"] = json!(format!("/api/chat/media/{id}"))
    } else if kind == "image" && !m.bytes.is_empty() {
        v["data"] = json!(STANDARD.encode(&m.bytes));
        if let Some((_, width, height)) = tuka_tools::attachments::image_header(&m.bytes) {
            v["width"] = json!(width);
            v["height"] = json!(height);
        }
    } else {
        return None;
    }
    Some(v)
}
pub fn response_id(run: &str, revision: u64) -> String {
    format!("{run}:{revision}")
}
pub fn compaction_id(trigger: &str, run: &str, revision: u64) -> String {
    format!("compaction:{trigger}:{run}:{revision}")
}
pub fn event(entry: &Entry) -> Option<Value> {
    let mut parts = vec![];
    let message = entry.message()?;
    let mut v = json!({"id":entry.id,"invocationId":entry.run,"timestamp":stamp(entry.time_ms),"author":entry.scope.agent});
    match &entry.change {
        Change::Saved(s) => {
            if !s.visible {
                return None;
            }
            v["author"] = json!(s.author);
            if s.input {
                v["mode"] = json!(if s.plan { "plan" } else { "auto" })
            }
            if !s.response_id.is_empty() {
                v["responseId"] = json!(s.response_id)
            }
            let used = usage(s.usage);
            if used != json!({}) {
                v["usage"] = used.clone()
            }
            if let Some(c) = &s.checkpoint {
                let text = message
                    .blocks
                    .iter()
                    .filter_map(|b| match &b.content {
                        Content::Text(t) => Some(t.as_str()),
                        _ => None,
                    })
                    .collect::<String>();
                v["author"] = json!("system");
                v["parts"] = json!([{"type":"compaction","callId":entry.id,"status":"completed","text":text,"result":{"trigger":c.trigger,"eventCount":c.count,"budgetBefore":c.before,"budgetAfter":c.after,"usage":used}}]);
                return Some(v);
            }
        }
        Change::User { origin, .. } => {
            v["author"] = json!("user");
            v["mode"] = json!(if origin.plan { "plan" } else { "auto" });
        }
        Change::Model { usage: u, .. } => {
            v["responseId"] = json!(response_id(&entry.run.0, entry.revision));
            let usage = usage(*u);
            if usage != json!({}) {
                v["usage"] = usage;
            }
        }
        Change::Summary {
            usage: u,
            through,
            event_count,
            budget_before,
            budget_after,
            idle,
            live_head,
            ..
        } => {
            let text = message
                .blocks
                .iter()
                .filter_map(|b| match &b.content {
                    Content::Text(t) => Some(t.as_str()),
                    _ => None,
                })
                .collect::<String>();
            v["author"] = json!("system");
            let count = if *event_count == 0 {
                *through
            } else {
                *event_count
            };
            let trigger = if idle.is_some() {
                "idle"
            } else if live_head.is_some() {
                "threshold"
            } else {
                "manual"
            };
            let id = compaction_id(trigger, &entry.run.0, entry.revision);
            v["responseId"] = json!(id);
            v["parts"] = json!([{"type":"compaction","callId":id,"status":"completed","text":text,"result":{"trigger":trigger,"eventCount":count,"usage":usage(*u)}}]);
            let result = &mut v["parts"][0]["result"];
            if let Some(n) = idle.map(|v| v.budget_before).or(*budget_before) {
                result["budgetBefore"] = json!(n);
            }
            if let Some(n) = idle.map(|v| v.budget_after).or(*budget_after) {
                result["budgetAfter"] = json!(n);
            }
            return Some(v);
        }
        _ => (),
    }
    let mut citations = citations::Renderer::new(message);
    for (index, b) in message.blocks.iter().enumerate() {
        match &b.content{
            Content::Text(t) if index==0 && v["mode"]=="plan" && t=="/plan\n"=>(),
            Content::Text(t) if !t.is_empty()=>parts.push(json!({"type":"text","text":citations.render(t,&b.citations)})),
            Content::Reasoning(t) if !t.is_empty()=>parts.push(json!({"type":"thinking","text":t})),
            Content::Call(c)=>parts.push(json!({"type":"tool_call","name":c.name,"callId":c.id,"args":tuka_tools::mcp::display_args(&c.name,&c.arguments)})),
            Content::Result(o)=>{
                if matches!(&entry.change,Change::Results{outcomes,..} if outcomes.get(index)==Some(&Outcome::Question)){continue}
                let result=serde_json::from_str::<Value>(&o.body).unwrap_or_else(|_|json!({"error":"unreadable result"}));
                if matches!(entry.change,Change::Saved(_))&&o.name=="ask_user"&&result["status"]=="waiting_for_user"{continue}
                parts.push(json!({"type":"tool_result","name":o.name,"callId":o.id,"result":result}));
                parts.extend(o.media.iter().filter_map(media));
            }
            Content::Hosted{id,name,status}=>parts.push(json!({"type":"hosted_tool_status","name":name,"callId":id,"status":status})),
            Content::Media(m)=>parts.extend(media(m)),
            _=>()
        }
    }
    if parts.is_empty() && v.get("usage").is_none() {
        return None;
    }
    v["parts"] = Value::Array(parts);
    Some(v)
}
/// Restore the richer UI result without ever changing the journal or the
/// parent model's projection. A denied call has no matching worker.
pub fn project_tools(
    event: &mut Value,
    anchor: &str,
    work: &tuka_agent::work::Work,
    tasks: &tuka_agent::tasks::TaskBook,
    saved: bool,
) {
    let Some(run) = event["invocationId"].as_str().map(str::to_owned) else {
        return;
    };
    let id = event["id"].as_str().unwrap_or_default().to_owned();
    let Some(parts) = event["parts"].as_array_mut() else {
        return;
    };
    for part in parts {
        if part["type"] == "tool_result" && part["name"] == "write_artifact" {
            if saved {
                let call = part["callId"].as_str().unwrap_or_default().to_owned();
                work.project_saved(&id, &call, &mut part["result"]);
            } else {
                work.project(&mut part["result"]);
            }
        }
        if part["type"] == "tool_result"
            && part["name"]
                .as_str()
                .and_then(tuka_agent::tasks::child_name)
                .is_some()
            && let Some(id) = part["callId"].as_str()
            && let Ok(Some(result)) = tasks.client_result(&run, anchor, id)
        {
            part["result"] = result;
        }
    }
}
pub fn preview(run: &str, revision: u64, id: &MessageId, p: &Preview) -> Option<Value> {
    let parts = match p {
        Preview::Text(text) => json!([{"type":"text","text":text}]),
        Preview::Reasoning(text) => json!([{"type":"thinking","text":text}]),
        Preview::Reset => json!([]),
        // Partial JSON is not executable evidence. The durable call is the
        // first authoritative tool event, with its final call id.
        Preview::Tool { .. } => return None,
    };
    Some(
        json!({"id":id,"responseId":response_id(run,revision),"author":PRIMARY,
        "invocationId":run,"partial":true,"reset":matches!(p,Preview::Reset),"timestamp":stamp(tuka_store::queue::now_ms()),"parts":parts}),
    )
}
pub fn early_question(
    scope: &tuka_runtime::Scope,
    q: &tuka_store::queue::EarlyQuestion,
) -> Option<Value> {
    if q.answer.is_some() {
        return None;
    }
    Some(json!({"sessionId":scope.session,"userId":scope.user,
        "requestId":q.request,"invocationId":q.run,"callId":q.call.id,
        "questions":questions(&q.call).ok()?,"createdAt":stamp(q.created)}))
}
pub fn pending_question(session: &Session, lane: &tuka_store::queue::Lane) -> Option<Value> {
    let request = lane.pending_question()?;
    match &lane.early {
        Some(q) => early_question(session.scope(), q),
        None => question(session).filter(|v| v["requestId"] == request),
    }
}
pub fn question(session: &Session) -> Option<Value> {
    let Recovery::Waiting(p) = session.recovery().ok()? else {
        return None;
    };
    let call = p.calls.first()?;
    let items = questions(call).ok()?;
    Some(
        json!({"sessionId":session.scope().session,"userId":session.scope().user,
      "requestId":p.cursor.target,"invocationId":p.cursor.run,"callId":call.id,
      "questions":items,"createdAt":stamp(session.last()?.time_ms)}),
    )
}
pub fn summary(session: &Session, model: &str, roots: &[std::path::PathBuf]) -> Value {
    let user_text = session
        .entries()
        .iter()
        .filter(|e| e.is_input())
        .filter_map(|e| e.message())
        .flat_map(|m| &m.blocks)
        .filter_map(|b| match &b.content {
            Content::Text(t) if t != "/plan\n" => Some(t.as_str()),
            _ => None,
        })
        .next();
    let title = user_text
        .and_then(|s| s.lines().next())
        .unwrap_or("新会话")
        .chars()
        .take(80)
        .collect::<String>();
    json!({"id":session.scope().session,"title":title,"model":model,"workspaceRoots":roots,
         "updatedAt":stamp(session.last().map_or(0,|e|e.time_ms)),"eventCount":session.entries().len()})
}
/// A single tape can have subscribers from different instances. Scrub
/// local-only paths on the copy being sent, never on the stored event.
pub(crate) fn hide_work_paths(event: &mut Value) {
    for part in event
        .get_mut("parts")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if matches!(
            part["name"].as_str(),
            Some("read_artifact" | "write_artifact")
        ) {
            if let Some(args) = part.get_mut("args").and_then(Value::as_object_mut) {
                args.remove("source_path");
                args.remove("path");
            }
            if let Some(result) = part.get_mut("result").and_then(Value::as_object_mut) {
                result.remove("file_path");
            }
        }
    }
}
/// Only stable, client-facing text belongs on SSE and in session detail.
/// Provider bodies and subprocess diagnostics can contain credentials.
pub fn run_error(code: &str, cause: Option<tuka_runtime::Error>) -> Value {
    use tuka_runtime::{Error, KernelError};
    let (message, retryable) = match (code, cause) {
        ("budget_exceeded", Some(Error::Engine(KernelError::Budget))) => (
            "本轮已达到配置的模型调用上限，请继续发送消息以接着执行。",
            false,
        ),
        ("budget_exceeded" | "context_exceeded", _) => {
            ("本次请求超出模型资源预算，请缩小问题范围后重试。", false)
        }
        ("unavailable", _) => ("模型上游服务暂时不可用或连接中断，请稍后重试。", true),
        ("delivery_unknown", _) => ("原渠道投递未确认，请先核对历史记录，避免重复发送。", false),
        ("lease_expired", _) => ("设备授权已过期，请重新连接后接管这条消息。", false),
        ("media_missing", _) => ("附件已失效，请重新上传原文件后重试。", false),
        ("forbidden", _) => ("当前设备无权执行此操作。", false),
        ("rate_limited", Some(Error::Quota)) => ("模型用量已达到上限，请检查账号额度。", false),
        ("rate_limited", _) => ("模型上游请求过多，请稍后重试。", true),
        ("timeout", _) => ("模型响应超时，请稍后重试。", true),
        ("auth_required" | "authentication_failed", _) => {
            ("模型服务鉴权失败，请联系管理员检查上游凭据。", false)
        }
        ("permission_denied", _) => ("模型服务拒绝了当前请求，请联系管理员检查上游权限。", false),
        ("invalid_argument", _) => ("模型服务未接受当前请求，请调整内容后重试。", false),
        ("no_compaction_savings", _) => ("摘要未减少上下文用量，已保留原始对话。", false),
        ("output_limit", _) => ("回答达到模型输出上限，请缩小问题范围后重试。", false),
        ("provider_protocol_error", Some(Error::Repetition)) => (
            "模型输出陷入重复循环，已自动中止，请重试或换个表述继续。",
            true,
        ),
        ("provider_protocol_error", Some(Error::Truncated)) => {
            ("模型上游响应流意外中断，请稍后重试。", true)
        }
        ("provider_protocol_error", _) => ("模型上游返回了无法识别的响应。", false),
        ("unsupported_capability", _) => ("当前模型不支持这项请求能力。", false),
        ("model_switch_context_exceeded", _) => ("无法切换模型，请切回刚才的模型。", false),
        ("cancelled", _) => ("请求已取消。", false),
        ("internal", Some(Error::Config)) => {
            ("当前配置不可用，请检查模型连接和工作区设置。", false)
        }
        ("internal", Some(Error::Storage)) => {
            ("无法读写本地数据，请检查磁盘空间和访问权限。", false)
        }
        ("needs_review", _) | ("interrupted", Some(Error::Unresolved)) => (
            "工具执行结果未确认，后续消息已暂停。请先核对已执行的操作，再选择回滚本轮或新建会话。回滚不会撤销工具操作。",
            false,
        ),
        ("interrupted", _) => ("运行中断，请先核对工具执行结果。", false),
        _ => ("Agent 运行失败", false),
    };
    let mut error = json!({"code":code,"message":message});
    if retryable {
        error["retryable"] = json!(true);
    }
    error
}
pub fn switch_error(
    previous: &str,
    level: &str,
    target: &str,
    estimate: Option<(u64, u64)>,
) -> Value {
    let mut error = json!({"code":tuka_runtime::Error::ModelSwitch(estimate).run_code(),
        "previousModel":previous,"targetModel":target});
    if !level.is_empty() {
        error["previousThinkingLevel"] = json!(level)
    }
    if let Some((tokens, limit)) = estimate {
        error["estimatedInputTokens"] = json!(tokens);
        error["maxInputTokens"] = json!(limit);
        error["message"] = json!(format!(
            "切换到 {target} 后，首个请求预计需要 {tokens} 个输入 token，超过该模型可用的 {limit} 个。请切回刚才的模型 {previous}。"
        ));
    } else {
        error["message"] = json!(format!(
            "当前对话包含图片，{target} 不支持图片输入。请切回 {previous} 或选择支持图片的模型。"
        ));
    }
    error
}
