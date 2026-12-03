use crate::api::client::ApiClient;
use crate::api::types::*;
use crate::sidecar::SidecarManager;
use crate::state::session_vm::SessionViewModel;
use crate::ui::chat_view::{ChatTimelineCallbacks, render_chat_timeline};
use crate::ui::settings_view::*;
use gpui::{
    AppContext as _, Context, ElementId, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::{
    ActiveTheme, Disableable as _, Sizable as _, StyledExt, Theme, ThemeMode, WindowExt as _,
    h_flex, v_flex,
};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActivePage {
    Chat,
    Settings,
    Projects,
}

#[derive(Debug, Clone)]
struct PendingAttachment {
    media: MediaObject,
    is_image: bool,
}

#[derive(Clone)]
enum DeleteTarget {
    Session(String),
    Skill(String),
    Schedule(i64),
    Memory(String),
}

pub struct TukaApp {
    rt: tokio::runtime::Handle,
    sidecar: SidecarManager,
    api: ApiClient,

    active_page: ActivePage,
    settings_tab: SettingsTab,
    is_dark: bool,

    // Catalog & Chat state
    models: Vec<String>,
    models_loading: bool,
    models_error: Option<String>,
    default_model: String,
    selected_model: String,
    sessions: Vec<SessionListItem>,
    running_sessions: HashSet<String>,
    starred_only: bool,
    catalog_request: u64,
    view_epoch: u64,
    session_loading: bool,
    settings_saving: bool,
    current_vm: SessionViewModel,
    expanded_thinking: HashSet<String>,
    expanded_tools: HashSet<String>,
    expanded_skills: HashSet<String>,
    pending_attachments: Vec<PendingAttachment>,
    composer_session: String,
    drafts: HashMap<String, (String, Vec<PendingAttachment>)>,
    reset_composer: bool,

    projects: Vec<Project>,
    selected_project: String,
    workspace_context: WorkspaceContext,
    context_request: u64,
    project_edit_id: String,
    project_roots: Vec<String>,
    project_name: Entity<InputState>,
    project_saving: bool,

    // Management data
    settings: PublicSettings,
    feishu_status: FeishuRuntimeStatus,
    feishu_bind: FeishuBindStatus,
    skills: Vec<SkillMetadataView>,
    schedules: Vec<ScheduleView>,
    schedule_draft_kind: String,
    memories: Vec<MemoryEntryView>,
    selected_memory_path: String,
    allow_unbound_dm_draft: bool,

    // Inputs
    search_input: Entity<InputState>,
    composer_input: Entity<TextareaState>,
    settings_inputs: SettingsInputs,

    // Feedback banner
    banner_message: Option<(String, bool)>,
    _subscriptions: Vec<Subscription>,
}

impl TukaApp {
    pub fn new(
        rt: tokio::runtime::Handle,
        sidecar: SidecarManager,
        api: ApiClient,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("搜索开发任务..."));
        let composer_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 6)
                .submit_on_enter(true)
                .placeholder("描述要实现、修复或验证的任务…")
        });
        let settings_inputs = SettingsInputs::new(window, cx);
        let project_name = cx.new(|cx| InputState::new(window, cx).placeholder("项目名称"));

        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(
            &search_input,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change | InputEvent::PressEnter { .. }) {
                    this.refresh_sessions(cx);
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &composer_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                cx.notify();
                if let InputEvent::PressEnter { shift, .. } = event {
                    if !shift {
                        this.send_current_message(window, cx);
                    }
                }
            },
        ));

        let mut app = Self {
            rt,
            sidecar,
            api,
            active_page: ActivePage::Chat,
            settings_tab: SettingsTab::Models,
            is_dark: false,
            models: Vec::new(),
            models_loading: true,
            models_error: None,
            default_model: String::new(),
            selected_model: String::new(),
            sessions: Vec::new(),
            running_sessions: HashSet::new(),
            starred_only: false,
            catalog_request: 0,
            view_epoch: 0,
            session_loading: false,
            settings_saving: false,
            current_vm: SessionViewModel::default(),
            expanded_thinking: HashSet::new(),
            expanded_tools: HashSet::new(),
            expanded_skills: HashSet::new(),
            pending_attachments: Vec::new(),
            composer_session: String::new(),
            drafts: HashMap::new(),
            reset_composer: false,
            projects: Vec::new(),
            selected_project: String::new(),
            workspace_context: WorkspaceContext::default(),
            context_request: 0,
            project_edit_id: String::new(),
            project_roots: Vec::new(),
            project_name,
            project_saving: false,
            settings: PublicSettings::default(),
            feishu_status: FeishuRuntimeStatus::default(),
            feishu_bind: FeishuBindStatus::default(),
            skills: Vec::new(),
            schedules: Vec::new(),
            schedule_draft_kind: "daily".into(),
            memories: Vec::new(),
            selected_memory_path: String::new(),
            allow_unbound_dm_draft: false,
            search_input,
            composer_input,
            settings_inputs,
            banner_message: None,
            _subscriptions: subs,
        };

        app.bootstrap_data(window, cx);
        app.start_global_event_listener(cx);
        app
    }

    fn set_banner(&mut self, msg: impl Into<String>, is_error: bool, cx: &mut Context<Self>) {
        self.banner_message = Some((msg.into(), is_error));
        cx.notify();
    }

    fn bootstrap_data(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_projects(cx);
        self.refresh_workspace(cx);
        self.refresh_models(cx);
        self.refresh_sessions(cx);
        self.refresh_settings_and_feishu(window, cx);
    }

    fn refresh_models(&mut self, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        self.models_loading = true;
        self.models_error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = rt.spawn(async move { api.list_models().await }).await;
            let _ = this.update(cx, |this, cx| {
                this.models_loading = false;
                match result {
                    Ok(Ok(resp)) => {
                        this.models = resp.models.into_iter().map(|model| model.name).collect();
                        this.default_model = if this.models.contains(&resp.default_model) {
                            resp.default_model
                        } else {
                            this.models.first().cloned().unwrap_or_default()
                        };
                        if this.selected_model.is_empty()
                            || !this.models.contains(&this.selected_model)
                        {
                            this.selected_model = this.default_model.clone();
                        }
                    }
                    Ok(Err(err)) => {
                        this.models_error = Some(err.to_string());
                        this.set_banner(format!("模型列表加载失败：{err}"), true, cx);
                    }
                    Err(err) => {
                        this.models_error = Some(err.to_string());
                        this.set_banner(format!("模型列表加载失败：{err}"), true, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh_sessions(&mut self, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        self.catalog_request += 1;
        let request = self.catalog_request;
        let query = self.search_input.read(cx).value().to_string();
        let starred = self.starred_only;
        let project = self.selected_project.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn(async move { api.list_sessions(&query, starred, &project).await })
                .await;
            if let Ok(Ok(list)) = res {
                let _ = this.update(cx, |this, cx| {
                    if this.catalog_request != request {
                        return;
                    }
                    this.sessions = list;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn refresh_settings_and_feishu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = rt
                .spawn(async move {
                    let s = api.get_settings().await?;
                    let f_stat = api.get_feishu_status().await.unwrap_or_default();
                    let f_bind = api.get_feishu_bind().await.unwrap_or_default();
                    Ok::<_, anyhow::Error>((s, f_stat, f_bind))
                })
                .await;
            if let Ok(Ok((settings, f_stat, f_bind))) = res {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.settings_inputs.hydrate_from(&settings, window, cx);
                    this.allow_unbound_dm_draft = settings.feishu.allow_unbound_dm;
                    this.settings = settings;
                    this.feishu_status = f_stat;
                    this.feishu_bind = f_bind;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn refresh_management_tabs(&mut self, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn(async move {
                    let skills = api.list_skills().await.unwrap_or_default();
                    let schedules = api.list_schedules().await.unwrap_or_default();
                    let memories = api.list_memories().await.unwrap_or_default();
                    let f_bind = api.get_feishu_bind().await.unwrap_or_default();
                    let f_stat = api.get_feishu_status().await.unwrap_or_default();
                    (skills, schedules, memories, f_bind, f_stat)
                })
                .await;
            if let Ok((skills, schedules, memories, f_bind, f_stat)) = res {
                let _ = this.update(cx, |this, cx| {
                    this.skills = skills;
                    this.schedules = schedules;
                    this.memories = memories;
                    this.feishu_bind = f_bind;
                    this.feishu_status = f_stat;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn start_global_event_listener(&mut self, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        let (tx, rx) = async_channel::bounded::<GlobalEvent>(64);

        rt.spawn(async move {
            loop {
                let _ = api.subscribe_global_events(tx.clone()).await;
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });

        cx.spawn(async move |this, cx| {
            while let Ok(evt) = rx.recv().await {
                let _ = this.update(cx, |this, cx| {
                    match evt.event_type.as_str() {
                        "feishu_status" => {
                            let state = evt.payload.get("state").and_then(|v| v.as_str()).unwrap_or("").to_string();
                            let err = evt.payload.get("error").and_then(|v| v.as_str()).unwrap_or("").to_string();
                            this.feishu_status = FeishuRuntimeStatus { state, error: err };
                        }
                        "feishu_bind_request" => {
                            let code = evt.payload.get("code").and_then(|v| v.as_str()).unwrap_or("");
                            this.set_banner(
                                format!("收到飞书配对请求，配对码：{code}（请前往「设置 → 飞书长连接」确认）"),
                                false,
                                cx,
                            );
                            this.refresh_management_tabs(cx);
                        }
                        "run_started" => {
                            if let Some(sid) = evt.payload.get("sessionId").and_then(|v| v.as_str()) {
                                this.running_sessions.insert(sid.to_string());
                                if this.current_vm.session_id == sid && !this.current_vm.running && !this.session_loading {
                                    this.attach_running_session_stream(sid.to_string(), cx);
                                }
                            }
                            this.refresh_sessions(cx);
                        }
                        "run_finished" | "session_updated" => {
                            if let Some(sid) = evt.payload.get("sessionId").and_then(|v| v.as_str()) {
                                this.running_sessions.remove(sid);
                                if this.current_vm.session_id == sid && !this.current_vm.running && !this.session_loading {
                                    let page = this.active_page;
                                    this.load_session(sid.to_string(), cx);
                                    this.active_page = page;
                                }
                            }
                            this.refresh_sessions(cx);
                        }
                        "schedule_finished" => {
                            let name = evt.payload.get("name").and_then(|v| v.as_str()).unwrap_or("定时任务");
                            let status = evt.payload.get("status").and_then(|v| v.as_str()).unwrap_or("");
                            this.set_banner(format!("定时任务「{name}」已结束（{status}）"), status == "error", cx);
                            this.refresh_sessions(cx);
                            this.refresh_management_tabs(cx);
                        }
                        _ => {}
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn start_new_chat(&mut self, cx: &mut Context<Self>) {
        self.view_epoch += 1;
        self.session_loading = false;
        self.expanded_thinking.clear();
        self.expanded_tools.clear();
        self.active_page = ActivePage::Chat;
        self.current_vm = SessionViewModel::default();
        self.selected_model = self.default_model.clone();
        if self.composer_session.is_empty() {
            self.reset_composer = true;
        }
        self.banner_message = None;
        self.refresh_workspace(cx);
        cx.notify();
    }

    fn load_session(&mut self, session_id: String, cx: &mut Context<Self>) {
        self.active_page = ActivePage::Chat;
        self.view_epoch += 1;
        let epoch = self.view_epoch;
        self.session_loading = true;
        cx.notify();
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn(async move { api.get_session(&session_id).await })
                .await;
            match res {
                Ok(Ok(detail)) => {
                    let sid = detail.session.id.clone();
                    let is_running = detail.running;
                    let _ = this.update(cx, |this, cx| {
                        if this.view_epoch != epoch {
                            return;
                        }
                        this.session_loading = false;
                        this.selected_model = detail.session.model.clone();
                        this.selected_project = detail.session.project_id.clone();
                        this.current_vm = SessionViewModel::from_replay(
                            detail.session.id,
                            detail.session.title,
                            detail.session.model,
                            detail.session.source,
                            detail.session.starred,
                            detail.running,
                            &detail.events,
                        );
                        this.refresh_workspace(cx);
                        if is_running {
                            this.running_sessions.insert(sid.clone());
                            this.attach_running_session_stream(sid, cx);
                        }
                        cx.notify();
                    });
                }
                Ok(Err(err)) => {
                    let _ = this.update(cx, |this, cx| {
                        if this.view_epoch != epoch {
                            return;
                        }
                        this.session_loading = false;
                        this.set_banner(format!("加载会话失败：{err}"), true, cx);
                    });
                }
                Err(err) => {
                    let _ = this.update(cx, |this, cx| {
                        if this.view_epoch != epoch {
                            return;
                        }
                        this.session_loading = false;
                        this.set_banner(format!("加载会话失败：{err}"), true, cx);
                    });
                }
            }
        })
        .detach();
    }

    /// Reconnects to an active run (including runs triggered from Feishu) via `run_events?cursor=...`
    /// and reconciles with authoritative `get_session` once `running == false`.
    fn attach_running_session_stream(&mut self, session_id: String, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        self.current_vm.running = true;
        self.current_vm.drop_partial_previews();
        let epoch = self.view_epoch;

        cx.spawn(async move |this, cx| {
            let mut cursor = 0u64;
            loop {
                let api_step = api.clone();
                let sid_step = session_id.clone();
                let res = rt
                    .spawn(async move { api_step.get_run_events(&sid_step, cursor).await })
                    .await;
                let Ok(Ok(page)) = res else {
                    break;
                };
                cursor = page.cursor;
                let still_running = page.running;
                let keep_going = this
                    .update(cx, |this, cx| {
                        if this.view_epoch != epoch || this.current_vm.session_id != session_id {
                            return false;
                        }
                        for ev in &page.events {
                            this.current_vm.apply_event(ev);
                        }
                        this.current_vm.running = still_running;
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    return;
                }
                if !still_running {
                    // Authoritative reconciliation after run ends.
                    let _ = this.update(cx, |this, cx| {
                        if this.view_epoch != epoch {
                            return;
                        }
                        this.running_sessions.remove(&session_id);
                        let page = this.active_page;
                        this.load_session(session_id.clone(), cx);
                        this.active_page = page;
                    });
                    return;
                }
                rt.spawn(async { tokio::time::sleep(Duration::from_millis(250)).await })
                    .await
                    .ok();
            }
        })
        .detach();
    }

    fn send_current_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.current_vm.running
            || self.session_loading
            || self.models_loading
            || self.models_error.is_some()
            || self.models.is_empty()
        {
            return;
        }
        let message = self.composer_input.read(cx).value().trim().to_string();
        if message.is_empty() && self.pending_attachments.is_empty() {
            return;
        }
        self.composer_input
            .update(cx, |s, cx| s.set_value("", window, cx));

        let mut images = Vec::new();
        let mut files = Vec::new();
        for att in self.pending_attachments.drain(..) {
            let item = AttachmentRef {
                name: att.media.name,
                mime_type: att.media.mime_type,
                url: att.media.uri,
            };
            if att.is_image {
                images.push(item);
            } else {
                files.push(item);
            }
        }

        let session_id_opt = if self.current_vm.session_id.is_empty() {
            None
        } else {
            Some(self.current_vm.session_id.clone())
        };
        let model_opt = if session_id_opt.is_none() && !self.selected_model.is_empty() {
            Some(self.selected_model.clone())
        } else {
            None
        };

        let req = RunSSERequest {
            project_id: if self.selected_project.is_empty() {
                None
            } else {
                Some(self.selected_project.clone())
            },
            session_id: session_id_opt,
            message,
            model: model_opt,
            images,
            files,
        };

        self.current_vm.running = true;
        let epoch = self.view_epoch;
        self.banner_message = None;
        cx.notify();

        let api = self.api.clone();
        let rt = self.rt.clone();
        let (tx, rx) = async_channel::bounded::<RunStreamMessage>(256);

        rt.spawn(async move {
            if let Err(err) = api.run_sse(req, tx.clone()).await {
                let _ = tx
                    .send(RunStreamMessage::Error(ErrorView {
                        code: "transport_error".into(),
                        message: err.to_string(),
                        retryable: true,
                    }))
                    .await;
            }
        });

        cx.spawn(async move |this, cx| {
            while let Ok(msg) = rx.recv().await {
                let _ = this.update(cx, |this, cx| {
                    if this.view_epoch != epoch {
                        return;
                    }
                    match msg {
                        RunStreamMessage::Session(ev) => {
                            if !ev.session_id.is_empty() {
                                if this.current_vm.session_id.is_empty() {
                                    this.composer_session = ev.session_id.clone();
                                }
                                this.current_vm.session_id = ev.session_id.clone();
                                this.running_sessions.insert(ev.session_id);
                            }
                            if !ev.title.is_empty() {
                                this.current_vm.title = ev.title;
                            }
                            if !ev.model.is_empty() {
                                this.current_vm.model = ev.model.clone();
                                this.selected_model = ev.model;
                            }
                            this.refresh_sessions(cx);
                            this.refresh_workspace(cx);
                        }
                        RunStreamMessage::Event(ev) => {
                            this.current_vm.apply_event(&ev);
                        }
                        RunStreamMessage::Done => {
                            this.current_vm.running = false;
                            let sid = this.current_vm.session_id.clone();
                            this.running_sessions.remove(&sid);
                            this.refresh_sessions(cx);
                        }
                        RunStreamMessage::Error(err) => {
                            this.current_vm.running = false;
                            let sid = this.current_vm.session_id.clone();
                            this.running_sessions.remove(&sid);
                            this.set_banner(err.message, true, cx);
                        }
                    }
                    cx.notify();
                });
            }
            let _ = this.update(cx, |this, cx| {
                if this.view_epoch == epoch && this.current_vm.running {
                    this.current_vm.running = false;
                    let sid = this.current_vm.session_id.clone();
                    this.running_sessions.remove(&sid);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn cancel_current_run(&mut self, cx: &mut Context<Self>) {
        let sid = self.current_vm.session_id.clone();
        if sid.is_empty() {
            return;
        }
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let _ = rt.spawn(async move { api.cancel_run(&sid).await }).await;
            let _ = this.update(cx, |this, cx| {
                this.set_banner("已发送停止指令", false, cx);
            });
        })
        .detach();
    }

    fn pick_attachment(&mut self, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let picked = rt
                .spawn_blocking(|| {
                    rfd::FileDialog::new()
                        .set_title("选择本地图片或文档")
                        .pick_file()
                })
                .await
                .ok()
                .flatten();
            let Some(path) = picked else {
                return;
            };
            let res = rt
                .spawn(async move { api.import_local_media(&path).await })
                .await;
            match res {
                Ok(Ok(media)) => {
                    let is_image = media.mime_type.starts_with("image/");
                    let _ = this.update(cx, |this, cx| {
                        this.pending_attachments
                            .push(PendingAttachment { media, is_image });
                        cx.notify();
                    });
                }
                Ok(Err(err)) => {
                    let _ = this.update(cx, |this, cx| {
                        this.set_banner(format!("附件导入失败：{err}"), true, cx);
                    });
                }
                Err(_) => {}
            }
        })
        .detach();
    }

    fn export_session(&mut self, session_id: String, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let md = match rt
                .spawn(async move { api.export_session_markdown(&session_id).await })
                .await
            {
                Ok(Ok(md)) => md,
                Ok(Err(err)) => {
                    let _ = this.update(cx, |this, cx| {
                        this.set_banner(format!("导出失败：{err}"), true, cx)
                    });
                    return;
                }
                Err(_) => return,
            };
            let dest = rt
                .spawn_blocking(|| {
                    rfd::FileDialog::new()
                        .set_title("导出会话为 Markdown")
                        .set_file_name("tuka-conversation.md")
                        .save_file()
                })
                .await
                .ok()
                .flatten();
            if let Some(path) = dest {
                if let Err(err) = std::fs::write(&path, md) {
                    let _ = this.update(cx, |this, cx| {
                        this.set_banner(format!("写入文件失败：{err}"), true, cx)
                    });
                } else {
                    let _ = this.update(cx, |this, cx| {
                        this.set_banner(format!("已导出到 {}", path.display()), false, cx);
                    });
                }
            }
        })
        .detach();
    }

    fn save_models_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let payload = json!({
            "defaultModel": self.default_model,
            "deepseek": {
                "apiKey": self.settings_inputs.deepseek_key.read(cx).value().to_string(),
                "baseUrl": self.settings_inputs.deepseek_base.read(cx).value().to_string(),
                "model": self.settings_inputs.deepseek_model.read(cx).value().to_string(),
            },
            "openai": {
                "apiKey": self.settings_inputs.openai_key.read(cx).value().to_string(),
                "baseUrl": self.settings_inputs.openai_base.read(cx).value().to_string(),
                "model": self.settings_inputs.openai_model.read(cx).value().to_string(),
            },
            "grok": {
                "apiKey": self.settings_inputs.grok_key.read(cx).value().to_string(),
                "baseUrl": self.settings_inputs.grok_base.read(cx).value().to_string(),
                "model": self.settings_inputs.grok_model.read(cx).value().to_string(),
            }
        });
        self.apply_settings_update(payload, window, cx);
    }

    fn save_feishu_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let groups: Vec<String> = self
            .settings_inputs
            .feishu_allowed_groups
            .read(cx)
            .value()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let payload = json!({
            "feishu": {
                "appId": self.settings_inputs.feishu_app_id.read(cx).value().to_string(),
                "appSecret": self.settings_inputs.feishu_app_secret.read(cx).value().to_string(),
                "allowUnboundDm": self.allow_unbound_dm_draft,
                "allowedGroupChatIds": groups,
                "hasAllowedGroups": true,
            }
        });
        self.apply_settings_update(payload, window, cx);
    }

    fn apply_settings_update(
        &mut self,
        payload: serde_json::Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings_saving {
            return;
        }
        self.settings_saving = true;
        self.set_banner("正在保存设置…", false, cx);
        let api = self.api.clone();
        let sidecar = self.sidecar.clone();
        let rt = self.rt.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = rt
                .spawn(async move {
                    let (updated, restart) = api.update_settings(payload).await?;
                    if restart {
                        let new_ep =
                            tokio::task::spawn_blocking(move || sidecar.restart()).await??;
                        api.update_endpoint(new_ep);
                    }
                    Ok::<_, anyhow::Error>((updated, restart))
                })
                .await;
            match res {
                Ok(Ok((updated, restarted))) => {
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.settings_saving = false;
                        this.settings = updated;
                        this.settings_inputs
                            .deepseek_key
                            .update(cx, |s, cx| s.set_value("", window, cx));
                        this.settings_inputs
                            .openai_key
                            .update(cx, |s, cx| s.set_value("", window, cx));
                        this.settings_inputs
                            .grok_key
                            .update(cx, |s, cx| s.set_value("", window, cx));
                        this.settings_inputs
                            .feishu_app_secret
                            .update(cx, |s, cx| s.set_value("", window, cx));
                        this.refresh_models(cx);
                        this.refresh_settings_and_feishu(window, cx);
                        this.set_banner(
                            if restarted {
                                "配置已保存，本地引擎已重启并生效"
                            } else {
                                "配置已保存"
                            },
                            false,
                            cx,
                        );
                    });
                }
                Ok(Err(err)) => {
                    let _ = this.update(cx, |this, cx| {
                        this.settings_saving = false;
                        this.set_banner(format!("保存配置失败：{err}"), true, cx);
                    });
                }
                Err(err) => {
                    let _ = this.update(cx, |this, cx| {
                        this.settings_saving = false;
                        this.set_banner(format!("保存未完成：{err}"), true, cx);
                    });
                }
            }
        })
        .detach();
    }

    fn open_in_finder(&self, path: String) {
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("open").arg(path).spawn();
        }
        #[cfg(target_os = "linux")]
        {
            let _ = std::process::Command::new("xdg-open").arg(path).spawn();
        }
    }

    fn confirm_delete(
        &mut self,
        target: DeleteTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let description = match &target {
            DeleteTarget::Session(_) => "会话和其中的消息将被删除，无法恢复。",
            DeleteTarget::Skill(_) => "此自定义技能将从本机移除，内置技能不受影响。",
            DeleteTarget::Schedule(_) => "任务将停止调度，已有对话结果会保留。",
            DeleteTarget::Memory(_) => "此记忆文件将被删除，无法恢复。",
        };
        let entity = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let target = target.clone();
            let entity = entity.clone();
            alert
                .title("确认删除？")
                .description(description)
                .confirm()
                .ok_text("删除")
                .cancel_text("取消")
                .on_ok(move |_, window, cx| {
                    let target = target.clone();
                    let _ = entity.update(cx, |this, cx| {
                        let api = this.api.clone();
                        let rt = this.rt.clone();
                        let request = target.clone();
                        cx.spawn_in(window, async move |this, cx| {
                            let result = rt
                                .spawn(async move {
                                    match request {
                                        DeleteTarget::Session(id) => api.delete_session(&id).await,
                                        DeleteTarget::Skill(name) => api.delete_skill(&name).await,
                                        DeleteTarget::Schedule(id) => api.delete_schedule(id).await,
                                        DeleteTarget::Memory(path) => {
                                            api.delete_memory_file(&path).await
                                        }
                                    }
                                })
                                .await;
                            let _ = this.update_in(cx, |this, window, cx| match result {
                                Ok(Ok(())) => {
                                    match target {
                                        DeleteTarget::Session(id)
                                            if this.current_vm.session_id == id =>
                                        {
                                            this.start_new_chat(cx)
                                        }
                                        DeleteTarget::Memory(path)
                                            if this.selected_memory_path == path =>
                                        {
                                            this.selected_memory_path.clear();
                                            this.settings_inputs
                                                .memory_editor
                                                .update(cx, |s, cx| s.set_value("", window, cx));
                                        }
                                        _ => {}
                                    }
                                    this.refresh_sessions(cx);
                                    this.refresh_management_tabs(cx);
                                    this.set_banner("已删除", false, cx);
                                }
                                Ok(Err(err)) => {
                                    this.set_banner(format!("删除失败：{err}"), true, cx)
                                }
                                Err(err) => this.set_banner(format!("删除未完成：{err}"), true, cx),
                            });
                        })
                        .detach();
                    });
                    true
                })
        });
    }

    fn refresh_projects(&mut self, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let result = rt.spawn(async move { api.list_projects().await }).await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(Ok(projects)) => {
                    this.projects = projects;
                    cx.notify();
                }
                Ok(Err(err)) => this.set_banner(format!("加载项目失败：{err}"), true, cx),
                Err(err) => this.set_banner(format!("加载项目失败：{err}"), true, cx),
            });
        })
        .detach();
    }

    fn refresh_workspace(&mut self, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        let project = self.selected_project.clone();
        let session = self.current_vm.session_id.clone();
        self.context_request += 1;
        let request = self.context_request;
        self.workspace_context = WorkspaceContext::default();
        cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { api.workspace_context(&project, &session).await })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.context_request != request {
                    return;
                }
                match result {
                    Ok(Ok(context)) => {
                        this.workspace_context = context;
                        cx.notify();
                    }
                    Ok(Err(err)) => this.set_banner(format!("加载工作区失败：{err}"), true, cx),
                    Err(err) => this.set_banner(format!("加载工作区失败：{err}"), true, cx),
                }
            });
        })
        .detach();
    }

    fn edit_project(
        &mut self,
        project: Option<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.project_saving {
            return;
        }
        let (id, name, roots) = project.map(|p| (p.id, p.name, p.roots)).unwrap_or_default();
        self.project_edit_id = id;
        self.project_roots = roots;
        self.project_name
            .update(cx, |s, cx| s.set_value(name, window, cx));
        self.active_page = ActivePage::Projects;
        cx.notify();
    }

    fn pick_project_folders(&mut self, cx: &mut Context<Self>) {
        let rt = self.rt.clone();
        let edit_id = self.project_edit_id.clone();
        cx.spawn(async move |this, cx| {
            let selected = rt
                .spawn_blocking(|| {
                    rfd::FileDialog::new()
                        .set_title("选择工作区文件夹（可多选）")
                        .pick_folders()
                })
                .await
                .ok()
                .flatten();
            if let Some(paths) = selected {
                let _ = this.update(cx, |this, cx| {
                    if this.project_edit_id != edit_id || this.active_page != ActivePage::Projects {
                        return;
                    }
                    for path in paths {
                        let path = path.to_string_lossy().into_owned();
                        if !this.project_roots.contains(&path) {
                            this.project_roots.push(path);
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn save_project(&mut self, cx: &mut Context<Self>) {
        if self.project_saving {
            return;
        }
        let api = self.api.clone();
        let rt = self.rt.clone();
        let id = self.project_edit_id.clone();
        let name = self.project_name.read(cx).value().to_string();
        let roots = self.project_roots.clone();
        self.project_saving = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { api.save_project(&id, &name, &roots).await })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.project_saving = false;
                match result {
                    Ok(Ok(project)) => {
                        this.selected_project = project.id;
                        this.refresh_projects(cx);
                        this.start_new_chat(cx);
                        this.refresh_sessions(cx);
                        this.set_banner("Project 已保存；已有任务继续使用原工作区。", false, cx);
                    }
                    Ok(Err(err)) => this.set_banner(format!("保存项目失败：{err}"), true, cx),
                    Err(err) => this.set_banner(format!("保存项目失败：{err}"), true, cx),
                }
            });
        })
        .detach();
    }

    fn render_project_navigation(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let mut list = v_flex()
            .id("project-list")
            .max_h(px(220.))
            .overflow_y_scroll()
            .gap_1();
        let mut local = Button::new("local-project")
            .small()
            .label("本地任务 / 默认工作区");
        local = if self.selected_project.is_empty() {
            local.secondary()
        } else {
            local.ghost()
        };
        list = list.child(local.on_click(cx.listener(|this, _, _, cx| {
            this.selected_project.clear();
            this.start_new_chat(cx);
            this.refresh_sessions(cx);
        })));
        for project in &self.projects {
            let id = project.id.clone();
            let mut button = Button::new(ElementId::Name(SharedString::from(format!(
                "project:{}",
                id
            ))))
            .small()
            .label(format!("▸ {}  · {}", project.name, project.roots.len()));
            button = if self.selected_project == id {
                button.secondary()
            } else {
                button.ghost()
            };
            list = list.child(button.on_click(cx.listener(move |this, _, _, cx| {
                this.selected_project = id.clone();
                this.start_new_chat(cx);
                this.refresh_sessions(cx);
            })));
        }
        v_flex()
            .p_2()
            .gap_2()
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(div().text_xs().font_semibold().child("PROJECTS"))
                    .child(
                        Button::new("create-project")
                            .ghost()
                            .xsmall()
                            .label("+ 项目")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.edit_project(None, window, cx)
                            })),
                    ),
            )
            .child(list)
    }

    fn render_project_editor(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let mut folders = v_flex().gap_2();
        for (index, path) in self.project_roots.iter().enumerate() {
            folders = folders.child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .p_3()
                    .border_1()
                    .border_color(theme.border)
                    .child(div().flex_1().text_sm().child(format!(
                        "{}  {}",
                        if index == 0 {
                            "默认目录"
                        } else {
                            "工作区"
                        },
                        path
                    )))
                    .child(
                        Button::new(ElementId::Name(SharedString::from(format!(
                            "primary-root:{index}"
                        ))))
                        .ghost()
                        .xsmall()
                        .label("设为默认")
                        .disabled(index == 0 || self.project_saving)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.project_roots.swap(0, index);
                            cx.notify();
                        })),
                    )
                    .child(
                        Button::new(ElementId::Name(SharedString::from(format!(
                            "remove-root:{index}"
                        ))))
                        .ghost()
                        .xsmall()
                        .label("移除")
                        .disabled(self.project_saving)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.project_roots.remove(index);
                            cx.notify();
                        })),
                    ),
            );
        }
        v_flex().id("project-editor").flex_1().min_h_0().overflow_y_scroll().p_8().gap_4()
            .child(div().text_2xl().font_semibold().child(if self.project_edit_id.is_empty() {"新建 Project"} else {"编辑 Project"}))
            .child(div().text_sm().text_color(theme.muted_foreground).child("为开发任务指定一个或多个本地文件夹。第一个文件夹是命令与相对路径的默认目录。"))
            .child(Input::new(&self.project_name))
            .child(folders)
            .child(Button::new("pick-project-roots").secondary().label("+ 选择文件夹（可多选）")
                .disabled(self.project_saving).on_click(cx.listener(|this,_,_,cx| this.pick_project_folders(cx))))
            .child(div().text_xs().text_color(theme.muted_foreground).child("保存后用于新任务；已有任务保留创建时的目录。AGENTS.md 和 skills 会从本地文件加载。"))
            .child(h_flex().gap_2()
                .child(Button::new("save-project").primary().label(if self.project_saving {"保存中…"} else {"保存 Project"})
                    .disabled(self.project_saving || self.project_roots.is_empty() || self.project_name.read(cx).value().trim().is_empty())
                    .on_click(cx.listener(|this,_,_,cx| this.save_project(cx))))
                .child(Button::new("cancel-project").ghost().label("返回任务").disabled(self.project_saving)
                    .on_click(cx.listener(|this,_,_,cx| { this.active_page=ActivePage::Chat; cx.notify(); }))))
    }

    fn render_workspace_context(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let selected = self
            .projects
            .iter()
            .find(|p| p.id == self.selected_project)
            .cloned();
        let name = selected
            .as_ref()
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "本地工作区".into());
        let mut panel = v_flex()
            .id("workspace-context")
            .w(px(270.))
            .flex_shrink_0()
            .h_full()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .gap_3()
            .border_l_1()
            .border_color(theme.border)
            .bg(theme.sidebar)
            .child(div().text_xs().font_semibold().child("WORKSPACE"))
            .child(div().text_sm().font_semibold().child(name));
        if let Some(project) = selected {
            panel = panel.child(
                Button::new("edit-project")
                    .ghost()
                    .xsmall()
                    .label("编辑项目目录")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.edit_project(Some(project.clone()), window, cx)
                    })),
            );
        }
        if !self.current_vm.session_id.is_empty() {
            panel = panel.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("此任务创建时的工作区"),
            );
        }
        for (index, path) in self.workspace_context.roots.iter().enumerate() {
            panel = panel.child(
                v_flex()
                    .gap_1()
                    .child(div().text_xs().font_medium().child(if index == 0 {
                        "默认目录"
                    } else {
                        "附加目录"
                    }))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(path.clone()),
                    ),
            );
        }
        panel = panel.child(
            h_flex()
                .justify_between()
                .items_center()
                .child(div().text_xs().font_semibold().child("AGENTS.md"))
                .child(
                    Button::new("refresh-context")
                        .ghost()
                        .xsmall()
                        .label("刷新")
                        .on_click(cx.listener(|this, _, _, cx| this.refresh_workspace(cx))),
                ),
        );
        if self.workspace_context.instructions.is_empty() {
            panel = panel.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("未发现根级规则"),
            );
        }
        for rule in &self.workspace_context.instructions {
            panel = panel.child(
                v_flex()
                    .gap_1()
                    .child(div().text_xs().child(rule.path.clone()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("范围：{}", rule.scope)),
                    ),
            );
        }
        panel = panel
            .child(div().text_xs().font_semibold().child(format!(
                "LOCAL SKILLS · {}",
                self.workspace_context.skills.len()
            )))
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("按需读取 SKILL.md；子目录规则在修改前读取。"),
            );
        for skill in &self.workspace_context.skills {
            let key = skill.path.clone();
            let expanded = self.expanded_skills.contains(&key);
            let mut row = v_flex().gap_1().child(
                Button::new(ElementId::Name(SharedString::from(format!(
                    "context-skill:{key}"
                ))))
                .ghost()
                .xsmall()
                .label(format!(
                    "{} {}",
                    if expanded { "▾" } else { "▸" },
                    skill.name
                ))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.expanded_skills.remove(&key) {
                        this.expanded_skills.insert(key.clone());
                    }
                    cx.notify();
                })),
            );
            if expanded {
                row = row
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(skill.description.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(skill.path.clone()),
                    );
            }
            panel = panel.child(row);
        }
        for warning in &self.workspace_context.warnings {
            panel = panel.child(
                div()
                    .text_xs()
                    .text_color(theme.danger)
                    .child(warning.clone()),
            );
        }
        panel
    }

    fn render_sidebar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let mut list = v_flex()
            .id("sidebar-sessions-scroll")
            .flex_1()
            .gap_1()
            .px_2()
            .py_1()
            .overflow_y_scroll();

        for item in &self.sessions {
            let active =
                self.active_page == ActivePage::Chat && self.current_vm.session_id == item.id;
            let is_running = self.running_sessions.contains(&item.id);
            let sid_open = item.id.clone();
            let sid_star = item.id.clone();
            let sid_del = item.id.clone();
            let next_star = !item.starred;

            let badge = match item.source.as_str() {
                "feishu" => Some("飞书"),
                "schedule" => Some("定时"),
                _ => None,
            };

            let mut meta_row = h_flex().gap_1().items_center();
            if let Some(b) = badge {
                meta_row = meta_row.child(
                    div()
                        .px_1()
                        .rounded_sm()
                        .bg(theme.primary.opacity(0.15))
                        .text_xs()
                        .text_color(theme.primary)
                        .child(b),
                );
            }
            if !item.model.is_empty() {
                meta_row = meta_row.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(item.model.clone()),
                );
            }
            if is_running {
                meta_row =
                    meta_row.child(div().text_xs().text_color(theme.primary).child("● 运行中"));
            }

            list =
                list.child(
                    h_flex()
                        .id(ElementId::Name(SharedString::from(format!(
                            "sess:{}",
                            item.id
                        ))))
                        .w_full()
                        .px_2p5()
                        .py_2()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(if active {
                            theme.secondary
                        } else {
                            theme.transparent
                        })
                        .hover(|s| s.bg(theme.secondary.opacity(0.7)))
                        .justify_between()
                        .items_center()
                        .gap_1()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.load_session(sid_open.clone(), cx);
                        }))
                        .child(
                            v_flex()
                                .flex_1()
                                .overflow_hidden()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(theme.foreground)
                                        .truncate()
                                        .child(if item.title.is_empty() {
                                            "新任务".to_string()
                                        } else {
                                            item.title.clone()
                                        }),
                                )
                                .child(meta_row),
                        )
                        .child(
                            h_flex()
                                .gap_0p5()
                                .child(
                                    Button::new(ElementId::Name(SharedString::from(format!(
                                        "star:{}",
                                        item.id
                                    ))))
                                    .ghost()
                                    .xsmall()
                                    .label(if item.starred { "★" } else { "☆" })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let api = this.api.clone();
                                        let rt = this.rt.clone();
                                        cx.stop_propagation();
                                        let sid = sid_star.clone();
                                        cx.spawn(async move |this, cx| {
                                            let _ = rt
                                                .spawn(async move {
                                                    api.patch_session(&sid, None, Some(next_star))
                                                        .await
                                                })
                                                .await;
                                            let _ = this
                                                .update(cx, |this, cx| this.refresh_sessions(cx));
                                        })
                                        .detach();
                                    })),
                                )
                                .child(
                                    Button::new(ElementId::Name(SharedString::from(format!(
                                        "del:{}",
                                        item.id
                                    ))))
                                    .ghost()
                                    .xsmall()
                                    .label("×")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.confirm_delete(
                                            DeleteTarget::Session(sid_del.clone()),
                                            window,
                                            cx,
                                        );
                                    })),
                                ),
                        ),
                );
        }

        if self.sessions.is_empty() {
            let searching = !self.search_input.read(cx).value().trim().is_empty();
            list = list.child(
                v_flex()
                    .p_4()
                    .gap_2()
                    .child(div().text_sm().font_medium().child(if searching {
                        "没有找到任务"
                    } else if self.starred_only {
                        "还没有收藏"
                    } else {
                        "在项目中开始开发任务"
                    }))
                    .child(div().text_xs().text_color(theme.muted_foreground).child(
                        if searching {
                            "试试其他关键词，或清空搜索。"
                        } else if self.starred_only {
                            "点击任务旁的 ☆，方便下次继续。"
                        } else {
                            "任务、执行记录与结果保存在本机。"
                        },
                    )),
            );
        }

        let feishu_dot = match self.feishu_status.state.as_str() {
            "connected" => ("● 飞书在线", theme.primary),
            "connecting" | "reconnecting" => ("◐ 飞书重连中", theme.muted_foreground),
            "error" => ("✕ 飞书异常", theme.danger),
            _ => ("○ 飞书未启用", theme.muted_foreground),
        };

        v_flex()
            .w(px(252.))
            .flex_shrink_0()
            .h_full()
            .border_r_1()
            .border_color(theme.border)
            .bg(theme.sidebar)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .px_3()
                    .py_3()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        v_flex()
                            .gap_0p5()
                            .child(div().text_lg().font_semibold().child("Tuka"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("本地 Coding Agent"),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("new-chat-btn")
                                    .primary()
                                    .xsmall()
                                    .label("+ 新任务")
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.start_new_chat(cx)),
                                    ),
                            )
                            .child(
                                Button::new("open-settings-btn")
                                    .secondary()
                                    .xsmall()
                                    .label("设置")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.active_page = ActivePage::Settings;
                                        this.refresh_management_tabs(cx);
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .child(self.render_project_navigation(cx))
            .child(
                v_flex()
                    .p_2()
                    .gap_1p5()
                    .child(Input::new(&self.search_input).cleanable(true))
                    .child(
                        h_flex()
                            .gap_1()
                            .child({
                                let mut b = Button::new("filter-all").xsmall().label("全部");
                                b = if !self.starred_only {
                                    b.secondary()
                                } else {
                                    b.ghost()
                                };
                                b.on_click(cx.listener(|this, _, _, cx| {
                                    this.starred_only = false;
                                    this.refresh_sessions(cx);
                                }))
                            })
                            .child({
                                let mut b = Button::new("filter-starred").xsmall().label("★ 收藏");
                                b = if self.starred_only {
                                    b.secondary()
                                } else {
                                    b.ghost()
                                };
                                b.on_click(cx.listener(|this, _, _, cx| {
                                    this.starred_only = true;
                                    this.refresh_sessions(cx);
                                }))
                            }),
                    ),
            )
            .child(list)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(theme.border)
                    .text_xs()
                    .child(div().text_color(feishu_dot.1).child(feishu_dot.0))
                    .child(
                        Button::new("theme-toggle-btn")
                            .ghost()
                            .xsmall()
                            .label(if self.is_dark {
                                "☀ 浅色"
                            } else {
                                "☾ 深色"
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.is_dark = !this.is_dark;
                                let mode = if this.is_dark {
                                    ThemeMode::Dark
                                } else {
                                    ThemeMode::Light
                                };
                                Theme::change(mode, Some(window), cx);
                                cx.notify();
                            })),
                    ),
            )
    }

    fn render_chat_workspace(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let entity = cx.entity().clone();
        let e1 = entity.clone();
        let e2 = entity.clone();
        let e3 = entity.clone();

        let callbacks = ChatTimelineCallbacks {
            on_toggle_thinking: Rc::new(move |key, cx| {
                e1.update(cx, |this, cx| {
                    if !this.expanded_thinking.remove(&key) {
                        this.expanded_thinking.insert(key);
                    }
                    cx.notify();
                });
            }),
            on_toggle_tool: Rc::new(move |key, cx| {
                e2.update(cx, |this, cx| {
                    if !this.expanded_tools.remove(&key) {
                        this.expanded_tools.insert(key);
                    }
                    cx.notify();
                });
            }),
            on_rollback: Rc::new(move |event_id, cx| {
                e3.update(cx, |this, cx| {
                    let sid = this.current_vm.session_id.clone();
                    if sid.is_empty() || this.current_vm.running {
                        return;
                    }
                    let api = this.api.clone();
                    let rt = this.rt.clone();
                    cx.spawn(async move |this, cx| {
                        let res = rt
                            .spawn(async move { api.rollback_session(&sid, &event_id).await })
                            .await;
                        if let Ok(Ok(())) = res {
                            let _ = this.update(cx, |this, cx| {
                                let cur = this.current_vm.session_id.clone();
                                this.load_session(cur, cx);
                                this.refresh_sessions(cx);
                            });
                        }
                    })
                    .detach();
                });
            }),
        };

        let model_locked = !self.current_vm.session_id.is_empty();
        let mut model_selector = h_flex().gap_1().items_center();
        if model_locked {
            model_selector = model_selector.child(
                div()
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .bg(theme.secondary)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!("模型已锁定：{}", self.current_vm.model)),
            );
        } else {
            for m in &self.models {
                let m_val = m.clone();
                let active = self.selected_model == *m;
                let mut b = Button::new(ElementId::Name(SharedString::from(format!("pick-m:{m}"))))
                    .xsmall()
                    .label(m.clone());
                b = if active { b.primary() } else { b.secondary() };
                model_selector =
                    model_selector.child(b.on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_model = m_val.clone();
                        cx.notify();
                    })));
            }
        }

        let mut header_right = h_flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .child(model_selector);
        if !self.current_vm.session_id.is_empty() {
            let sid_exp = self.current_vm.session_id.clone();
            header_right = header_right.child(
                Button::new("export-md-btn")
                    .ghost()
                    .xsmall()
                    .label("导出 MD")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.export_session(sid_exp.clone(), cx);
                    })),
            );
        }

        let mut attachments_bar = h_flex().flex_wrap().gap_1p5();
        for (idx, att) in self.pending_attachments.iter().enumerate() {
            attachments_bar = attachments_bar.child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .bg(theme.secondary)
                    .border_1()
                    .border_color(theme.border)
                    .text_xs()
                    .child(format!(
                        "{} {}",
                        if att.is_image { "🖼" } else { "📎" },
                        att.media.name
                    ))
                    .child(
                        Button::new(ElementId::Name(SharedString::from(format!("rm-att:{idx}"))))
                            .ghost()
                            .xsmall()
                            .label("×")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if idx < this.pending_attachments.len() {
                                    this.pending_attachments.remove(idx);
                                    cx.notify();
                                }
                            })),
                    ),
            );
        }

        let mut root = v_flex()
            .flex_1()
            .h_full()
            .min_h_0()
            .min_w_0()
            .bg(theme.background);

        // Header
        root =
            root.child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .px_5()
                    .py_3()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(div().text_sm().font_semibold().child(
                        if self.current_vm.title.is_empty() {
                            "新任务".to_string()
                        } else {
                            self.current_vm.title.clone()
                        },
                    ))
                    .child(header_right),
            );

        // Scrollable chat timeline
        root = root.child(
            div()
                .id("chat-timeline-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(render_chat_timeline(
                    &self.current_vm,
                    &self.api,
                    &self.expanded_thinking,
                    &self.expanded_tools,
                    &callbacks,
                    cx,
                )),
        );

        if self.session_loading || self.current_vm.running {
            root = root.child(
                div()
                    .px_5()
                    .py_2()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(if self.session_loading {
                        "正在恢复任务…"
                    } else {
                        "正在执行任务 · 可随时停止"
                    }),
            );
        }

        // Composer
        let mut composer_box = v_flex()
            .w_full()
            .p_4()
            .mb_4()
            .gap_3()
            .rounded_md()
            .bg(theme.sidebar)
            .border_1()
            .border_color(theme.border);

        if !self.pending_attachments.is_empty() {
            composer_box = composer_box.child(attachments_bar);
        }

        composer_box = composer_box
            .child(
                Textarea::new(&self.composer_input)
                    .h(px(76.))
                    .aria_label("任务指令"),
            )
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        Button::new("attach-file-btn")
                            .secondary()
                            .small()
                            .label("+ 添加附件")
                            .on_click(cx.listener(|this, _, _, cx| this.pick_attachment(cx))),
                    )
                    .child(if self.current_vm.running {
                        Button::new("stop-run-btn")
                            .danger()
                            .small()
                            .label("■ 停止任务")
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_current_run(cx)))
                    } else {
                        Button::new("send-msg-btn")
                            .primary()
                            .small()
                            .label("执行 ↵")
                            .disabled(
                                self.models.is_empty()
                                    || self.models_loading
                                    || self.models_error.is_some()
                                    || self.session_loading
                                    || (self.composer_input.read(cx).value().trim().is_empty()
                                        && self.pending_attachments.is_empty()),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.send_current_message(window, cx);
                            }))
                    }),
            );

        composer_box =
            composer_box.child(div().text_xs().text_color(theme.muted_foreground).child(
                if self.models_loading {
                    "正在加载可用模型…"
                } else if self.models_error.is_some() {
                    "模型列表加载失败，请重试；已输入的任务会保留"
                } else if self.models.is_empty() {
                    "先在设置中配置模型，再开始开发任务"
                } else {
                    "Enter 执行 · Shift + Enter 换行 · 使用当前工作区"
                },
            ));
        if self.models_error.is_some() {
            composer_box = composer_box.child(
                Button::new("retry-models")
                    .secondary()
                    .small()
                    .label("重新加载模型")
                    .on_click(cx.listener(|this, _, _, cx| this.refresh_models(cx))),
            );
        }
        h_flex()
            .flex_1()
            .h_full()
            .min_h_0()
            .min_w_0()
            .items_start()
            .overflow_hidden()
            .child(root.child(div().px_5().child(composer_box)))
            .child(self.render_workspace_context(cx))
    }

    fn render_settings_workspace(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut tab_nav = h_flex().flex_1().min_w_0().gap_1p5().flex_wrap();
        for tab in SettingsTab::all() {
            let t = *tab;
            let active = self.settings_tab == t;
            let mut btn = Button::new(ElementId::Name(SharedString::from(format!("stab:{t:?}"))))
                .small()
                .label(t.label());
            btn = if active { btn.primary() } else { btn.ghost() };
            tab_nav = tab_nav.child(btn.on_click(cx.listener(move |this, _, _, cx| {
                this.settings_tab = t;
                this.refresh_management_tabs(cx);
                cx.notify();
            })));
        }

        let body = match self.settings_tab {
            SettingsTab::Models => render_models_panel(
                &self.settings,
                &self.settings_inputs,
                &self.default_model,
                cx,
                |this, dm, _, cx| {
                    this.default_model = dm;
                    cx.notify();
                },
                |this, window, cx| this.save_models_settings(window, cx),
            ),
            SettingsTab::Feishu => render_feishu_panel(
                &self.settings,
                &self.feishu_status,
                &self.feishu_bind,
                &self.settings_inputs,
                self.allow_unbound_dm_draft,
                cx,
                |this, checked, _, cx| {
                    this.allow_unbound_dm_draft = checked;
                    cx.notify();
                },
                |this, window, cx| this.save_feishu_settings(window, cx),
                |this, code, window, cx| {
                    let api = this.api.clone();
                    let rt = this.rt.clone();
                    cx.spawn_in(window, async move |this, cx| {
                        let res = rt
                            .spawn(async move { api.confirm_feishu_bind(&code).await })
                            .await;
                        match res {
                            Ok(Ok(())) => {
                                let _ = this.update_in(cx, |this, window, cx| {
                                    this.settings_inputs
                                        .feishu_pairing_code
                                        .update(cx, |s, cx| s.set_value("", window, cx));
                                    this.refresh_settings_and_feishu(window, cx);
                                    this.set_banner("飞书账号配对成功！", false, cx);
                                });
                            }
                            Ok(Err(err)) => {
                                let _ = this.update(cx, |this, cx| {
                                    this.set_banner(format!("配对失败：{err}"), true, cx)
                                });
                            }
                            Err(_) => {}
                        }
                    })
                    .detach();
                },
                |this, window, cx| {
                    let api = this.api.clone();
                    let rt = this.rt.clone();
                    cx.spawn_in(window, async move |this, cx| {
                        let _ = rt.spawn(async move { api.unbind_feishu().await }).await;
                        let _ = this.update_in(cx, |this, window, cx| {
                            this.refresh_settings_and_feishu(window, cx);
                            this.set_banner("已解除飞书绑定", false, cx);
                        });
                    })
                    .detach();
                },
            ),
            SettingsTab::Skills => render_skills_panel(
                &self.skills,
                &self.settings.data_dir,
                cx,
                |this, _, cx| {
                    let api = this.api.clone();
                    let rt = this.rt.clone();
                    cx.spawn(async move |this, cx| {
                        let folder = rt
                            .spawn_blocking(|| {
                                rfd::FileDialog::new()
                                    .set_title("选择包含 SKILL.md 的技能目录")
                                    .pick_folder()
                            })
                            .await
                            .ok()
                            .flatten();
                        let Some(path) = folder else {
                            return;
                        };
                        let res = rt
                            .spawn(async move { api.import_skill_dir(&path).await })
                            .await;
                        match res {
                            Ok(Ok(sk)) => {
                                let _ = this.update(cx, |this, cx| {
                                    this.refresh_management_tabs(cx);
                                    this.set_banner(
                                        format!("已导入本地技能「{}」", sk.name),
                                        false,
                                        cx,
                                    );
                                });
                            }
                            Ok(Err(err)) => {
                                let _ = this.update(cx, |this, cx| {
                                    this.set_banner(format!("导入技能失败：{err}"), true, cx)
                                });
                            }
                            Err(_) => {}
                        }
                    })
                    .detach();
                },
                |this, dir, _, _| this.open_in_finder(dir),
                |this, name, window, cx| this.confirm_delete(DeleteTarget::Skill(name), window, cx),
            ),
            SettingsTab::Schedules => render_schedules_panel(
                &self.schedules,
                &self.settings_inputs,
                &self.schedule_draft_kind,
                cx,
                |this, kind, _, cx| {
                    this.schedule_draft_kind = kind;
                    cx.notify();
                },
                |this, window, cx| {
                    let kind = this.schedule_draft_kind.clone();
                    let weekday = if kind == "weekly" { Some(1) } else { None };
                    let draft = ScheduleDraft {
                        name: this.settings_inputs.sched_name.read(cx).value().to_string(),
                        prompt: this
                            .settings_inputs
                            .sched_prompt
                            .read(cx)
                            .value()
                            .to_string(),
                        schedule_kind: kind,
                        time_of_day: this.settings_inputs.sched_time.read(cx).value().to_string(),
                        weekday,
                        timezone: "Asia/Shanghai".into(),
                        enabled: true,
                    };
                    let valid_time = draft.time_of_day.split_once(':').is_some_and(|(h, m)| {
                        h.len() == 2
                            && m.len() == 2
                            && h.parse::<u8>().is_ok_and(|h| h < 24)
                            && m.parse::<u8>().is_ok_and(|m| m < 60)
                    });
                    if draft.name.trim().is_empty() || draft.prompt.trim().is_empty() || !valid_time
                    {
                        this.set_banner("请填写任务名称、指令及有效时间（如 09:00）。", true, cx);
                        return;
                    }
                    let api = this.api.clone();
                    let rt = this.rt.clone();
                    cx.spawn_in(window, async move |this, cx| {
                        let res = rt
                            .spawn(async move { api.create_schedule(&draft).await })
                            .await;
                        match res {
                            Ok(Ok(_)) => {
                                let _ = this.update_in(cx, |this, window, cx| {
                                    this.settings_inputs
                                        .sched_name
                                        .update(cx, |s, cx| s.set_value("", window, cx));
                                    this.settings_inputs
                                        .sched_prompt
                                        .update(cx, |s, cx| s.set_value("", window, cx));
                                    this.refresh_management_tabs(cx);
                                    this.set_banner("定时任务已创建", false, cx);
                                });
                            }
                            Ok(Err(err)) => {
                                let _ = this.update(cx, |this, cx| {
                                    this.set_banner(format!("创建失败：{err}"), true, cx)
                                });
                            }
                            Err(_) => {}
                        }
                    })
                    .detach();
                },
                |this, id, _, cx| {
                    let api = this.api.clone();
                    let rt = this.rt.clone();
                    cx.spawn(async move |this, cx| {
                        let res = rt
                            .spawn(async move { api.run_schedule_now(id).await })
                            .await;
                        let _ = this.update(cx, |this, cx| match res {
                            Ok(Ok(_)) => {
                                this.refresh_management_tabs(cx);
                                this.set_banner("已触发定时任务后台执行", false, cx);
                            }
                            Ok(Err(err)) => this.set_banner(format!("执行失败：{err}"), true, cx),
                            Err(_) => {}
                        });
                    })
                    .detach();
                },
                |this, sid, _, cx| this.load_session(sid, cx),
                |this, id, window, cx| this.confirm_delete(DeleteTarget::Schedule(id), window, cx),
            ),
            SettingsTab::Memory => render_memory_panel(
                self.settings.memory.enabled,
                &self.memories,
                &self.selected_memory_path,
                &self.settings_inputs,
                cx,
                |this, enabled, window, cx| {
                    let payload = json!({
                        "memory": { "enabled": enabled, "model": this.settings.memory.model }
                    });
                    this.apply_settings_update(payload, window, cx);
                },
                |this, path, window, cx| {
                    this.selected_memory_path = path.clone();
                    let api = this.api.clone();
                    let rt = this.rt.clone();
                    cx.spawn_in(window, async move |this, cx| {
                        if let Ok(Ok(content)) = rt
                            .spawn(async move { api.read_memory_file(&path).await })
                            .await
                        {
                            let _ = this.update_in(cx, |this, window, cx| {
                                this.settings_inputs
                                    .memory_editor
                                    .update(cx, |s, cx| s.set_value(content, window, cx));
                                cx.notify();
                            });
                        }
                    })
                    .detach();
                },
                |this, _, cx| {
                    let path = this.selected_memory_path.clone();
                    if path.is_empty() {
                        return;
                    }
                    let content = this
                        .settings_inputs
                        .memory_editor
                        .read(cx)
                        .value()
                        .to_string();
                    let api = this.api.clone();
                    let rt = this.rt.clone();
                    cx.spawn(async move |this, cx| {
                        let res = rt
                            .spawn(async move { api.write_memory_file(&path, &content).await })
                            .await;
                        let _ = this.update(cx, |this, cx| match res {
                            Ok(Ok(())) => this.set_banner("记忆已保存", false, cx),
                            Ok(Err(err)) => {
                                this.set_banner(format!("保存记忆失败：{err}"), true, cx)
                            }
                            Err(_) => {}
                        });
                    })
                    .detach();
                },
                |this, window, cx| {
                    if !this.selected_memory_path.is_empty() {
                        this.confirm_delete(
                            DeleteTarget::Memory(this.selected_memory_path.clone()),
                            window,
                            cx,
                        );
                    }
                },
            ),
            SettingsTab::Workspace => render_workspace_panel(
                &self.settings,
                cx,
                |this, window, cx| {
                    let rt = this.rt.clone();
                    cx.spawn_in(window, async move |this, cx| {
                        let folder = rt
                            .spawn_blocking(|| {
                                rfd::FileDialog::new()
                                    .set_title("选择 Agent 工作区目录")
                                    .pick_folder()
                            })
                            .await
                            .ok()
                            .flatten();
                        let Some(path) = folder else {
                            return;
                        };
                        let _ = this.update_in(cx, |this, window, cx| {
                            this.apply_settings_update(
                                json!({ "workspaceDir": path.to_string_lossy() }),
                                window,
                                cx,
                            );
                        });
                    })
                    .detach();
                },
                |this, dir, _, _| this.open_in_finder(dir),
            ),
        };

        let bg = cx.theme().background;
        let border = cx.theme().border;
        v_flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .bg(bg)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .px_5()
                    .py_3()
                    .border_b_1()
                    .border_color(border)
                    .child(tab_nav)
                    .child(
                        Button::new("back-to-chat-btn")
                            .secondary()
                            .small()
                            .label("返回对话")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.active_page = ActivePage::Chat;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .id("settings-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(px(820.))
                            .mx_auto()
                            .p_5()
                            .gap_4()
                            .child(
                                v_flex()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xl()
                                            .font_semibold()
                                            .child(self.settings_tab.label()),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(cx.theme().muted_foreground)
                                            .child("按你的工作方式，配置 Tuka。"),
                                    ),
                            )
                            .child(body),
                    ),
            )
    }
}

