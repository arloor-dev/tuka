mod access;
use access::Caller;
use axum::Extension;
mod branches;
mod catalog;
mod control;
mod devices;
mod feishu;
mod history;
mod images;
mod mcp;
mod media;
mod memories;
mod oauth;
mod output;
mod recovery;
mod remote_access;
pub use remote_access::pairing_ttl;
mod schedules;
mod sessions;
mod stream;
mod terminals;
mod weixin;
mod workspace;
use super::*;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use subtle::ConstantTimeEq;
use tuka_store::queue::{Command, Receipt};

type App = State<Arc<Host>>;
type Reply<T = Json<Value>> = std::result::Result<T, Failure>;
struct Failure(StatusCode, &'static str);
impl Failure {
    fn disabled() -> Self {
        Self(StatusCode::SERVICE_UNAVAILABLE, "disabled")
    }
    fn missing() -> Self {
        Self(StatusCode::NOT_FOUND, "not_found")
    }
}
impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        let status = match e {
            Error::Input | Error::MediaMissing => StatusCode::BAD_REQUEST,
            Error::Denied | Error::Auth => StatusCode::FORBIDDEN,
            Error::Unsupported => StatusCode::UNPROCESSABLE_ENTITY,
            Error::Conflict | Error::Unresolved => StatusCode::CONFLICT,
            Error::RateLimit(_) | Error::Engine(tuka_runtime::KernelError::Overloaded) => {
                StatusCode::TOO_MANY_REQUESTS
            }
            _ => StatusCode::SERVICE_UNAVAILABLE,
        };
        Self(status, code(e))
    }
}
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        // Both native clients display the HTTP message verbatim. Keep the
        // machine-readable code independent of user-facing guidance.
        let message = match self.1 {
            "invalid_argument" | "invalid_request" => "请求内容无效，请检查输入后重试。",
            "invalid_work_command" => "实时引导不接受工作模式命令，请在新消息中发送。",
            "media_missing" => "附件已失效，请重新上传原文件后重试。",
            "configuration_error" => "当前配置不可用，请检查模型连接和工作区设置。",
            "unsupported" => "当前配置不支持这项操作，请检查模型和附件类型。",
            "model_rejected" => "模型服务未接受请求，请检查输入内容和所选模型。",
            "quota_exhausted" => "模型用量已达到上限，请检查账号额度。",
            "timeout" => "请求超时，请先核对会话中的执行结果。",
            "transport" => "连接中断，请重新连接后核对会话。",
            "input_too_large" => "输入过长，请缩短内容后重试。",
            "conflict" | "stale_run" | "stale_input" => "当前状态已变化，请刷新后重试（409）。",
            "needs_review" => "上次运行中断，请先核对执行结果。",
            "session_busy" => "会话正在处理其他操作，请稍后重试。",
            "nothing_to_compact" => "当前对话还没有可压缩的内容。",
            "compacting" => "正在压缩上下文，请稍后重试。",
            "not_running" => "这次运行已经结束。",
            "disabled" => "共享队列已停用。",
            "rate_limited" | "too_many_requests" => "请求过多，请稍后重试。",
            "unavailable" | "shutdown" => "服务暂时不可用，请重新连接后重试。",
            "storage_error" => "无法读写本地数据，请检查磁盘空间和访问权限。",
            "forbidden" => "当前设备无权执行此操作。",
            "unauthorized" => "连接凭据无效或已过期，请重新连接（401）。",
            "not_found" => "目标资源不存在（404）。",
            code => code,
        };
        (self.0, Json(json!({"code":self.1,"message":message}))).into_response()
    }
}
pub fn router(host: Arc<Host>) -> Router {
    routes(host, access::Source::Local)
}
pub(super) fn remote_router(host: Arc<Host>) -> Router {
    routes(host, access::Source::Lan)
}
pub(super) fn paired_router(host: Arc<Host>, pin: Arc<str>) -> Router {
    routes(host, access::Source::Tunnel(pin))
}
fn routes(host: Arc<Host>, remote: access::Source) -> Router {
    let chat = Router::new()
        .route("/capabilities", get(capabilities))
        .route("/control-runs", get(devices::runs))
        .merge(terminals::routes(&host))
        .merge(remote_access::routes())
        .route("/instance/restart", post(remote_access::restart))
        .merge(schedules::routes())
        .nest("/weixin", weixin::routes())
        .nest("/feishu", feishu::routes())
        .nest("/auth/openai", oauth::routes())
        .nest("/mcp", mcp::routes())
        .route("/settings/opencode-go/usage", get(oauth::opencode_usage))
        .route("/models", get(models))
        .route("/model-catalog", get(model_catalog))
        .route(
            "/settings",
            get(settings_view)
                .put(update_settings)
                .layer(DefaultBodyLimit::max(64 << 10)),
        )
        .route("/settings/models", post(configured_models))
        .route("/settings/model-choice", axum::routing::put(model_choice))
        .route(
            "/media",
            post(media::upload).layer(DefaultBodyLimit::max(51 << 20)),
        )
        .route("/media/{id}", get(media::serve))
        .route("/media-ticket", post(media::ticket))
        .route("/image_proxy", get(images::proxy))
        .route("/memories", get(memories::catalog))
        .route("/memories/search", get(memories::search))
        .route(
            "/memories/files/{*path}",
            get(memories::read)
                .put(memories::write)
                .delete(memories::delete)
                .layer(DefaultBodyLimit::max((64 << 10) + 4096)),
        )
        .route("/events", get(stream::global))
        .merge(workspace::routes())
        .route("/sessions", get(catalog::list))
        .route(
            "/sessions/{sid}",
            get(sessions::detail)
                .patch(catalog::rename)
                .delete(history::delete),
        )
        .route(
            "/sessions/{sid}/navigation",
            axum::routing::patch(catalog::navigate),
        )
        .route("/sessions/{sid}/export", get(catalog::export))
        .route("/sessions/{sid}/rollback", post(history::rollback))
        .route(
            "/sessions/{sid}/side-chats",
            get(branches::list)
                .post(branches::create)
                .layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/submissions",
            post(control::submit).layer(DefaultBodyLimit::max(30 << 20)),
        )
        .route("/pending-sessions", get(control::pending))
        .route("/operations/{op}", get(control::operation))
        .route("/operations/{op}/cancel", post(control::cancel_operation))
        .route("/sessions/{sid}/run-state", get(control::snapshot))
        .route("/sessions/{sid}/queue-actions", post(control::action))
        .route("/sessions/{sid}/run-stream", get(stream::live))
        .route("/sessions/{sid}/run_events", get(stream::page))
        .route(
            "/run_sse",
            post(stream::legacy).layer(DefaultBodyLimit::max(30 << 20)),
        )
        .route("/sessions/{sid}/steer", post(control::steer))
        .route("/sessions/{sid}/cancel", post(control::cancel))
        .route("/sessions/{sid}/compact", post(sessions::compact))
        .route("/sessions/{sid}/work", get(sessions::work))
        .route(
            "/sessions/{sid}/artifacts/restore",
            post(sessions::restore).layer(DefaultBodyLimit::max(410000)),
        )
        .route("/sessions/{sid}/recovery", get(recovery::status))
        .route(
            "/sessions/{sid}/review",
            post(recovery::review).layer(DefaultBodyLimit::max(1 << 20)),
        )
        .route("/sessions/{sid}/resume", post(recovery::resume))
        .route("/questions", get(sessions::questions))
        .route(
            "/sessions/{sid}/questions/{request}/answer",
            post(sessions::answer),
        )
        .route("/sessions/{sid}/shell-output", get(output::inline))
        .route("/sessions/{sid}/async-tasks", get(sessions::tasks))
        .route("/sessions/{sid}/async-tasks/{id}/output", get(output::page))
        .route(
            "/sessions/{sid}/async-tasks/{id}/output/raw",
            get(output::raw),
        )
        .route(
            "/sessions/{sid}/async-tasks/{id}/cancel",
            post(sessions::cancel_task),
        )
        .route(
            "/sessions/{sid}/subagent-sessions/{id}",
            get(sessions::child),
        );
    Router::new()
        .nest("/api/chat", chat)
        .route(
            "/api/browser/tasks",
            post(devices::browser).layer(DefaultBodyLimit::max(64 << 10)),
        )
        .route(
            "/api/computer/tasks",
            post(devices::computer).layer(DefaultBodyLimit::max(64 << 10)),
        )
        .route("/healthz", get(|| async { Json(json!({"ok":true})) }))
        .layer(DefaultBodyLimit::max(128 << 10))
        .layer(middleware::from_fn_with_state(
            (host.clone(), remote),
            access::authorize,
        ))
        .with_state(host)
}
async fn capabilities(State(h): App, Extension(c): Extension<Caller>) -> Json<Value> {
    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        s => s,
    };
    let product = h.profiles().settings.is_some();
    let desktop = c.manager && h.local.managed && product;
    Json(
        json!({"app":APP,"instanceId":h.instance,"bootId":h.runs.shared.boot,"platform":platform,"mode":if h.local.managed{"desktop"}else{"headless"},"version":"0.2.0",
        "permissions":{"useTerminal":c.manager&&h.terminals.enabled(),"editSettings":c.manager&&h.profiles().settings.is_some(),"manageMcp":c.local&&c.mcp&&h.profiles().settings.is_some(),"browseDirectories":c.manager&&(product||h.local.managed),"manageRemoteAccess":desktop,"manageOAuth":desktop,"manageWeixin":desktop,"restartEngine":c.manager&&h.restart_enabled()},
        "features":{"sessionRunsV1":h.runs.queue.shared_runs(),"asyncTasksV1":h.local.permissions.delegate || h.local.permissions.command || h.local.permissions.control,"subagentTaskEventsV1":h.local.permissions.delegate || h.local.permissions.control,
        "manualCompaction":true,"artifactRestore":c.local&&h.local.managed && h.local.exports.is_some(),"recoveryV1":true,"reviewToolReceipts":h.local.managed,"askUser":h.local.permissions.interactive,"steer":true,"steerAttachmentsV1":true,
        "remoteTerminal":h.terminals.enabled(),"remoteTerminalV2":true,"mediaThumbnails":true,"imageThumbnailsV2":true,"mediaTickets":true,"instanceManagementV1":true,"directoryBrowser":product||h.local.managed,"sideChatsV1":true,"mcpTools":c.mcp,"projects":product||h.local.managed,"workspaceFiles":true,"git":h.local.git.is_some(),
        "computerAgent":h.local.controllers.supports(tuka_tools::control::Device::Computer),"browserAgent":h.local.controllers.supports(tuka_tools::control::Device::Browser),"memories":h.local.notebook.is_none()||h.live_local().permissions.memory,"memoryWrite":h.live_local().permissions.memory,"schedules":true,"weixin":h.local.managed,"feishu":true}}),
    )
}
async fn settings_view(State(h): App, Extension(c): Extension<Caller>) -> Reply {
    let profiles = h.profiles();
    let s = profiles.settings.as_ref().ok_or(Error::Denied)?;
    let mut view = s.view(&profiles.default);
    if c.local
        && let Ok(devices) = h.remote.list(&s.dir, None)
    {
        view["remoteAccess"]["tunnel"]["devices"] = devices;
    }
    if s.headless {
        view.as_object_mut().unwrap().remove("openAiOAuth");
        view["remoteAccess"]
            .as_object_mut()
            .unwrap()
            .remove("tunnel");
    }
    if !c.manager {
        for k in ["openAiOAuth", "thirdPartyResponses", "environmentOverrides"] {
            view.as_object_mut().unwrap().remove(k);
        }
        view["remoteAccess"]
            .as_object_mut()
            .unwrap()
            .remove("tunnel");
    }
    Ok(Json(json!({"settings":view})))
}
async fn update_settings(
    State(h): App,
    Extension(c): Extension<Caller>,
    headers: header::HeaderMap,
    Json(input): Json<Value>,
) -> Reply {
    let expected = match headers.get(header::IF_MATCH) {
        Some(v) => v.to_str().map_err(|_| Error::Input)?,
        None => "",
    };
    let only_default = input
        .as_object()
        .is_some_and(|m| m.len() == 1 && m.contains_key("defaultModel"));
    if h.headless()
        && (!input["remoteAccess"].is_null() || input["openai"]["authMode"] == "chatgpt_oauth")
    {
        return Err(Error::Denied.into());
    }
    if !c.manager && !only_default {
        return Err(Error::Denied.into());
    }
    let _guard = h.settings_gate.lock().await;
    let view = h
        .edit_settings(
            &input,
            expected,
            c.direct() && !(c.paired && only_default && expected.is_empty()),
        )
        .map_err(|err| match err {
            Error::Conflict => Failure(StatusCode::CONFLICT, "settings_conflict"),
            e => e.into(),
        })?;
    if !input["feishu"].is_null() {
        h.reload_feishu()?;
    }
    if !input["remoteAccess"].is_null() {
        h.start_remote().await?
    }
    let Json(mut result) = settings_view(State(h.clone()), Extension(c)).await?;
    result["restartRequired"] = view["restartRequired"].clone();
    Ok(Json(result))
}
async fn models(State(h): App) -> Json<Value> {
    let local = h.live_local();
    let profiles = h.profiles();
    let main = profiles.entries.get(&profiles.default);
    let mut agents = json!({});
    for (key, route, enabled) in [
        ("coding", &local.coding, true),
        (
            "browser",
            &local.browser,
            h.local
                .controllers
                .supports(tuka_tools::control::Device::Browser),
        ),
        (
            "computer",
            &local.computer,
            h.local
                .controllers
                .supports(tuka_tools::control::Device::Computer),
        ),
    ] {
        if let Some(s) = &profiles.settings {
            let configured = s.roles.get(key).cloned().unwrap_or_else(|| json!({}));
            let has_provider = configured["provider"]
                .as_str()
                .is_some_and(|p| !p.is_empty());
            agents[key] =
                json!({"configured":configured, "fallback":has_provider && route.is_none()});
            if let Some(child) = route {
                agents[key]["effectiveProvider"] = json!(child.provider);
                agents[key]["effectiveModel"] = json!(child.model.route().model);
                agents[key]["effectiveThinkingLevel"] = json!(child.thinking);
            }
            continue;
        }
        if !enabled || main.is_none() {
            continue;
        }
        agents[key] = if let Some(child) = route {
            let model = &child.model.route().model;
            json!({"effectiveModel":model,"effectiveProvider":child.provider,"effectiveThinkingLevel":child.thinking,"fallback":false,
                "configured":{"provider":child.provider,"model":model,"thinkingLevel":child.thinking}})
        } else {
            let main = main.expect("checked above");
            json!({"effectiveModel":main.model.route().model,"effectiveProvider":profiles.default,"effectiveThinkingLevel":main.local.thinking,"fallback":false,"configured":{}})
        };
    }
    Json(
        json!({"defaultModel":profiles.default,"models":profiles.all_models().map(|m|m.info(&profiles)).collect::<Vec<_>>(),"subagentModels":agents}),
    )
}
fn describe_error(error: &mut Value, needs_review: bool) {
    if error["message"]
        .as_str()
        .is_none_or(|s| s.trim().is_empty())
    {
        let code = error["code"].as_str().unwrap_or("internal");
        let fallback = view::run_error(code, needs_review.then_some(Error::Unresolved));
        if let (Some(fields), Value::Object(defaults)) = (error.as_object_mut(), fallback) {
            fields.extend(defaults);
        }
    }
}
impl Host {
    fn state(&self, lane: &Lane, caller: &Caller) -> Result<Value> {
        let active = lane.active.as_ref();
        let can_steer = if let Some(f) = active {
            self.runs
                .slot(&lane.session)?
                .current()?
                .is_some_and(|p| p.steering.active(&f.run))
        } else {
            false
        };
        let mut state = lane.snapshot(
            &caller.run_queue(self)?,
            &self.runs.shared.boot,
            &self.instance,
            can_steer,
        );
        if let Some(error) = state.get_mut("lastRunError") {
            describe_error(error, lane.gate == "needs_review");
        }
        if let Some(fork) = self.runs.queue.inherited(&lane.session)? {
            state["parentSessionId"] = json!(fork.parent_session_id);
        }
        for item in state["queue"].as_array_mut().into_iter().flatten() {
            if item["origin"] != "client" {
                if caller.local
                    && let Some(text) = item["input"]["message"].as_str()
                {
                    item["input"] = json!({"message":text});
                } else {
                    item.as_object_mut().unwrap().remove("input");
                }
            }
        }
        Ok(state)
    }
    fn lookup_lane(&self, sid: &str) -> Reply<Lane> {
        self.runs.queue.lane(sid).map_err(|e| {
            if e == Error::Input {
                Failure::missing()
            } else {
                e.into()
            }
        })
    }
}
#[derive(Deserialize)]
struct CatalogQuery {
    provider: String,
}

