//! Independent browser and native desktop child agents. The child may use
//! only its bound controller, the current run's crop tool and, when enabled,
//! the same explicitly authorized image sources as the parent.
use crate::main_agent::{AgentRoute, Local};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};
use tuka_runtime::{
    Access, Agent, CancellationToken, Config, Error, Hook, Model, Permissions, Registry, Result,
    Session, Stop, Turn, user_message,
};
use tuka_tools::{
    control::{Controller, Controllers, Device, Selected},
    declaration,
    vision::Vision,
    web::Web,
};

pub(super) struct Devices {
    pub configured: Controllers,
    model: Arc<dyn Model>,
    browser: Option<AgentRoute>,
    computer: Option<AgentRoute>,
    images: bool,
    inspect_image: bool,
    roots: Vec<PathBuf>,
    denied: Vec<PathBuf>,
    web: Arc<Web>,
    network: bool,
    max_calls: u64,
    max_output_tokens: Option<u32>,
}
use tuka_tools::control::BrowserRequest as BrowserTask;
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ComputerTask {
    task: String,
    app: String,
    title: String,
    window_id: Option<u64>,
    background: bool,
}
pub(super) struct Job {
    pub device: Device,
    pub background: bool,
    target: String,
    browser: Option<BrowserTask>,
    input: String,
    fields: Value,
    pub trace: Value,
}
pub(super) struct Response {
    pub body: Value,
    pub reason: &'static str,
    pub images: Vec<Selected>,
}
fn validate_task(task: &str) -> Result<&str> {
    let task = task.trim();
    if task.is_empty() || task.chars().count() > 8000 || task.contains('\0') {
        return Err(Error::Input);
    }
    Ok(task)
}
fn platform() -> Result<&'static str> {
    match std::env::consts::OS {
        "macos" => Ok("darwin"),
        "windows" => Ok("windows"),
        _ => Err(Error::Unsupported),
    }
}
impl Devices {
    pub fn from_local(local: &Local, model: Arc<dyn Model>) -> Self {
        Self {
            configured: local.controllers.clone(),
            model,
            browser: local.browser.clone(),
            computer: local.computer.clone(),
            images: local.images,
            inspect_image: local.managed || local.headless,
            roots: local.sources.roots.clone(),
            denied: local.sources.denied.clone(),
            web: local.web.clone(),
            network: local.permissions.network,
            max_calls: local.child_max_calls,
            max_output_tokens: local.max_output_tokens,
        }
    }
    pub fn task(&self, name: &str, raw: &str) -> Result<Job> {
        let device = Device::named(name).ok_or(Error::Denied)?;
        if !self.configured.supports(device) {
            return Err(Error::Denied);
        }
        let mut target = String::new();
        let mut trace = json!({"invocation_id":"","call_id":""});
        let mut browser = None;
        let (background, input, fields) = match device {
            Device::Browser => {
                let b: BrowserTask = serde_json::from_str(raw).map_err(|_| Error::Input)?;
                let task = validate_task(&b.task)?.to_owned();
                if b.require_live && !b.profile.trim().is_empty() {
                    return Err(Error::Input);
                }
                if let Some(driver) = self.configured.driver(device)
                    && (b.close_after
                        || b.headed == Some(false)
                        || (!matches!(b.browser.as_str(), "" | "auto")
                            && b.browser != driver.browser())
                        || (!b.profile.is_empty() && b.profile != driver.profile()))
                {
                    return Err(Error::Denied);
                }
                let url = b.url.trim();
                trace["task"] = json!(task);
                trace["url"] = json!(url);
                if !self.configured.managed()
                    && !url.is_empty()
                    && !url::Url::parse(url).is_ok_and(|v| {
                        matches!(v.scheme(), "http" | "https")
                            && v.host().is_some()
                            && v.username().is_empty()
                            && v.password().is_none()
                    })
                {
                    return Err(Error::Input);
                }
                let background = b.background;
                browser = Some(b);
                (background, task, json!({}))
            }
            Device::Computer => {
                let c: ComputerTask = serde_json::from_str(raw).map_err(|_| Error::Input)?;
                let os = platform()?;
                let app = c.app.trim();
                let title = c.title.trim();
                target = format!("{app} {title}").trim().to_owned();
                let mut input = format!("当前操作系统平台：{os}。\n");
                if !app.is_empty() {
                    input += &format!("目标应用提示：{app}。\n")
                }
                if !title.is_empty() {
                    input += &format!("目标窗口标题提示：{title}。\n")
                }
                if let Some(id) = c.window_id.filter(|n| *n > 0) {
                    input += &format!("指定窗口 ID：{id}（优先直接传 --window {id}）。\n")
                }
                input += "\n委派任务：\n";
                let task = validate_task(&c.task)?;
                input += task;
                trace["task"] = json!(task);
                let mut fields = json!({"platform":os});
                if !app.is_empty() {
                    fields["target_app"] = json!(app)
                }
                (c.background, input, fields)
            }
        };
        if input.len() > 65536 || input.contains('\0') {
            return Err(Error::Input);
        }
        Ok(Job {
            device,
            target,
            browser,
            background,
            input,
            fields,
            trace,
        })
    }
    pub async fn run(
        &self,
        mut job: Job,
        parent: &tuka_runtime::Scope,
        session: &mut Session,
        hook: Arc<dyn Hook>,
        cancel: CancellationToken,
    ) -> Result<Response> {
        let started = chrono::Utc::now();
        let setup = std::time::Instant::now();
        let override_route = match job.device {
            Device::Browser => self.browser.as_ref(),
            Device::Computer => self.computer.as_ref(),
        };
        let model = override_route.map_or(&self.model, |r| &r.model);
        let images_enabled = override_route.map_or(self.images, |r| r.images);
        let instruction = match job.device {
            Device::Browser => include_str!("../assets/browser-prefix.txt"),
            Device::Computer if platform()? == "darwin" => {
                include_str!("../assets/darwin-prefix.txt")
            }
            Device::Computer => include_str!("../assets/windows-prefix.txt"),
        };
        let mut cfg = Config::new(job.device.agent(), vec![instruction.into()]);
        cfg.max_calls = self.max_calls;
        cfg.max_output_tokens = self.max_output_tokens;
        cfg.foreground = Some(crate::summary_policy(true, 0));
        cfg.continuation_prompt = Some(crate::CONTINUATION_PROMPT);
        let mut tools = Registry::default();
        let driver = match job.device {
            Device::Computer => {
                self.configured
                    .computer(parent, &session.scope().session, job.target, &cancel)
                    .await?
            }
            Device::Browser => {
                let req = job.browser.as_ref().ok_or(Error::Input)?;
                let driver = self
                    .configured
                    .browser(parent, &session.scope().session, req, &cancel)
                    .await?;
                let (mode, headed, group) = driver.browser_details();
                let url = req.url.trim();
                let mut input = format!(
                    "当前浏览器环境：{}（用户档案：{}，模式：{mode}，可视化窗口：{headed}）。\n",
                    driver.browser(),
                    driver.profile()
                );
                if mode == "extension_bridge" && !group.is_empty() {
                    input += &format!(
                        "当前标签页组：{group}（宿主已自动切换或创建该意图对应的标签页组；后续通过 [\"tab\", \"new\"] 打开的新标签页也会自动归入该组）。\n"
                    )
                }
                if !url.is_empty() {
                    input += &format!("起始 URL：{url}（请先打开或确认当前页面已位于该 URL）。\n")
                }
                input += "\n委派任务：\n";
                input += &job.input;
                job.input = input;
                job.fields = json!({"browser":driver.browser(),"profile":driver.profile(),"mode":mode,"closed":false});
                let title = if group.is_empty() {
                    req.tab_group.trim()
                } else {
                    group
                };
                if !title.is_empty() {
                    job.fields["tab_group"] = json!(title)
                }
                driver
            }
        };
        let lease = driver.lease().cloned();
        if lease.is_some() {
            let mut data = job.trace;
            for k in [
                "platform",
                "target_app",
                "browser",
                "mode",
                "tab_group",
                "profile",
            ] {
                if let Some(v) = job.fields.get(k) {
                    data[k] = v.clone()
                }
            }
            data["user_id"] = json!(parent.user);
            data["session_id"] = json!(parent.session);
            data["model"] = json!(model.route().model);
            data["started_at"] = json!(started);
            data["setup_duration_ms"] = json!(setup.elapsed().as_millis() as u64);
            data["max_llm_calls"] = json!(self.max_calls);
            driver.begin_trace(data);
        }
        let controller =
            Controller::open(session.scope(), job.device, driver.clone(), images_enabled)?;
        controller.register(&mut tools)?;
        let vision = if self.inspect_image || images_enabled {
            let vision = Arc::new(
                Vision::new(
                    session.scope().clone(),
                    &self.roots,
                    &self.denied,
                    self.web.clone(),
                )?
                .with_controller(controller.clone()),
            );
            tools.register(
                declaration("inspect_image")?,
                Access::Read,
                false,
                vision.clone(),
            )?;
            Some(vision)
        } else {
            None
        };
        let mut agent = Agent::new(cfg, model.clone(), tools)?.with_hook(hook);
        if let Some(v) = vision {
            agent = agent.with_hook(v)
        }
        agent = agent.with_hook(controller.clone());
        let policy = Permissions {
            control: true,
            network: self.network,
            ..Default::default()
        };
        let mut turn = Turn::new(user_message(job.input), &policy);
        turn.cancel = if let Some(l) = &lease {
            l.running();
            l.token()
        } else {
            cancel
        };
        let report = agent.run(session, turn).await;
        let reason = match report.stop {
            _ if lease.as_ref().is_some_and(|l| l.handed_over()) => "human_takeover",
            Stop::Complete => "completed",
            Stop::Failed(Error::Cancelled) => "cancelled",
            Stop::Failed(Error::Timeout) => "timeout",
            Stop::Failed(Error::Unresolved | Error::Storage) => "interrupted",
            _ if session.unresolved() => "interrupted",
            _ => "error",
        };
        let mut body = job.fields;
        let mut summary = report.answer.trim();
        let mut images = vec![];
        if let Some(line) = summary.lines().last()
            && let Some(raw) = line
                .trim()
                .strip_prefix("<selected_screenshots>")
                .and_then(|s| s.strip_suffix("</selected_screenshots>"))
            && let Ok(names) = serde_json::from_str::<Vec<String>>(raw.trim_end_matches('\\'))
        {
            summary = summary[..summary.len() - line.len()].trim_end();
            images = controller.select(&names).unwrap_or_default();
        }
        let scope = session.scope();
        body["summary"] = json!(summary);
        body["steps"] = json!(report.tool_calls);
        body["model"] = json!(model.route().model);
        if !self.images {
            images.clear()
        }
        body["run_id"] = json!(scope.session);
        body["subagent_session_id"] = json!(scope.session);
        body["subagent_app_name"] = json!(scope.agent);
        if job.device == Device::Browser {
            driver.page_meta(&mut body).await;
        }
        body["usage"] = crate::report::usage(report.usage);
        if reason != "completed" {
            body["partial"] = json!(true);
            body["stop_reason"] = json!(reason)
        }
        let mut cleanup_failed = false;
        if job.device == Device::Browser {
            let cleanup = driver.finish_browser(reason == "completed").await;
            cleanup_failed = cleanup.is_err();
            if reason == "human_takeover" {
                images.clear();
                body["summary"] = json!(if cleanup_failed {
                    "用户在浏览器页面点击了「我要接管」，当前浏览器任务已取消，尚未确认调试连接释放。不要重试，等待用户后续指示。"
                } else {
                    "用户在浏览器页面点击了「我要接管」，已停止当前浏览器操作。不要重试，等待用户后续指示。"
                });
            } else {
                match cleanup {
                    Ok(true) => body["closed"] = json!(true),
                    Err(label) if !summary.is_empty() && reason != "cancelled" => {
                        body["closed"] = json!(false);
                        body["cleanup_error"] =
                            json!(format!("{label}，请勿因此重复已执行的操作。"));
                    }
                    _ => {}
                }
            }
        }
        driver.finish_trace(&mut body, reason, &images);
        if let Some(l) = lease {
            l.finish(if cleanup_failed && reason == "completed" {
                "error"
            } else {
                reason
            })
        }
        Ok(Response {
            body,
            reason,
            images,
        })
    }
}
/// External commands run under their own durable child identity. They have
/// no parent conversation, model history, work queue or background delivery.
pub async fn control_task(
    local: &Local,
    model: Arc<dyn Model>,
    journal: Arc<dyn tuka_runtime::Journal>,
    device: Device,
    input: &Value,
    cancel: CancellationToken,
) -> Result<Value> {
    if !local.permissions.control {
        return Err(Error::Denied);
    }
    let runtime = Devices::from_local(local, model);
    let job = runtime.task(device.parent(), &input.to_string())?;
    let parent = tuka_runtime::Scope {
        app: crate::main_agent::APP.into(),
        agent: crate::main_agent::PRIMARY.into(),
        user: "local".into(),
        session: uuid::Uuid::new_v4().to_string(),
    };
    let scope = tuka_runtime::Scope {
        app: device.agent().into(),
        agent: device.agent().into(),
        user: parent.user.clone(),
        session: uuid::Uuid::new_v4().to_string(),
    };
    let mut session = Session::open(scope, journal)?;
    struct Direct;
    impl Hook for Direct {}
    let response = runtime
        .run(job, &parent, &mut session, Arc::new(Direct), cancel)
        .await?;
    Ok(response.body)
}