impl Render for TukaApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.reset_composer {
            self.reset_composer = false;
            self.pending_attachments.clear();
            self.composer_input
                .update(cx, |s, cx| s.set_value("", window, cx));
        }
        let composer_key = if self.current_vm.session_id.is_empty() {
            format!("project:{}", self.selected_project)
        } else {
            self.current_vm.session_id.clone()
        };
        if self.composer_session != composer_key {
            self.drafts.insert(
                self.composer_session.clone(),
                (
                    self.composer_input.read(cx).value().to_string(),
                    std::mem::take(&mut self.pending_attachments),
                ),
            );
            self.composer_session = composer_key;
            let (text, attachments) = self
                .drafts
                .remove(&self.composer_session)
                .unwrap_or_default();
            self.pending_attachments = attachments;
            self.composer_input
                .update(cx, |s, cx| s.set_value(text, window, cx));
        }
        let mut content = v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_hidden();
        if let Some((ref msg, is_err)) = self.banner_message {
            content = content.child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .px_4()
                    .py_2()
                    .bg(if is_err {
                        cx.theme().danger.opacity(0.12)
                    } else {
                        cx.theme().primary.opacity(0.10)
                    })
                    .border_b_1()
                    .border_color(if is_err {
                        cx.theme().danger
                    } else {
                        cx.theme().primary
                    })
                    .child(
                        div()
                            .text_xs()
                            .text_color(if is_err {
                                cx.theme().danger
                            } else {
                                cx.theme().foreground
                            })
                            .child(msg.clone()),
                    )
                    .child(
                        Button::new("dismiss-banner")
                            .ghost()
                            .xsmall()
                            .label("关闭")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.banner_message = None;
                                cx.notify();
                            })),
                    ),
            );
        }

        content = content.child(match self.active_page {
            ActivePage::Chat => self.render_chat_workspace(cx).into_any_element(),
            ActivePage::Settings => self.render_settings_workspace(cx).into_any_element(),
            ActivePage::Projects => self.render_project_editor(cx).into_any_element(),
        });
        h_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_sidebar(cx))
            .child(content)
    }
}