async fn model_catalog(State(h): App, Query(q): Query<CatalogQuery>) -> Reply {
    let profiles = h.profiles();
    if let Some(s) = &profiles.settings {
        let name = settings::catalog::runtime(&q.provider);
        let current = profiles.select(name)?;
        let list = s.listed(name, true).await?;
        return Ok(Json(s.picker(name, &current.model.route().model, &list)));
    }
    Ok(Json(profiles.catalog(&q.provider)?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CatalogRequest {
    provider: String,
    #[serde(default)]
    api_key: String,
    #[serde(rename = "preferCache")]
    _prefer_cache: Option<bool>,
    #[serde(default)]
    base_url: String,
    #[serde(default)]
    catalog_url: String,
    #[serde(default)]
    catalog_send_key: bool,
}

async fn configured_models(State(h): App, Json(q): Json<CatalogRequest>) -> Reply {
    let profiles = h.profiles();
    if let Some(s) = &profiles.settings {
        return Ok(Json(s.discover(&json!({"provider":q.provider,"baseUrl":q.base_url,"apiKey":q.api_key,
            "catalogUrl":q.catalog_url,"catalogSendKey":q.catalog_send_key,"preferCache":q._prefer_cache})).await?));
    }
    if !q.api_key.is_empty()
        || !q.base_url.is_empty()
        || !q.catalog_url.is_empty()
        || q.catalog_send_key
    {
        return Err(Error::Denied.into());
    }
    Ok(Json(profiles.catalog(&q.provider)?))
}
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct Preference {
    provider: String,
    model: String,
    thinking_level: String,
    default_provider: String,
}
async fn model_choice(State(h): App, Json(p): Json<Preference>) -> Reply {
    if p.provider.trim().is_empty() {
        return Err(Error::Input.into());
    }
    let previous = h.profiles();
    let name = settings::catalog::runtime(p.provider.trim());
    let selected = previous
        .checked(name, p.model.trim(), p.thinking_level.trim(), true)
        .await?;
    let default = settings::catalog::runtime(p.default_provider.trim());
    if !default.is_empty() {
        previous.select(default)?;
    }
    let _guard = h.settings_gate.lock().await;
    if !Arc::ptr_eq(&previous, &h.profiles()) {
        return Err(Error::Conflict.into());
    }
    Ok(Json(h.save_choice(&previous, selected, default)?))
}
