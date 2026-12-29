use crate::api::client::{
    ApiClient, MAX_MEDIA_BYTES, SessionHttpTiming, SessionListQuery,
};
use crate::api::types::*;
use crate::autostart::AutostartStatus;
use crate::macos_permissions::{self, DeveloperToolStatus, MacOsPermissionStatus};
use crate::markdown::incremental::IncrementalMarkdownDoc;
#[cfg(target_os = "macos")]
use crate::notifications::permission as notification_permission;
#[cfg(windows)]
use crate::notifications::windows as win_notifications;
use crate::sidecar::SidecarManager;
use crate::state::message_queue::MessageQueue;
use crate::state::session_vm::{DisplayTurn, SessionViewModel, ToolCallItem, WorkCommand};
use crate::tray::TrayHandle;
use crate::ui::a11y::{
    a11y_alert, a11y_heading, a11y_heading_with, a11y_label, a11y_label_with, a11y_status,
    is_activation_key, named_id,
};
use crate::ui::chat_view::{
    ActivityOverrides, ChatEmptyStateContext, ChatTimelineCallbacks, ChatTimelineView,
    RECENT_ACTIVITY_LIMIT, ReplyUsage, SubagentCompactionStatus, SubagentLiveStats,
    TimelinePlanCache, abbreviate_home, chat_content_column, format_short_url,
    normalize_screenshot_path_key, render_chat_timeline, render_empty_workbench,
    render_side_chat_timeline, render_usage_compact_pill, split_filename_dir,
    toggle_activity_override, virtual_enabled,
};
use crate::ui::clipboard_image::{
    ClipboardPasteOutcome, PastedImagePayload, is_paste_keystroke, next_pasted_image_name,
    resolve_clipboard_paste,
};
use crate::ui::image_cache::{
    SESSION_WARM_THUMBNAIL_BUDGET_BYTES, TukaImageCache, lookup_image_dimensions,
    probe_local_image_dimensions, record_image_dimensions,
};
use crate::ui::image_viewer::{
    ImageGallerySource, ImagePreviewItem, ImageViewerCallbacks, ImageViewerState, OnPreviewImage,
    ViewerCaches, collect_conversation_images, collect_subagent_images_with_steps,
    render_image_viewer_overlay, subagent_step_shot_key,
};
use crate::ui::markdown_view::{render_compact_markdown_doc, render_unified_diff_view};
use crate::ui::memory_view::{
    MEMORY_MAX_FILES, MemoryDocState, MemoryEditTarget, MemoryForm, MemoryFormField,
    MemoryPanelCallbacks, MemoryPanelProps, MemoryWorkspaceState, build_memory_content,
    clear_memory_inputs, hydrate_memory_inputs, memory_form_from_file, memory_form_from_inputs,
    memory_path_for_name, pick_next_memory_after_delete, render_memory_panel, validate_memory_form,
};
use crate::ui::model_icons::{ModelProvider, model_display_name, model_logo_icon};
use crate::ui::preferences::{
    ConversationStepsMode, DesktopPreferences, SidebarGroupBy, UI_SCALE_PRESETS,
    UiFontPreset, UiTextSmoothing, normalize_ui_scale_pct,
};
use crate::ui::qr::encode_qr;
use crate::ui::question_panel::{QuestionDraft, QuestionPanelCallbacks, render_question_panel};
use crate::ui::selectable_text::{begin_render_frame, selectable_text};
use crate::ui::settings_view::*;
use crate::ui::sidebar_model::{
    self, TaskFilter, TaskListScope, main_list_pinned_filter, parse_rfc3339_unix_secs,
};
use crate::ui::spinner::Spinner;
use crate::ui::theme::typography;
use crate::updater::{
    DownloadSource, UpdateChannel, UpdateManager, UpdatePhase, UpdateReleaseInfo, UpdateSettings,
    UpdateSnapshot, format_bytes_human,
};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, MouseButton, ObjectFit, Orientation, ParentElement as _,
    Render, Role, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled,
    StyledImage as _, Subscription, Window, actions, div, img, px,
};
use gpui_base::{ElementExt as _, GlobalState, TextSelection};
use gpui_component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_component::input::{
    Escape as InputEscape, Input, InputEvent, InputState, Textarea, TextareaState,
};
use gpui_component::menu::{ContextMenuExt as _, DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::tooltip::Tooltip;
use gpui_component::{
    ActiveTheme, Disableable as _, Icon, Side, Sizable as _, StyledExt, ThemeMode, WindowExt as _,
    h_flex, v_flex,
};
use gpui_kit_assets::IconName;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod session_runs;
mod async_cards;
mod chat_models;
mod connections;
mod directory_picker;
#[cfg(all(debug_assertions, feature = "ui-driver"))]
mod driver;
mod instances;
mod mcp;
mod page_read;
use page_read::{Intent, ListKey, PageRead, Reads, ViewKey};
mod quick_search;
mod quote;
mod right_workbench;
mod slash_commands;
mod terminals;
use quick_search::QuickSearch;
use slash_commands::SlashCommandMenu;
pub(crate) mod work_panel;
use work_panel::OnWorkAction;

/// Coalescing interval for high-frequency partial SSE streaming deltas (~20 fps).
/// First token and non-partial/control events still flush immediately with 0 ms delay.
const STREAM_UI_FLUSH_INTERVAL: Duration = Duration::from_millis(50);
const TOP_CHROME_HEIGHT: gpui::Pixels = px(42.);

actions!(
    tuka,
    [
        NewTask,
        FocusTaskSearch,
        ToggleSidebar,
        ToggleInspector,
        ToggleOverview,
        NewSideChat,
        CloseInspector,
        NewWorkbenchTab,
        CloseWorkbenchTab,
        OpenSettings,
        NavigateBack,
        NavigateForward,
        SaveDocument,
        CancelRun
    ]
);

#[derive(Debug, Clone, PartialEq, Eq)]
enum NavEntry {
    Home { project_id: String },
    Session(String),
    Settings(SettingsTab),
    Projects(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActivePage {
    Chat,
    Settings,
    Projects,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InspectorTab {
    Changes,
    Context,
    Touched,
}

impl InspectorTab {
    const ALL: [Self; 3] = [Self::Changes, Self::Context, Self::Touched];

    fn index(self) -> usize {
        Self::ALL.iter().position(|tab| *tab == self).unwrap()
    }

    fn adjacent(self, forward: bool) -> Self {
        let step = if forward { 1 } else { Self::ALL.len() - 1 };
        Self::ALL[(self.index() + step) % Self::ALL.len()]
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingAttachment {
    media: MediaObject,
    is_image: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AttachmentTarget {
    Main(String),
    SideChat(gpui::EntityId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ComposerDraft {
    pub(super) text: String,
    pub(super) attachments: Vec<PendingAttachment>,
    pub(super) plan_mode: bool,
}

pub(super) fn rollback_draft_from_turn(turn: &DisplayTurn) -> ComposerDraft {
    let mut attachments = Vec::with_capacity(turn.images.len() + turn.files.len());
    for image in &turn.images {
        let url = image.url.trim();
        if url.is_empty() {
            continue;
        }
        let name = if image.name.trim().is_empty() {
            "图片".to_string()
        } else {
            image.name.clone()
        };
        let mime_type = if image.mime_type.trim().is_empty() {
            "image/png".to_string()
        } else {
            image.mime_type.clone()
        };
        attachments.push(PendingAttachment {
            media: MediaObject {
                id: url.to_string(),
                uri: url.to_string(),
                url: url.to_string(),
                mime_type,
                size: 0,
                width: 0,
                height: 0,
                name,
            },
            is_image: true,
        });
    }
    for file in &turn.files {
        let url = file.url.trim();
        if url.is_empty() {
            continue;
        }
        let name = if file.name.trim().is_empty() {
            "附件".to_string()
        } else {
            file.name.clone()
        };
        let mime_type = if file.mime_type.trim().is_empty() {
            "application/octet-stream".to_string()
        } else {
            file.mime_type.clone()
        };
        attachments.push(PendingAttachment {
            media: MediaObject {
                id: url.to_string(),
                uri: url.to_string(),
                url: url.to_string(),
                mime_type,
                size: 0,
                width: 0,
                height: 0,
                name,
            },
            is_image: false,
        });
    }
    let plan_mode =
        turn.mode.as_deref() == Some("plan") || matches!(WorkCommand::parse(&turn.user_text), Some(WorkCommand::Plan(_)));
    ComposerDraft {
        text: turn.user_text.clone(),
        attachments,
        plan_mode,
    }
}

#[derive(Default)]
struct SessionReplayTiming {
    http: SessionHttpTiming,
    json_decode: Option<Duration>,
    replay: Option<Duration>,
    seed_images: Option<Duration>,
    finished_at: Option<Instant>,
}

type QuestionSnapshot = (usize, HashMap<String, Vec<String>>, HashMap<String, String>);
/// Lightweight UI state preserved across window close-to-tray destruction and reopen.
#[derive(Clone, Default)]
pub struct WindowReopenState {
    sidebar_visible: bool,
    workbench: right_workbench::WorkbenchSnapshot,
    terminal_drafts: terminals::Drafts,
    queue: MessageQueue,
    shared_pending: HashMap<String, (String, RunSSERequest)>,
    shared_edits: HashMap<String, String>,
    shared_edit_sessions: HashMap<String, String>,
    shared_leases: HashMap<String, String>,
    shared_target: String,
    questions: HashMap<String, QuestionSnapshot>,
    restart: bool,

    pub(crate) session_id: String,
    pub(crate) selected_project: String,
    pub(crate) composer_key: String,
    pub(crate) composer_text: String,
    pub(crate) pending_attachments: Vec<PendingAttachment>,
    pub(crate) drafts: HashMap<String, (String, Vec<PendingAttachment>)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BannerAction {
    ApproveFeishu(String),
    Reply(String),
    Unarchive(String),
}

#[derive(Clone)]
enum DeleteTarget {
    Session(String),
    Project(String),
    Schedule(i64),
    Memory { path: String, revision: String },
}

#[derive(Default)]
struct TaskList {
    page: SessionListResponse,
    show_all: bool,
    visible_limit: usize,
    loading: Option<gpui::Task<()>>,
    loading_more: bool,
    generation: u64,
    initial_load_logged: bool,
    first_page: PageRead<ListKey>,
    error: Option<String>,
}

/// Both the branch badge and its directory fallback belong to the same workspace.
#[derive(Default)]
struct WorkspacePreview {
    // Sessions can have frozen roots distinct from the current project configuration.
    target: (String, String, page_read::Target),
    context: WorkspaceContext,
    git: WorkspaceGitStatus,
    git_request: u64,
}

impl WorkspacePreview {
    fn begin_git(&mut self, project: &str, session: &str, generation: page_read::Target) -> u64 {
        let target = (project.to_owned(), session.to_owned(), generation);
        if self.target != target {
            self.target = target;
            self.context = WorkspaceContext::default();
            self.git = WorkspaceGitStatus::default();
        }
        self.git_request += 1;
        self.git_request
    }

    fn finish_git(&mut self, request: u64, status: Option<WorkspaceGitStatus>) -> bool {
        if request != self.git_request {
            return false;
        }
        self.git = status.unwrap_or_default();
        true
    }
}

pub struct TukaApp {
    terminal: terminals::Panel,
    #[cfg(all(debug_assertions, feature = "ui-driver"))]
    driver: Option<driver::Fixture>,
    picker: Option<directory_picker::Picker>,
    instances: instances::Instances,
    restored_questions: HashMap<String, QuestionSnapshot>,
    rt: tokio::runtime::Handle,
    sidecar: SidecarManager,
    api: ApiClient,
    updater: UpdateManager,
    update_snapshot: UpdateSnapshot,
    update_banner_dismissed_tag: Option<String>,
    macos_translocation_banner_visible: bool,
    auto_check_updates: bool,
    auto_download_updates: bool,
    update_download_source: DownloadSource,
    skipped_update_version: Option<String>,
    focus_handle: FocusHandle,
    window_handle: gpui::AnyWindowHandle,
    opened_at: Instant,
    preferences: DesktopPreferences,
    // Offline workspaces have no persistence target, including debounced writes.
    preferences_path: Option<PathBuf>,
    preferences_save: Option<gpui::Task<()>>,

    active_page: ActivePage,
    mcp_panel: mcp::Panel,
    settings_tab: SettingsTab,
    macos_permissions: MacOsPermissionStatus,
    developer_tool_status: DeveloperToolStatus,
    #[cfg(target_os = "macos")]
    developer_tool_check: Option<gpui::Task<()>>,
    floating_bar_generation: u64,
    floating_bar_task: Option<gpui::Task<()>>,
    permission_guide_open: bool,
    permission_guide_dismissed: bool,
    permission_guide_focus: FocusHandle,
    instances_focus: FocusHandle,
    picker_focus: FocusHandle,
    permission_restart_highlighted: bool,
    settings_tab_focus: Vec<FocusHandle>,
    is_dark: bool,
    ui_scale_pct: u16,
    ui_font_preset: UiFontPreset,
    ui_text_smoothing: UiTextSmoothing,
    conversation_steps_mode: ConversationStepsMode,
    sidebar_visible: bool,
    search_visible: bool,
    inspector_visible: bool,
    inspector_tab: InspectorTab,
    inspector_tab_focus: [FocusHandle; InspectorTab::ALL.len()],
    right_wb: right_workbench::RightWorkbench,
    last_viewport_width: f32,
    diff_fullscreen: bool,
    nav_history: Vec<NavEntry>,
    nav_index: usize,
    nav_suppress_record: bool,

    // Catalog & Chat state
    models: Vec<String>,
    attachment_support: HashMap<String, (bool, bool)>,
    models_loading: bool,
    models_error: Option<String>,
    default_model: String,
    default_model_draft: Option<String>,
    selected_model: String,
    chat_models: chat_models::ChatModels,
    task_lists: HashMap<TaskListScope, TaskList>,
    deleting_sessions: HashSet<String>,
    running_sessions: HashSet<String>,
    active_session_cache: HashMap<String, SessionListItem>,
    active_meta_inflight: HashSet<String>,
    archived_active_sessions: HashSet<String>,
    cancelling_sessions: HashSet<String>,
    browser_bridge_connected: Option<bool>,
    browser_bridge_status_unavailable: bool,
    browser_guide_expanded: bool,
    update_quarantine_tip_expanded: bool,
    global_reconnecting: bool,
    subagent_sync_pending: bool,
    pending_steers: HashMap<String, Vec<SteerMessage>>,
    shared: session_runs::SharedRuns,
    message_queue: MessageQueue,
    task_cards: Option<Entity<async_cards::Cards>>,
    side_task_cards: Option<Entity<async_cards::Cards>>,
    automatic_sessions: HashSet<String>,
    pending_questions: HashMap<String, PendingQuestion>,
    question_drafts: HashMap<String, QuestionDraft>,
    question_focus: FocusHandle,
    active_question_focus: Option<String>,
    task_filter: TaskFilter,
    sidebar_group_by: SidebarGroupBy,
    collapsed_sections: BTreeSet<String>,
    pinned_projects: BTreeSet<String>,
    pending_read: Option<String>,
    view_epoch: u64,
    run_stream_gen: u64,
    session_loading: bool,
    loading_session_id: Option<String>,
    database_encrypted: bool,
    database_progress: Option<&'static str>,
    settings_saving: bool,
    settings_saving_inline: bool,
    gemini_mode_draft: Option<bool>,
    openai_oauth_mode_draft: Option<bool>,
    openai_oauth_busy: bool,
    openai_oauth_authorize_url: Option<String>,
    current_vm: SessionViewModel,
    compacting_sessions: HashSet<String>,
    rolling_back_sessions: HashSet<String>,
    run_notices: HashMap<String, String>,
    expanded_thinking: HashSet<String>,
    work: work_panel::WorkPanel,
    expanded_tools: HashSet<String>,
    activity_overrides: ActivityOverrides,
    expanded_skills: HashSet<String>,
    pending_attachments: Vec<PendingAttachment>,
    uploading_attachments: usize,
    attachment_focus: Option<AttachmentTarget>,
    pasted_image_seq: u64,
    composer_session: String,
    drafts: HashMap<String, (String, Vec<PendingAttachment>)>,
    reset_composer: bool,
    pending_composer_insert: Option<String>,
    pending_rollback_restore: HashMap<String, ComposerDraft>,
    timeline_scroll: ScrollHandle,
    follow_output: bool,
    timeline_scrollbar_used: Rc<std::cell::Cell<bool>>,
    timeline_context_menu_open: Rc<std::cell::Cell<bool>>,
    timeline_plan_cache: TimelinePlanCache,
    stream_frame: Entity<()>,
    window_visible: bool,
    window_visible_flag: Arc<AtomicBool>,
    window_visible_notify: Arc<tokio::sync::Notify>,
    hidden_ui_dirty: bool,
    hidden_refresh_sessions: bool,
    hidden_refresh_git: bool,
    hidden_refresh_mgmt: bool,

    // Projects, Workspace & Git inspector state
    projects: Vec<Project>,
    projects_loaded: bool,
    projects_error: Option<String>,
    projects_generation: u64,
    pending_restore_project: Option<String>,
    selected_project: String,
    collapsed_projects: BTreeSet<String>,
    agent_steps: AgentSteps,
    agent_status: AgentStatus,
    agent_usage: HashMap<(String, String, String), ReplyUsage>,
    agent_compaction: HashMap<(String, String, String), SubagentCompactionStatus>,
    selected_agent: Option<(String, String, String)>,
    workspace: WorkspacePreview,
    workspace_loading: bool,
    context_request: u64,
    git_loading: bool,
    selected_diff_path: String,
    selected_diff: Option<WorkspaceGitDiff>,
    diff_loading: bool,
    project_edit_id: String,
    pending_project_name: Option<String>,
    project_roots: Vec<String>,
    project_name: Entity<InputState>,
    project_saving: bool,

    // Management data
    settings: PublicSettings,
    autostart_status: AutostartStatus,
    feishu_status: FeishuRuntimeStatus,
    feishu_bind: FeishuBindStatus,
    weixin_status: WeixinRuntimeStatus,
    weixin_login: Option<WeixinLoginState>,
    weixin_qr_image: Option<std::sync::Arc<gpui::Image>>,
    weixin_qr_url: String,
    weixin_poll_task: Option<gpui::Task<()>>,
    schedules: Vec<ScheduleView>,
    schedule_draft_kind: String,
    schedule_weekday: i32,
    schedule_validation: bool,
    keys_to_clear: HashSet<String>,
    memories: Vec<MemoryEntryView>,
    memories_version: u64,
    memory_workspace: MemoryWorkspaceState,
    memory_request: u64,
    memory_search_request: u64,
    memory_search_task: Option<gpui::Task<()>>,
    allow_unbound_dm_draft: bool,
    remote_status: RemoteRuntimeStatus,
    remote_enabled_draft: bool,
    remote_terminal_draft: bool,
    remote_tunnel_enabled_draft: bool,
    remote_revealed: Option<RemoteTokenReveal>,
    remote_relay_qr_image: Option<std::sync::Arc<gpui::Image>>,
    remote_lan_qr_image: Option<std::sync::Arc<gpui::Image>>,
    remote_relay_pairing_open: bool,
    remote_lan_pairing_open: bool,
    remote_token_open: bool,
    remote_clear_access_token: bool,
    remote_sensitive_generation: u64,
    remote_pairing_seq: u64,

    // Inputs
    search: QuickSearch,
    list_generation: u64,
    reads: Reads,
    composer_input: Entity<TextareaState>,
    slash_menu: SlashCommandMenu,
    settings_inputs: SettingsInputs,

    // Feedback banner & image lightbox
    banner_message: Option<String>,
    action_banners: Vec<(String, BannerAction)>,
    toast: Option<String>,
    toast_timer: Option<gpui::Task<()>>,
    image_viewer: Option<ImageViewerState>,
    image_feedback: Option<String>,
    image_viewer_focus: FocusHandle,
    image_viewer_focus_pending: bool,
    image_viewer_return_focus: Option<FocusHandle>,
    session_image_cache: Entity<TukaImageCache>,
    session_image_cache_scope: String,
    subagent_image_cache: Entity<TukaImageCache>,
    subagent_image_cache_scope: Option<(String, String, String)>,
    viewer_image_cache: Entity<TukaImageCache>,
    viewer_prewarm_until: Option<std::time::Instant>,
    viewer_prewarm_cleanup: Option<gpui::Task<()>>,
    pending_viewer_open: Option<gpui::Task<()>>,
    pending_viewer_open_seq: u64,
    bg_tokio_tasks: Vec<tokio::task::JoinHandle<()>>,
    _bg_tasks: Vec<gpui::Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Drop for TukaApp {
    fn drop(&mut self) {
        self.api.cancel_callback();
        if self.floating_bar_task.take().is_some() {
            macos_permissions::hide_floating_drag_bar();
        }
        for handle in self.bg_tokio_tasks.drain(..) {
            handle.abort();
        }
    }
}

impl TukaApp {
    pub fn new(
        rt: tokio::runtime::Handle,
        sidecar: SidecarManager,
        api: ApiClient,
        updater: UpdateManager,
        (preferences, preferences_path): (DesktopPreferences, PathBuf),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut app = Self::build_workspace(
            rt, sidecar, api, updater, (preferences, Some(preferences_path)), window, cx,
        );
        app.bootstrap_data(window, cx);
        app.start_global_event_listener(cx);
        if app.macos_permissions.supported {
            let initial_permissions = app.macos_permissions.clone();
            app.rt.spawn_blocking(move || {
                macos_permissions::record_observed_permissions(&initial_permissions);
            });
        }
        let mut update_rx = app.updater.subscribe();
        let update_watch_task = cx.spawn(async move |this, cx| {
            loop {
                if update_rx.changed().await.is_err() {
                    break;
                }
                let next = update_rx.borrow_and_update().clone();
                if this
                    .update(cx, |this, cx| {
                        if this.update_snapshot != next {
                            this.update_snapshot = next;
                            this.notify_if_visible(cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        app._bg_tasks.push(update_watch_task);
        let clock_task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(60))
                    .await;
                if this
                    .update(cx, |this, cx| {
                        this.refresh_opencode_usage(UsageRefresh::Automatic, cx);
                        this.refresh_codex_usage(UsageRefresh::Automatic, cx);
                        this.notify_if_visible(cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        app._bg_tasks.push(clock_task);
        app
    }

    fn build_workspace(
        rt: tokio::runtime::Handle,
        sidecar: SidecarManager,
        api: ApiClient,
        updater: UpdateManager,
        (preferences, preferences_path): (DesktopPreferences, Option<PathBuf>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = QuickSearch::new(window, cx);
        let composer_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 7)
                .submit_on_enter(true)
                .placeholder("输入任务指令，粘贴图片、代码或报错信息…")
        });
        let settings_inputs = SettingsInputs::new(window, cx);
        let project_name = cx.new(|cx| {
            InputState::new(window, cx).placeholder("留空则自动使用主目录名称（如 tuka）")
        });

        let mut subs = Vec::new();
        #[cfg(target_os = "macos")]
        subs.push(
            cx.observe_global::<notification_permission::Permission>(|this, cx| {
                if this.active_page == ActivePage::Settings
                    && this.settings_tab == SettingsTab::Workspace
                {
                    this.notify_if_visible(cx);
                }
            }),
        );
        #[cfg(windows)]
        subs.push(cx.observe_global::<win_notifications::Status>(|this, cx| {
            if this.active_page == ActivePage::Settings
                && this.settings_tab == SettingsTab::Workspace
            {
                this.notify_if_visible(cx);
            }
        }));
        subs.push(cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                crate::window_host::activated(this.api.remote_id(), cx);
                #[cfg(windows)]
                if this.active_page == ActivePage::Settings
                    && this.settings_tab == SettingsTab::Workspace
                {
                    win_notifications::refresh(cx);
                }
            }
            if window.is_window_active() && this.macos_permissions.supported {
                this.cancel_floating_drag_bar();
                this.refresh_macos_permissions(cx);
            } else {
                cx.notify();
            }
        }));
        subs.push(cx.subscribe_in(
            &project_name,
            window,
            |this, _, event: &InputEvent, _, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. }
                    if this.active_page == ActivePage::Projects
                        && !this.project_saving
                        && !this.project_roots.is_empty() =>
                {
                    this.save_project(cx);
                }
                _ => {}
            },
        ));
        subs.push(cx.subscribe_in(
            &composer_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                match event {
                    InputEvent::Change => this.on_composer_input_changed(cx),
                    InputEvent::Blur => this.slash_menu.reset(),
                    InputEvent::PressEnter { shift, secondary } if !shift => {
                        if !*secondary && this.execute_selected_slash_command(window, cx) {
                            return;
                        }
                        this.submit_current_message(*secondary, window, cx);
                    }
                    _ => {}
                }
                cx.notify();
            },
        ));

        // Subscribe only to InputEvent::Change instead of cx.observe(...) so cursor blinking
        // (~2Hz) and selection/caret movement never trigger full-window TukaApp re-renders.
        for input in [
            &settings_inputs.deepseek_key,
            &settings_inputs.deepseek_base,
            &settings_inputs.openai_key,
            &settings_inputs.openai_base,
            &settings_inputs.openai_model,
            &settings_inputs.openai_oauth_model,
            &settings_inputs.opencode_key,
            &settings_inputs.opencode_model,
            &settings_inputs.grok_key,
            &settings_inputs.grok_base,
            &settings_inputs.grok_model,
            &settings_inputs.google_ai_studio_key,
            &settings_inputs.google_ai_studio_model,
            &settings_inputs.gemini_key,
            &settings_inputs.gemini_base,
            &settings_inputs.gemini_model,
            &settings_inputs.gemini_project,
            &settings_inputs.gemini_location,
            &settings_inputs.gemini_credentials_file,
            &settings_inputs.feishu_app_id,
            &settings_inputs.feishu_app_secret,
            &settings_inputs.feishu_allowed_groups,
            &settings_inputs.remote_addr,
            &settings_inputs.remote_public_url,
            &settings_inputs.remote_relay_url,
            &settings_inputs.remote_relay_access_token,
            &settings_inputs.sched_name,
            &settings_inputs.sched_time,
            &settings_inputs.idle_compaction_minutes,
            &settings_inputs.idle_compaction_min_tokens,
        ] {
            subs.push(
                cx.subscribe_in(input, window, |this, _, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change)
                        && this.active_page == ActivePage::Settings
                    {
                        cx.notify();
                    }
                },
            ));
        }
        for input in [
            &settings_inputs.memory_name,
            &settings_inputs.memory_summary,
            &settings_inputs.memory_scope,
        ] {
            subs.push(cx.subscribe_in(
                input,
                window,
                |this, _, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.memory_workspace
                            .recompute_edit_metrics(&this.settings_inputs, cx);
                        if this.active_page == ActivePage::Settings
                            && this.settings_tab == SettingsTab::Memory
                        {
                            cx.notify();
                        }
                    }
                },
            ));
        }
        subs.push(cx.subscribe_in(
            &settings_inputs.memory_search,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.on_memory_search_changed(cx);
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &settings_inputs.memory_editor,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.memory_workspace
                        .recompute_edit_metrics(&this.settings_inputs, cx);
                    if this.active_page == ActivePage::Settings
                        && this.settings_tab == SettingsTab::Memory
                    {
                        cx.notify();
                    }
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &settings_inputs.sched_prompt,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change)
                    && this.active_page == ActivePage::Settings
                {
                    cx.notify();
                }
            },
        ));

        let focus_handle = cx.focus_handle();
        let image_viewer_focus = cx.focus_handle();
        let session_image_cache = TukaImageCache::new_thumbnail(cx);
        let subagent_image_cache = TukaImageCache::new_thumbnail(cx);
        let viewer_image_cache = TukaImageCache::new_windowed_full_res(3, cx);
        subs.push(cx.observe_window_bounds(window, |_, _, cx| cx.notify()));
        subs.push(
            cx.observe_window_visibility(window, |this, visibility, _, cx| {
            this.handle_window_visibility_change(visibility.is_visible(), cx);
            }),
        );
        let window_visible = window.is_visible();
        let window_visible_flag = Arc::new(AtomicBool::new(window_visible));
        let window_visible_notify = Arc::new(tokio::sync::Notify::new());
        let update_snapshot = updater.snapshot();
        let auto_check_updates = preferences.auto_check_updates;
        let auto_download_updates = preferences.auto_download_updates;
        let update_download_source = preferences.update_download_source;
        let skipped_update_version = preferences.skipped_update_version.clone();
        let pending_restore_project =
            (!preferences.last_project_id.is_empty()).then(|| preferences.last_project_id.clone());
        let database_encrypted = api.is_managed_local()
            && crate::database::encrypted(std::path::Path::new(&api.endpoint().data_dir));
        let mut app = Self {
            database_encrypted,
            database_progress: None,
            picker: None,
            instances: Default::default(),
            restored_questions: Default::default(),
            rt,
            sidecar,
            api,
            updater,
            update_snapshot,
            update_banner_dismissed_tag: None,
            macos_translocation_banner_visible:
                crate::updater::is_running_from_translocated_macos_app(),
            auto_check_updates,
            auto_download_updates,
            update_download_source,
            skipped_update_version,
            focus_handle,
            window_handle: window.window_handle(),
            opened_at: Instant::now(),
            active_page: ActivePage::Chat,
            mcp_panel: Default::default(),
            settings_tab: SettingsTab::Models,
            macos_permissions: macos_permissions::check_permissions(),
            developer_tool_status: DeveloperToolStatus::Checking,
            #[cfg(target_os = "macos")]
            developer_tool_check: None,
            floating_bar_generation: 0,
            floating_bar_task: None,
            permission_guide_open: false,
            permission_guide_dismissed: false,
            permission_guide_focus: cx.focus_handle(),
            instances_focus: cx.focus_handle(),
            picker_focus: cx.focus_handle(),
            permission_restart_highlighted: false,
            settings_tab_focus: SettingsTab::all()
                .iter()
                .map(|_| cx.focus_handle())
                .collect(),
            is_dark: cx.theme().mode.is_dark(),
            ui_scale_pct: normalize_ui_scale_pct(preferences.ui_scale_pct),
            ui_font_preset: preferences.ui_font_preset,
            ui_text_smoothing: preferences.ui_text_smoothing,
            conversation_steps_mode: preferences.conversation_steps_mode,
            sidebar_visible: true,
            search_visible: false,
            inspector_visible: false,
            inspector_tab: InspectorTab::Changes,
            inspector_tab_focus: InspectorTab::ALL.map(|_| cx.focus_handle()),
            right_wb: right_workbench::RightWorkbench::new(window, cx),
            last_viewport_width: 1360.0,
            diff_fullscreen: false,
            nav_history: vec![NavEntry::Home {
                project_id: String::new(),
            }],
            nav_index: 0,
            nav_suppress_record: false,
            models: Vec::new(),
            attachment_support: HashMap::new(),
            models_loading: true,
            models_error: None,
            default_model: String::new(),
            default_model_draft: None,
            selected_model: String::new(),
            chat_models: Default::default(),
            task_lists: HashMap::new(),
            deleting_sessions: HashSet::new(),
            running_sessions: HashSet::new(),
            active_session_cache: HashMap::new(),
            active_meta_inflight: HashSet::new(),
            archived_active_sessions: HashSet::new(),
            cancelling_sessions: HashSet::new(),
            browser_bridge_connected: None,
            browser_bridge_status_unavailable: false,
            browser_guide_expanded: false,
            update_quarantine_tip_expanded: false,
            global_reconnecting: false,
            subagent_sync_pending: false,
            pending_steers: HashMap::new(),
            shared: Default::default(),
            message_queue: MessageQueue::default(),
            task_cards: None,
            side_task_cards: None,
            automatic_sessions: HashSet::new(),
            pending_questions: HashMap::new(),
            question_drafts: HashMap::new(),
            question_focus: cx.focus_handle(),
            active_question_focus: None,
            task_filter: TaskFilter::Active,
            sidebar_group_by: preferences.sidebar_group_by,
            collapsed_sections: preferences.sidebar_collapsed_sections.clone(),
            pinned_projects: preferences.sidebar_pinned_projects.clone(),
            pending_read: None,
            view_epoch: 0,
            run_stream_gen: 0,
            session_loading: false,
            loading_session_id: None,
            settings_saving: false,
            settings_saving_inline: false,
            gemini_mode_draft: None,
            openai_oauth_mode_draft: None,
            openai_oauth_busy: false,
            openai_oauth_authorize_url: None,
            current_vm: SessionViewModel::default(),
            compacting_sessions: HashSet::new(),
            rolling_back_sessions: HashSet::new(),
            run_notices: HashMap::new(),
            expanded_thinking: HashSet::new(),
            work: Default::default(),
            expanded_tools: HashSet::new(),
            activity_overrides: HashMap::new(),
            expanded_skills: HashSet::new(),
            pending_attachments: Vec::new(),
            uploading_attachments: 0,
            attachment_focus: None,
            pasted_image_seq: 0,
            composer_session: String::new(),
            drafts: HashMap::new(),
            reset_composer: false,
            pending_composer_insert: None,
            pending_rollback_restore: HashMap::new(),
            timeline_scroll: ScrollHandle::new(),
            follow_output: true,
            timeline_scrollbar_used: Rc::new(std::cell::Cell::new(false)),
            timeline_context_menu_open: Rc::new(std::cell::Cell::new(false)),
            timeline_plan_cache: TimelinePlanCache::default(),
            stream_frame: cx.new(|_| ()),
            window_visible,
            window_visible_flag,
            window_visible_notify,
            hidden_ui_dirty: false,
            hidden_refresh_sessions: false,
            hidden_refresh_git: false,
            hidden_refresh_mgmt: false,
            projects: Vec::new(),
            projects_loaded: false,
            projects_error: None,
            projects_generation: 0,
            pending_restore_project,
            selected_project: String::new(),
            collapsed_projects: preferences.sidebar_collapsed_projects.clone(),
            agent_steps: HashMap::new(),
            agent_status: HashMap::new(),
            agent_usage: HashMap::new(),
            agent_compaction: HashMap::new(),
            selected_agent: None,
            workspace: WorkspacePreview::default(),
            workspace_loading: false,
            terminal: terminals::Panel::default(),
            context_request: 0,
            git_loading: false,
            selected_diff_path: String::new(),
            selected_diff: None,
            diff_loading: false,
            project_edit_id: String::new(),
            pending_project_name: None,
            project_roots: Vec::new(),
            project_name,
            project_saving: false,
            settings: PublicSettings::default(),
            autostart_status: crate::autostart::status(),
            feishu_status: FeishuRuntimeStatus::default(),
            feishu_bind: FeishuBindStatus::default(),
            weixin_status: WeixinRuntimeStatus::default(),
            weixin_login: None,
            weixin_qr_image: None,
            weixin_qr_url: String::new(),
            weixin_poll_task: None,
            schedules: Vec::new(),
            schedule_draft_kind: "daily".into(),
            schedule_weekday: 1,
            schedule_validation: false,
            keys_to_clear: HashSet::new(),
            memories: Vec::new(),
            memories_version: 0,
            memory_workspace: MemoryWorkspaceState::new(),
            memory_request: 0,
            memory_search_request: 0,
            memory_search_task: None,
            allow_unbound_dm_draft: false,
            remote_status: RemoteRuntimeStatus::default(),
            remote_enabled_draft: false,
            remote_terminal_draft: true,
            remote_tunnel_enabled_draft: false,
            remote_revealed: None,
            remote_relay_qr_image: None,
            remote_lan_qr_image: None,
            remote_relay_pairing_open: false,
            remote_lan_pairing_open: false,
            remote_token_open: false,
            remote_clear_access_token: false,
            remote_sensitive_generation: 0,
            remote_pairing_seq: 0,
            #[cfg(all(debug_assertions, feature = "ui-driver"))]
            driver: None,
            search,
            list_generation: 0,
            reads: Reads::default(),
            composer_input,
            slash_menu: SlashCommandMenu::default(),
            settings_inputs,
            banner_message: None,
            action_banners: Vec::new(),
            toast: None,
            toast_timer: None,
            image_viewer: None,
            image_feedback: None,
            image_viewer_focus,
            image_viewer_focus_pending: false,
            image_viewer_return_focus: None,
            session_image_cache,
            session_image_cache_scope: String::new(),
            subagent_image_cache,
            subagent_image_cache_scope: None,
            viewer_image_cache,
            viewer_prewarm_until: None,
            viewer_prewarm_cleanup: None,
            pending_viewer_open: None,
            pending_viewer_open_seq: 0,
            preferences,
            preferences_path,
            preferences_save: None,
            bg_tokio_tasks: Vec::new(),
            _bg_tasks: Vec::new(),
            _subscriptions: subs,
        };

        CopyFeedback::register(cx.entity().downgrade(), cx);
        let window_id = window.window_handle().window_id();
        let md_owner = cx.entity().downgrade();
        crate::ui::markdown_view::MarkdownLinkHandlers::register(
            window_id,
            Rc::new(move |path, fallback_path, _window, cx| {
                let _ = md_owner.update(cx, |this, cx| {
                    this.open_markdown_preview_tab_with_fallback(path, fallback_path, cx);
                });
            }),
            cx,
        );
        app._subscriptions.push(cx.on_release(move |_, cx| {
            crate::ui::markdown_view::MarkdownLinkHandlers::unregister(window_id, cx);
        }));
        app.composer_input.focus_handle(cx).focus(window, cx);
        app
    }

    #[cfg(feature = "timeline-bench")]
    pub(crate) fn replay_workspace(
        vm: SessionViewModel,
        scroll: ScrollHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let sidecar = SidecarManager::new_unmanaged_for_test("http://127.0.0.1:1");
        let api = ApiClient::new(sidecar.endpoint());
        let rt = tokio::runtime::Handle::current();
        // The disabled updater probes its data path on construction. Never reuse
        // a PID-based path: a previous replay may have left settings there.
        let dir = std::env::temp_dir().join(format!("tuka-replay-{:032x}", rand::random::<u128>()));
        let updater = UpdateManager::new(rt.clone(), dir, crate::updater::UpdateSettings {
            auto_check: false,
            auto_download: false,
            ..Default::default()
        });
        let mut app = Self::build_workspace(
            rt, sidecar, api, updater, (Default::default(), None), window, cx,
        );
        if std::env::var_os("TUKA_BENCH_NEUTRAL").is_some() {
            app.focus_handle.focus(window, cx);
        }
        app.sidebar_visible = false;
        app.inspector_visible = false;
        app.current_vm = vm;
        app.timeline_scroll = scroll;
        app.macos_permissions = Default::default();
        app.session_loading = false;
        app.models_loading = false;
        app
    }

    #[cfg(feature = "timeline-bench")]
    pub(crate) fn replay_image_bytes(&self, cx: &App) -> usize {
        self.session_image_cache.read(cx).total_decoded_bytes()
    }

    #[cfg(feature = "timeline-bench")]
    pub(crate) fn replay_composer_focused(&self, window: &Window, cx: &App) -> bool {
        self.composer_input.focus_handle(cx).is_focused(window)
    }

    #[cfg(feature = "timeline-bench")]
    pub(crate) fn replay_edit(&self, value: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.composer_input.update(cx, |s, cx| s.set_value(value.to_string(), window, cx));
        cx.notify();
    }

    #[cfg(feature = "timeline-bench")]
    pub(crate) fn replay_list(&self) -> Option<&gpui::ListState> {
        self.timeline_plan_cache.rows.state.as_ref()
    }

    #[cfg(feature = "timeline-bench")]
    pub(crate) fn replay_change(
        &mut self,
        change: impl FnOnce(&mut SessionViewModel),
        cx: &mut Context<Self>,
    ) {
        let rev = self.current_vm.revision();
        let old = self.current_vm.session_id.clone();
        change(&mut self.current_vm);
        if self.current_vm.session_id != old {
            self.follow_output = true;
            self.timeline_scroll.scroll_to_bottom();
            cx.notify();
        } else {
            self.notify_stream(rev, cx);
        }
    }

    fn notify_stream(&mut self, before: u64, cx: &mut Context<Self>) {
        if virtual_enabled()
            && !self.follow_output
            && self.active_page == ActivePage::Chat
            && !self.diff_fullscreen
            && self.current_vm.only_tail_text_since(before)
            && self
                .timeline_plan_cache
                .rows
                .tail_below_viewport(&self.current_vm, cx)
        {
            // Schedule layout (including row planning and the scrollbar) without
            // invalidating the cached history or masking unrelated owner notifications.
            self.stream_frame.update(cx, |_, cx| cx.notify());
        } else {
            cx.notify();
        }
    }

    fn notify_if_visible(&mut self, cx: &mut Context<Self>) {
        if self.window_visible {
            cx.notify();
        } else {
            self.hidden_ui_dirty = true;
        }
    }

    fn refresh_sessions_if_visible(&mut self, cx: &mut Context<Self>) {
        if self.window_visible {
            self.load_sessions(Intent::Changed, cx);
        } else {
            self.hidden_refresh_sessions = true;
        }
    }

    fn view_key(&self) -> ViewKey {
        ViewKey {
            target: self.api.read_generation(),
            page: self.active_page,
            tab: (self.active_page == ActivePage::Settings).then_some(self.settings_tab),
            epoch: self.view_epoch,
            project: self.selected_project.clone(),
            session: self.current_vm.session_id.clone(),
        }
    }

    fn refresh_git_status_if_visible(&mut self, cx: &mut Context<Self>) {
        if self.window_visible {
            self.load_git_status(Intent::Changed, cx);
        } else {
            self.hidden_refresh_git = true;
        }
    }

    fn refresh_management_tabs_if_visible(&mut self, cx: &mut Context<Self>) {
        if self.window_visible {
            self.load_management_tabs(Intent::Changed, cx);
        } else {
            self.hidden_refresh_mgmt = true;
        }
    }

    fn handle_window_visibility_change(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.window_visible == visible {
            return;
        }
        self.window_visible = visible;
        if !visible {
            self.suspend_readers();
            self.task_cards = None;
            self.side_task_cards = None;
            self.terminal.detach(cx);
        } else {
            cx.notify();
        }
        self.window_visible_flag.store(visible, Ordering::Relaxed);
        if visible {
            self.window_visible_notify.notify_waiters();
            self.sync_runs(cx);
            self.repair_subagents(cx);
            self.sync_inspected_shell_task(cx);
            self.refresh_opencode_usage(UsageRefresh::PageOpen, cx);
            self.refresh_codex_usage(UsageRefresh::PageOpen, cx);
            if std::mem::take(&mut self.hidden_refresh_sessions) {
                self.load_sessions(Intent::Changed, cx);
            }
            if std::mem::take(&mut self.hidden_refresh_git) {
                self.load_git_status(Intent::Changed, cx);
            }
            if std::mem::take(&mut self.hidden_refresh_mgmt) {
                self.load_management_tabs(Intent::Changed, cx);
            }
            if std::mem::take(&mut self.hidden_ui_dirty) {
                cx.notify();
            }
        }
    }

    fn current_preferences(&self, window: &Window) -> DesktopPreferences {
        let mut next = self.preferences.clone();
        next.dark = self.is_dark;
        next.right_workbench_ratio = self.effective_workbench_ratio();
        next.ui_scale_pct = self.ui_scale_pct;
        next.ui_font_preset = self.ui_font_preset;
        next.ui_text_smoothing = self.ui_text_smoothing;
        next.conversation_steps_mode = self.conversation_steps_mode;
        next.auto_check_updates = self.auto_check_updates;
        next.auto_download_updates = self.auto_download_updates;
        next.update_download_source = self.update_download_source;
        next.skipped_update_version = self.skipped_update_version.clone();
        next.sidebar_group_by = self.sidebar_group_by;
        next.sidebar_collapsed_projects = self.collapsed_projects.clone();
        next.sidebar_collapsed_sections = self.collapsed_sections.clone();
        next.sidebar_pinned_projects = self.pinned_projects.clone();
        next.last_project_id = self
            .pending_restore_project
            .clone()
            .unwrap_or_else(|| self.selected_project.clone());
        next.capture_bounds(window.window_bounds());
        next
    }

    pub fn request_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.activate_window();
        if self.busy_for_close() {
            self.set_banner(
                "请等待保存、上传、回滚、重启或消息提交确认完成后再退出",
                true,
                cx,
            );
            return;
        }
        if self.confirm_discard(|this, window, cx| this.request_quit(window, cx), cx) {
            return;
        }
        let current = cx.entity().entity_id();
        let pending = cx.global::<crate::MainWindowHost>().windows.slots.iter()
            .filter(|slot| slot.view.entity_id() != current)
            .find(|slot| {
                let app = slot.view.read(cx);
                app.is_dirty(cx) || app.busy_for_close()
            })
            .map(|slot| (slot.window, slot.view.clone()));
        if let Some((other, view)) = pending {
            cx.defer(move |cx| {
                let _ = other.update(cx, |_, window, cx| {
                    view.update(cx, |app, cx| app.request_quit(window, cx))
                });
            });
            return;
        }
        self.save_window_preferences(window, false, cx);
        self.clear_remote_sensitive();
        crate::quit_with_terminals(cx, false);
    }

    pub(crate) fn active_remote_sessions(&self) -> HashSet<String> {
        self.running_sessions.iter().chain(self.pending_questions.keys()).cloned().collect()
    }

    pub fn confirm_close(&mut self, cx: &mut Context<Self>) -> bool {
        if self.busy_for_close() {
            self.set_banner(
                "请等待保存、上传、回滚、重启或消息提交确认完成后再退出",
                true,
                cx,
            );
            return true;
        }
        self.confirm_discard(|this, window, cx| this.request_quit(window, cx), cx)
    }

    fn sync_global_preferences(&self, next: &DesktopPreferences, cx: &mut Context<Self>) {
        use gpui::BorrowAppContext;
        if !cx.has_global::<crate::MainWindowHost>() {
            return;
        }
        let current = cx.entity().entity_id();
        cx.update_global::<crate::MainWindowHost, _>(|host, cx| {
            #[cfg(windows)]
            let previous = host.windows.prefs.notifications;
            if !host.windows.prefs.merge_global(next) {
                return;
            }
            #[cfg(windows)]
            if previous != next.notifications {
                host.notification_policy
                    .changed(previous, next.notifications);
                cx.global_mut::<win_notifications::Bridge>()
                    .apply_preferences(previous, next.notifications);
                host.sync_local_notifications();
            }
            // GPUI serializes writers. Preserve the local window's independent state on disk.
            let mut local = DesktopPreferences::load(&host.preferences_path);
            local.merge_global(next);
            if let Err(error) = local.save(&host.preferences_path) {
                tracing::warn!(%error,"saving shared preferences failed")
            }
            for slot in &host.windows.slots {
                if slot.view.entity_id() == current {
                    continue;
                }
                let appearance = slot.view.update(cx, |other, cx| {
                    let changed = other.is_dark != next.dark
                        || other.ui_scale_pct != next.ui_scale_pct
                        || other.ui_font_preset != next.ui_font_preset
                        || other.ui_text_smoothing != next.ui_text_smoothing;
                    other.preferences.merge_global(next);
                    other.is_dark = next.dark;
                    other.ui_scale_pct = next.ui_scale_pct;
                    other.ui_font_preset = next.ui_font_preset;
                    other.ui_text_smoothing = next.ui_text_smoothing;
                    other.auto_check_updates = next.auto_check_updates;
                    other.auto_download_updates = next.auto_download_updates;
                    other.update_download_source = next.update_download_source;
                    other.skipped_update_version = next.skipped_update_version.clone();
                    cx.notify();
                    changed
                });
                if appearance {
                    let win = slot.window;
                    let view = slot.view.downgrade();
                    cx.defer(move |cx| {
                        let _ = win.update(cx, |_, w, cx| {
                            let _ = view.update(cx, |a, cx| a.apply_appearance(w, cx));
                        });
                    });
                }
            }
        });
    }
    fn persist_preferences(&self) {
        if let Some(path) = &self.preferences_path
            && let Err(error) = self.preferences.save(path)
        {
            tracing::warn!(%error, "saving desktop UI preferences failed");
        }
    }

    pub fn save_window_preferences(
        &mut self,
        window: &Window,
        show_tray_hint: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut next = self.current_preferences(window);
        let show_hint = show_tray_hint && !next.tray_hint_shown;
        next.tray_hint_shown |= show_hint;
        self.sync_global_preferences(&next, cx);
        self.preferences = next;
        self.preferences_save = None;
        self.persist_preferences();
        show_hint
    }

    /// Releases decoded image caches and raw URI bytes when the window is hidden or dismissed to
    /// the system tray/menu bar so background memory stays minimal.
    pub fn release_background_caches(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal.detach(cx);
        self.cancel_pending_viewer_open();
        self.image_viewer = None;
        self.image_viewer_focus_pending = false;
        self.viewer_image_cache.update(cx, |cache, cx| {
            cache.clear(window, cx);
            cache.reset_raw_bytes();
        });
        self.subagent_image_cache
            .update(cx, |cache, cx| cache.clear(window, cx));
        self.session_image_cache
            .update(cx, |cache, cx| cache.clear(window, cx));
        self.subagent_image_cache_scope = None;
        self.clear_remote_sensitive();
        cx.notify();
    }

    fn invalidate_pairing(&mut self) {
        self.remote_pairing_seq = self.remote_pairing_seq.wrapping_add(1);
        self.remote_revealed = None;
        self.remote_relay_qr_image = None;
        self.remote_lan_qr_image = None;
        self.remote_relay_pairing_open = false;
        self.remote_lan_pairing_open = false;
        self.remote_token_open = false;
    }

    fn maybe_clear_remote_pairing(&mut self) {
        if !self.remote_relay_pairing_open
            && !self.remote_lan_pairing_open
            && !self.remote_token_open
        {
            self.invalidate_pairing();
        }
    }

    fn clear_remote_sensitive(&mut self) {
        self.mcp_panel.clear();
        self.remote_sensitive_generation = self.remote_sensitive_generation.wrapping_add(1);
        self.invalidate_pairing();
    }

    /// Captures lightweight session & draft state before destroying the window on close-to-tray.
    pub fn capture_reopen_state(&self, cx: &App) -> WindowReopenState {
        let mut questions = self.restored_questions.clone();
        for (k, v) in &self.question_drafts {
            questions.insert(
                k.clone(),
                (
                    v.active_index,
                    v.selections.clone(),
                    v.custom_inputs
                        .iter()
                        .map(|(id, e)| (id.clone(), e.read(cx).value().to_string()))
                        .collect(),
                ),
            );
        }
        WindowReopenState {
            sidebar_visible: self.sidebar_visible,
            workbench: self.right_wb.snapshot(cx),
            terminal_drafts: self.terminal.park(cx),
            queue: self.message_queue.parked(),
            shared_target: self.api.remote_id().to_owned(),
            shared_pending: self.shared.pending.clone(),
            shared_leases: self.shared.leases.clone(),
            shared_edit_sessions: self.shared.edit_sessions.clone(),
            shared_edits: self
                .shared
                .editors
                .iter()
                .map(|(k, v)| (k.clone(), v.read(cx).value().to_string()))
                .collect(),
            questions,
            restart: self.instances.restart,
            session_id: if self.right_wb.restoring {
                self.right_wb.session_scope.clone()
            } else {
                self.current_vm.session_id.clone()
            },
            selected_project: if !self.projects_loaded && self.selected_project.is_empty() {
                self.pending_restore_project.clone().unwrap_or_default()
            } else {
                self.selected_project.clone()
            },
            composer_key: if self.right_wb.restoring {
                self.composer_session.clone()
            } else {
                self.current_composer_key()
            },
            composer_text: self.composer_input.read(cx).value().to_string(),
            pending_attachments: self.pending_attachments.clone(),
            drafts: self.drafts.clone(),
        }
    }

    /// Restores session & draft state when reopening the window from the tray/menu bar/Dock.
    pub fn restore_reopen_state(
        &mut self,
        state: WindowReopenState,
        notification_session: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sidebar_visible = state.sidebar_visible;
        self.terminal.restore(state.terminal_drafts, window, cx);
        self.shared = Default::default();
        if state.shared_target == self.api.remote_id() {
            self.shared.pending = state.shared_pending;
            self.shared.leases = state.shared_leases;
            self.shared.edit_sessions = state.shared_edit_sessions;
            for (id, text) in state.shared_edits {
                if let Some(sid) = self.shared.edit_sessions.get(&id).cloned() {
                    self.open_shared_editor(&sid, &id, text, window, cx);
                }
            }
            self.reconcile_shared(cx);
        }
        self.message_queue = state.queue;
        self.restored_questions = state.questions;
        self.instances.restart = state.restart;
        self.selected_project = state.selected_project;
        self.pending_restore_project = None;
        if notification_session
            .as_ref()
            .is_none_or(|sid| sid == &state.session_id)
        {
            self.restore_workbench(state.workbench, window, cx);
        } else {
            self.restore_workbench_parked(state.workbench, window, cx);
        }
        if let Some(NavEntry::Home { project_id }) = self.nav_history.get_mut(self.nav_index) {
            *project_id = self.selected_project.clone();
        }
        self.drafts = state.drafts;
        self.composer_session = state.composer_key;
        self.pending_attachments = state.pending_attachments;
        if !state.composer_text.is_empty() {
            self.composer_input
                .update(cx, |s, cx| s.set_value(state.composer_text, window, cx));
        }
        // Preserve the previous composer's ownership, but only replay the target.
        #[cfg(all(target_os = "macos", feature = "timeline-bench"))]
        if crate::terminal_lab::active() {
            return; // The isolated window already has its offline transcript.
        }
        if let Some(session_id) = notification_session {
            self.open_session_from_notification(session_id, cx);
        } else if !state.session_id.is_empty() {
            self.reload_session(state.session_id, None, cx);
        } else {
            self.refresh_workspace(cx);
        }
    }

    #[cfg(windows)]
    pub fn is_reading_session(&self, session: &str) -> bool {
        self.active_page == ActivePage::Chat
            && self.current_vm.session_id == session
            && !self.session_loading
            && !self.diff_fullscreen
            && self.picker.is_none()
            && !self.work_reader_open()
            && self.image_viewer.is_none()
            && !self.search_visible
            && !self.instances.visible
    }

    /// Opens the conversation targeted by a clicked desktop notification.
    pub fn open_session_from_notification(&mut self, session_id: String, cx: &mut Context<Self>) {
        self.load_session(session_id, cx);
    }

    pub fn set_banner(&mut self, msg: impl Into<String>, is_error: bool, cx: &mut Context<Self>) {
        if is_error {
            self.toast = None;
            self.toast_timer = None;
            self.banner_message = Some(msg.into());
        } else {
            self.toast = Some(msg.into());
            self.toast_timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(3500))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.toast = None;
                    cx.notify();
                });
            }));
        }
        cx.notify();
    }

    fn queue_action_banner(&mut self, message: String, action: BannerAction) {
        if let Some((existing, _)) = self
            .action_banners
            .iter_mut()
            .find(|(_, pending)| pending == &action)
        {
            *existing = message;
        } else {
            self.action_banners.push((message, action));
        }
    }

    fn open_banner_action(
        &mut self,
        action: BannerAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A navigation request can fail or be superseded. Only consume Reply
        // once the question panel is shown, not when its button is pressed.
        if !matches!(action, BannerAction::Reply(_)) {
            self.action_banners
                .retain(|(_, pending)| pending != &action);
        }
        match action {
            BannerAction::ApproveFeishu(code) => {
                self.open_settings_tab(SettingsTab::Channels, cx);
                self.settings_inputs
                    .feishu_pairing_code
                    .update(cx, |s, cx| s.set_value(code, window, cx));
            }
            BannerAction::Reply(session) => self.load_session(session, cx),
            BannerAction::Unarchive(session) => {
                self.update_navigation(session, json!({"archived": false}), cx)
            }
        }
        cx.notify();
    }

    fn copy_with_feedback(&mut self, key: String, text: String, cx: &mut Context<Self>) {
        CopyFeedback::copy_from_entity(key, text, cx.entity_id(), cx);
        cx.notify();
    }

    fn thumbnail_cache(&self, source: ImageGallerySource) -> &Entity<TukaImageCache> {
        match source {
            ImageGallerySource::Session => &self.session_image_cache,
            ImageGallerySource::Subagent => &self.subagent_image_cache,
        }
    }

    fn prewarm_preview_image(
        &mut self,
        source: gpui::ImageSource,
        gallery_source: ImageGallerySource,
        cx: &mut Context<Self>,
    ) {
        if self.image_viewer.is_some() {
            return;
        }
        let gpui::ImageSource::Resource(resource) = source else {
            return;
        };
        if self
            .thumbnail_cache(gallery_source)
            .read(cx)
            .peek_full_res(&resource)
            .is_some()
        {
            return;
        }
        let deadline = std::time::Instant::now() + Duration::from_millis(1200);
        self.viewer_prewarm_until = Some(deadline);
        self.viewer_image_cache
            .update(cx, |cache, cx| cache.prewarm_single(&resource, cx));
        // If the user cancels the click (drags off thumbnail without opening the lightbox),
        // release the prewarmed full-resolution image promptly after the grace window expires.
        self.viewer_prewarm_cleanup = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1300))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.image_viewer.is_none()
                    && this
                        .viewer_prewarm_until
                        .is_some_and(|until| std::time::Instant::now() >= until)
                {
                    this.viewer_prewarm_until = None;
                    this.viewer_image_cache
                        .update(cx, |cache, cx| cache.clear_deferred(cx));
                }
            });
        }));
    }

    fn cancel_pending_viewer_open(&mut self) {
        self.pending_viewer_open = None;
        self.pending_viewer_open_seq = self.pending_viewer_open_seq.wrapping_add(1);
    }

    fn present_image_viewer(&mut self, state: ImageViewerState, cx: &mut Context<Self>) {
        self.viewer_prewarm_until = None;
        self.viewer_prewarm_cleanup = None;
        self.image_viewer = Some(state);
        self.image_feedback = None;
        self.image_viewer_focus_pending = true;
        cx.notify();
    }

    fn open_image_viewer(
        &mut self,
        items: Vec<ImagePreviewItem>,
        index: usize,
        gallery_source: ImageGallerySource,
        cx: &mut Context<Self>,
    ) {
        const LIGHTBOX_WAIT_BEFORE_OPEN_MS: u64 = 120;

        let Some(state) = ImageViewerState::open(items, index) else {
            return;
        };
        let state = state.with_gallery_source(gallery_source);
        self.cancel_pending_viewer_open();

        // Open immediately if a lightbox is already mounted or the image is already in memory.
        if self.image_viewer.is_some() {
            self.present_image_viewer(state, cx);
            return;
        }
        let Some(gpui::ImageSource::Resource(resource)) = state.current().map(|c| &c.source) else {
            self.present_image_viewer(state, cx);
            return;
        };

        if self
            .thumbnail_cache(gallery_source)
            .read(cx)
            .peek_full_res(resource)
            .is_some()
        {
            self.present_image_viewer(state, cx);
            return;
        }

        // Ensure full-res decode is in flight (reusing any MouseDown prewarm) and subscribe to
        // its completion. If already decoded, present immediately with zero delay.
        let wait_rx = self.viewer_image_cache.update(cx, |cache, cx| {
            cache.prewarm_single_and_subscribe(resource, cx)
        });
        let Some(rx) = wait_rx else {
            self.present_image_viewer(state, cx);
            return;
        };

        // Wait-before-Open: hold on the conversation view for up to ~120ms so large local/4K
        // images finish decoding before the dark backdrop appears; if still loading at the cap,
        // open the lightbox anyway so slow remote images stay responsive with a Spinner.
        self.viewer_prewarm_until = None;
        self.viewer_prewarm_cleanup = None;
        let seq = self.pending_viewer_open_seq;
        let expected_epoch = self.view_epoch;
        let expected_session_id = self.current_vm.session_id.clone();
        self.pending_viewer_open = Some(cx.spawn(async move |this, cx| {
            let timer = std::pin::pin!(
                cx.background_executor()
                    .timer(Duration::from_millis(LIGHTBOX_WAIT_BEFORE_OPEN_MS))
            );
            let superseded = matches!(
                futures_util::future::select(rx, timer).await,
                futures_util::future::Either::Left((Err(_), _))
            );
            let _ = this.update(cx, |this, cx| {
                if this.pending_viewer_open_seq != seq {
                    return;
                }
                this.pending_viewer_open = None;
                if superseded
                    || this.view_epoch != expected_epoch
                    || this.current_vm.session_id != expected_session_id
                {
                    return;
                }
                this.present_image_viewer(state, cx);
            });
        }));
    }

    fn open_conversation_image(
        &mut self,
        clicked_key: String,
        fallback: ImagePreviewItem,
        cx: &mut Context<Self>,
    ) {
        let workspace_root = self
            .current_vm
            .workspace_roots
            .first()
            .or_else(|| self.workspace.context.roots.first())
            .map(String::as_str)
            .unwrap_or("");
        let items = collect_conversation_images(
            &self.current_vm,
            workspace_root,
            &self.api,
            &self.expanded_thinking,
        );
        if let Some(idx) = items.iter().position(|it| it.key == clicked_key) {
            self.open_image_viewer(items, idx, ImageGallerySource::Session, cx);
        } else {
            self.open_image_viewer(vec![fallback], 0, ImageGallerySource::Session, cx);
        }
    }

    fn open_gallery_image(
        &mut self,
        items: Vec<ImagePreviewItem>,
        clicked_key: String,
        fallback: ImagePreviewItem,
        gallery_source: ImageGallerySource,
        cx: &mut Context<Self>,
    ) {
        if let Some(idx) = items.iter().position(|it| it.key == clicked_key) {
            self.open_image_viewer(items, idx, gallery_source, cx);
        } else {
            self.open_image_viewer(vec![fallback], 0, gallery_source, cx);
        }
    }

    fn viewer_overlay(
        &self,
        viewer: &ImageViewerState,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let entity = cx.entity().clone();
        let e_close = entity.clone();
        let e_prev = entity.clone();
        let e_next = entity.clone();
        let e_select = entity.clone();
        let e_zin = entity.clone();
        let e_zout = entity.clone();
        let e_reset = entity.clone();
        let e_toggle = entity.clone();
        let e_wheel = entity.clone();
        let e_dstart = entity.clone();
        let e_dmove = entity.clone();
        let e_dend = entity.clone();
        let e_transfer = entity.clone();
        let e_open = entity;

        let viewer_callbacks = ImageViewerCallbacks {
            on_close: Rc::new(move |window, cx| {
                e_close.update(cx, |this, cx| this.close_image_viewer(window, cx));
            }),
            on_prev: Rc::new(move |cx| {
                e_prev.update(cx, |this, cx| {
                    if let Some(v) = &mut this.image_viewer
                        && v.prev()
                    {
                        cx.notify();
                    }
                });
            }),
            on_next: Rc::new(move |cx| {
                e_next.update(cx, |this, cx| {
                    if let Some(v) = &mut this.image_viewer
                        && v.next()
                    {
                        cx.notify();
                    }
                });
            }),
            on_select: Rc::new(move |idx, cx| {
                e_select.update(cx, |this, cx| {
                    if let Some(v) = &mut this.image_viewer
                        && v.select_index(idx)
                    {
                        cx.notify();
                    }
                });
            }),
            on_zoom_in: Rc::new(move |stage_bounds, fit_size, cx| {
                e_zin.update(cx, |this, cx| {
                    if let Some(v) = &mut this.image_viewer
                        && v.zoom_in_in_stage(stage_bounds, fit_size)
                    {
                        cx.notify();
                    }
                });
            }),
            on_zoom_out: Rc::new(move |stage_bounds, fit_size, cx| {
                e_zout.update(cx, |this, cx| {
                    if let Some(v) = &mut this.image_viewer
                        && v.zoom_out_in_stage(stage_bounds, fit_size)
                    {
                        cx.notify();
                    }
                });
            }),
            on_reset: Rc::new(move |cx| {
                e_reset.update(cx, |this, cx| {
                    if let Some(v) = &mut this.image_viewer {
                        v.reset_transform();
                        cx.notify();
                    }
                });
            }),
            on_toggle_zoom: Rc::new(move |cursor_pos, stage_bounds, fit_size, cx| {
                e_toggle.update(cx, |this, cx| {
                    if let Some(v) = &mut this.image_viewer {
                        v.toggle_zoom_fit_at(cursor_pos, stage_bounds, fit_size);
                        cx.notify();
                    }
                });
            }),
            on_wheel_zoom: Rc::new(move |delta_y, cursor_pos, stage_bounds, fit_size, cx| {
                e_wheel.update(cx, |this, cx| {
                    if let Some(v) = &mut this.image_viewer
                        && v.zoom_by_wheel_at(delta_y, cursor_pos, stage_bounds, fit_size)
                    {
                        cx.notify();
                    }
                });
            }),
            on_drag_start: Rc::new(move |pos, cx| {
                e_dstart.update(cx, |this, cx| {
                    if let Some(v) = &mut this.image_viewer {
                        v.start_drag(pos);
                        cx.notify();
                    }
                });
            }),
            on_drag_move: Rc::new(move |pos, stage_size, fit_size, cx| {
                e_dmove.update(cx, |this, cx| {
                    let Some(v) = &mut this.image_viewer else {
                        return false;
                    };
                    if v.drag_origin.is_none() {
                        return false;
                    }
                    if v.update_drag(pos, stage_size, fit_size) {
                        cx.notify();
                    }
                    true
                })
            }),
            on_drag_end: Rc::new(move |cx| {
                e_dend.update(cx, |this, cx| {
                    if let Some(v) = &mut this.image_viewer
                        && v.end_drag()
                    {
                        cx.notify();
                        return true;
                    }
                    false
                })
            }),
            on_transfer: Rc::new(move |item, save, cx| {
                e_transfer.update(cx, |this, cx| {
                    #[cfg(all(debug_assertions, feature = "ui-driver"))]
                    if this.driver.is_some() {
                        return;
                    }
                    this.transfer_preview_image(item, save, cx)
                });
            }),
            on_open_external: Rc::new(move |target, cx| {
                e_open.update(cx, |this, cx| {
                    #[cfg(all(debug_assertions, feature = "ui-driver"))]
                    if this.driver.is_some() {
                        return;
                    }
                    this.open_external_image_target(target, cx);
                });
            }),
        };

        let thumb_cache = match viewer.gallery_source {
            ImageGallerySource::Session => &self.session_image_cache,
            ImageGallerySource::Subagent => &self.subagent_image_cache,
        };
        render_image_viewer_overlay(
            viewer,
            &self.image_viewer_focus,
            self.image_feedback.as_deref(),
            ViewerCaches {
                full: &self.viewer_image_cache,
                thumbnails: thumb_cache,
            },
            viewer_callbacks,
            window,
            cx,
        )
    }

    fn close_image_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_pending_viewer_open();
        if self.image_viewer.take().is_some() {
            self.image_viewer_focus_pending = false;
            self.viewer_prewarm_until = None;
            self.viewer_prewarm_cleanup = None;
            self.viewer_image_cache
                .update(cx, |cache, cx| cache.clear(window, cx));
            self.image_viewer_return_focus
                .take()
                .unwrap_or_else(|| self.focus_handle.clone())
                .focus(window, cx);
            cx.notify();
        }
    }

    fn sync_image_caches(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let viewer_resource = self
            .image_viewer
            .as_ref()
            .and_then(ImageViewerState::current_resource);
        let viewer_gallery = self
            .image_viewer
            .as_ref()
            .map(|viewer| viewer.gallery_source);
        for gallery in [ImageGallerySource::Session, ImageGallerySource::Subagent] {
            let resource = viewer_resource
                .as_ref()
                .filter(|_| viewer_gallery == Some(gallery));
            self.thumbnail_cache(gallery).update(cx, |cache, cx| {
                cache.pin_full_res(resource);
                cache.begin_frame(window, cx);
            });
        }
        self.viewer_image_cache
            .update(cx, |cache, cx| cache.begin_frame(window, cx));

        let current_sid = self.current_vm.session_id.as_str();
        if self.session_image_cache_scope != current_sid {
            let promoted_draft_to_running = self.session_image_cache_scope.is_empty()
                && !current_sid.is_empty()
                && self.current_vm.running;
            if !promoted_draft_to_running {
                self.session_image_cache.update(cx, |cache, cx| {
                    cache.trim_to_budget(SESSION_WARM_THUMBNAIL_BUDGET_BYTES, window, cx)
                });
                self.viewer_image_cache
                    .update(cx, |cache, _| cache.reset_raw_bytes());
            }
            self.session_image_cache_scope = current_sid.to_owned();
        }

        let viewer_uses_subagent = self
            .image_viewer
            .as_ref()
            .is_some_and(|v| v.gallery_source == ImageGallerySource::Subagent);
        let subagent_scope = if self.right_wb.workbench_open {
            self.right_wb.active_tab().and_then(|tab| match &tab.kind {
                right_workbench::WorkbenchTabKind::Subagent {
                    session_id,
                    invocation_id,
                    call_id,
                    ..
                } => Some((session_id.clone(), invocation_id.clone(), call_id.clone())),
                _ => None,
            })
        } else {
            None
        };
        if !viewer_uses_subagent && self.subagent_image_cache_scope != subagent_scope {
            self.subagent_image_cache
                .update(cx, |cache, cx| cache.clear(window, cx));
            self.subagent_image_cache_scope = subagent_scope;
        }

        if let Some(viewer) = &mut self.image_viewer {
            let gallery_source = viewer.gallery_source;
            let (current_ready, neighbors, keep, hold_thumb_resource) = {
                let thumb_cache = match gallery_source {
                    ImageGallerySource::Session => self.session_image_cache.read(cx),
                    ImageGallerySource::Subagent => self.subagent_image_cache.read(cx),
                };
                let current_ready = viewer_resource.as_ref().is_none_or(|res| {
                    thumb_cache.peek_full_res(res).is_some()
                        || matches!(
                            self.viewer_image_cache.read(cx).peek_result(res),
                            Some(Ok(_))
                        )
                });
                if current_ready && let Some(cur) = viewer.current() {
                    viewer.last_displayed_source = Some(cur.source.clone());
                }
                let neighbors: Vec<_> = viewer
                    .prefetch_neighbors()
                    .into_iter()
                    .filter(|res| thumb_cache.peek_full_res(res).is_none())
                    .collect();
                let keep: Vec<_> = viewer
                    .retained_resources(current_ready)
                    .into_iter()
                    .filter(|res| thumb_cache.peek_full_res(res).is_none())
                    .collect();
                let hold_thumb_resource = if !current_ready {
                    match &viewer.last_displayed_source {
                        Some(gpui::ImageSource::Resource(res))
                            if thumb_cache.peek_full_res(res).is_some() =>
                        {
                            Some(res.clone())
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                (current_ready, neighbors, keep, hold_thumb_resource)
            };
            if let Some(hold_res) = hold_thumb_resource {
                self.thumbnail_cache(gallery_source)
                    .update(cx, |cache, _| cache.touch(&hold_res));
            }
            self.viewer_image_cache.update(cx, |cache, cx| {
                cache.retain_only(&keep, window, cx);
                if current_ready {
                    for neighbor in &neighbors {
                        cache.prefetch(neighbor, window, cx);
                    }
                }
            });
        } else {
            let prewarm_active = self.pending_viewer_open.is_some()
                || self
                    .viewer_prewarm_until
                    .is_some_and(|until| std::time::Instant::now() < until);
            if !prewarm_active {
                self.viewer_prewarm_until = None;
                if !self.viewer_image_cache.read(cx).is_empty() {
                    self.viewer_image_cache
                        .update(cx, |cache, cx| cache.clear(window, cx));
                }
            }
        }
    }

    fn transfer_preview_image(
        &mut self,
        item: ImagePreviewItem,
        save: bool,
        cx: &mut Context<Self>,
    ) {
        let title = item.title;
        let source = match item.source {
            gpui::ImageSource::Image(image) => Ok(image),
            gpui::ImageSource::Resource(
                resource @ (gpui::Resource::Path(_) | gpui::Resource::Uri(_)),
            ) => Err(resource),
            _ => {
                self.image_feedback = Some("图片源暂不可导出".into());
                cx.notify();
                return;
            }
        };
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    let image = match source {
                        Ok(image) => image,
                        Err(gpui::Resource::Uri(uri)) => {
                            api.download_preview_image(uri.as_ref()).await?
                        }
                        Err(gpui::Resource::Path(path)) => {
                            anyhow::ensure!(api.remote.is_none(), "不能读取远端文件路径");
                            let image = tokio::task::spawn_blocking(move || {
                                anyhow::ensure!(
                                    std::fs::metadata(&path)?.len() <= MAX_MEDIA_BYTES as u64,
                                    "图片超过 50 MiB"
                                );
                                let format = match path
                                    .extension()
                                    .and_then(|ext| ext.to_str())
                                    .unwrap_or("")
                                    .to_ascii_lowercase()
                                    .as_str()
                                {
                                    "png" => gpui::ImageFormat::Png,
                                    "jpeg" | "jpg" => gpui::ImageFormat::Jpeg,
                                    "gif" => gpui::ImageFormat::Gif,
                                    "webp" => gpui::ImageFormat::Webp,
                                    "bmp" => gpui::ImageFormat::Bmp,
                                    "tif" | "tiff" => gpui::ImageFormat::Tiff,
                                    _ => anyhow::bail!("不支持此图片格式"),
                                };
                                Ok::<_, anyhow::Error>(gpui::Image::from_bytes(
                                    format,
                                    std::fs::read(path)?,
                                ))
                            })
                            .await??;
                            std::sync::Arc::new(image)
                        }
                        _ => anyhow::bail!("图片源暂不可导出"),
                    };
                    if save {
                        tokio::task::spawn_blocking(move || {
                            let Some((_, extension)) =
                                crate::ui::clipboard_image::supported_clipboard_image_spec(
                                    image.format,
                                )
                            else {
                                anyhow::bail!("不支持此图片格式");
                            };
                            let title = Path::new(&title)
                                .file_stem()
                                .and_then(|part| part.to_str())
                                .filter(|part| !part.is_empty())
                                .unwrap_or("tuka-image");
                            if let Some(path) = rfd::FileDialog::new()
                                .set_title("另存图片")
                                .set_file_name(format!("{title}.{extension}"))
                                .add_filter("图片", &[extension])
                                .save_file()
                            {
                                std::fs::write(path, &image.bytes)?;
                                return Ok(Some((None, "图片已保存")));
                            }
                            Ok(None)
                        })
                        .await?
                    } else {
                        Ok(Some((Some(image), "图片已复制")))
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(Ok(Some((image, message)))) => {
                    if let Some(image) = image {
                        cx.write_to_clipboard(ClipboardItem::new_image(&image));
                    }
                    this.set_banner(message, false, cx);
                    this.image_feedback = Some(message.into());
                    cx.notify();
                }
                Ok(Ok(None)) => {}
                Ok(Err(err)) => {
                    this.image_feedback = Some(format!("图片操作失败：{err}"));
                    cx.notify();
                }
                Err(_) => {
                    this.image_feedback = Some("图片操作未完成".into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn open_external_image_target(&self, target: String, cx: &mut App) {
        if let Ok(url) = reqwest::Url::parse(&target)
            && matches!(url.scheme(), "http" | "https")
        {
            if !url
                .query_pairs()
                .any(|(key, _)| key.eq_ignore_ascii_case("token"))
            {
                cx.open_url(url.as_str());
            }
        } else {
            self.open_in_finder(target);
        }
    }

    fn bootstrap_data(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_projects(cx);
        self.refresh_workspace(cx);
        self.refresh_models(cx);
        self.refresh_sessions(cx);
        self.refresh_pending_questions(cx);
        self.refresh_settings_and_feishu(window, cx);
    }

    fn refresh_pending_questions(&mut self, cx: &mut Context<Self>) {
        let generation = self.api.generation();
        let initial: HashMap<_, _> = self
            .pending_questions
            .iter()
            .map(|(sid, q)| (sid.clone(), q.request_id.clone()))
            .collect();
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn(async move { api.list_pending_questions().await })
                .await;
            if let Ok(Ok(questions)) = res {
                let _ = this.update(cx, |this, cx| {
                    if this.api.generation() != generation {
                        return;
                    }
                    // Preserve questions delivered or resolved while the list was in flight.
                    let mut refreshed: HashMap<_, _> = questions
                        .into_iter()
                        .map(|q| (q.session_id.clone(), q))
                        .collect();
                    for (sid, previous) in &initial {
                        if this
                            .pending_questions
                            .get(sid)
                            .is_none_or(|q| q.request_id != *previous)
                        {
                            refreshed.remove(sid);
                        }
                    }
                    for (sid, q) in this.pending_questions.drain() {
                        if initial.get(&sid) != Some(&q.request_id) {
                            refreshed.insert(sid, q);
                        }
                    }
                    let changed = initial.len() != refreshed.len() || refreshed.iter().any(|(sid, q)| {
                        initial.get(sid) != Some(&q.request_id)
                    });
                    this.pending_questions = refreshed;
                    let live_req_ids: HashSet<_> = this
                        .pending_questions
                        .values()
                        .map(|q| q.request_id.clone())
                        .collect();
                    let active_ids: HashSet<_> = this
                        .running_sessions
                        .iter()
                        .chain(this.pending_questions.keys())
                        .cloned()
                        .collect();
                    this.active_session_cache
                        .retain(|id, _| active_ids.contains(id));
                    this.active_meta_inflight
                        .retain(|id| active_ids.contains(id));
                    this.archived_active_sessions
                        .retain(|id| active_ids.contains(id));
                    this.question_drafts
                        .retain(|req_id, _| live_req_ids.contains(req_id));
                    prune_stale_reply_banners(&mut this.action_banners, &this.pending_questions);
                    this.notify_if_visible(cx);
                    if changed {
                        this.refresh_sessions_if_visible(cx);
                    }
                });
            }
        })
        .detach();
    }

    fn apply_synced_default_model(&mut self, next_raw: &str) {
        let next = next_raw.trim().to_ascii_lowercase();
        if next.is_empty() {
            return;
        }
        if !self.models.is_empty() && !self.models.contains(&next) {
            return;
        }
        let prev_default = self.default_model.clone();
        self.default_model = next.clone();
        self.settings.default_model = next.clone();
        if self.default_model_draft.as_deref() == Some(next.as_str()) {
            self.default_model_draft = None;
        }
        if self.current_vm.session_id.is_empty()
            && !self.current_vm.running
            && self.selected_model != next
            && (self.selected_model.is_empty()
                || (!self.models.is_empty() && !self.models.contains(&self.selected_model))
                || (self.selected_model == prev_default && !self.chat_models.dirty))
        {
            self.chat_models.restore(None);
            self.selected_model = next;
        }
    }

    fn refresh_models(&mut self, cx: &mut Context<Self>) {
        self.load_models(Intent::Read, None, cx);
    }

    fn load_models(&mut self, intent: Intent, side: Option<String>, cx: &mut Context<Self>) {
        let key = self.view_key();
        let generation = key.target;
        let Some(ticket) = self.reads.models.begin((key, side), intent) else { return };
        let api = self.api.clone();
        let rt = self.rt.clone();
        let window_id = self.window_handle.window_id();
        let opened_at = self.opened_at;
        let queued_at = Instant::now();
        self.models_loading = true;
        self.models_error = None;
        cx.notify();
        let fetch_task = rt.spawn(async move {
            let request_at = Instant::now();
            let result = api.list_models().await;
            (result, request_at, Instant::now())
        });
        cx.spawn(async move |this, cx| {
            let response = fetch_task.await;
            let (result, request_times) = match response {
                Ok((result, start, end)) => (Ok(result), Some((start, end))),
                Err(err) => (Err(err), None),
            };
            let ok = matches!(&result, Ok(Ok(_)));
            let apply_at = Instant::now();
            let applied = this.update(cx, |this, cx| {
                let Some(_) = this.reads.models.finish(ticket) else { return };
                if this.api.read_generation() != generation {
                    return;
                }
                this.models_loading = false;
                match result {
                    Ok(Ok(resp)) => {
                        this.chat_models.names = resp
                            .models
                            .iter()
                            .filter(|m| !m.display_name.is_empty())
                            .map(|m| (m.name.clone(), m.display_name.clone()))
                            .collect();
                        this.chat_models.defaults = resp
                            .models
                            .iter()
                            .filter_map(|model| Some((model.name.clone(), model.chat_model.clone()?)))
                            .collect();
                        this.chat_models.subagents = resp.subagent_models;
                        this.refresh_opencode_usage(UsageRefresh::Automatic, cx);
                        this.sync_chat_catalogs(cx);
                        this.attachment_support = resp.models.iter()
                            .map(|m| (m.name.clone(), (m.supports_images, m.supports_files)))
                            .collect();
                        this.models = resp.models.into_iter().map(|model| model.name).collect();
                        let next_default = if this.models.contains(&resp.default_model) {
                            resp.default_model
                        } else {
                            this.models.first().cloned().unwrap_or_default()
                        };
                        if next_default.is_empty() {
                            this.default_model.clear();
                            if this.current_vm.session_id.is_empty() {
                                this.selected_model.clear();
                                this.chat_models.restore(None);
                            }
                        } else {
                            this.apply_synced_default_model(&next_default);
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
            let done_at = Instant::now();
            rt.spawn_blocking(move || {
                tracing::info!(
                    target: "tuka::bootstrap",
                    operation = "models",
                    ?window_id,
                    ok,
                    applied = applied.is_ok(),
                    window_age_ms = (done_at - opened_at).as_millis(),
                    total_ms = (done_at - queued_at).as_millis(),
                    request_queue_ms = ?request_times.map(|(start, _)| (start - queued_at).as_millis()),
                    request_ms = ?request_times.map(|(start, end)| (end - start).as_millis()),
                    gpui_queue_ms = ?request_times.map(|(_, end)| (apply_at - end).as_millis()),
                    gpui_update_ms = (done_at - apply_at).as_millis(),
                    "desktop_bootstrap"
                );
            });
        })
        .detach();
    }

    fn apply_session_title_locally(&mut self, session_id: &str, title: &str) {
        if session_id.is_empty() || title.is_empty() {
            return;
        }
        for list in self.task_lists.values_mut() {
            for item in &mut list.page.sessions {
                if item.id == session_id {
                    item.title = title.to_string();
                }
            }
        }
        if let Some(item) = self.active_session_cache.get_mut(session_id) {
            item.title = title.to_string();
        }
    }

    fn refresh_sessions(&mut self, cx: &mut Context<Self>) {
        self.load_sessions(Intent::Read, cx);
    }

    fn load_sessions(&mut self, intent: Intent, cx: &mut Context<Self>) {
        let active_ids: HashSet<_> = self
            .running_sessions
            .iter()
            .chain(self.pending_questions.keys())
            .cloned()
            .collect();
        self.active_session_cache
            .retain(|id, _| active_ids.contains(id));
        self.active_meta_inflight
            .retain(|id| active_ids.contains(id));
        self.archived_active_sessions
            .retain(|id| active_ids.contains(id));
        for id in active_ids {
            self.ensure_active_session_metadata(id, cx);
        }
        let query = self.search.server_query(cx);
        if !query.is_empty() {
            self.load_task_list(TaskListScope::Search, query, intent, cx);
            cx.notify();
            return;
        }
        self.refresh_sidebar_lists(false, intent, cx);
    }

    fn refresh_sidebar_lists(&mut self, only_missing: bool, intent: Intent, cx: &mut Context<Self>) {
        let mut scopes = Vec::new();
        if matches!(self.task_filter, TaskFilter::Active | TaskFilter::Unread) {
            scopes.push(TaskListScope::Pinned);
        }
        if self.task_filter == TaskFilter::Active {
            // Project and global previews can omit older unread sessions.
            scopes.push(TaskListScope::Unread);
        }
        if self.sidebar_group_by == SidebarGroupBy::Project {
            scopes.push(TaskListScope::Project(String::new()));
            scopes.extend(self.projects.iter().map(|p| TaskListScope::Project(p.id.clone())));
        } else {
            scopes.push(TaskListScope::Global);
        }
        for scope in scopes {
            if only_missing && self.task_lists.get(&scope).is_some_and(|list| list.error.is_none()) {
                continue;
            }
            self.load_task_list(scope, String::new(), intent, cx);
        }
        cx.notify();
    }

    fn ensure_active_session_metadata(&mut self, session_id: String, cx: &mut Context<Self>) {
        if self.has_side_chat_session(&session_id)
            || self.active_session_cache.contains_key(&session_id)
            || self.active_meta_inflight.contains(&session_id)
            || self.archived_active_sessions.contains(&session_id)
            || self
                .task_lists
                .values()
                .any(|list| list.page.sessions.iter().any(|item| item.id == session_id))
        {
            return;
        }
        self.active_meta_inflight.insert(session_id.clone());
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let request_id = session_id.clone();
            let result = rt
                .spawn(async move { api.get_session(&request_id, None).await })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.active_meta_inflight.remove(&session_id);
                if let Ok(Ok(detail)) = result
                    && (this.running_sessions.contains(&session_id)
                        || this.pending_questions.contains_key(&session_id))
                {
                    if detail.side_chat.is_some() {
                        this.running_sessions.remove(&session_id);
                        this.load_side_chats(Intent::Changed, cx);
                        cx.notify();
                        return;
                    }
                    let session = detail.session;
                    this.active_session_cache.insert(
                        session_id.clone(),
                        SessionListItem {
                            project_id: session.project_id,
                            id: session.id,
                            title: session.title,
                            source: session.source,
                            model: session.model,
                            updated_at: session.updated_at,
                            unread: false,
                            pinned: false,
                            archived: false,
                        },
                    );
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn remove_session_locally(&mut self, session_id: &str, cx: &mut Context<Self>) {
        self.shared.remove_session(session_id);
        prune_session_from_task_lists(&mut self.task_lists, session_id);
        self.running_sessions.remove(session_id);
        self.active_session_cache.remove(session_id);
        self.active_meta_inflight.remove(session_id);
        self.archived_active_sessions.remove(session_id);
        self.cancelling_sessions.remove(session_id);
        self.pending_steers.remove(session_id);
        self.compacting_sessions.remove(session_id);
        self.rolling_back_sessions.remove(session_id);
        self.pending_rollback_restore.remove(session_id);
        self.message_queue.clear_session(session_id);
        if let Some(old) = self.pending_questions.remove(session_id) {
            self.question_drafts.remove(&old.request_id);
        }
        self.run_notices.remove(session_id);
        self.chat_models.rejected.remove(session_id);
        self.chat_models.switch_back.remove(session_id);
        self.drafts.remove(session_id);
        self.action_banners.retain(
            |(_, action)| {
                !matches!(action, BannerAction::Reply(session) | BannerAction::Unarchive(session) if session == session_id)
            },
        );
        self.agent_steps.retain(|(sid, _, _), _| sid != session_id);
        self.agent_status.retain(|(sid, _, _), _| sid != session_id);
        self.right_wb.coding_ids.retain(|(sid, _, _), _| sid != session_id);
        self.agent_usage.retain(|(sid, _, _), _| sid != session_id);
        self.agent_compaction
            .retain(|(sid, _, _), _| sid != session_id);
        if self
            .selected_agent
            .as_ref()
            .is_some_and(|(sid, _, _)| sid == session_id)
        {
            self.selected_agent = None;
        }
        if self.right_wb.purge_session(session_id) {
            self.sync_inspector_visible_compat();
        }
        let fallback_project = self.selected_project.clone();
        prune_nav_history_for_session(
            &mut self.nav_history,
            &mut self.nav_index,
            session_id,
            &fallback_project,
        );

        let affects_current = self.current_vm.session_id == session_id
            || self.loading_session_id.as_deref() == Some(session_id);
        if affects_current {
            if self.active_page == ActivePage::Chat {
                self.start_new_chat(cx);
                return;
            }
            self.view_epoch += 1;
            self.session_loading = false;
            self.loading_session_id = None;
            self.work = Default::default();
            self.slash_menu.reset();
            self.current_vm = SessionViewModel::default();
            self.chat_models.restore(None);
            self.pending_read = None;
        }
        cx.notify();
    }

    fn refresh_task_list(&mut self, scope: TaskListScope, query: String, cx: &mut Context<Self>) {
        self.load_task_list(scope, query, Intent::Read, cx);
        cx.notify();
    }

    fn load_task_list(
        &mut self,
        scope: TaskListScope,
        query: String,
        intent: Intent,
        cx: &mut Context<Self>,
    ) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        let filter = self.task_filter;
        let project = match &scope {
            TaskListScope::Project(id) => Some(id.clone()),
            _ => None,
        };
        let unread = filter == TaskFilter::Unread || scope == TaskListScope::Unread;
        let pinned = match &scope {
            TaskListScope::Pinned => Some(true),
            TaskListScope::Unread => Some(false),
            TaskListScope::Search => None,
            TaskListScope::Global | TaskListScope::Project(_) => main_list_pinned_filter(filter),
        };
        let list = self.task_lists.entry(scope.clone()).or_default();
        let (expanded, limit_override) = match &scope {
            TaskListScope::Pinned | TaskListScope::Unread => (true, None),
            TaskListScope::Search => (list.show_all, None),
            TaskListScope::Global => (false, Some(list.visible_limit.max(FLAT_TASK_PREVIEW_LIMIT))),
            TaskListScope::Project(_) => (
                false,
                Some(list.visible_limit.max(PROJECT_TASK_PREVIEW_LIMIT)),
            ),
        };
        let api_generation = api.read_generation();
        let key = ListKey {
            target: api_generation,
            filter,
            query: query.clone(),
            expanded,
            limit: limit_override,
        };
        let Some(ticket) = list.first_page.begin(key, intent) else { return };
        list.loading_more = false;
        let log_initial_load = query.is_empty()
            && (scope == TaskListScope::Global
                || matches!(&scope, TaskListScope::Project(id) if id.is_empty()))
            && !list.initial_load_logged;
        let window_id = self.window_handle.window_id();
        let opened_at = self.opened_at;
        let queued_at = Instant::now();
        self.list_generation = self.list_generation.wrapping_add(1);
        list.generation = self.list_generation;
        let expected_query = query.clone();
        let generation = list.generation;
        let params = SessionListQuery {
            unread,
            archived: filter == TaskFilter::Archived,
            pinned,
            expanded,
            limit_override,
            ..Default::default()
        };
        // Dropping this list's GPUI task cancels only its own HTTP read.
        let fetch = crate::http::AbortOnDrop(rt.spawn(async move {
            if !query.is_empty() {
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
            let request_at = Instant::now();
            let result = api.list_sessions(SessionListQuery {
                query: &query,
                project: project.as_deref(),
                ..params
            }).await;
            (result, request_at, Instant::now())
        }));
        list.loading = Some(cx.spawn(async move |this, cx| {
            let (res, request_times) = match fetch.await {
                Ok((result, start, end)) => (result, Some((start, end))),
                Err(err) => (Err(err.into()), None),
            };
            let ok = res.is_ok();
            let apply_at = Instant::now();
            let applied = this.update(cx, |this, cx| {
                let deleting = this.deleting_sessions.clone();
                let Some(list) = this.task_lists.get_mut(&scope) else {
                    return false;
                };
                if list.generation != generation
                    || this.task_filter != filter
                    || this.api.read_generation() != api_generation
                    || (scope == TaskListScope::Search
                        && (!this.search_visible || this.search.server_query(cx) != expected_query))
                {
                    return false;
                }
                list.loading = None;
                let Some(dirty) = list.first_page.finish(ticket) else { return false };
                list.initial_load_logged |= log_initial_load;
                if scope == TaskListScope::Search {
                    this.search.failed = !ok;
                }
                match res {
                    Ok(mut page) => {
                        if !deleting.is_empty() {
                            page.sessions.retain(|item| !deleting.contains(&item.id));
                        }
                        list.page = page;
                        clear_task_list_error(&mut this.task_lists, &scope, &mut this.banner_message);
                    }
                    Err(err) => {
                        let message = format!("加载任务列表失败：{err}");
                        list.error = Some(message.clone());
                        this.set_banner(message, true, cx);
                    }
                }
                if dirty {
                    if this.window_visible {
                        this.load_task_list(scope, expected_query, Intent::Read, cx);
                    } else {
                        this.hidden_refresh_sessions = true;
                    }
                }
                this.notify_if_visible(cx);
                true
            });
            if log_initial_load && matches!(applied, Ok(true)) {
                let done_at = Instant::now();
                rt.spawn_blocking(move || {
                    tracing::info!(
                        target: "tuka::bootstrap",
                        operation = "session_list",
                        ?window_id,
                        generation,
                        ok,
                        window_age_ms = (done_at - opened_at).as_millis(),
                        total_ms = (done_at - queued_at).as_millis(),
                        request_queue_ms = ?request_times.map(|(start, _)| (start - queued_at).as_millis()),
                        request_ms = ?request_times.map(|(start, end)| (end - start).as_millis()),
                        gpui_queue_ms = ?request_times.map(|(_, end)| (apply_at - end).as_millis()),
                        gpui_update_ms = (done_at - apply_at).as_millis(),
                        "desktop_bootstrap"
                    );
                });
            }
        }));
    }

    fn remove_task_list(&mut self, scope: &TaskListScope) {
        clear_task_list_error(&mut self.task_lists, scope, &mut self.banner_message);
        self.task_lists.remove(scope);
    }

    fn reset_task_lists(&mut self) {
        if self.banner_message.is_some()
            && self.task_lists.values().any(|list| list.error == self.banner_message)
        {
            self.banner_message = None;
        }
        self.task_lists.clear();
    }

    fn set_task_filter(&mut self, filter: TaskFilter, cx: &mut Context<Self>) {
        if self.task_filter != filter {
            self.task_filter = filter;
            self.reset_task_lists();
        }
        self.refresh_sessions(cx);
    }

    fn toggle_task_list(&mut self, scope: TaskListScope, cx: &mut Context<Self>) {
        let Some(list) = self.task_lists.get_mut(&scope) else {
            return;
        };
        list.show_all = !list.show_all;
        if list.show_all && (list.loading.is_some() || !list.page.next_cursor.is_empty()) {
            let query = if scope == TaskListScope::Search {
                self.search.server_query(cx)
            } else {
                String::new()
            };
            self.refresh_task_list(scope, query, cx);
        }
        cx.notify();
    }

    fn show_more_task_list(
        &mut self,
        scope: TaskListScope,
        visible_loaded_count: usize,
        cx: &mut Context<Self>,
    ) {
        let step = match &scope {
            TaskListScope::Project(_) => PROJECT_TASK_PAGE_STEP,
            TaskListScope::Global => FLAT_TASK_PREVIEW_LIMIT,
            _ => return,
        };
        let Some(list) = self.task_lists.get_mut(&scope) else {
            return;
        };
        if list.loading_more {
            return;
        }
        let prev_limit = list.visible_limit;
        let next_limit = match &scope {
            TaskListScope::Project(_) => {
                sidebar_model::next_project_visible_limit(list.visible_limit)
            }
            TaskListScope::Global => sidebar_model::next_global_visible_limit(list.visible_limit),
            _ => return,
        };
        list.visible_limit = next_limit;
        if visible_loaded_count >= next_limit || list.page.next_cursor.is_empty() {
            cx.notify();
            return;
        }
        if list.loading.is_some() {
            self.refresh_task_list(scope, String::new(), cx);
            return;
        }
        let cursor = list.page.next_cursor.clone();
        let needed = next_limit.saturating_sub(visible_loaded_count).max(step);
        let api = self.api.clone();
        let rt = self.rt.clone();
        let filter = self.task_filter;
        let project = match &scope {
            TaskListScope::Project(id) => Some(id.clone()),
            _ => None,
        };
        let pinned = main_list_pinned_filter(filter);
        self.list_generation = self.list_generation.wrapping_add(1);
        list.generation = self.list_generation;
        let generation = list.generation;
        let api_generation = self.api.read_generation();
        list.loading_more = true;
        let fetch = crate::http::AbortOnDrop(rt.spawn(async move {
            api.list_sessions(SessionListQuery {
                project: project.as_deref(),
                unread: filter == TaskFilter::Unread,
                archived: filter == TaskFilter::Archived,
                pinned,
                limit_override: Some(needed),
                cursor: Some(&cursor),
                ..Default::default()
            })
            .await
        }));
        list.loading = Some(cx.spawn(async move |this, cx| {
            let res = fetch.await.map_err(anyhow::Error::from).and_then(|result| result);
            let _ = this.update(cx, |this, cx| {
                let deleting = this.deleting_sessions.clone();
                let Some(list) = this.task_lists.get_mut(&scope) else {
                    return;
                };
                if list.generation != generation
                    || this.task_filter != filter
                    || this.api.read_generation() != api_generation
                {
                    return;
                }
                list.loading = None;
                list.loading_more = false;
                match res {
                    Ok(page) => {
                        let mut seen: HashSet<_> = list
                            .page
                            .sessions
                            .iter()
                            .map(|item| item.id.clone())
                            .collect();
                        list.page.sessions.extend(page.sessions.into_iter().filter(|item| {
                            !deleting.contains(&item.id) && seen.insert(item.id.clone())
                        }));
                        list.page.next_cursor = page.next_cursor;
                        clear_task_list_error(&mut this.task_lists, &scope, &mut this.banner_message);
                    }
                    Err(err) => {
                        list.visible_limit = prev_limit;
                        let message = format!("加载更多任务失败：{err}");
                        list.error = Some(message.clone());
                        this.set_banner(message, true, cx);
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn collapse_task_list(&mut self, scope: TaskListScope, cx: &mut Context<Self>) {
        self.list_generation = self.list_generation.wrapping_add(1);
        let generation = self.list_generation;
        let Some(list) = self.task_lists.get_mut(&scope) else {
            return;
        };
        list.visible_limit = 0;
        if list.loading_more {
            list.loading = None;
            list.loading_more = false;
            list.generation = generation;
        }
        cx.notify();
    }

    fn toggle_project(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.collapsed_projects.remove(id) {
            self.collapsed_projects.insert(id.to_owned());
        }
        cx.notify();
    }

    fn update_navigation(&mut self, id: String, patch: serde_json::Value, cx: &mut Context<Self>) {
        let archived_change = patch.get("archived").and_then(|value| value.as_bool());
        let was_suppressed = self.archived_active_sessions.contains(&id);
        match archived_change {
            Some(true)
                if self.running_sessions.contains(&id)
                    || self.pending_questions.contains_key(&id) =>
            {
                self.archived_active_sessions.insert(id.clone());
            }
            Some(false) => {
                self.archived_active_sessions.remove(&id);
            }
            _ => {}
        }
        cx.notify();
        let api = self.api.clone();
        let rt = self.rt.clone();
        let request_id = id.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn(async move { api.update_navigation(&request_id, patch).await })
                .await;
            let _ = this.update(cx, |this, cx| {
                match res {
                    Ok(Ok(())) => this.load_sessions(Intent::Reload, cx),
                    Ok(Err(err)) => {
                        if was_suppressed {
                            this.archived_active_sessions.insert(id.clone());
                        } else {
                            this.archived_active_sessions.remove(&id);
                        }
                        if archived_change == Some(true) {
                            this.action_banners.retain(
                                |(_, action)| {
                                    !matches!(action, BannerAction::Unarchive(session) if session == &id)
                                },
                            );
                        }
                        this.set_banner(format!("更新任务状态失败：{err}"), true, cx);
                    }
                    Err(err) => {
                        if was_suppressed {
                            this.archived_active_sessions.insert(id.clone());
                        } else {
                            this.archived_active_sessions.remove(&id);
                        }
                        if archived_change == Some(true) {
                            this.action_banners.retain(
                                |(_, action)| {
                                    !matches!(action, BannerAction::Unarchive(session) if session == &id)
                                },
                            );
                        }
                        this.set_banner(format!("更新任务状态失败：{err}"), true, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn set_session_unread(&mut self, id: String, unread: bool, cx: &mut Context<Self>) {
        if unread && self.current_vm.session_id == id {
            self.pending_read = None;
        }
        self.update_navigation(id, json!({"unread": unread}), cx);
    }

    fn request_toggle_archive(
        &mut self,
        id: String,
        title: String,
        archived: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if archived {
            self.action_banners.retain(
                |(_, action)| !matches!(action, BannerAction::Unarchive(session) if session == &id),
            );
            self.update_navigation(id, json!({"archived": false}), cx);
            return;
        }
        if !self.running_sessions.contains(&id) && !self.pending_questions.contains_key(&id) {
            self.update_navigation(id.clone(), json!({"archived": true}), cx);
            self.queue_action_banner(
                format!(
                    "已归档「{}」",
                    if title.is_empty() {
                        "新对话"
                    } else {
                        &title
                    }
                ),
                BannerAction::Unarchive(id),
            );
            cx.notify();
            return;
        }

        cx.notify();
        let entity = cx.entity().downgrade();
        let archived_title = if title.is_empty() {
            "新对话".to_string()
        } else {
            title
        };
        window.defer(cx, move |window, cx| {
            if window.has_active_dialog(cx) {
                return;
            }
            window.open_alert_dialog(cx, move |alert, _, _| {
                let entity = entity.clone();
                let id = id.clone();
                let archived_title = archived_title.clone();
                alert
                    .title("归档进行中的任务？")
                    .description(
                        "该任务仍在运行或等待回复，归档后将从活跃列表隐藏，可随时在「已归档」筛选中恢复。",
                    )
                    .confirm()
                    .ok_text("归档")
                    .cancel_text("取消")
                    .on_ok(move |_, _, cx| {
                        let id = id.clone();
                        let archived_title = archived_title.clone();
                        let _ = entity.update(cx, |this, cx| {
                            this.update_navigation(id.clone(), json!({"archived": true}), cx);
                            this.queue_action_banner(
                                format!("已归档「{archived_title}」"),
                                BannerAction::Unarchive(id),
                            );
                            cx.notify();
                        });
                        true
                    })
            });
        });
    }

    fn refresh_settings_and_feishu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.api.generation();
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = rt
                .spawn(async move {
                    let s = api.get_settings().await?;
                    if api.remote.is_some()
                        && api
                            .caps()
                            .features
                            .get("remoteTerminal")
                            .is_some_and(|enabled| {
                                *enabled != s.remote_access.allow_remote_terminal
                            })
                    {
                        // Permissions must come from the managed capabilities handshake.
                        let _ = api.validate_target().await;
                    }
                    let f_stat = api.get_feishu_status().await.unwrap_or_default();
                    let f_bind = api.get_feishu_bind().await.unwrap_or_default();
                    let w_stat = api.get_weixin_status().await.unwrap_or_default();
                    let r_stat = api.get_remote_status().await.unwrap_or_default();
                    Ok::<_, anyhow::Error>((s, f_stat, f_bind, w_stat, r_stat))
                })
                .await;
            if let Ok(Ok((settings, f_stat, f_bind, w_stat, r_stat))) = res {
                let _ = this.update_in(cx, |this, window, cx| {
                    if this.api.generation() != generation {
                        return;
                    }
                    if this.api.remote.is_some()
                        && this.terminal.route.is_none()
                        && !this.workspace_loading
                    {
                        this.resolve_terminal_roots(cx);
                    }
                    if std::mem::take(&mut this.instances.callback_pending) {
                        if let Some(status) = settings.open_ai_oauth.clone() {
                            this.set_oauth_status(status.clone());
                            if status.pending
                                || status.needs_reauth
                                || !status.last_error.is_empty()
                                || !status.connected
                                || !status.plan_usage_granted
                            {
                                this.set_banner("未确认订阅授权，请检查目标账号状态", true, cx)
                            } else if status.restart_required {
                                this.pending_restart(cx)
                            } else {
                                this.set_banner("目标实例已完成授权", false, cx)
                            }
                        }
                    }
                    if !this.settings_saving
                        && this.is_dirty(cx)
                        && !this.settings.revision.is_empty()
                        && this.settings.revision != settings.revision
                    {
                        this.set_banner(
                            "目标设置已变更，已保留本地草稿。请放弃修改后刷新。",
                            true,
                            cx,
                        );
                        return;
                    }
                    if this.settings.revision != settings.revision
                        && !this.settings_inputs.connections.dirty(cx)
                    {
                        this.reset_connections();
                    }
                    let clean_sources: Vec<_> = MODEL_SOURCES
                        .into_iter()
                        .filter(|source| {
                            !this.settings_inputs.provider_dirty(
                                source,
                                &this.settings,
                                &this.keys_to_clear,
                                cx,
                            )
                        })
                        .collect();
                    this.settings_inputs.hydrate_model_sources(
                        &settings,
                        &clean_sources,
                        window,
                        cx,
                    );
                    if !this.settings_inputs.context_dirty(&this.settings, cx) {
                        this.settings_inputs.hydrate_context(&settings, window, cx);
                    }
                    if !this.settings_inputs.feishu_dirty(&this.settings, cx)
                        && this.allow_unbound_dm_draft == this.settings.feishu.allow_unbound_dm
                    {
                        this.settings_inputs.hydrate_feishu(&settings, window, cx);
                        this.allow_unbound_dm_draft = settings.feishu.allow_unbound_dm;
                    }
                    if !this.remote_clear_access_token
                        && !this.settings_inputs.remote_dirty(&this.settings, cx)
                        && this.remote_enabled_draft == this.settings.remote_access.enabled
                        && this.remote_terminal_draft
                            == this.settings.remote_access.allow_remote_terminal
                        && this.remote_tunnel_enabled_draft
                            == this.settings.remote_access.tunnel.enabled
                    {
                        this.settings_inputs.hydrate_remote(&settings, window, cx);
                        this.remote_enabled_draft = settings.remote_access.enabled;
                        this.remote_terminal_draft = settings.remote_access.allow_remote_terminal;
                        this.remote_tunnel_enabled_draft = settings.remote_access.tunnel.enabled;
                    }
                    let old_remote_access = this.settings.remote_access.clone();
                    let synced_default = settings.default_model.clone();
                    // On startup the runtime model list can arrive first and already
                    // have started a query with the same credentials.
                    let previous = &this.settings.opencode_go;
                    if previous.has_api_key
                        && (!settings.opencode_go.has_api_key
                            || previous.api_key_masked != settings.opencode_go.api_key_masked)
                    {
                        this.settings_inputs.opencode_usage = OpenCodeUsage::default();
                    }
                    this.settings = settings;
                    let new_remote_access = this.settings.remote_access.clone();
                    let pairing_changed = old_remote_access.has_token
                        != new_remote_access.has_token
                        || old_remote_access.token_masked
                            != new_remote_access.token_masked
                        || old_remote_access.addr.trim() != new_remote_access.addr.trim()
                        || old_remote_access
                            .public_base_url
                            .trim_end_matches('/')
                            != new_remote_access
                                .public_base_url
                                .trim_end_matches('/')
                        || old_remote_access
                            .tunnel
                            .relay_url
                            .trim_end_matches('/')
                            != new_remote_access
                                .tunnel
                                .relay_url
                                .trim_end_matches('/')
                        || old_remote_access.tunnel.instance_id.trim()
                            != new_remote_access.tunnel.instance_id.trim()
                        || old_remote_access
                            .tunnel
                            .public_base_url
                            .trim_end_matches('/')
                            != new_remote_access
                                .tunnel
                                .public_base_url
                                .trim_end_matches('/');
                    if pairing_changed {
                        this.invalidate_pairing();
                    }
                    this.apply_synced_default_model(&synced_default);
                    if this.active_page == ActivePage::Settings
                        && this.settings_tab == SettingsTab::Models
                    {
                        this.prefill_provider_models(cx);
                        this.refresh_opencode_usage(UsageRefresh::Automatic, cx);
                        this.refresh_codex_usage(UsageRefresh::Automatic, cx);
                    }
                    this.feishu_status = f_stat;
                    this.feishu_bind = f_bind;
                    this.weixin_status = w_stat;
                    this.remote_status = r_stat;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn apply_memories_list(
        &mut self,
        memories: Vec<MemoryEntryView>,
        cx: &mut Context<Self>,
    ) -> bool {
        let list_changed = self.memories != memories;
        if list_changed {
            self.memories = memories;
            self.memories_version = self.memories_version.wrapping_add(1);
        }
        let mut refresh_viewing_path: Option<String> = None;
        let mut reset_deleted = false;
        if let Some(active_path) = self.memory_workspace.active_path().map(str::to_string) {
            if let Some(updated) = self.memories.iter().find(|e| e.path == active_path).cloned() {
                if let MemoryDocState::Viewing { revision, .. } = &self.memory_workspace.doc
                    && !updated.revision.is_empty()
                    && updated.revision != *revision
                {
                    refresh_viewing_path = Some(updated.path.clone());
                }
                self.memory_workspace.sync_entry_metadata(&updated);
            } else if !self.memory_workspace.is_editing() {
                reset_deleted = true;
            }
        }
        if reset_deleted {
            self.memory_workspace.doc = MemoryDocState::Empty;
        }
        let mut state_changed = list_changed || reset_deleted;
        if let Some(path) = refresh_viewing_path {
            self.fetch_memory_file(path, false, cx);
            state_changed = true;
        } else if self.active_page == ActivePage::Settings
            && self.settings_tab == SettingsTab::Memory
            && self.settings.memory.enabled
            && matches!(self.memory_workspace.doc, MemoryDocState::Empty)
            && !self.memories.is_empty()
        {
            self.auto_select_first_memory(cx);
            state_changed = true;
        }
        state_changed
    }

    fn refresh_memories(&mut self, cx: &mut Context<Self>) {
        self.load_memories(Intent::Read, false, cx);
    }

    fn load_memories(&mut self, intent: Intent, background: bool, cx: &mut Context<Self>) {
        let key = self.view_key();
        let generation = key.target;
        let Some(ticket) = self.reads.memories.begin((key, background), intent) else { return };
        if !background {
            self.memory_workspace.refreshing = true;
            if self.active_page == ActivePage::Settings && self.settings_tab == SettingsTab::Memory {
                cx.notify();
            }
        }
        // Dispatch immediately on tokio so the first hop never waits behind ForegroundExecutor.
        let api = self.api.clone();
        let task = self.rt.spawn(async move { api.list_memories().await });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| {
                let Some(dirty) = this.reads.memories.finish(ticket) else { return };
                let was_refreshing = std::mem::take(&mut this.memory_workspace.refreshing);
                if this.api.read_generation() != generation { return; }
                match res {
                    Ok(Ok(memories)) => {
                        let changed = this.apply_memories_list(memories, cx);
                        if changed || was_refreshing {
                            this.notify_if_visible(cx);
                        }
                    }
                    _ if background => this.notify_if_visible(cx),
                    Ok(Err(err)) => {
                        this.set_banner(format!("刷新长期记忆失败：{err}"), true, cx);
                    }
                    Err(err) => {
                        this.set_banner(format!("刷新长期记忆失败：{err}"), true, cx);
                    }
                }
                if dirty {
                    if this.window_visible {
                        this.load_memories(Intent::Read, background, cx);
                    } else {
                        this.hidden_refresh_mgmt = true;
                    }
                }
            });
        })
        .detach();
    }

    fn receive_subagent_update(&mut self, update: SubagentTaskUpdate) -> bool {
        if self.current_vm.session_id == update.session_id {
            self.current_vm.apply_subagent_task_update(update)
        } else if let Some(st) = self.right_wb.side_chat_tabs.get_mut(&update.session_id) {
            st.vm.apply_subagent_task_update(update)
        } else {
            false
        }
    }

    // A missed global frame must not require a full replay or disrupt a live run.
    fn repair_subagents(&mut self, cx: &mut Context<Self>) {
        if !self.window_visible || self.subagent_sync_pending {
            return;
        }
        let sessions: Vec<_> = std::iter::once(&self.current_vm)
            .chain(self.right_wb.side_chat_tabs.values().map(|st| &st.vm))
            .filter(|vm| !vm.session_id.is_empty())
            .filter_map(|vm| {
                let ids = vm.active_subagent_ids();
                (!ids.is_empty()).then(|| (vm.session_id.clone(), ids))
            })
            .collect();
        if sessions.is_empty() {
            return;
        }
        self.subagent_sync_pending = true;
        let api = self.api.clone();
        let generation = api.generation();
        let job = self.rt.spawn(async move {
            let mut updates = Vec::new();
            for (sid, ids) in sessions {
                for batch in ids.chunks(32) {
                    if let Ok(results) = api.subagent_updates(&sid, batch).await {
                        updates.extend(results);
                    }
                }
            }
            updates
        });
        cx.spawn(async move |this, cx| {
            let updates = job.await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                this.subagent_sync_pending = false;
                if this.api.generation() != generation {
                    return;
                }
                let mut changed = false;
                for update in updates {
                    changed |= this.receive_subagent_update(update);
                }
                if changed {
                    this.notify_if_visible(cx);
                }
            });
        })
        .detach();
    }

    fn start_global_event_listener(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(15)).await;
                if this.update(cx, |this, cx| {
                    this.repair_subagents(cx);
                    if this.api.shared_runs() {
                        this.sync_runs(cx);
                        this.reconcile_shared(cx);
                    }
                }).is_err() {
                    break;
                }
            }
        })
        .detach();
        let api = self.api.clone();
        let sidecar = self.sidecar.clone();
        let rt = self.rt.clone();
        let (tx, rx) = async_channel::bounded::<GlobalEvent>(64);

        let control_api = api.clone();
        let control_tx = tx.clone();
        let bridge_visible = self.window_visible_flag.clone();
        let bridge_wake = self.window_visible_notify.clone();
        let remote_events = control_api
            .remote
            .as_ref()
            .map(|r| (r.clone(), r.events.subscribe()));
        let bridge_handle = rt.spawn(async move {
            if let Some((remote, mut events)) = remote_events {
                if !control_api.online()
                    && control_tx.send(GlobalEvent {
                        event_type: "global_disconnected".into(),
                        payload: json!(null),
                        timestamp: String::new(),
                        received_at: std::time::Instant::now(),
                    }).await.is_err()
                {
                    return;
                }
                loop {
                    let event = tokio::select! {
                        received = events.recv() => match received {
                            Ok(event) => event,
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => GlobalEvent {
                                event_type: "global_events_lagged".into(),
                                payload: json!(null),
                                timestamp: String::new(),
                                received_at: std::time::Instant::now(),
                            },
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        },
                        _ = remote.wake.notified() => GlobalEvent {
                            event_type: "oauth_callback".into(),
                            payload: json!(null),
                            timestamp: String::new(),
                            received_at: std::time::Instant::now(),
                        },
                    };
                    if control_tx.send(event).await.is_err() {
                        break;
                    }
                }
                return;
            }
            let mut previous = None;
            loop {
                if !bridge_visible.load(Ordering::Relaxed) {
                    let notified = bridge_wake.notified();
                    if !bridge_visible.load(Ordering::Relaxed) {
                        notified.await;
                    }
                    continue;
                }
                let (kind, payload) = match control_api.browser_bridge_connected().await {
                    Ok(v) => ("browser_bridge_status", json!(v)),
                    Err(_) => ("browser_bridge_status_unavailable", serde_json::json!({})),
                };
                if previous.as_ref() != Some(&(kind, payload.clone())) {
                    previous = Some((kind, payload.clone()));
                    let event = GlobalEvent {
                        event_type: kind.to_string(),
                        payload,
                        timestamp: String::new(),
                        received_at: std::time::Instant::now(),
                    };
                    if control_tx.send(event).await.is_err() {
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        });
        self.bg_tokio_tasks.push(bridge_handle);
        if self.api.remote.is_none() {
            let events_handle = rt.spawn(async move {
                loop {
                    api.async_enabled().await;
                    let _ = api.subscribe_global_events(tx.clone(), false).await;
                    if tx
                        .send(GlobalEvent {
                            event_type: "global_disconnected".into(),
                            payload: json!(null),
                            timestamp: String::new(),
                            received_at: std::time::Instant::now(),
                        })
                        .await
                        .is_err()
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    let sidecar_check = sidecar.clone();
                    if let Ok(Ok(Some(new_ep))) =
                        tokio::task::spawn_blocking(move || sidecar_check.ensure_running()).await
                    {
                        tracing::warn!(
                            base_url = %new_ep.base_url,
                            "respawned exited tukad sidecar and updated desktop API endpoint"
                        );
                        api.update_endpoint(new_ep);
                    } else {
                        api.update_endpoint(sidecar.endpoint());
                    }
                }
            });
            self.bg_tokio_tasks.push(events_handle);
        }

        let listener_task = cx.spawn(async move |this, cx| {
            while let Ok(evt) = rx.recv().await {
                if this
                    .update(cx, |this, cx| {
                    let mut changed = false;
                    if evt.event_type == "connection_error" {
                        this.set_banner(evt.payload.as_str().unwrap_or("连接失败").to_string(), true, cx);
                        return;
                    }
                    // A parked window can miss the disconnect before it subscribes.
                    let reconnected = (evt.event_type == "global_connected"
                        && (this.global_reconnecting || this.projects_generation != this.api.generation()))
                        || evt.event_type == "global_events_lagged";
                    if reconnected || evt.event_type == "global_connected" {
                        this.sync_runs(cx);
                        this.reconcile_shared(cx);
                    }
                    if reconnected {
                        for cards in this.task_cards.iter().chain(&this.side_task_cards) {
                            cards.update(cx, |cards, cx| cards.refresh(cx));
                        }
                        this.right_wb.shell_inspector.reconnect();
                        this.sync_inspected_shell_task(cx);
                        this.repair_subagents(cx);
                        this.sync_coding_tabs(true, cx);
                    }
                    if evt.event_type == "instance_settings_changed"
                        || (this.api.remote.is_some() && (reconnected
                            || matches!(evt.event_type.as_str(), "oauth_callback" | "chat_model_updated")))
                    {
                        this.instances.refresh = true;
                        this.instances.reload |= reconnected;
                        changed = true;
                        if evt.event_type == "oauth_callback" {
                            this.openai_oauth_authorize_url = None;
                            this.instances.callback_pending = true;
                        }
                    }
                    if !matches!(
                        evt.event_type.as_str(),
                        "browser_bridge_status" | "browser_bridge_status_unavailable" | "global_disconnected"
                    ) && this.global_reconnecting
                    {
                        this.global_reconnecting = false;
                        changed = true;
                    }
                    // V1 notifications invalidate projections. Even a seemingly current
                    // finish can race a newer claim whose start hint was dropped.
                    if this.api.shared_runs()
                        && matches!(evt.event_type.as_str(), "run_started" | "run_finished")
                        && evt.payload["runId"].as_str().is_some_and(|id| !id.is_empty())
                        && let Some(sid) = evt.payload["sessionId"].as_str()
                    {
                        let started = evt.event_type == "run_started";
                        let parent_sid = evt.payload["parentSessionId"]
                            .as_str()
                            .filter(|s| !s.is_empty());
                        let compacting = started && (evt.payload["kind"] == "manual_compaction"
                            || evt.payload["source"] == "manual_compaction");
                        if parent_sid.is_none() {
                            changed |= if started { this.running_sessions.insert(sid.to_owned()) }
                                else { this.running_sessions.remove(sid) };
                        }
                        changed |= if compacting { this.compacting_sessions.insert(sid.to_owned()) }
                            else { this.compacting_sessions.remove(sid) };
                        if sid == this.current_vm.session_id || this.right_wb.side_chat_tabs.contains_key(sid) {
                            this.sync_run(sid, cx);
                        }
                        if changed { this.notify_if_visible(cx); }
                        if let Some(parent) = parent_sid {
                            if parent == this.current_vm.session_id && this.window_visible {
                                this.load_side_chats(Intent::Changed, cx);
                            }
                        } else {
                            this.refresh_sessions_if_visible(cx);
                        }
                        return;
                    }
                    match evt.event_type.as_str() {
                        "global_disconnected" => {
                            if this.global_reconnecting {
                                return;
                            }
                            this.global_reconnecting = true;
                            changed = true;
                        }
                        "browser_bridge_status" => {
                            let connected = evt.payload.as_bool();
                            if this.browser_bridge_connected == connected
                                && !this.browser_bridge_status_unavailable
                            {
                                return;
                            }
                            this.browser_bridge_connected = connected;
                            this.browser_bridge_status_unavailable = false;
                            changed = true;
                        }
                        "browser_bridge_status_unavailable" => {
                            if this.browser_bridge_status_unavailable {
                                return;
                            }
                            this.browser_bridge_status_unavailable = true;
                            changed = true;
                        }

                        "coding_agent_event" => {
                            changed |= this.receive_coding_event(&evt.payload, cx);
                        }
                        "browser_agent_progress" | "computer_agent_progress" | "coding_agent_progress" => {
                            let field = |key: &str| {
                                evt.payload.get(key).and_then(serde_json::Value::as_str)
                            };
                            if evt.event_type == "computer_agent_progress"
                                && let Some(action) = field("action")
                            {
                                this.maybe_prompt_macos_permissions_for_text(action, cx);
                            }
                            if let (Some(sid), Some(inv), Some(call), Some(step), Some(action)) = (
                                field("sessionId"),
                                field("invocationId"),
                                field("callId"),
                                evt.payload["step"].as_u64(),
                                field("action"),
                            ) {
                                if evt.event_type == "coding_agent_progress" {
                                    changed |= this.receive_coding_event(&evt.payload, cx);
                                }
                                let screenshot_path = field("screenshotPath")
                                    .or_else(|| field("screenshot_path"))
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(PathBuf::from);
                                apply_agent_progress(
                                    &mut this.agent_steps,
                                    &mut this.agent_status,
                                    (sid.into(), inv.into(), call.into()),
                                    step,
                                    action,
                                    screenshot_path,
                                );
                                if this.current_vm.session_id == sid
                                    || this.has_side_chat_session(sid)
                                {
                                    changed = true;
                                }
                            }
                        }
                        "browser_agent_usage" | "computer_agent_usage" | "coding_agent_usage" => {
                            let field = |key: &str| {
                                evt.payload.get(key).and_then(serde_json::Value::as_str)
                            };
                            if let (Some(sid), Some(inv), Some(call), Some(usage)) = (
                                field("sessionId"),
                                field("invocationId"),
                                field("callId"),
                                evt.payload
                                    .get("usage")
                                    .and_then(ReplyUsage::from_subagent_usage_json),
                            ) {
                                this.agent_usage
                                    .insert((sid.into(), inv.into(), call.into()), usage);
                                if this.current_vm.session_id == sid
                                    || this.has_side_chat_session(sid)
                                {
                                    changed = true;
                                }
                            }
                        }
                        "browser_agent_compaction" | "computer_agent_compaction" | "coding_agent_compaction" => {
                            let field = |key: &str| {
                                evt.payload.get(key).and_then(serde_json::Value::as_str)
                            };
                            if let (Some(sid), Some(inv), Some(call), Some(compaction)) = (
                                field("sessionId"),
                                field("invocationId"),
                                field("callId"),
                                evt.payload
                                    .get("compaction")
                                    .and_then(SubagentCompactionStatus::from_json),
                            ) {
                                this.agent_compaction
                                    .insert((sid.into(), inv.into(), call.into()), compaction);
                                if this.current_vm.session_id == sid
                                    || this.has_side_chat_session(sid)
                                {
                                    changed = true;
                                }
                            }
                        }
                        "tool_completed" => {
                            let field = |key: &str| {
                                evt.payload.get(key).and_then(serde_json::Value::as_str)
                            };
                            let result = evt.payload.get("result");
                            if this.macos_permissions.supported && let Some(result) = result {
                                this.maybe_prompt_macos_permissions_for_text(&result.to_string(), cx);
                            }
                            if let (Some(sid), Some(call_id)) =
                                (field("sessionId"), field("callId"))
                            {
                                let inv = field("invocationId").unwrap_or("");
                                if this.current_vm.session_id == sid {
                                    if this.current_vm
                                        .apply_early_tool_result(inv, call_id, result.cloned())
                                    {
                                        changed = true;
                                    }
                                } else {
                                    for st in this.right_wb.side_chat_tabs.values_mut() {
                                        if st.session_id.as_deref() == Some(sid)
                                            && st.vm.apply_early_tool_result(
                                                inv,
                                                call_id,
                                                result.cloned(),
                                            )
                                        {
                                            changed = true;
                                        }
                                    }
                                }
                            }
                        }
                        "subagent_task_updated" => {
                            if evt.payload["tool"] == "coding_agent" {
                                changed |= this.receive_coding_event(&evt.payload, cx);
                            }
                            if let Ok(update) = serde_json::from_value(evt.payload) {
                                changed |= this.receive_subagent_update(update);
                            }
                        }
                        "feishu_status" => {
                            let state = evt
                                .payload
                                .get("state")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let err = evt
                                .payload
                                .get("error")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let next = FeishuRuntimeStatus { state, error: err };
                            if this.feishu_status != next {
                                this.feishu_status = next;
                                changed = true;
                            }
                        }
                        "weixin_status" => {
                            if let Some(raw) = evt.payload.get("status")
                                && let Ok(next) =
                                    serde_json::from_value::<WeixinRuntimeStatus>(raw.clone())
                                && this.weixin_status != next
                            {
                                this.weixin_status = next;
                                changed = true;
                            }
                        }
                        "weixin_login_updated" => {
                            if let Some(raw) = evt.payload.get("login")
                                && let Ok(next) =
                                    serde_json::from_value::<WeixinLoginState>(raw.clone())
                            {
                                this.apply_weixin_login_state(next, cx);
                                changed = true;
                            }
                        }
                        "default_model_updated" => {
                            if let Some(dm) = evt
                                .payload
                                .get("defaultModel")
                                .and_then(|v| v.as_str())
                            {
                                this.apply_synced_default_model(dm);
                                changed = true;
                            }
                        }
                        "remote_status" => {
                            if let Ok(status) =
                                serde_json::from_value::<RemoteRuntimeStatus>(evt.payload.clone())
                                && this.remote_status != status
                            {
                                this.remote_status = status;
                                changed = true;
                            }
                        }
                        "openai_oauth_updated" => {
                            let status_val = evt
                                .payload
                                .get("status")
                                .cloned()
                                .unwrap_or_else(|| evt.payload.clone());
                            if let Ok(status) =
                                serde_json::from_value::<OpenAiOAuthStatus>(status_val)
                            {
                                let restart_required = evt
                                    .payload
                                    .get("restartRequired")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(status.restart_required);
                                let was_busy = this.openai_oauth_busy;
                                let is_silent = status.silent;
                                if !is_silent {
                                    this.openai_oauth_busy = false;
                                    if !status.pending {
                                        this.openai_oauth_authorize_url = None;
                                    }
                                }
                                let ready = status.connected
                                    && status.plan_usage_granted
                                    && !status.needs_reauth;
                                let last_err = status.last_error.clone();
                                let active_label = if !status.email.trim().is_empty() {
                                    status.email.trim().to_string()
                                } else if !status.name.trim().is_empty() {
                                    status.name.trim().to_string()
                                } else {
                                    String::new()
                                };
                                this.set_oauth_status(status);
                                this.refresh_codex_usage(UsageRefresh::PageOpen, cx);
                                changed = true;
                                if !was_busy && !is_silent {
                                    if ready {
                                        this.settings.openai.auth_mode =
                                            "chatgpt_oauth".to_string();
                                        this.openai_oauth_mode_draft = None;
                                        if restart_required {
                                            this.restart_sidecar_for_openai_oauth(cx);
                                        } else {
                                            this.load_models(Intent::Reload, None, cx);
                                            if !active_label.is_empty() {
                                                this.set_banner(
                                                    format!(
                                                        "ChatGPT 订阅授权已更新，当前账号：{active_label}"
                                                    ),
                                                    false,
                                                    cx,
                                                );
                                            } else {
                                                this.set_banner(
                                                    "ChatGPT 订阅授权已更新并就绪",
                                                    false,
                                                    cx,
                                                );
                                            }
                                        }
                                    } else if !last_err.is_empty() {
                                        this.set_banner(last_err, true, cx);
                                    }
                                }
                            }
                        }
                        "feishu_bind_request" => {
                            let code = evt
                                .payload
                                .get("code")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            this.queue_action_banner(
                                format!("收到飞书配对请求，配对码 {code}"),
                                BannerAction::ApproveFeishu(code.to_owned()),
                            );
                            this.refresh_management_tabs_if_visible(cx);
                            changed = true;
                        }
                        "async_task_updated" | "async_task_output_available" => {
                            if let Ok(task) = serde_json::from_value::<crate::api::types::AsyncTaskView>(
                                evt.payload["task"].clone(),
                            ) {
                                if task.tool == "shell" {
                                    this.promote_shell_tab_to_async(
                                        &task.session_id,
                                        &task.invocation_id,
                                        &task.call_id,
                                        &task.task_id,
                                        cx,
                                    );
                                }
                                if evt.payload["sessionId"].as_str() == Some(&task.session_id)
                                    && let Some(cards) = this.cards_for_session(&task.session_id, cx)
                                {
                                    cards.update(cx, |cards, cx| cards.receive(task, cx));
                                }
                            }
                        }
                        "shell_task_output_available" => {
                            if let (Some(sid), Some(inv), Some(call)) = (
                                evt.payload["sessionId"].as_str(),
                                evt.payload["invocationId"].as_str(),
                                evt.payload["callId"].as_str(),
                            ) {
                                let status = evt.payload["status"].as_str().unwrap_or("running");
                                let stdout_bytes = evt.payload["stdoutBytes"].as_u64().unwrap_or(0);
                                let stderr_bytes = evt.payload["stderrBytes"].as_u64().unwrap_or(0);
                                this.on_inline_shell_output_event(
                                    sid,
                                    inv,
                                    call,
                                    status,
                                    stdout_bytes,
                                    stderr_bytes,
                                    cx,
                                );
                            }
                        }
                        "session_run_changed" => {
                            if let Some(sid) = evt.payload["sessionId"].as_str()
                                && (sid == this.current_vm.session_id || this.right_wb.side_chat_tabs.contains_key(sid)) {
                                this.sync_run(sid,cx);
                            }
                            if evt.payload["parentSessionId"] == this.current_vm.session_id && this.window_visible {
                                this.load_side_chats(Intent::Changed, cx);
                            }
                        }
                        "run_started" => {
                            if let Some(sid) = evt.payload["sessionId"].as_str() {
                                if evt.payload["source"] == "async_task" { this.automatic_sessions.insert(sid.to_owned()); }
                                else { this.automatic_sessions.remove(sid); }
                            }
                            let parent_sid = evt
                                .payload
                                .get("parentSessionId")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            if let Some(sid) = evt.payload.get("sessionId").and_then(|v| v.as_str())
                            {
                                if !parent_sid.is_empty() {
                                    if evt.payload["source"] == "manual_compaction" {
                                        this.compacting_sessions.insert(sid.to_owned());
                                    }
                                    for st in this.right_wb.side_chat_tabs.values_mut() {
                                        if st.session_id.as_deref() == Some(sid) {
                                            st.vm.running = true;
                                        }
                                    }
                                    if parent_sid == this.current_vm.session_id {
                                        this.load_side_chats(Intent::Changed, cx);
                                    }
                                } else {
                                    if evt.payload["source"] == "manual_compaction" {
                                        this.compacting_sessions.insert(sid.to_owned());
                                    }
                                    this.run_notices.remove(sid);
                                    this.running_sessions.insert(sid.to_string());
                                    this.ensure_active_session_metadata(sid.to_string(), cx);
                                    if this.current_vm.session_id == sid
                                        && !this.current_vm.running
                                        && !this.session_loading
                                    {
                                        this.attach_running_session_stream(sid.to_string(), cx);
                                    }
                                    this.refresh_sessions_if_visible(cx);
                                }
                            }
                            changed = true;
                        }
                        "session_navigation_updated" => {
                            if let Some(parent) = evt.payload["parentSessionId"].as_str() {
                                if parent == this.current_vm.session_id && this.window_visible {
                                    this.load_side_chats(Intent::Changed, cx);
                                }
                            } else {
                                this.refresh_sessions_if_visible(cx);
                            }
                        }
                        "session_title_updated" => {
                            if let (Some(sid), Some(title)) = (
                                evt.payload.get("sessionId").and_then(|v| v.as_str()),
                                evt.payload.get("title").and_then(|v| v.as_str()),
                            ) {
                                let title = title.trim();
                                if !sid.is_empty() && !title.is_empty() {
                                    if this.current_vm.session_id == sid {
                                        this.current_vm.title = title.to_string();
                                    }
                                    this.apply_session_title_locally(sid, title);
                                }
                            }
                            this.refresh_sessions_if_visible(cx);
                            changed = true;
                        }
                        "side_chat_created" => {
                            if evt
                                .payload
                                .get("parentSessionId")
                                .and_then(|v| v.as_str())
                                == Some(this.current_vm.session_id.as_str())
                            {
                                this.load_side_chats(Intent::Changed, cx);
                                changed = true;
                            }
                        }
                        "session_deleted" => {
                            let is_side_chat = evt
                                .payload
                                .get("parentSessionId")
                                .and_then(|v| v.as_str())
                                .is_some_and(|s| !s.is_empty());
                            if let Some(sid) = evt.payload.get("sessionId").and_then(|v| v.as_str())
                            {
                                this.deleting_sessions.remove(sid);
                                if is_side_chat {
                                    this.shared.remove_session(sid);
                                    this.clear_side_question(sid);
                                    this.message_queue.clear_session(sid);
                                    this.pending_steers.remove(sid);
                                    this.compacting_sessions.remove(sid);
                                    this.agent_steps.retain(|(s, _, _), _| s != sid);
                                    this.agent_status.retain(|(s, _, _), _| s != sid);
                                    this.agent_usage.retain(|(s, _, _), _| s != sid);
                                    this.agent_compaction.retain(|(s, _, _), _| s != sid);
                                    if this
                                        .selected_agent
                                        .as_ref()
                                        .is_some_and(|(s, _, _)| s == sid)
                                    {
                                        this.selected_agent = None;
                                    }
                                    if this.right_wb.purge_side_chat(sid) {
                                        this.sync_inspector_visible_compat();
                                    }
                                } else {
                                    this.remove_session_locally(sid, cx);
                                }
                            }
                            if evt
                                .payload
                                .get("parentSessionId")
                                .and_then(|v| v.as_str())
                                == Some(this.current_vm.session_id.as_str())
                            {
                                this.load_side_chats(Intent::Changed, cx);
                            }
                            if !is_side_chat {
                                this.refresh_sessions_if_visible(cx);
                            }
                            changed = true;
                        }
                        "run_finished" | "session_updated" => {
                            if evt.event_type == "run_finished" && let Some(sid) = evt.payload["sessionId"].as_str() {
                                this.automatic_sessions.remove(sid);
                            }
                            let waiting = evt.payload["status"] == "waiting_for_user";
                            let side_parent = evt
                                .payload
                                .get("parentSessionId")
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.is_empty());
                            if let Some(parent_id) = side_parent {
                                if let Some(sid) = evt.payload.get("sessionId").and_then(|v| v.as_str())
                                {
                                    if evt.event_type == "run_finished" {
                                        this.pending_steers.remove(sid);
                                        if !waiting {
                                            this.clear_side_question(sid);
                                        }
                                        let (failed, error) = run_finished_error(&evt.payload);
                                        let manual = evt.payload["source"] == "manual_compaction";
                                        if manual {
                                            this.compacting_sessions.remove(sid);
                                        }
                                        if let Some(st) = this.right_wb.side_chat_tabs.get_mut(sid)
                                            && st.can_refresh()
                                        {
                                            // Local streams and rollback apply their own completion state.
                                            st.vm.running = false;
                                            st.cancelling = false;
                                            if let Some(err) = error
                                                .filter(|e| failed && !e.message.trim().is_empty())
                                            {
                                                st.error = Some(err.message);
                                            }
                                            this.load_side_chat_detail(sid, cx);
                                        }
                                        if !waiting && (!failed || manual) {
                                            this.send_next_queued_message(sid.to_string(), cx);
                                        }
                                    }
                                }
                                if parent_id == this.current_vm.session_id {
                                    this.load_side_chats(Intent::Changed, cx);
                                }
                                changed = true;
                            } else {
                                if let Some(sid) = evt.payload.get("sessionId").and_then(|v| v.as_str())
                                {
                                    this.running_sessions.remove(sid);
                                    if evt.event_type == "run_finished" {
                                        this.cancelling_sessions.remove(sid);
                                        this.pending_steers.remove(sid);
                                        this.action_banners.retain(|(_, action)| {
                                            waiting || !matches!(action, BannerAction::Reply(session) if session == sid)
                                        });
                                        let (failed, error) = run_finished_error(&evt.payload);
                                        let manual = evt.payload["source"] == "manual_compaction";
                                        if manual {
                                            this.compacting_sessions.remove(sid);
                                        }
                                        if !waiting && (!failed || manual) {
                                            this.send_next_queued_message(sid.to_string(), cx);
                                        }
                                        if !waiting && let Some(old) = this.pending_questions.remove(sid) {
                                            this.question_drafts.remove(&old.request_id);
                                        }
                                        if let Some(error) = error.filter(|e| failed && !e.message.trim().is_empty()) {
                                            this.run_notices
                                                .entry(sid.to_string())
                                                .or_insert(error.message);
                                        }
                                        if this.current_vm.session_id == sid && !this.session_loading {
                                            this.current_vm.running = false;
                                            if !failed || manual {
                                                this.reload_session(sid.to_string(), None, cx);
                                            }
                                        }
                                    } else if this.current_vm.session_id == sid
                                        && !this.current_vm.running
                                        && !this.session_loading
                                    {
                                        this.reload_session(sid.to_string(), None, cx);
                                    }
                                    if !this.running_sessions.contains(sid)
                                        && !this.pending_questions.contains_key(sid)
                                    {
                                        this.active_session_cache.remove(sid);
                                        this.active_meta_inflight.remove(sid);
                                        this.archived_active_sessions.remove(sid);
                                    }
                                }
                                this.refresh_sessions_if_visible(cx);
                                this.refresh_git_status_if_visible(cx);
                                changed = true;
                            }
                        }
                        "run_steered" => {
                            if let Some(raw_s) = evt.payload.get("steer")
                                && let Ok(steer) =
                                    serde_json::from_value::<SteerMessage>(raw_s.clone())
                                {
                                    let sid = steer.session_id.clone();
                                    let entry = this.pending_steers.entry(sid).or_default();
                                    if !entry.iter().any(|m| m.id == steer.id) {
                                        entry.push(steer);
                                        changed = true;
                                    }
                                }
                        }
                        "run_steer_delivered" => {
                            if let Some(sid) = evt.payload.get("sessionId").and_then(|v| v.as_str())
                            {
                                let ids: HashSet<String> = evt
                                    .payload
                                    .get("ids")
                                    .and_then(|v| v.as_array())
                                    .map(|arr| {
                                        arr.iter()
                                            .filter_map(|v| v.as_str().map(String::from))
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                if let Some(queue) = this.pending_steers.get_mut(sid) {
                                    let before = queue.len();
                                    if ids.is_empty() {
                                        queue.clear();
                                    } else {
                                        queue.retain(|m| !ids.contains(&m.id));
                                    }
                                    if queue.is_empty() {
                                        this.pending_steers.remove(sid);
                                    }
                                    if before > 0 {
                                        changed = true;
                                    }
                                }
                            }
                        }
                        "user_question_requested" => {
                            let is_side_chat = evt
                                .payload
                                .get("parentSessionId")
                                .and_then(|v| v.as_str())
                                .is_some_and(|s| !s.is_empty());
                            if let Some(raw_q) = evt.payload.get("question")
                                && let Ok(pq) =
                                    serde_json::from_value::<PendingQuestion>(raw_q.clone())
                            {
                                let sid = pq.session_id.clone();
                                this.pending_questions.insert(sid.clone(), pq);
                                changed = true;
                                if is_side_chat || this.has_side_chat_session(&sid) {
                                    if let Some(side) = this.right_wb.side_chat_tabs.get_mut(&sid) {
                                        side.vm.running = true;
                                    }
                                } else {
                                    this.ensure_active_session_metadata(sid.clone(), cx);
                                    // sync_question_draft consumes this before banners
                                    // render if the question is actually on screen.
                                    let title = this
                                        .task_lists
                                        .values()
                                        .flat_map(|tasks| &tasks.page.sessions)
                                        .find(|s| s.id == sid)
                                        .map(|s| s.title.as_str())
                                        .filter(|t| !t.trim().is_empty())
                                        .unwrap_or("后台任务");
                                    this.queue_action_banner(
                                        format!("任务「{title}」正在等待你的回复"),
                                        BannerAction::Reply(sid),
                                    );
                                }
                            }
                        }
                        "user_question_resolved" => {
                            let sid = evt
                                .payload
                                .get("sessionId")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let req_id = evt
                                .payload
                                .get("requestId")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let (resolved_changed, session_cleared) =
                                resolve_pending_question_state(
                                    &mut this.pending_questions,
                                    &mut this.question_drafts,
                                    &mut this.action_banners,
                                    sid,
                                    req_id,
                                );
                            if session_cleared && !this.running_sessions.contains(sid) {
                                this.active_session_cache.remove(sid);
                                this.active_meta_inflight.remove(sid);
                                this.archived_active_sessions.remove(sid);
                            }
                            if resolved_changed {
                                changed = true;
                            }
                        }
                        "schedule_finished" => {
                            let name = evt
                                .payload
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("定时任务");
                            let status = evt
                                .payload
                                .get("status")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            this.set_banner(
                                format!("定时任务「{name}」已结束（{status}）"),
                                status == "error",
                                cx,
                            );
                            this.refresh_sessions_if_visible(cx);
                            this.refresh_management_tabs_if_visible(cx);
                            changed = true;
                        }
                        _ => {}
                    }
                    if changed {
                        this.notify_if_visible(cx);
                    }
                })
                .is_err()
                {
                    break;
                }
            }
        });
        self._bg_tasks.push(listener_task);
    }

    fn record_nav(&mut self, entry: NavEntry) {
        if self.nav_suppress_record {
            return;
        }
        push_nav_entry(&mut self.nav_history, &mut self.nav_index, entry);
    }

    fn can_go_back(&self) -> bool {
        self.nav_index > 0
    }

    fn can_go_forward(&self) -> bool {
        self.nav_index + 1 < self.nav_history.len()
    }

    fn is_dirty(&self, cx: &App) -> bool {
        if self.active_page != ActivePage::Settings {
            return false;
        }
        match self.settings_tab {
            SettingsTab::Models => {
                self.model_settings_dirty(cx)
                    || self.settings_inputs.context_dirty(&self.settings, cx)
                    || self.default_model_draft.is_some()
                    || self.gemini_mode_draft.is_some()
                    || self.openai_oauth_mode_draft.is_some()
            }
            SettingsTab::RemoteAccess => {
                self.remote_clear_access_token
                    || self.settings_inputs.remote_dirty(&self.settings, cx)
                    || self.remote_enabled_draft != self.settings.remote_access.enabled
                    || self.remote_terminal_draft
                        != self.settings.remote_access.allow_remote_terminal
                    || self.remote_tunnel_enabled_draft
                        != self.settings.remote_access.tunnel.enabled
            }
            SettingsTab::Channels => {
                self.settings_inputs.feishu_dirty(&self.settings, cx)
                    || self.allow_unbound_dm_draft != self.settings.feishu.allow_unbound_dm
            }
            SettingsTab::Memory => self.memory_workspace.is_dirty(),
            SettingsTab::Schedules => {
                !self.settings_inputs.sched_name.read(cx).value().is_empty()
                    || !self
                        .settings_inputs
                        .sched_prompt
                        .read(cx)
                        .value()
                        .is_empty()
                    || self.settings_inputs.sched_time.read(cx).value().as_str() != "09:00"
                    || self.schedule_draft_kind != "daily"
            }
            SettingsTab::Mcp => self.mcp_panel.has_unsaved_edit(cx),
            SettingsTab::Browser | SettingsTab::Workspace => false,
        }
    }

    // Navigation can also start from global actions and callbacks without a
    // Window argument. Defer the dialog until the current entity update ends.
    fn confirm_discard(
        &self,
        next: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_dirty(cx) || self.settings_saving || self.memory_workspace.saving {
            return false;
        }
        let handle = self.window_handle;
        let entity = cx.entity().downgrade();
        let next = Rc::new(next);
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                if window.has_active_dialog(cx) {
                    return;
                }
                window.open_alert_dialog(cx, move |alert, _, _| {
                    let entity = entity.clone();
                    let next = next.clone();
                    alert
                        .title("放弃未保存的修改？")
                        .description("离开后，此表单中的修改将被丢弃。")
                        .confirm()
                        .ok_text("放弃修改")
                        .ok_variant(ButtonVariant::Danger)
                        .cancel_text("继续编辑")
                        .on_ok(move |_, window, cx| {
                            let _ = entity.update(cx, |this, cx| {
                                this.discard_settings_draft(window, cx);
                                next(this, window, cx);
                            });
                            true
                        })
                });
            });
        });
        true
    }

    fn discard_settings_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.settings_tab {
            SettingsTab::Models => {
                self.default_model_draft = None;
                self.gemini_mode_draft = None;
                self.settings_inputs.studio_key_required = false;
                self.openai_oauth_mode_draft = None;
                self.keys_to_clear.clear();
                self.settings_inputs.pickers.clear();
                self.settings_inputs.connections = Default::default();
                self.settings_inputs
                    .hydrate_models(&self.settings, window, cx);
                self.settings_inputs
                    .hydrate_context(&self.settings, window, cx);
            }
            SettingsTab::RemoteAccess => {
                self.remote_clear_access_token = false;
                self.remote_enabled_draft = self.settings.remote_access.enabled;
                self.remote_terminal_draft = self.settings.remote_access.allow_remote_terminal;
                self.remote_tunnel_enabled_draft = self.settings.remote_access.tunnel.enabled;
                self.settings_inputs
                    .hydrate_remote(&self.settings, window, cx);
                self.clear_remote_sensitive();
            }
            SettingsTab::Channels => {
                self.allow_unbound_dm_draft = self.settings.feishu.allow_unbound_dm;
                self.settings_inputs
                    .hydrate_feishu(&self.settings, window, cx);
            }
            SettingsTab::Memory => {
                self.discard_memory_edit(window, cx);
            }
            SettingsTab::Schedules => self.reset_schedule_form(window, cx),
            SettingsTab::Mcp => self.mcp_panel.clear(),
            SettingsTab::Browser | SettingsTab::Workspace => {}
        }
    }

    fn reset_schedule_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.schedule_draft_kind = "daily".into();
        self.schedule_weekday = 1;
        self.schedule_validation = false;
        self.settings_inputs
            .sched_name
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.settings_inputs
            .sched_prompt
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.settings_inputs
            .sched_time
            .update(cx, |s, cx| s.set_value("09:00", window, cx));
    }

    fn navigate_back(&mut self, cx: &mut Context<Self>) {
        if self.can_go_back() && !self.confirm_discard(|this, _, cx| this.navigate_back(cx), cx) {
            self.nav_index -= 1;
            self.apply_nav_entry(self.nav_history[self.nav_index].clone(), cx);
        }
    }

    fn navigate_forward(&mut self, cx: &mut Context<Self>) {
        if self.can_go_forward()
            && !self.confirm_discard(|this, _, cx| this.navigate_forward(cx), cx)
        {
            self.nav_index += 1;
            self.apply_nav_entry(self.nav_history[self.nav_index].clone(), cx);
        }
    }

    fn apply_nav_entry(&mut self, entry: NavEntry, cx: &mut Context<Self>) {
        self.nav_suppress_record = true;
        self.clear_remote_sensitive();
        match entry {
            NavEntry::Home { project_id } => {
                if self.session_loading
                    || !self.current_vm.session_id.is_empty()
                    || self.selected_project != project_id
                {
                    self.selected_project = project_id;
                    self.start_new_chat(cx);
                } else {
                    self.active_page = ActivePage::Chat;
                    cx.notify();
                }
            }
            NavEntry::Session(sid)
                if self.current_vm.session_id == sid && !self.session_loading =>
            {
                self.active_page = ActivePage::Chat;
                cx.notify();
            }
            NavEntry::Session(sid) => self.load_session(sid, cx),
            NavEntry::Settings(tab) => self.open_settings_tab(tab, cx),
            NavEntry::Projects(id) => {
                let project = self.projects.iter().find(|p| p.id == id).cloned();
                self.show_project_editor(project, cx);
            }
        }
        self.nav_suppress_record = false;
    }

    fn return_to_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm_discard(|this, window, cx| this.return_to_chat(window, cx), cx) {
            return;
        }
        self.mcp_panel.clear();
        self.active_page = ActivePage::Chat;
        let entry = if self.current_vm.session_id.is_empty() {
            NavEntry::Home {
                project_id: self.selected_project.clone(),
            }
        } else {
            NavEntry::Session(self.current_vm.session_id.clone())
        };
        self.record_nav(entry);
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn refresh_macos_permissions(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        if self.active_page == ActivePage::Settings && self.settings_tab == SettingsTab::Workspace {
            notification_permission::refresh(cx);
            // Keep the synchronous ExecutionPolicy XPC call off the UI thread.
            // Replacing the task cancels delivery of any earlier result.
            let check = self
                .rt
                .spawn_blocking(macos_permissions::developer_tool_status);
            self.developer_tool_check = Some(cx.spawn(async move |this, cx| {
                let status = check.await.unwrap_or(DeveloperToolStatus::Unknown);
                let _ = this.update(cx, |this, cx| {
                    if this.developer_tool_status != status {
                        this.developer_tool_status = status;
                        cx.notify();
                    }
                });
            }));
        }
        let status = macos_permissions::check_permissions();
        let changed = status != self.macos_permissions;
        self.permission_restart_highlighted |=
            status.missing_count() < self.macos_permissions.missing_count();
        self.macos_permissions = status.clone();
        if changed && status.supported {
            self.rt.spawn_blocking(move || {
                macos_permissions::record_observed_permissions(&status);
            });
        }
        cx.notify();
    }

    fn maybe_prompt_macos_permissions_for_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.api.remote.is_some() {
            return;
        }
        if !self.macos_permissions.supported
            || !macos_permissions::payload_indicates_macos_permission_error(text)
        {
            return;
        }
        self.refresh_macos_permissions(cx);
        if !self.macos_permissions.all_granted() && !self.permission_guide_dismissed {
            self.permission_guide_open = true;
            cx.notify();
        }
    }

    fn cancel_floating_drag_bar(&mut self) {
        self.floating_bar_generation = self.floating_bar_generation.wrapping_add(1);
        self.floating_bar_task = None;
        macos_permissions::hide_floating_drag_bar();
    }

    fn open_macos_permission_settings(
        &mut self,
        target: macos_permissions::PrivacyTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use macos_permissions::{PermissionPane, PrivacyTarget, StaleTccCleanupOutcome};

        self.cancel_floating_drag_bar();
        if let PrivacyTarget::Desktop(pane) = target {
            self.refresh_macos_permissions(cx);
            if self.macos_permissions.is_pane_granted(pane) {
                macos_permissions::open_settings_pane(target);
                return;
            }
            if pane == PermissionPane::ScreenRecording {
                self.permission_restart_highlighted = true;
                cx.notify();
            }
        } else {
            // Open immediately. The read-only ExecutionPolicy check runs before
            // showing the bar, independently of desktop-control TCC cleanup.
            macos_permissions::open_settings_pane(target);
            if !macos_permissions::supports_floating_drag_bar() {
                return;
            }
        }
        let app_path = self.macos_permissions.app_bundle_path.clone();
        let rt = self.rt.clone();
        let generation = self.floating_bar_generation;
        self.floating_bar_task = Some(cx.spawn_in(window, async move |this, cx| {
            if let PrivacyTarget::Desktop(pane) = target {
                let app_path_for_cleanup = app_path.clone();
                let cleanup = rt
                    .spawn_blocking(move || {
                        macos_permissions::prepare_ungranted_pane_before_open(
                            pane,
                            app_path_for_cleanup.as_deref(),
                        )
                    })
                    .await;
                let Ok(true) = this.update_in(cx, |this, _, cx| {
                    if this.floating_bar_generation != generation {
                        return false;
                    }
                    match cleanup {
                        Ok(Ok(StaleTccCleanupOutcome::ClearedAfterSignatureChange)) => {
                            this.set_banner(
                                format!(
                                    "检测到应用签名变更，已自动清除「{}」旧授权冲突记录。",
                                    pane.label_zh()
                                ),
                                false,
                                cx,
                            );
                        }
                        Ok(Ok(
                            StaleTccCleanupOutcome::ClearedInitial
                            | StaleTccCleanupOutcome::Unchanged,
                        )) => {}
                        Ok(Err(err)) => {
                            tracing::warn!(%err, "auto-clearing stale macOS TCC entry failed");
                        }
                        Err(err) => {
                            tracing::warn!(%err, "joining stale macOS TCC cleanup task failed");
                        }
                    }
                    macos_permissions::open_settings_pane(target);
                    this.refresh_macos_permissions(cx);
                    macos_permissions::supports_floating_drag_bar()
                        && !this.macos_permissions.is_pane_granted(pane)
                }) else {
                    return;
                };
            }
            if !macos_permissions::supports_floating_drag_bar() {
                return;
            }
            let Some(app_path) = app_path else {
                return;
            };
            let executor = cx.background_executor().clone();
            let still_pending = |this: &Self| {
                this.floating_bar_generation == generation
                    && match target {
                        PrivacyTarget::Desktop(pane) => {
                            !macos_permissions::check_permissions().is_pane_granted(pane)
                        }
                        PrivacyTarget::DeveloperTools => true,
                    }
            };
            let mut settings_visible = false;
            for delay in [120, 120, 150, 200, 250, 300, 350, 450] {
                executor.timer(Duration::from_millis(delay)).await;
                match this.update_in(cx, |this, window, _| {
                    if !still_pending(this) {
                        return None;
                    }
                    // Keep waiting while System Settings is still cold-launching and Tuka is active.
                    Some(
                        !window.is_window_active()
                            && macos_permissions::is_system_settings_window_visible(),
                    )
                }) {
                    Ok(Some(true)) => {
                        settings_visible = true;
                        break;
                    }
                    Ok(Some(false)) => {}
                    _ => return,
                }
            }
            if !settings_visible {
                return;
            }
            executor.timer(Duration::from_millis(180)).await;
            let check_developer_tools = async || {
                if target == PrivacyTarget::DeveloperTools {
                    rt.spawn_blocking(macos_permissions::developer_tool_status)
                        .await
                        .unwrap_or(DeveloperToolStatus::Unknown)
                } else {
                    DeveloperToolStatus::Unknown
                }
            };
            let dev = check_developer_tools().await;
            let watch_list = target != PrivacyTarget::Desktop(PermissionPane::Accessibility);
            let Ok(Some(initial_tuka_in_list)) = this.update_in(cx, |this, window, _| {
                if !still_pending(this)
                    || window.is_window_active()
                    || !macos_permissions::is_system_settings_window_visible()
                    || !target.needs_drag_bar(&this.macos_permissions, dev)
                {
                    return None;
                }
                let initial = watch_list
                    .then(macos_permissions::system_settings_top_list_tuka_state)
                    .flatten();
                // If Tuka already has a row, the user only needs to flip its switch.
                if target == PrivacyTarget::DeveloperTools && initial.is_some_and(|s| s.present) {
                    return None;
                }
                macos_permissions::show_floating_drag_bar(&app_path, target);
                macos_permissions::is_floating_drag_bar_visible().then_some(initial)
            }) else {
                return;
            };

            for _ in 0..450 {
                executor.timer(Duration::from_millis(650)).await;
                let dev = check_developer_tools().await;
                match this.update_in(cx, |this, window, cx| {
                    if this.floating_bar_generation != generation
                        || !macos_permissions::is_floating_drag_bar_visible()
                    {
                        return None;
                    }
                    if window.is_window_active()
                        || !macos_permissions::is_system_settings_window_visible()
                    {
                        macos_permissions::hide_floating_drag_bar();
                        return None;
                    }
                    if (target == PrivacyTarget::Desktop(PermissionPane::Accessibility)
                        && macos_permissions::check_permissions().accessibility)
                        || dev == DeveloperToolStatus::Granted
                    {
                        this.refresh_macos_permissions(cx);
                        macos_permissions::show_floating_drag_bar_granted();
                        return Some(true);
                    }
                    if watch_list
                        && let Some(current) =
                            macos_permissions::system_settings_top_list_tuka_state()
                        && ((!initial_tuka_in_list.is_some_and(|state| state.present)
                            && current.present)
                            || (!initial_tuka_in_list.is_some_and(|state| state.enabled)
                                && current.enabled))
                    {
                        macos_permissions::hide_floating_drag_bar();
                        return None;
                    }
                    if !macos_permissions::is_floating_drag_bar_dragging() {
                        macos_permissions::reposition_floating_drag_bar();
                    }
                    macos_permissions::is_floating_drag_bar_visible().then_some(false)
                }) {
                    Ok(Some(true)) => {
                        executor.timer(Duration::from_millis(1100)).await;
                        let fade = this.update_in(cx, |this, window, _| {
                            if this.floating_bar_generation != generation
                                || !macos_permissions::is_floating_drag_bar_visible()
                            {
                                return false;
                            }
                            if window.is_window_active()
                                || !macos_permissions::is_system_settings_window_visible()
                            {
                                macos_permissions::hide_floating_drag_bar();
                                return false;
                            }
                            macos_permissions::fade_out_floating_drag_bar();
                            true
                        });
                        if !matches!(fade, Ok(true)) {
                            return;
                        }
                        executor
                            .timer(Duration::from_millis(
                                macos_permissions::FLOATING_BAR_FADE_MS,
                            ))
                            .await;
                        break;
                    }
                    Ok(Some(false)) => {}
                    _ => return,
                }
            }
            let _ = this.update_in(cx, |this, _, _| {
                if this.floating_bar_generation == generation {
                    macos_permissions::hide_floating_drag_bar();
                }
            });
        }));
    }

    fn reset_macos_permissions(&mut self, cx: &mut Context<Self>) {
        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(macos_permissions::reset_stale_permissions)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.permission_restart_highlighted = true;
                this.refresh_macos_permissions(cx);
                match res {
                    Ok(Ok(())) => this.set_banner(
                        "已撤销辅助功能、屏幕录制和开发者工具授权。",
                        false,
                        cx,
                    ),
                    Ok(Err(err)) => this.set_banner(format!("撤销授权失败：{err}"), true, cx),
                    Err(err) => this.set_banner(format!("撤销授权失败：{err}"), true, cx),
                }
            });
        })
        .detach();
    }

    fn relaunch_macos_app(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm_discard(Self::relaunch_macos_app, cx) {
            return;
        }
        if Self::live_terminals(cx) {
            let owner = cx.weak_entity();
            window.open_alert_dialog(cx, move |a, _, _| {
                let owner = owner.clone();
                a.title("重启将结束所有本机和远程终端及其中的程序")
                    .confirm()
                    .cancel_text("取消")
                    .ok_text("重启")
                    .on_ok(move |_, w, cx| {
                        let _ = owner.update(cx, |t, cx| t.relaunch_after_confirmation(w, cx));
                        true
                    })
            });
            return;
        }
        self.relaunch_after_confirmation(window, cx);
    }
    fn relaunch_after_confirmation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_floating_drag_bar();
        if macos_permissions::relaunch_app(self.macos_permissions.app_bundle_path.as_deref()) {
            self.save_window_preferences(window, false, cx);
            crate::quit_with_terminals(cx, true);
        } else {
            self.set_banner("无法重启 Tuka", true, cx);
        }
    }

    fn dismiss_permission_guide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.permission_guide_open = false;
        self.permission_guide_dismissed = true;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn render_macos_permissions(
        &self,
        developer_tools: Option<DeveloperToolStatus>,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        render_macos_permissions_content(
            &self.macos_permissions,
            developer_tools,
            self.permission_restart_highlighted,
            PermissionActions {
                on_open_settings: Self::open_macos_permission_settings,
                on_refresh: Self::refresh_macos_permissions,
                on_reset: Self::reset_macos_permissions,
                on_relaunch: Self::relaunch_macos_app,
            },
            cx,
        )
    }

    fn render_permission_guide(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        if !window.has_active_dialog(cx)
            && !self.permission_guide_focus.contains_focused(window, cx)
        {
            self.permission_guide_focus.focus(window, cx);
        }

        let granted = self.macos_permissions.all_granted();
        let title = if granted {
            "权限已就绪"
        } else {
            "需要 macOS 桌面操控权限"
        };
        let theme = cx.theme();
        let title_color = if granted {
            theme.success
        } else {
            theme.foreground
        };
        let icon = if granted {
            IconName::Check
        } else {
            IconName::Shield
        };

        div()
            .id("macos-permission-guide")
            .role(Role::Dialog)
            .aria_label(title)
            .track_focus(&self.permission_guide_focus)
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .occlude()
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .bg(gpui::black().opacity(0.55))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.dismiss_permission_guide(window, cx);
                        }),
                    ),
            )
            .child(
                v_flex()
                    .id("macos-permission-guide-card")
                    .occlude()
                    .w_full()
                    .max_w(px(560.))
                    .max_h_full()
                    .overflow_y_scroll()
                    .p_4()
                    .gap_4()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .shadow_lg()
                    .child(
                        h_flex()
                            .gap_2()
                            .text_color(title_color)
                            .child(Icon::new(icon).small())
                            .child(div().flex_1().font_semibold().child(title))
                            .child(
                                Button::new("close-permission-guide")
                                    .ghost()
                                    .small()
                                    .icon(IconName::X)
                                    .label("关闭")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.dismiss_permission_guide(window, cx);
                                    })),
                            ),
                    )
                    .child(self.render_macos_permissions(None, cx))
                    .child(
                        h_flex().justify_end().child(
                            Button::new("defer-permission-guide")
                                .secondary()
                                .small()
                                .label("稍后处理")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.dismiss_permission_guide(window, cx);
                                })),
                        ),
                    ),
            )
    }

    fn open_settings_tab(&mut self, tab: SettingsTab, cx: &mut Context<Self>) {
        #[cfg(windows)]
        if tab == SettingsTab::Workspace {
            win_notifications::refresh(cx);
        }
        if self.active_page == ActivePage::Settings && self.settings_tab == tab {
            if tab == SettingsTab::Workspace && self.macos_permissions.supported {
                self.refresh_macos_permissions(cx);
            }
            return;
        }
        if self.confirm_discard(move |this, _, cx| this.open_settings_tab(tab, cx), cx) {
            return;
        }
        self.clear_remote_sensitive();
        self.active_page = ActivePage::Settings;
        self.settings_tab = tab;
        if tab == SettingsTab::Workspace && self.macos_permissions.supported {
            self.refresh_macos_permissions(cx);
        }
        self.autostart_status = crate::autostart::status();
        self.record_nav(NavEntry::Settings(tab));
        if tab == SettingsTab::Models {
            self.refresh_opencode_usage(UsageRefresh::PageOpen, cx);
            self.refresh_codex_usage(UsageRefresh::PageOpen, cx);
            self.prefill_provider_models(cx);
            self.refresh_models(cx);
        }
        if tab == SettingsTab::Mcp {
            self.mcp_request("list", "", "", String::new(), String::new(), 0, cx);
        } else if tab == SettingsTab::Memory {
            self.memory_workspace
                .list_scroll
                .set_offset(gpui::point(px(0.), px(0.)));
            if self.settings.memory.enabled
                && matches!(self.memory_workspace.doc, MemoryDocState::Empty)
            {
                self.auto_select_first_memory(cx);
            }
            self.refresh_memories(cx);
        } else {
            self.load_management_tabs(Intent::Read, cx);
        }
        cx.notify();
    }

    pub fn open_updates_from_external(&mut self, cx: &mut Context<Self>) {
        self.open_settings_tab(SettingsTab::Workspace, cx);
        if !self.update_snapshot.is_busy()
            && !matches!(
                self.update_snapshot.phase,
                UpdatePhase::ReadyToInstall { .. }
            )
        {
            self.updater.trigger_manual_check();
        }
    }

    fn update_channel(&self) -> UpdateChannel {
        self.preferences
            .update_channel
            .unwrap_or_else(UpdateChannel::installed)
    }

    fn set_update_channel(
        &mut self,
        channel: UpdateChannel,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.update_channel() == channel {
            return;
        }
        let previous = self.preferences.update_channel.replace(channel);
        if !self.sync_updater_settings() {
            self.preferences.update_channel = previous;
            self.set_banner("正在安装更新，暂时无法切换通道", true, cx);
            return;
        }
        self.update_banner_dismissed_tag = None;
        self.update_snapshot = self.updater.snapshot();
        self.save_window_preferences(window, false, cx);
        cx.notify();
    }

    fn sync_updater_settings(&self) -> bool {
        self.updater.update_settings(UpdateSettings {
            channel: self.update_channel(),
            auto_check: self.auto_check_updates,
            auto_download: self.auto_download_updates,
            download_source: self.update_download_source,
            skipped_version: self.skipped_update_version.clone(),
        })
    }

    fn set_auto_check_updates(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.auto_check_updates = enabled;
        self.sync_updater_settings();
        self.set_banner(
            if enabled {
                "已开启自动检查更新"
            } else {
                "已关闭自动检查更新（仍可随时手动检查）"
            },
            false,
            cx,
        );
        cx.notify();
    }

    fn set_auto_download_updates(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.auto_download_updates = enabled;
        self.sync_updater_settings();
        if enabled
            && self.update_snapshot.can_auto_install
            && let UpdatePhase::Available { release } = &self.update_snapshot.phase
        {
            self.updater.trigger_download(release.clone());
        }
        self.set_banner(
            if enabled {
                "已开启自动后台下载更新"
            } else {
                "已关闭自动后台下载更新"
            },
            false,
            cx,
        );
        cx.notify();
    }

    fn set_update_download_source(&mut self, source: DownloadSource, cx: &mut Context<Self>) {
        if self.update_download_source == source {
            return;
        }
        self.update_download_source = source;
        self.sync_updater_settings();
        let message = if matches!(self.update_snapshot.phase, UpdatePhase::Downloading { .. }) {
            format!("已切换更新下载线路为「{}」（下次下载生效）", source.label())
        } else {
            format!("已切换更新下载线路为「{}」", source.label())
        };
        self.set_banner(message, false, cx);
        cx.notify();
    }

    fn set_skipped_update_version(&mut self, version: Option<String>, cx: &mut Context<Self>) {
        self.skipped_update_version = version.clone();
        self.sync_updater_settings();
        if let Some(ver) = version {
            self.set_banner(format!("已跳过 v{ver} 的顶部提醒"), false, cx);
        } else {
            self.update_banner_dismissed_tag = None;
            self.set_banner("已恢复此版本的更新提醒", false, cx);
        }
        cx.notify();
    }

    fn trigger_manual_update_check(&mut self, cx: &mut Context<Self>) {
        self.update_banner_dismissed_tag = None;
        self.updater.trigger_manual_check();
        cx.notify();
    }

    fn request_install_update(
        &mut self,
        release: UpdateReleaseInfo,
        downloaded_path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rel_for_discard = release.clone();
        let path_for_discard = downloaded_path.clone();
        if self.confirm_discard(
            move |this, window, cx| {
                this.request_install_update(
                    rel_for_discard.clone(),
                    path_for_discard.clone(),
                    window,
                    cx,
                )
            },
            cx,
        ) {
            return;
        }

        if !self.running_sessions.is_empty() || Self::live_terminals(cx) {
            let entity = cx.entity().downgrade();
            let ver = release.version.clone();
            if window.has_active_dialog(cx) {
                return;
            }
            window.open_alert_dialog(cx, move |alert, _, _| {
                let entity = entity.clone();
                let release = release.clone();
                let downloaded_path = downloaded_path.clone();
                alert
                    .title(format!("确认重启并安装 Tuka v{ver}？"))
                    .description(
                        "安装将重启 Tuka，中断运行中的任务并结束所有本机和远程终端及其中的程序。",
                    )
                    .confirm()
                    .ok_text("重启并安装")
                    .ok_variant(ButtonVariant::Primary)
                    .cancel_text("稍后再说")
                    .on_ok(move |_, window, cx| {
                        let _ = entity.update(cx, |this, cx| {
                            this.execute_install_update(
                                release.clone(),
                                downloaded_path.clone(),
                                window,
                                cx,
                            );
                        });
                        true
                    })
            });
            return;
        }

        self.execute_install_update(release, downloaded_path, window, cx);
    }

    fn execute_install_update(
        &mut self,
        release: UpdateReleaseInfo,
        downloaded_path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_window_preferences(window, false, cx);
        let terminals = cx.global::<crate::MainWindowHost>().terminals.clone();
        if terminals.borrow().installing {
            return;
        }
        terminals.borrow_mut().installing = true;
        let updater = self.updater.clone();
        let task = self.rt.spawn(async move {
            match downloaded_path {
                Some(path) => updater.launch_installer_for_path(release, path).await,
                None => updater.download_and_launch_installer(release).await,
            }
        });
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            if matches!(outcome, Ok(Ok(()))) {
                cx.update(|cx| crate::quit_with_terminals(cx, true));
                return;
            }
            terminals.borrow_mut().installing = false;
            let _ = this.update(cx, |this, cx| match outcome {
                Ok(Ok(())) => unreachable!(),
                Ok(Err(err)) => {
                    this.set_banner(format!("安装更新失败：{err}"), true, cx);
                }
                Err(err) => {
                    this.set_banner(format!("更新安装任务异常中止：{err}"), true, cx);
                }
            });
        })
        .detach();
    }

    fn render_macos_translocation_banner(&self, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        if !self.macos_translocation_banner_visible {
            return None;
        }
        let theme = cx.theme();
        let is_dark = self.is_dark;
        Some(
            h_flex()
                .id("macos-translocation-banner")
                .accessibility_id("tuka.macos.translocation.banner")
                .role(Role::Status)
                .items_center()
                .gap_2()
                .px_4()
                .py_2()
                .bg(theme.warning.opacity(if is_dark { 0.16 } else { 0.12 }))
                .border_b_1()
                .border_color(theme.warning.opacity(if is_dark { 0.34 } else { 0.28 }))
                .child(
                    Icon::new(IconName::CircleAlert)
                        .xsmall()
                        .text_color(theme.warning),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .child("当前正从 macOS 临时隔离路径运行，无法自动解除隔离或应用内更新。请将 Tuka.app 拖入「应用程序」后重新打开，并在「系统设置 → 隐私与安全性」点击一次「仍要打开」。"),
                )
                .child(
                    Button::new("macos-translocation-open-applications")
                        .accessibility_id("tuka.macos.translocation.open-applications")
                        .secondary()
                        .xsmall()
                        .icon(Icon::new(IconName::FolderOpen).xsmall())
                        .label("打开应用程序目录")
                        .on_click(cx.listener(|this, _, _, _| {
                            this.open_in_finder("/Applications".to_string());
                        })),
                )
                .child(
                    Button::new("macos-translocation-dismiss")
                        .accessibility_id("tuka.macos.translocation.dismiss")
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(IconName::X).xsmall())
                        .tooltip("暂时隐藏")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.macos_translocation_banner_visible = false;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    fn render_update_banner(&self, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        let theme = cx.theme();
        let is_dark = self.is_dark;
        let can_auto_install = self.update_snapshot.can_auto_install;

        match &self.update_snapshot.phase {
            UpdatePhase::ReadyToInstall {
                release,
                downloaded_path,
            } if can_auto_install => {
                if self.skipped_update_version.as_deref() == Some(release.version.as_str())
                    || self.update_banner_dismissed_tag.as_deref()
                        == Some(release.tag_name.as_str())
                {
                    return None;
                }
                let rel = release.clone();
                let path = downloaded_path.clone();
                let tag = release.tag_name.clone();
                let msg = format!(
                    "Tuka v{} 已下载并校验就绪，点击「立即重启并安装」完成升级",
                    release.version
                );
                Some(
                    h_flex()
                        .id("update-banner")
                        .accessibility_id("tuka.update.banner")
                        .role(Role::Status)
                        .items_center()
                        .gap_2()
                        .px_4()
                        .py_2()
                        .bg(theme.success.opacity(if is_dark { 0.16 } else { 0.11 }))
                        .border_b_1()
                        .border_color(theme.success.opacity(0.28))
                        .child(
                            Icon::new(IconName::Download)
                                .xsmall()
                                .text_color(theme.success),
                        )
                        .child(div().flex_1().min_w_0().text_sm().child(msg))
                        .child(
                            Button::new("update-banner-install")
                                .primary()
                                .xsmall()
                                .label("立即重启并安装")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.request_install_update(
                                        rel.clone(),
                                        Some(path.clone()),
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new("update-banner-details")
                                .secondary()
                                .xsmall()
                                .label("查看详情")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_settings_tab(SettingsTab::Workspace, cx);
                                })),
                        )
                        .child(
                            Button::new("update-banner-dismiss")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::X).xsmall())
                                .tooltip("稍后提醒")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.update_banner_dismissed_tag = Some(tag.clone());
                                    cx.notify();
                                })),
                        )
                        .into_any_element(),
                )
            }
            UpdatePhase::Downloading {
                release,
                source,
                downloaded_bytes,
                total_bytes,
            } => {
                if self.update_banner_dismissed_tag.as_deref() == Some(release.tag_name.as_str()) {
                    return None;
                }
                let progress = match total_bytes.filter(|t| *t > 0) {
                    Some(total) => format!(
                        "{:.0}% ({} / {})",
                        ((*downloaded_bytes as f64 / total as f64) * 100.0).clamp(0.0, 100.0),
                        format_bytes_human(*downloaded_bytes),
                        format_bytes_human(total)
                    ),
                    None => format_bytes_human(*downloaded_bytes),
                };
                let tag = release.tag_name.clone();
                Some(
                    h_flex()
                        .id("update-banner")
                        .accessibility_id("tuka.update.banner")
                        .role(Role::Status)
                        .items_center()
                        .gap_2()
                        .px_4()
                        .py_2()
                        .bg(theme.info.opacity(if is_dark { 0.16 } else { 0.11 }))
                        .border_b_1()
                        .border_color(theme.info.opacity(0.25))
                        .child(Spinner::new().xsmall().color(theme.primary))
                        .child(div().flex_1().min_w_0().text_sm().child(format!(
                            "正在下载 Tuka v{} · {} · {}",
                            release.version, source.label(), progress
                        )))
                        .child(
                            Button::new("update-banner-progress-details")
                                .secondary()
                                .xsmall()
                                .label("查看进度")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_settings_tab(SettingsTab::Workspace, cx);
                                })),
                        )
                        .child(
                            Button::new("update-banner-dismiss")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::X).xsmall())
                                .tooltip("隐藏横幅（后台继续下载）")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.update_banner_dismissed_tag = Some(tag.clone());
                                    cx.notify();
                                })),
                        )
                        .into_any_element(),
                )
            }
            UpdatePhase::Available { release } => {
                if self.skipped_update_version.as_deref() == Some(release.version.as_str())
                    || self.update_banner_dismissed_tag.as_deref()
                        == Some(release.tag_name.as_str())
                {
                    return None;
                }
                let rel = release.clone();
                let ver_skip = release.version.clone();
                let tag = release.tag_name.clone();
                let url = release.html_url.clone();
                let msg = format!(
                    "发现新版本 Tuka v{}（当前 v{}）",
                    release.version, self.update_snapshot.current_version
                );
                let mut bar = h_flex()
                    .id("update-banner")
                    .accessibility_id("tuka.update.banner")
                    .role(Role::Status)
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py_2()
                    .bg(theme.info.opacity(if is_dark { 0.16 } else { 0.11 }))
                    .border_b_1()
                    .border_color(theme.info.opacity(0.25))
                    .child(
                        Icon::new(IconName::Download)
                            .xsmall()
                            .text_color(theme.primary),
                    )
                    .child(div().flex_1().min_w_0().text_sm().child(msg));
                if can_auto_install {
                    bar = bar
                        .child(
                            Button::new("update-banner-download-install")
                                .primary()
                                .xsmall()
                                .label("下载并安装")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.request_install_update(rel.clone(), None, window, cx);
                                })),
                        )
                        .child(
                            Button::new("update-banner-details")
                                .secondary()
                                .xsmall()
                                .label("查看详情")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_settings_tab(SettingsTab::Workspace, cx);
                                })),
                        );
                } else {
                    bar = bar.child(
                        Button::new("update-banner-open-release")
                            .secondary()
                            .xsmall()
                            .label("打开发布页")
                            .on_click(move |_, _, cx| {
                                cx.open_url(&url);
                            }),
                    );
                }
                Some(
                    bar.child(
                        Button::new("update-banner-skip")
                            .ghost()
                            .xsmall()
                            .label("跳过")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_skipped_update_version(Some(ver_skip.clone()), cx);
                            })),
                    )
                    .child(
                        Button::new("update-banner-dismiss")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::X).xsmall())
                            .tooltip("稍后提醒")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.update_banner_dismissed_tag = Some(tag.clone());
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
                )
            }
            UpdatePhase::Installing { release } => Some(
                h_flex()
                    .id("update-banner")
                    .accessibility_id("tuka.update.banner")
                    .role(Role::Status)
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py_2()
                    .bg(theme.info.opacity(if is_dark { 0.16 } else { 0.11 }))
                    .border_b_1()
                    .border_color(theme.info.opacity(0.25))
                    .child(Spinner::new().xsmall().color(theme.primary))
                    .child(div().flex_1().min_w_0().text_sm().child(format!(
                        "正在启动 Tuka v{} 更新安装程序，即将退出并重启…",
                        release.version
                    )))
                    .into_any_element(),
            ),
            _ => None,
        }
    }

    pub fn toggle_autostart(&mut self, enabled: bool, cx: &mut Context<Self>) {
        match crate::autostart::set_enabled(enabled) {
            Ok(status) => {
                let actual = status.enabled;
                self.autostart_status = status;
                if let Some(tray) = cx.try_global::<TrayHandle>() {
                    tray.set_autostart_checked(actual);
                }
                if actual {
                    self.set_banner("已开启开机自启动（登录后将在托盘静默运行）", false, cx);
                } else {
                    self.set_banner("已关闭开机自启动", false, cx);
                }
            }
            Err(err) => {
                let status = crate::autostart::status();
                let actual = status.enabled;
                self.autostart_status = status;
                if let Some(tray) = cx.try_global::<TrayHandle>() {
                    tray.set_autostart_checked(actual);
                }
                self.set_banner(format!("更新开机自启动失败：{err}"), true, cx);
            }
        }
        cx.notify();
    }

    fn new_task_from_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm_discard(
            |this, window, cx| this.new_task_from_sidebar(window, cx),
            cx,
        ) {
            return;
        }
        self.start_new_chat(cx);
        self.composer_input.focus_handle(cx).focus(window, cx);
    }

    fn start_new_chat(&mut self, cx: &mut Context<Self>) {
        if self.confirm_discard(|this, _, cx| this.start_new_chat(cx), cx) {
            return;
        }
        self.shared.streams.remove(&self.current_vm.session_id);
        self.view_epoch += 1;
        self.session_loading = false;
        self.loading_session_id = None;
        self.pending_restore_project = None;
        self.expanded_thinking.clear();
        self.expanded_tools.clear();
        self.work = Default::default();
        self.slash_menu.reset();
        self.activity_overrides.clear();
        self.timeline_plan_cache = Default::default();
        self.follow_output = true;
        self.mcp_panel.clear();
        self.active_page = ActivePage::Chat;
        self.current_vm = SessionViewModel::default();
        self.chat_models.restore(None);
        self.pending_read = None;
        self.selected_model = self.default_model.clone();
        self.selected_diff_path.clear();
        self.selected_diff = None;
        self.diff_fullscreen = false;
        self.cancel_pending_viewer_open();
        self.image_viewer = None;
        self.image_viewer_focus_pending = false;
        self.session_image_cache
            .update(cx, |cache, cx| cache.clear_deferred(cx));
        self.subagent_image_cache
            .update(cx, |cache, cx| cache.clear_deferred(cx));
        self.viewer_image_cache.update(cx, |cache, cx| {
            cache.clear_deferred(cx);
            cache.reset_raw_bytes();
        });
        self.session_image_cache_scope.clear();
        self.subagent_image_cache_scope = None;
        if self.composer_session.is_empty() {
            self.reset_composer = true;
        }
        self.banner_message = None;
        self.record_nav(NavEntry::Home {
            project_id: self.selected_project.clone(),
        });
        self.refresh_workspace(cx);
        cx.notify();
    }

    fn load_session(&mut self, session_id: String, cx: &mut Context<Self>) {
        let load_started_at = Instant::now();
        if self.deleting_sessions.contains(&session_id) {
            return;
        }
        let target = session_id.clone();
        if self.confirm_discard(move |this, _, cx| this.load_session(target.clone(), cx), cx) {
            return;
        }
        self.mcp_panel.clear();
        self.active_page = ActivePage::Chat;
        self.diff_fullscreen = false;
        self.cancel_pending_viewer_open();
        self.image_viewer = None;
        self.image_viewer_focus_pending = false;
        self.viewer_image_cache
            .update(cx, |cache, cx| cache.clear_deferred(cx));
        self.record_nav(NavEntry::Session(session_id.clone()));
        if should_skip_redundant_session_load(
            self.session_loading,
            self.loading_session_id.as_deref(),
            &session_id,
        ) {
            cx.notify();
            return;
        }
        self.reload_session(session_id, Some(load_started_at), cx);
    }

    pub(super) fn apply_session_replay(&mut self, mut vm: SessionViewModel) {
        // Preserve any fresher live subagent terminal updates across an in-flight reload.
        if self.current_vm.session_id == vm.session_id {
            vm.merge_subagent_task_updates_from(&self.current_vm);
        }
        // A replay may replace a VM with another at the same revision.
        self.timeline_plan_cache.invalidate_replay();
        self.current_vm = vm;
    }

    fn reload_session(
        &mut self,
        session_id: String,
        load_started_at: Option<Instant>,
        cx: &mut Context<Self>,
    ) {
        let started_at = load_started_at.unwrap_or_else(Instant::now);
        let trigger = if load_started_at.is_some() {
            "navigation"
        } else {
            "reload"
        };
        self.shared.streams.remove(&self.current_vm.session_id);
        self.shared.first_main = None;
        self.view_epoch += 1;
        let epoch = self.view_epoch;
        self.session_loading = true;
        let loading_at = Instant::now();
        self.loading_session_id = Some(session_id.clone());
        let initial_question = self
            .pending_questions
            .get(&session_id)
            .map(|q| q.request_id.clone());
        cx.notify();
        let api = self.api.clone();
        let rt = self.rt.clone();
        let request_id = format!("{:032x}", rand::random::<u128>());
        let requested_id = session_id.clone();
        let http_request_id = request_id.clone();
        let fetch_task = rt.spawn(async move {
            let mut timing = SessionReplayTiming::default();
            let detail = api
                .get_session(&session_id, Some((&http_request_id, &mut timing.http)))
                .await;
            if timing.http.response_bytes.is_some() {
                timing.json_decode = timing.http.finished_at.map(|at| at.elapsed());
            }
            let result = detail.map(|detail| {
                let primary_root = detail
                    .session
                    .workspace_roots
                    .first()
                    .map(String::as_str)
                    .unwrap_or("");
                let replay_started_at = Instant::now();
                let mut vm = SessionViewModel::from_replay(
                    detail.session.id.clone(),
                    detail.session.title.clone(),
                    detail.session.model.clone(),
                    detail.session.source.clone(),
                    detail.running,
                    &detail.events,
                );
                vm.can_compact = detail.can_compact;
                vm.workspace_roots = detail.session.workspace_roots.clone();
                let seed_started_at = Instant::now();
                timing.replay = Some(seed_started_at - replay_started_at);
                seed_session_image_dimensions(&detail, &vm, primary_root, &api);
                timing.seed_images = Some(seed_started_at.elapsed());
                (detail, vm)
            });
            timing.finished_at = Some(Instant::now());
            (result, timing)
        });
        cx.spawn(async move |this, cx| {
            let res = fetch_task.await;
            let (result, timing) = match res {
                Ok((result, timing)) => (Ok(result), timing),
                Err(err) => (Err(err), SessionReplayTiming::default()),
            };
            let event_count = match &result {
                Ok(Ok((detail, _))) => Some(detail.events.len()),
                _ => None,
            };
            let apply_started_at = Instant::now();
            let updated = this.update(cx, |this, cx| {
                if this.view_epoch != epoch {
                    return "superseded";
                }
                this.session_loading = false;
                this.loading_session_id = None;
                match result {
                    Ok(Ok((detail, vm))) => {
                        if let Some(side_info) = detail.side_chat.as_ref()
                            && !side_info.parent_session_id.is_empty()
                        {
                            // Never render a side chat as a main conversation; route to its parent instead.
                            let parent_id = side_info.parent_session_id.clone();
                            if this.current_vm.session_id != parent_id {
                                this.load_session(parent_id, cx);
                            } else {
                                this.refresh_side_chats(cx);
                                this.right_wb.overview_open = true;
                                this.sync_inspector_visible_compat();
                            }
                            this.set_banner("该会话为侧边会话，请在右侧概览中打开", false, cx);
                            cx.notify();
                            return "redirected-side-chat";
                        }
                        let sid = detail.session.id.clone();
                        let is_running = detail.running;
                        if load_started_at.is_some() { this.banner_message = None; }
                        if this.current_vm.session_id != sid {
                            this.work = Default::default();
                            this.follow_output = true;
                        }
                        if this.current_vm.session_id != sid || !this.chat_models.dirty {
                            this.chat_models.restore(detail.chat_model);
                        }
                        this.selected_model = detail.session.model.clone();
                        let session_project = detail.session.project_id.clone();
                        this.selected_project = if session_project.is_empty()
                            || !this.projects_loaded
                            || this.projects.iter().any(|p| p.id == session_project)
                        {
                            session_project
                        } else {
                            String::new()
                        };
                        this.pending_read = Some(detail.session.updated_at);
                        this.apply_session_replay(vm);
                        for item in &detail.early_tool_results {
                            this.current_vm.apply_early_tool_result(
                                &item.invocation_id,
                                &item.call_id,
                                item.result.clone(),
                            );
                        }
                        // A question may have arrived or been answered while replay
                        // was being prepared. Don't overwrite a newer live state.
                        if this.pending_questions.get(&sid).map(|q| &q.request_id)
                            == initial_question.as_ref()
                        {
                            if let Some(pq) = detail.pending_question {
                                this.pending_questions.insert(sid.clone(), pq);
                            } else {
                                resolve_pending_question_state(
                                    &mut this.pending_questions,
                                    &mut this.question_drafts,
                                    &mut this.action_banners,
                                    &sid,
                                    "",
                                );
                            }
                        }
                        if detail.pending_steers.is_empty() {
                            this.pending_steers.remove(&sid);
                        } else {
                            this.pending_steers
                                .insert(sid.clone(), detail.pending_steers);
                        }
                        if !is_running {
                            this.running_sessions.remove(&sid);
                            this.cancelling_sessions.remove(&sid);
                            if let Some(error) = detail.last_run_error {
                                // No window may have been listening when this turn failed.
                                // Keep any newer, more specific live notice and don't drain
                                // the outbox simply because the user opened a failed turn.
                                if error.code != "cancelled" && !error.message.trim().is_empty() {
                                    this.run_notices
                                        .entry(sid.clone())
                                        .or_insert(error.message);
                                }
                            } else {
                                this.send_next_queued_message(sid.clone(), cx);
                            }
                        }
                        this.refresh_workspace(cx);
                        this.request_run_snapshot(&sid, true, cx);
                        if is_running {
                            this.running_sessions.insert(sid.clone());
                            if !this.api.shared_runs() {
                                this.attach_running_session_stream(sid, cx);
                            }
                        }
                        cx.notify();
                        "applied"
                    }
                    Ok(Err(err)) => {
                        if err.to_string().contains("会话不存在") {
                            this.remove_session_locally(&requested_id, cx);
                            this.load_sessions(Intent::Reload, cx);
                        }
                        this.set_banner(format!("加载会话失败：{err}"), true, cx);
                        "request_error"
                    }
                    Err(err) => {
                        this.set_banner(format!("加载会话失败：{err}"), true, cx);
                        "task_error"
                    }
                }
            });
            let applied_at = Instant::now();
            let outcome = updated.unwrap_or("view_closed");
            let total = applied_at - started_at;
            let finished_unix_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            rt.spawn_blocking(move || {
                let http = timing.http;
                let request_queue_ms = http.started_at.map(|at| (at - loading_at).as_millis());
                let request_start_ms = http.started_at.map(|at| (at - started_at).as_millis());
                let request_end_ms = http.finished_at.map(|at| (at - started_at).as_millis());
                let http_ms = http
                    .started_at
                    .zip(http.finished_at)
                    .map(|(start, end)| (end - start).as_millis());
                let gpui_queue_ms = timing
                    .finished_at
                    .map(|at| (apply_started_at - at).as_millis());
                macro_rules! log_session_load {
                    ($level:expr) => {
                        tracing::event!(
                            target: "tuka::session_load",
                            $level,
                            request_id,
                            session_id = requested_id,
                            trigger,
                            outcome,
                            event_count = ?event_count,
                            finished_unix_ms,
                            total_ms = total.as_millis(),
                            set_loading_ms = (loading_at - started_at).as_millis(),
                            ?request_queue_ms,
                            ?request_start_ms,
                            ?request_end_ms,
                            ?http_ms,
                            http_status = ?http.status,
                            response_bytes = ?http.response_bytes,
                            json_decode_ms = ?timing.json_decode.map(|time| time.as_millis()),
                            replay_ms = ?timing.replay.map(|time| time.as_millis()),
                            seed_images_ms = ?timing.seed_images.map(|time| time.as_millis()),
                            ?gpui_queue_ms,
                            gpui_update_ms = (applied_at - apply_started_at).as_millis(),
                            "session_load"
                        )
                    };
                }
                if total > Duration::from_millis(200) {
                    log_session_load!(tracing::Level::WARN);
                } else {
                    log_session_load!(tracing::Level::INFO);
                }
            });
        })
        .detach();
    }

    fn select_timeline(&self, window: &mut Window, cx: &mut App) {
        let plan = &self.timeline_plan_cache;
        plan.rows.selection.select_all(
            plan.copy_range(&self.current_vm, 0..usize::MAX, &self.expanded_thinking, &self.expanded_tools),
            window,
            cx,
        );
    }

    // Allow for minor layout shifts in the legacy scroll handle.
    fn near_timeline_end(&self) -> bool {
        self.timeline_scroll.max_offset().y + self.timeline_scroll.offset().y <= px(2.)
    }

    fn attach_running_session_stream(&mut self, session_id: String, cx: &mut Context<Self>) {
        self.current_vm.running = true;
        self.current_vm.drop_partial_previews();
        self.run_stream_gen += 1;
        self.follow_session(session_id, None, cx);
    }

    fn send_current_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.submit_current_message(false, window, cx);
    }

    fn submit_current_message(&mut self, steer: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.api.online() || self.instances.restarting {
            return self.set_banner("目标未连通，已保留草稿", true, cx);
        }
        if self.session_loading
            || self
                .pending_questions
                .contains_key(&self.current_vm.session_id)
            || self.uploading_attachments > 0
            || self.models_loading
            || self.models_error.is_some()
            || self.models.is_empty()
        {
            return;
        }
        if self.current_vm.session_id.is_empty()
            && !self.projects_loaded
            && self.pending_restore_project.is_some()
        {
            self.set_banner("正在恢复上次工作区，请稍候", false, cx);
            return;
        }
        if self.current_vm.session_id.is_empty() {
            self.pending_restore_project = None;
        }
        let message = self.composer_input.read(cx).value().trim().to_string();
        let sid = self.current_vm.session_id.clone();
        if !self.api.shared_runs()
            && self.current_vm.running
            && !self.pending_questions.contains_key(&sid)
            && (!message.is_empty() || !self.pending_attachments.is_empty())
            && self.automatic_sessions.remove(&sid)
        {
            self.run_stream_gen += 1;
            self.current_vm.running = false;
            self.current_vm.drop_partial_previews();
        }
        if (!sid.is_empty() && self.api.shared_runs())
            || self.current_vm.running
            || self.compacting_sessions.contains(&sid)
            || !self.message_queue.messages(&sid).is_empty()
        {
            if message.is_empty() && self.pending_attachments.is_empty() {
                return;
            }
            if sid.is_empty() {
                self.set_banner("会话初始化中，请稍候再加入队列", false, cx);
                return;
            }
            if steer && !self.validate_steer(&sid, self.work.plan_mode, !self.pending_attachments.is_empty(), cx) {
                return;
            }
            let mut request = RunSSERequest {
                session_id: Some(sid.clone()),
                project_id: None,
                mode: self.work.plan_mode.then(|| "plan".to_owned()),
                model: None,
                chat_model: self.chat_models.queued_selection(&self.selected_model),
                message,
                images: Vec::new(),
                files: Vec::new(),
            };
            for att in self.pending_attachments.drain(..) {
                let item = AttachmentRef {
                    name: att.media.name,
                    mime_type: att.media.mime_type,
                    url: att.media.uri,
                };
                if att.is_image {
                    request.images.push(item);
                } else {
                    request.files.push(item);
                }
            }
            if self.api.shared_runs() {
                self.work.plan_mode = false;
                self.composer_input
                    .update(cx, |s, cx| s.set_value("", window, cx));
                self.submit_shared_request(request, steer, cx);
                cx.notify();
                return;
            }
            let Some(id) = self.message_queue.push(request) else {
                return;
            };
            #[cfg(target_os = "macos")]
            notification_permission::on_message(cx);
            self.work.plan_mode = false;
            self.composer_input
                .update(cx, |s, cx| s.set_value("", window, cx));
            if steer && self.current_vm.running {
                self.steer_queued_message(sid, id, cx);
            } else if !self.current_vm.running {
                self.send_next_queued_message(sid, cx);
            }
            cx.notify();
            return;
        }
        if message.is_empty() && self.pending_attachments.is_empty() {
            return;
        }
        self.composer_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.dispatch_message(message, cx);
    }

    fn edit_queued_message(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let sid = self.current_vm.session_id.clone();
        if self.session_loading || self.pending_questions.contains_key(&sid) {
            return;
        }
        let Some(request) = self.message_queue.take_for_edit(&sid, id) else {
            return;
        };
        self.restore_request(request, window, cx);
    }
    fn restore_request(
        &mut self,
        request: RunSSERequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(choice) = request.chat_model {
            self.chat_models.select(choice);
        }
        let draft = self.composer_input.read(cx).value().to_string();
        let request_is_plan = request.mode.as_deref() == Some("plan")
            || matches!(WorkCommand::parse(&request.message), Some(WorkCommand::Plan(_)));
        let draft_is_plan = !draft.trim().is_empty()
            && (self.work.plan_mode || matches!(WorkCommand::parse(&draft), Some(WorkCommand::Plan(_))));
        self.work.plan_mode = request_is_plan || draft_is_plan;
        if !request.message.is_empty() {
            let text = if draft.is_empty() {
                request.message
            } else {
                format!("{draft}\n{}", request.message)
            };
            self.composer_input
                .update(cx, |s, cx| s.set_value(text, window, cx));
        }
        let target = self.current_composer_key();
        for file in request.images.into_iter().chain(request.files) {
            self.push_attachment_for_key(
                &target,
                MediaObject {
                    id: file.url.clone(),
                    uri: file.url.clone(),
                    url: file.url,
                    name: file.name,
                    mime_type: file.mime_type,
                    size: 0,
                    width: 0,
                    height: 0,
                },
            );
        }
        self.composer_input.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn apply_rollback_restore(
        &mut self,
        restore: ComposerDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.work.plan_mode = restore.plan_mode;
        self.pending_attachments = restore.attachments;
        let end = restore.text.len();
        self.composer_input.update(cx, |s, cx| {
            s.set_value(restore.text, window, cx);
            s.set_selected_range(end..end, cx);
        });
        if self.active_page == ActivePage::Chat
            && !self.session_loading
            && !self.diff_fullscreen
            && self.image_viewer.is_none()
            && !self
                .pending_questions
                .contains_key(&self.current_vm.session_id)
        {
            self.composer_input.focus_handle(cx).focus(window, cx);
        }
    }

    pub(super) fn steer_queued_message(&mut self, sid: String, id: usize, cx: &mut Context<Self>) {
        if !self.api.online() || self.instances.restarting {
            self.message_queue.pause(&sid);
            return;
        }
        if self.compacting_sessions.contains(&sid) || self.pending_questions.contains_key(&sid) {
            return;
        }
        let Some(request) = self.message_queue.begin(&sid, id) else {
            return;
        };
        if request.mode.as_deref() == Some("plan") || matches!(WorkCommand::parse(&request.message), Some(WorkCommand::Plan(_))) {
            self.message_queue.retry(&sid, id);
            self.set_banner(
                "Plan 模式消息不能作为实时引导；此消息会在当前任务结束后发送",
                false,
                cx,
            );
            return;
        }
        if (!request.images.is_empty() || !request.files.is_empty()) && !self.api.steer_attachments() {
            self.message_queue.retry(&sid, id);
            self.set_banner(
                "当前服务端不支持带附件的实时引导；此消息会在当前任务结束后发送",
                false,
                cx,
            );
            return;
        }
        let api = self.api.clone();
        let sid_req = sid.clone();
        let task = self.rt.spawn(async move { api.steer_run(&sid_req, &request).await });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(Ok(SteerRunOutcome::Queued(steer))) => {
                    this.message_queue.remove(&sid, id);
                    if this.current_vm.session_id == sid {
                        this.follow_output = true;
                    }
                    let entry = this.pending_steers.entry(sid.clone()).or_default();
                    if !entry.iter().any(|m| m.id == steer.id) {
                        entry.push(steer);
                    }
                    let side_running = this
                        .right_wb
                        .side_chat_tabs
                        .get(&sid)
                        .is_some_and(|st| st.vm.running);
                    if !this.running_sessions.contains(&sid) && !side_running {
                        this.send_next_queued_message(sid, cx);
                    }
                    cx.notify();
                }
                Ok(Ok(SteerRunOutcome::NotRunning)) => {
                    // Preserve the original session and FIFO order if the run just ended.
                    this.message_queue.retry(&sid, id);
                    this.send_next_queued_message(sid, cx);
                }
                Ok(Err(err)) => {
                    this.message_queue.retry(&sid, id);
                    this.message_queue.pause(&sid);
                    this.set_banner(
                        format!("发送实时引导失败，消息保留在队列中：{err}"),
                        true,
                        cx,
                    );
                }
                Err(err) => {
                    this.message_queue.retry(&sid, id);
                    this.message_queue.pause(&sid);
                    this.set_banner(
                        format!("发送实时引导失败，消息保留在队列中：{err}"),
                        true,
                        cx,
                    );
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn send_next_queued_message(&mut self, sid: String, cx: &mut Context<Self>) {
        if self.api.shared_runs() {
            return;
        }
        if self.right_wb.side_chat_tabs.contains_key(&sid) {
            self.send_next_queued_side_chat_message(sid, cx);
            return;
        }
        let Some(id) = self.message_queue.next(&sid) else {
            return;
        };
        self.send_queued_message(sid, id, cx);
    }

    pub(super) fn retry_legacy_busy(&mut self, sid: &str, id: usize, cx: &mut Context<Self>) -> bool {
        let residue = self.shared.snapshots.0.get(sid).is_some_and(|s| !s.queue.is_empty());
        if self.message_queue.retry_busy(sid, id, residue) {
            if !self.shared.snapshots.0.contains_key(sid) { self.sync_run(sid, cx); }
            true
        } else {
            self.set_banner("会话持续忙碌或有共享队列残留，已暂停本地队列。请核对后手动继续。", true, cx);
            false
        }
    }

    fn start_queued_stream(
        &self,
        request: RunSSERequest,
        stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> async_channel::Receiver<RunStreamMessage> {
        let api = self.api.clone();
        let sid_req = request.session_id.clone().expect("queued session");
        let (tx, rx) = async_channel::bounded::<RunStreamMessage>(256);
        self.rt.spawn(async move {
            let result = async {
                // A finish notification or session snapshot can race with a new run.
                if api.get_run_events(&sid_req, 0).await?.running {
                    let _ = tx
                        .send(RunStreamMessage::Error(ErrorView {
                            previous_model: String::new(),
                            previous_thinking_level: String::new(),
                            code: "queue_wait".into(),
                            message: String::new(),
                            retryable: true,
                        }))
                        .await;
                    return Ok(());
                }
                if stopped.load(std::sync::atomic::Ordering::Acquire) {
                    return Ok(());
                }
                api.run_sse(request, tx.clone()).await
            }
            .await;
            if let Err(err) = result {
                let _ = tx
                    .send(RunStreamMessage::Error(ErrorView {
                        previous_model: String::new(),
                        previous_thinking_level: String::new(),
                        code: "queue_send_failed".into(),
                        message: format!("发送排队消息失败：{err}"),
                        retryable: true,
                    }))
                    .await;
            }
        });
        rx
    }

    fn send_queued_message(&mut self, sid: String, id: usize, cx: &mut Context<Self>) {
        if self.compacting_sessions.contains(&sid) || self.pending_questions.contains_key(&sid) {
            return;
        }
        let Some(request) = self.message_queue.begin_idle(&sid, id) else {
            return;
        };
        let rt = self.rt.clone();
        let token = self.message_queue.dispatch(&sid);
        let api = self.api.clone();
        let rx = self.start_queued_stream(request, token.clone());
        cx.spawn(async move |this, cx| {
            let mut accepted = false;
            let mut done = false;
            let mut failed = false;
            let mut waiting = false;
            while let Ok(msg) = rx.recv().await {
                let _ = this.update(cx, |this, cx| {
                    if !this.message_queue.owns(&sid, &token) {
                        return;
                    }

                    match msg {
                        RunStreamMessage::Session(_) if !accepted => {
                            accepted = true;
                            if token.load(std::sync::atomic::Ordering::Acquire) {
                                let (api, sid) = (api.clone(), sid.clone());
                                this.rt.spawn(async move {
                                    let _ = api.cancel_run(&sid).await;
                                });
                            }
                            this.running_sessions.insert(sid.clone());
                            if this.current_vm.session_id == sid {
                                this.reload_session(sid.clone(), None, cx);
                            }
                        }
                        RunStreamMessage::Done => done = true,
                        RunStreamMessage::Error(err) => {
                            failed = true;
                            if err.code == "model_switch_context_exceeded" {
                                accepted = false;
                                this.running_sessions.remove(&sid);
                            }
                            waiting = err.code == "queue_wait"
                                || err.code == "session_busy" && this.retry_legacy_busy(&sid, id, cx);
                            if !waiting && err.code != "session_busy" {
                                this.message_queue.pause(&sid);
                                this.set_banner(err.message, true, cx);
                            }
                        }
                        _ => {}
                    }
                    cx.notify();
                });
            }
            if waiting {
                let _ = rt
                    .spawn(async { tokio::time::sleep(Duration::from_millis(400)).await })
                    .await;
            }
            let _ = this.update(cx, |this, cx| {
                if !this.message_queue.owns(&sid, &token) {
                    return;
                }
                if !done && !failed {
                    this.message_queue.pause(&sid);
                    this.set_banner("排队消息的连接提前结束，请检查会话后继续队列", true, cx);
                }
                this.message_queue.finish_run(&sid);
                if accepted && (done || failed) {
                    this.message_queue.remove(&sid, id);
                } else {
                    this.message_queue.retry(&sid, id);
                }
                if (done && !failed) || waiting {
                    this.send_next_queued_message(sid, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn dispatch_message(&mut self, message: String, cx: &mut Context<Self>) {
        if self.current_vm.running
            || self.compacting_sessions.contains(&self.current_vm.session_id)
            || self.session_loading
            || self.models_loading
            || self.models_error.is_some()
            || self.models.is_empty()
        {
            return;
        }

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

        self.dispatch_message_with_attachments(message, images, files, cx);
    }

    fn dispatch_message_with_attachments(
        &mut self,
        message: String,
        images: Vec<AttachmentRef>,
        files: Vec<AttachmentRef>,
        cx: &mut Context<Self>,
    ) {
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
            mode: std::mem::take(&mut self.work.plan_mode).then(|| "plan".to_owned()),
            model: model_opt,
            chat_model: self.chat_models.selection.clone(),
            images,
            files,
        };

        self.start_run_request(req, cx);
    }

    fn start_run_request(&mut self, req: RunSSERequest, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        notification_permission::on_message(cx);
        self.run_notices.remove(&self.current_vm.session_id);
        self.chat_models
            .switch_back
            .remove(&self.current_vm.session_id);
        let mut restore = Some(req.clone());
        self.current_vm.running = true;
        self.follow_output = true;
        let epoch = self.view_epoch;
        self.run_stream_gen += 1;
        let stream_gen = self.run_stream_gen;
        if self.api.remote.is_some() {
            self.instances.awaiting_receipt.insert(stream_gen);
        }
        self.banner_message = None;
        cx.notify();

        let submission = self
            .api
            .shared_runs()
            .then(crate::api::client::session_runs::operation);
        if let Some(id) = &submission {
            self.shared.submitting.insert(id.clone());
            self.shared.pending.insert(
                id.clone(),
                (req.session_id.clone().unwrap_or_default(), req.clone()),
            );
        }
        self.shared.first_main = Some(stream_gen);
        let op = submission.clone();
        let api = self.api.clone();
        let sidecar = self.sidecar.clone();
        let rt = self.rt.clone();
        let (tx, rx) = async_channel::bounded::<RunStreamMessage>(256);

        rt.spawn(async move {
            if let Some(op) = op {
                if let Err(e) = api.read_shared(req, tx.clone(), op).await {
                    let _ = tx.send(RunStreamMessage::Error(ErrorView {
                        code: "transport_error".into(),
                        message: e.to_string(),
                        ..Default::default()
                    })).await;
                }
                return;
            }
            if api.remote.is_some() {
                if api.run_sse(req, tx.clone()).await.is_err() {
                    let _ = tx.send(RunStreamMessage::Error(ErrorView {
                        previous_model: String::new(),
                        previous_thinking_level: String::new(),
                        code: "transport_error".into(),
                        message: "远端流连接中断，提交结果未确认，请刷新会话后核对。不会自动重发。".into(),
                        retryable: false,
                    })).await;
                }
                return;
            }
            let sidecar_check = sidecar.clone();
            match tokio::task::spawn_blocking(move || sidecar_check.ensure_running()).await {
                Ok(Ok(Some(new_ep))) => api.update_endpoint(new_ep),
                Ok(Ok(None)) => api.update_endpoint(sidecar.endpoint()),
                Ok(Err(err)) => {
                    let _ = tx
                        .send(RunStreamMessage::Error(ErrorView {
 previous_model:String::new(),previous_thinking_level:String::new(),
                            code: "sidecar_unavailable".into(),
                            message: format!("本地引擎未运行且自动恢复失败：{err}"),
                            retryable: true,
                        }))
                        .await;
                    return;
                }
                Err(err) => {
                    let _ = tx
                        .send(RunStreamMessage::Error(ErrorView {
 previous_model:String::new(),previous_thinking_level:String::new(),
                            code: "sidecar_unavailable".into(),
                            message: format!("检查本地引擎状态失败：{err}"),
                            retryable: true,
                        }))
                        .await;
                    return;
                }
            }
            if let Err(err) = api.run_sse(req, tx.clone()).await {
                let err_detail = format!("{err:#}");
                let sidecar_check = sidecar.clone();
                let message = match tokio::task::spawn_blocking(move || sidecar_check.ensure_running()).await {
                    Ok(Ok(Some(new_ep))) => {
                        tracing::warn!(
                            base_url = %new_ep.base_url,
                            error = %err_detail,
                            "tukad exited during run_sse; respawned sidecar and updated endpoint"
                        );
                        api.update_endpoint(new_ep);
                        format!(
                            "本地引擎意外退出并已自动重启，可继续当前会话（底层错误：{err_detail}）"
                        )
                    }
                    Ok(Ok(None)) => {
                        tracing::warn!(error = %err_detail, "run_sse stream failed");
                        format!("与本地引擎的流式连接中断（{err_detail}），请刷新会话查看最新状态。")
                    }
                    Ok(Err(recover_err)) => {
                        tracing::error!(
                            error = %err_detail,
                            recover_error = %recover_err,
                            "run_sse failed and tukad recovery failed"
                        );
                        format!(
                            "本地引擎连接中断且自动恢复失败：{recover_err}（底层错误：{err_detail}）"
                        )
                    }
                    Err(join_err) => {
                        tracing::error!(
                            error = %err_detail,
                            join_error = %join_err,
                            "run_sse failed and sidecar check task panicked"
                        );
                        format!(
                            "与本地引擎的流式连接中断（{err_detail}；引擎状态检查失败：{join_err}）"
                        )
                    }
                };
                let _ = tx
                    .send(RunStreamMessage::Error(ErrorView {
 previous_model:String::new(),previous_thinking_level:String::new(),
                        code: "transport_error".into(),
                        message,
                        retryable: true,
                    }))
                    .await;
            }
        });

        cx.spawn(async move |this, cx| {
            let mut accepted = false;
            let mut pending: Vec<RunStreamMessage> = Vec::new();
            let mut last_flush: Option<Instant> = None;
            let mut channel_closed = false;

            while !channel_closed || !pending.is_empty() {
                if pending.is_empty() {
                    match rx.recv().await {
                        Ok(msg) => pending.push(msg),
                        Err(_) => break,
                    }
                }
                loop {
                    match rx.try_recv() {
                        Ok(msg) => pending.push(msg),
                        Err(async_channel::TryRecvError::Empty) => break,
                        Err(async_channel::TryRecvError::Closed) => {
                            channel_closed = true;
                            break;
                        }
                    }
                }

                let has_urgent = pending.iter().any(|m| !is_coalesceable_stream_msg(m));
                let flush_due = channel_closed
                    || has_urgent
                    || last_flush.is_none_or(|t| t.elapsed() >= STREAM_UI_FLUSH_INTERVAL);

                if !flush_due {
                    let remaining = STREAM_UI_FLUSH_INTERVAL
                        .saturating_sub(last_flush.expect("checked above").elapsed());
                    let recv_fut = std::pin::pin!(rx.recv());
                    let timer_fut = std::pin::pin!(cx.background_executor().timer(remaining));
                    match futures_util::future::select(recv_fut, timer_fut).await {
                        futures_util::future::Either::Left((Ok(msg), _)) => {
                            pending.push(msg);
                            continue;
                        }
                        futures_util::future::Either::Left((Err(_), _)) => {
                            channel_closed = true;
                        }
                        futures_util::future::Either::Right((_, _)) => {}
                    }
                    loop {
                        match rx.try_recv() {
                            Ok(msg) => pending.push(msg),
                            Err(async_channel::TryRecvError::Empty) => break,
                            Err(async_channel::TryRecvError::Closed) => {
                                channel_closed = true;
                                break;
                            }
                        }
                    }
                }

                let batch = std::mem::take(&mut pending);
                last_flush = Some(Instant::now());
                let _ = this.update(cx, |this, cx| {
                    if batch.iter().any(|msg| matches!(msg, RunStreamMessage::Session(_) | RunStreamMessage::Error(_) | RunStreamMessage::Done | RunStreamMessage::Reset(_))) {
                        this.instances.awaiting_receipt.remove(&stream_gen);
                        if let Some(id) = &submission {
                            this.shared.submitting.remove(id);
                            if !batch.iter().any(|m| matches!(m, RunStreamMessage::Error(e) if e.code == "transport_error")) {
                                this.shared.pending.remove(id);
                            }
                        }
                    }
                    if this.view_epoch != epoch || this.run_stream_gen != stream_gen {
                        return;
                    }
                    for msg in &batch {
                        if let RunStreamMessage::Error(e) = msg
                            && e.code == "model_switch_context_exceeded"
                            && let Some(mut req) = restore.take()
                            && let Some(sid) = req.session_id.clone()
                        {
                            req.chat_model = None;
                            this.message_queue.pause(&sid);
                            this.running_sessions.remove(&sid);
                            this.chat_models.rejected.insert(sid.clone(), req);
                            this.chat_models.switch_back.insert(
                                sid.clone(),
                                ChatModel {
                                    id: e.previous_model.clone(),
                                    thinking_level: e.previous_thinking_level.clone(),
                                    ..Default::default()
                                },
                            );
                            this.run_notices.insert(sid, e.message.clone());
                        }
                    }
                    if this.view_epoch != epoch || this.run_stream_gen != stream_gen {
                        return;
                    }
                    let before = this.current_vm.revision();
                    // Group adjacent events without moving them into a second buffer.
                    // Session and terminal messages remain strict ordering barriers.
                    let is_event = |m: &RunStreamMessage| matches!(m, RunStreamMessage::Event(_));
                    let events_only = batch.iter().all(is_event);
                    for group in batch.chunk_by(|a, b| is_event(a) && is_event(b)) {
                        match &group[0] {
                            RunStreamMessage::Session(ev) => {
                                accepted = true;
                                let title_only_update = !ev.session_id.is_empty()
                                    && this.current_vm.session_id == ev.session_id
                                    && !ev.is_new;
                                if !ev.session_id.is_empty() {
                                    if this.current_vm.session_id.is_empty() {
                                        this.composer_session = ev.session_id.clone();
                                    }
                                    this.current_vm.session_id = ev.session_id.clone();
                                    this.sync_run(&ev.session_id, cx);
                                    this.chat_models.dirty = false;
                                    this.running_sessions.insert(ev.session_id.clone());
                                }
                                if !ev.title.is_empty() {
                                    this.current_vm.title = ev.title.clone();
                                    this.apply_session_title_locally(&ev.session_id, &ev.title);
                                }
                                if !ev.model.is_empty() {
                                    this.current_vm.model = ev.model.clone();
                                    this.selected_model.clone_from(&ev.model);
                                }
                                this.refresh_sessions_if_visible(cx);
                                if !title_only_update {
                                    this.load_workspace(Intent::Reload, cx);
                                }
                            }
                            RunStreamMessage::Event(_) => {
                                let events = group.iter().map(|msg| {
                                    let RunStreamMessage::Event(ev) = msg else {
                                        unreachable!()
                                    };
                                    ev.as_ref()
                                });
                                for ev in events.clone() {
                                    seed_event_image_dimensions(ev, &this.api);
                                    if this.macos_permissions.supported {
                                        for part in &ev.parts {
                                            if part.part_type == "tool_result"
                                                && let Some(result) = &part.result
                                            {
                                                this.maybe_prompt_macos_permissions_for_text(
                                                    &result.to_string(),
                                                    cx,
                                                );
                                            }
                                        }
                                    }
                                }
                                this.current_vm.apply_events(events);
                                let current_sid = this.current_vm.session_id.clone();
                                this.sync_promoted_shell_tab_from_vm(&current_sid, cx);
                            }
                            RunStreamMessage::InputCommitted => {
                                this.sync_run(&this.current_vm.session_id.clone(), cx);
                            }
                            RunStreamMessage::Continuation(page) => {
                                this.apply_continuation(&this.current_vm.session_id.clone(), *page.clone());
                            }
                            RunStreamMessage::Reset(_) | RunStreamMessage::Done => {
                                if let RunStreamMessage::Reset(id) = &group[0] {
                                    let sid = this.current_vm.session_id.clone();
                                    this.shared.reset_runs.insert(sid.clone(), id.clone());
                                    this.sync_run(&sid, cx);
                                }
                                this.current_vm.running = false;
                                let sid = this.current_vm.session_id.clone();
                                this.running_sessions.remove(&sid);
                                this.cancelling_sessions.remove(&sid);
                                this.pending_steers.remove(&sid);
                                // The stream can finish at a durable question. Reconcile from
                                // the snapshot rather than dismissing the card or its draft.
                                if !sid.is_empty() && !this.session_loading && this.window_visible {
                                    this.reload_session(sid, None, cx);
                                }
                                this.refresh_sessions_if_visible(cx);
                                this.refresh_git_status_if_visible(cx);
                            }
                            RunStreamMessage::Error(err) => {
                                this.current_vm.running = false;
                                let sid = this.current_vm.session_id.clone();
                                let was_cancelled = err.code == "cancelled";
                                if !accepted && !was_cancelled && !(submission.is_some() && err.code == "transport_error") && let Some(req) = restore.take() {
                                    this.chat_models.rejected.insert(sid.clone(), req);
                                }
                                this.running_sessions.remove(&sid);
                                this.cancelling_sessions.remove(&sid);
                                this.pending_steers.remove(&sid);
                                if let Some(old) = this.pending_questions.remove(&sid) {
                                    this.question_drafts.remove(&old.request_id);
                                }
                                clear_reply_banner(&mut this.action_banners, &sid);
                                if !was_cancelled {
                                    this.run_notices.insert(sid.clone(), err.message.clone());
                                }
                                if (was_cancelled
                                    || err.code == "transport_error" && this.api.remote.is_some())
                                    && !sid.is_empty()
                                    && !this.session_loading
                                {
                                    this.reload_session(sid, None, cx);
                                }
                                this.refresh_sessions_if_visible(cx);
                                this.refresh_git_status_if_visible(cx);
                            }
                        }
                    }
                    if events_only && this.window_visible {
                        this.notify_stream(before, cx);
                    } else {
                        this.notify_if_visible(cx);
                    }
                });
            }
            let _ = this.update(cx, |this, cx| {
                // A cancelled reader or malformed response can close without a terminal event.
                this.instances.awaiting_receipt.remove(&stream_gen);
                if this.view_epoch == epoch
                    && this.run_stream_gen == stream_gen
                    && this.current_vm.running
                {
                    this.current_vm.running = false;
                    let sid = this.current_vm.session_id.clone();
                    this.running_sessions.remove(&sid);
                    this.cancelling_sessions.remove(&sid);
                    this.pending_steers.remove(&sid);
                    if !sid.is_empty() && !this.session_loading {
                        this.reload_session(sid, None, cx);
                    }
                    this.refresh_git_status_if_visible(cx);
                    this.notify_if_visible(cx);
                }
            });
        })
        .detach();
    }

    /// Computes responsive `(sidebar_width, inspector_width, agent_detail_width)` from the
    /// current viewport width so the central conversation pane always retains generous width.
    fn pane_widths(&self) -> (f32, f32, f32) {
        self.right_pane_widths()
    }

    fn is_compact_viewport(&self) -> bool {
        self.last_viewport_width > 0.0 && self.last_viewport_width < 1140.0
    }

    fn open_inspector_responsive(&mut self) {
        self.inspector_visible = true;
        if self.is_compact_viewport() {
            self.sidebar_visible = false;
        }
    }

    #[allow(dead_code)]
    fn toggle_inspector_responsive(&mut self) {
        let mut state = RightSidebarState {
            on_chat_page: self.active_page == ActivePage::Chat,
            compact_viewport: self.is_compact_viewport(),
            sidebar_visible: self.sidebar_visible,
            inspector_visible: self.inspector_visible,
            has_selected_agent: self.selected_agent.is_some(),
            diff_fullscreen: self.diff_fullscreen,
            has_selected_diff: !self.selected_diff_path.is_empty(),
        };
        if state.toggle() {
            self.sidebar_visible = state.sidebar_visible;
            self.inspector_visible = state.inspector_visible;
        }
    }

    fn close_inspector(&mut self) -> bool {
        let mut state = RightSidebarState {
            on_chat_page: self.active_page == ActivePage::Chat,
            compact_viewport: self.is_compact_viewport(),
            sidebar_visible: self.sidebar_visible,
            inspector_visible: self.inspector_visible,
            has_selected_agent: self.selected_agent.is_some(),
            diff_fullscreen: self.diff_fullscreen,
            has_selected_diff: !self.selected_diff_path.is_empty(),
        };
        if !state.close() {
            return false;
        }
        self.inspector_visible = false;
        self.selected_agent = None;
        self.diff_fullscreen = false;
        self.selected_diff_path.clear();
        self.selected_diff = None;
        true
    }

    fn restore_focus_after_inspector_hide(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.composer_input.focus_handle(cx).is_focused(window)
            && !self
                .search
                .state
                .focus_handle(cx)
                .contains_focused(window, cx)
        {
            self.focus_handle.focus(window, cx);
        }
    }

    fn toggle_sidebar_responsive(&mut self) {
        if self.sidebar_visible {
            self.sidebar_visible = false;
        } else {
            self.sidebar_visible = true;
            if self.is_compact_viewport() {
                self.inspector_visible = false;
            }
        }
    }

    fn cancel_current_run(&mut self, cx: &mut Context<Self>) {
        let sid = self.current_vm.session_id.clone();
        if self.stop_shared(&sid,cx) || sid.is_empty(){return}
        self.message_queue.stop(&sid);
        self.cancelling_sessions.insert(sid.clone());
        self.set_banner("正在停止当前任务…", false, cx);
        let api = self.api.clone();
        let rt = self.rt.clone();
        let epoch = self.view_epoch;
        let sid_req = sid.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn(async move { api.cancel_run(&sid_req).await })
                .await;
            match res {
                Ok(Ok(())) => {
                    // Reconcile shortly afterwards in case the SSE stream missed
                    // the final cancelled frame so the UI can never stay stuck.
                    let api_check = { this.update(cx, |this, _| this.api.clone()).ok() };
                    if let Some(api_check) = api_check {
                        rt.spawn(async { tokio::time::sleep(Duration::from_millis(1200)).await })
                            .await
                            .ok();
                        let sid_check = sid.clone();
                        let detail = rt
                            .spawn(async move { api_check.get_session(&sid_check, None).await })
                            .await;
                        if let Ok(Ok(detail)) = detail
                            && !detail.running
                        {
                            let _ = this.update(cx, |this, cx| {
                                if this.view_epoch == epoch
                                    && this.current_vm.session_id == sid
                                    && this.current_vm.running
                                {
                                    this.current_vm.running = false;
                                    this.running_sessions.remove(&sid);
                                    this.cancelling_sessions.remove(&sid);
                                    this.pending_steers.remove(&sid);
                                    this.reload_session(sid, None, cx);
                                    cx.notify();
                                }
                            });
                        }
                    }
                }
                Ok(Err(err)) => {
                    let _ = this.update(cx, |this, cx| {
                        this.cancelling_sessions.remove(&sid);
                        this.set_banner(format!("停止任务失败：{err}"), true, cx);
                    });
                }
                Err(err) => {
                    let _ = this.update(cx, |this, cx| {
                        this.cancelling_sessions.remove(&sid);
                        this.set_banner(format!("停止任务失败：{err}"), true, cx);
                    });
                }
            }
        })
        .detach();
    }

    fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dismiss_slash_menu_if_open(window, cx) {
            cx.stop_propagation();
            return;
        }
        if self.picker.take().is_some() {
            return cx.notify();
        }
        if self.handle_instances_escape(cx) {
            return;
        }
        if self.permission_guide_open && !window.has_active_dialog(cx) {
            self.dismiss_permission_guide(window, cx);
            cx.stop_propagation();
            return;
        }
        if self.image_viewer.is_none() && self.pending_viewer_open.is_some() {
            self.cancel_pending_viewer_open();
            self.viewer_image_cache
                .update(cx, |cache, cx| cache.clear(window, cx));
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.active_page == ActivePage::Settings
            && self.settings_tab == SettingsTab::Memory
            && !window.has_active_dialog(cx)
            && self.image_viewer.is_none()
            && self.memory_workspace.is_editing()
        {
            self.cancel_memory_edit(window, cx);
            cx.stop_propagation();
            return;
        }
        if self.image_viewer.is_none()
            && !window.has_active_dialog(cx)
            && !self.search_visible
            && self.close_work_overlay(window, cx)
        {
            cx.stop_propagation();
            return;
        }
        if self.right_wb.overview_open && self.right_wb.workbench_open {
            self.right_wb.overview_open = false;
            self.sync_inspector_visible_compat();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.right_wb.workbench_expanded {
            self.right_wb.workbench_expanded = false;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let action = escape_action(
            self.image_viewer.is_some() || window.has_active_dialog(cx),
            self.diff_fullscreen || self.search_visible || self.active_page != ActivePage::Chat,
            TextSelection::has_selection(window, cx),
            self.right_wb.workbench_open || self.right_wb.overview_open,
            self.pending_questions
                .contains_key(&self.current_vm.session_id),
            self.current_vm.running,
        );
        match action {
            EscapeAction::Overlay if self.image_viewer.is_some() => {
                self.close_image_viewer(window, cx)
            }
            EscapeAction::Overlay => window.close_dialog(cx),
            EscapeAction::Page if self.diff_fullscreen => self.diff_fullscreen = false,
            EscapeAction::Page if self.search_visible => self.close_search_overlay(window, cx),
            EscapeAction::Page => self.return_to_chat(window, cx),
            EscapeAction::Selection => TextSelection::clear(window, cx),
            EscapeAction::Inspector => {
                self.close_right_panes(cx);
                self.restore_focus_after_inspector_hide(window, cx);
            }
            EscapeAction::Question => self.focus_handle.focus(window, cx),
            EscapeAction::Stop => self.cancel_current_run(cx),
            EscapeAction::None => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn sync_question_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_page != ActivePage::Chat || self.session_loading || self.diff_fullscreen {
            self.active_question_focus = None;
            return;
        }
        if let Some(pending) = self
            .pending_questions
            .get(&self.current_vm.session_id)
            .cloned()
        {
            self.prepare_question_draft(pending, true, window, cx);
        } else {
            self.active_question_focus = None;
        }
        if self.right_wb.workbench_open
            && let Some(key) = self.right_wb.active_side_chat_key()
            && let Some(pending) = self.pending_questions.get(&key).cloned()
            && let Some(side) = self.right_wb.side_chat_tabs.get(&key)
            && side.parent_session_id == self.current_vm.session_id
        {
            // A background question must not move focus out of the main conversation.
            let focus = side.composer.focus_handle(cx).is_focused(window)
                || self
                    .question_drafts
                    .get(&pending.request_id)
                    .is_some_and(|d| d.focus_next);
            self.prepare_question_draft(pending, focus, window, cx);
        }
    }

    fn prepare_question_draft(
        &mut self,
        pending: PendingQuestion,
        auto_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let unobscured = self.image_viewer.is_none() && !window.has_active_dialog(cx);
        if self.window_visible && unobscured {
            clear_reply_banner(&mut self.action_banners, &pending.session_id);
        }
        let main = pending.session_id == self.current_vm.session_id;
        let needs_focus = auto_focus
            && unobscured
            && (!main || self.active_question_focus.as_ref() != Some(&pending.request_id));
        if let Some(draft) = self.question_drafts.get_mut(&pending.request_id) {
            if needs_focus {
                draft.focus_next = false;
                if main {
                    self.active_question_focus = Some(pending.request_id);
                }
                self.focus_question(&pending.session_id, window, cx);
            }
            return;
        }
        let total = pending.questions.len();
        let mut custom_inputs = HashMap::with_capacity(total);
        let mut subscriptions = Vec::with_capacity(total);

        for q in &pending.questions {
            let placeholder = if !q.placeholder.trim().is_empty() {
                q.placeholder.clone()
            } else if q.options.is_empty() {
                "输入你的回答…".to_string()
            } else {
                "其他 / 补充说明（可选）…".to_string()
            };
            let input_entity = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
            let request_id = pending.request_id.clone();
            let sub = cx.subscribe_in(
                &input_entity,
                window,
                move |this, _, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => {
                        cx.notify();
                    }
                    InputEvent::PressEnter {
                        shift: false,
                        secondary,
                    } => {
                        this.advance_question(&request_id, *secondary, cx);
                    }
                    _ => {}
                },
            );
            subscriptions.push(sub);
            custom_inputs.insert(q.id.clone(), input_entity);
        }

        let (active_index, selections, values) = self
            .restored_questions
            .remove(&pending.request_id)
            .unwrap_or_default();
        for (k, v) in values {
            if let Some(e) = custom_inputs.get(&k) {
                e.update(cx, |s, cx| s.set_value(v, window, cx))
            }
        }
        self.question_drafts.insert(
            pending.request_id.clone(),
            QuestionDraft {
                focus_next: false,
                active_index: active_index.min(total.saturating_sub(1)),
                selections,
                custom_inputs,
                _subscriptions: subscriptions,
                option_focus: (0..pending
                    .questions
                    .iter()
                    .map(|q| q.options.len())
                    .max()
                    .unwrap_or(0))
                    .map(|_| cx.focus_handle())
                    .collect(),
                submitting: false,
            },
        );
        if needs_focus {
            if main {
                self.active_question_focus = Some(pending.request_id);
            }
            self.focus_question(&pending.session_id, window, cx);
        }
    }

    fn focus_question(&self, sid: &str, window: &mut Window, cx: &mut App) {
        let text_focus = self.pending_questions.get(sid).and_then(|pending| {
            let draft = self.question_drafts.get(&pending.request_id)?;
            let question = pending.questions.get(draft.active_index)?;
            if draft.submitting || !question.options.is_empty() {
                return None;
            }
            draft
                .custom_inputs
                .get(&question.id)
                .map(|input| input.focus_handle(cx))
        });
        text_focus
            .as_ref()
            .unwrap_or_else(|| self.question_panel_focus(sid))
            .focus(window, cx);
    }

    fn question_panel_focus(&self, sid: &str) -> &FocusHandle {
        self.right_wb
            .side_chat_tabs
            .get(sid)
            .map(|side| &side.question_focus)
            .unwrap_or(&self.question_focus)
    }

    // Reject callbacks from a removed panel, including an older request in the same session.
    fn visible_question(&self, request_id: &str) -> Option<&PendingQuestion> {
        let main = &self.current_vm.session_id;
        if let Some(pending) = self.pending_questions.get(main)
            && pending.request_id == request_id
        {
            return Some(pending);
        }
        let key = self.right_wb.active_side_chat_key()?;
        let side = self.right_wb.side_chat_tabs.get(&key)?;
        if !self.right_wb.workbench_open || side.parent_session_id != *main {
            return None;
        }
        self.pending_questions
            .get(&key)
            .filter(|p| p.request_id == request_id)
    }

    fn advance_question(&mut self, request_id: &str, submit: bool, cx: &mut Context<Self>) {
        let Some(pending) = self.visible_question(request_id) else {
            return;
        };
        let Some(draft) = self.question_drafts.get(&pending.request_id) else {
            return;
        };
        if draft.submitting {
            return;
        }
        if submit || draft.active_index + 1 >= pending.questions.len() {
            self.submit_current_question(request_id, cx);
        } else {
            self.select_question_tab(request_id, draft.active_index + 1, cx);
        }
    }

    fn select_question_tab(&mut self, request_id: &str, idx: usize, cx: &mut Context<Self>) {
        let Some(pending) = self.visible_question(request_id) else {
            return;
        };
        let main = pending.session_id == self.current_vm.session_id;
        if idx < pending.questions.len()
            && let Some(draft) = self.question_drafts.get_mut(request_id)
            && !draft.submitting
        {
            draft.active_index = idx;
            draft.focus_next = !main;
            if main {
                self.active_question_focus = None;
            }
            cx.notify();
        }
    }

    fn toggle_question_option(
        &mut self,
        request_id: &str,
        question_id: String,
        label: String,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.visible_question(request_id).cloned() else {
            return;
        };
        let Some(question) = pending.questions.iter().find(|q| q.id == question_id) else {
            return;
        };
        if let Some(draft) = self.question_drafts.get_mut(&pending.request_id) {
            if draft.submitting {
                return;
            }
            draft.toggle_option(question, &label);
            cx.notify();
        }
    }

    fn submit_current_question(&mut self, request_id: &str, cx: &mut Context<Self>) {
        let Some(pending) = self.visible_question(request_id).cloned() else {
            return;
        };
        let Some(draft) = self.question_drafts.get(&pending.request_id) else {
            return;
        };
        if draft.submitting {
            return;
        }
        if !draft.can_submit(&pending, cx) {
            if let Some(i) = pending
                .questions
                .iter()
                .position(|q| !draft.is_question_answered(&q.id, cx))
            {
                self.select_question_tab(request_id, i, cx);
            }
            return;
        }
        let answers = draft.build_answers(&pending, cx);
        if answers.is_empty() {
            return;
        }
        if let Some(draft_mut) = self.question_drafts.get_mut(&pending.request_id) {
            draft_mut.submitting = true;
        }
        cx.notify();

        #[cfg(all(debug_assertions, feature = "ui-driver"))]
        if let Some(driver) = &mut self.driver {
            driver.submitted += 1;
            driver.result = serde_json::to_string(&answers).unwrap();
            return;
        }
        self.send_question_answer(
            pending,
            AnswerQuestionRequest {
                status: "answered".into(),
                answers,
                reason: String::new(),
            },
            cx,
        );
    }

    fn dismiss_current_question(&mut self, request_id: &str, cx: &mut Context<Self>) {
        #[cfg(all(debug_assertions, feature = "ui-driver"))]
        if self.driver.is_some() {
            return;
        }
        let Some(pending) = self.visible_question(request_id).cloned() else {
            return;
        };
        if let Some(draft_mut) = self.question_drafts.get_mut(&pending.request_id) {
            if draft_mut.submitting {
                return;
            }
            draft_mut.submitting = true;
        }
        cx.notify();

        self.send_question_answer(
            pending,
            AnswerQuestionRequest {
                status: "dismissed".into(),
                answers: Vec::new(),
                reason: "用户选择跳过，由 Agent 自行决定并继续".into(),
            },
            cx,
        );
    }

    fn send_question_answer(
        &mut self,
        pending: PendingQuestion,
        payload: AnswerQuestionRequest,
        cx: &mut Context<Self>,
    ) {
        use crate::api::client::session_runs::RunRpcError;
        let sid = pending.session_id;
        let req_id = pending.request_id;
        let api = self.api.clone();
        let generation = api.generation();
        let rt = self.rt.clone();
        let action = if payload.status == "dismissed" {
            "跳过提问"
        } else {
            "提交回复"
        };
        cx.spawn(async move |this, cx| {
            let sid_call = sid.clone();
            let req_call = req_id.clone();
            let res = rt
                .spawn(async move { api.answer_question(&sid_call, &req_call, payload).await })
                .await
                .unwrap_or_else(|err| Err(err.into()));
            let _ = this.update(cx, |this, cx| {
                if this.api.generation() != generation {
                    return;
                }
                if let Err(err) = res {
                    // An SSE resolution or a new question may have won the race.
                    if this
                        .pending_questions
                        .get(&sid)
                        .is_none_or(|q| q.request_id != req_id)
                    {
                        return;
                    }
                    if let Some(draft) = this.question_drafts.get_mut(&req_id) {
                        draft.submitting = false;
                    }
                    let stale = err.downcast_ref::<RunRpcError>().is_some_and(|e| {
                        matches!(
                            e.status,
                            reqwest::StatusCode::CONFLICT | reqwest::StatusCode::NOT_FOUND
                        )
                    });
                    this.refresh_pending_questions(cx);
                    if !stale && this.visible_question(&req_id).is_some() {
                        this.set_banner(format!("{action}失败：{err}"), true, cx);
                    }
                } else {
                    resolve_pending_question_state(
                        &mut this.pending_questions,
                        &mut this.question_drafts,
                        &mut this.action_banners,
                        &sid,
                        &req_id,
                    );
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn current_composer_key(&self) -> String {
        if self.current_vm.session_id.is_empty() {
            "new-chat".to_string()
        } else {
            self.current_vm.session_id.clone()
        }
    }

    fn select_project_for_new_chat(&mut self, project_id: String, cx: &mut Context<Self>) {
        self.selected_project = project_id;
        self.pending_restore_project = None;
        if let Some(NavEntry::Home { project_id }) = self.nav_history.get_mut(self.nav_index) {
            *project_id = self.selected_project.clone();
        }
        self.refresh_workspace(cx);
    }

    fn push_attachment(&mut self, target: &AttachmentTarget, media: MediaObject) {
        match target {
            AttachmentTarget::Main(key) => self.push_attachment_for_key(key, media),
            AttachmentTarget::SideChat(id) => {
                let is_image = media.mime_type.starts_with("image/");
                if let Some(st) = self.right_wb.side_by_composer(*id) {
                    st.pending_attachments
                        .push(PendingAttachment { media, is_image });
                }
            }
        }
    }

    fn adjust_uploading_attachments(&mut self, target: &AttachmentTarget, delta: isize) {
        match target {
            AttachmentTarget::Main(_) => {
                if delta >= 0 {
                    self.uploading_attachments += delta as usize;
                } else {
                    self.uploading_attachments =
                        self.uploading_attachments.saturating_sub((-delta) as usize);
                }
            }
            AttachmentTarget::SideChat(id) => {
                if let Some(st) = self.right_wb.side_by_composer(*id) {
                    if delta >= 0 {
                        st.uploading_attachments += delta as usize;
                    } else {
                        st.uploading_attachments =
                            st.uploading_attachments.saturating_sub((-delta) as usize);
                    }
                }
            }
        }
    }

    fn push_attachment_for_key(&mut self, target_key: &str, media: MediaObject) {
        let is_image = media.mime_type.starts_with("image/");
        let attachment = PendingAttachment { media, is_image };
        if self.composer_session == target_key {
            self.pending_attachments.push(attachment);
        } else {
            self.drafts
                .entry(target_key.to_string())
                .or_default()
                .1
                .push(attachment);
        }
    }

    fn handle_clipboard_paste(
        &mut self,
        item: Option<&ClipboardItem>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.handle_clipboard_paste_for(
            AttachmentTarget::Main(self.current_composer_key()),
            item,
            cx,
        )
    }

    pub(super) fn handle_clipboard_paste_for(
        &mut self,
        target: AttachmentTarget,
        item: Option<&ClipboardItem>,
        cx: &mut Context<Self>,
    ) -> bool {
        match resolve_clipboard_paste(item) {
            ClipboardPasteOutcome::Images(PastedImagePayload::Bytes {
                bytes,
                mime_type,
                extension,
            }) => {
                self.pasted_image_seq += 1;
                let filename = next_pasted_image_name(self.pasted_image_seq, extension);
                self.upload_pasted_image_bytes_for(target, bytes, filename, mime_type, cx);
                true
            }
            ClipboardPasteOutcome::Images(PastedImagePayload::Files(paths)) => {
                self.import_pasted_image_paths_for(target, paths, cx);
                true
            }
            ClipboardPasteOutcome::UnsupportedImageFormat(_) => {
                self.set_banner(
                    "暂不支持粘贴该图片格式，仅支持 PNG、JPEG、WebP、GIF、BMP 或 TIFF",
                    true,
                    cx,
                );
                true
            }
            ClipboardPasteOutcome::PassThroughText => false,
        }
    }

    fn upload_pasted_image_bytes_for(
        &mut self,
        target: AttachmentTarget,
        bytes: Vec<u8>,
        filename: String,
        mime_type: &'static str,
        cx: &mut Context<Self>,
    ) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        self.adjust_uploading_attachments(&target, 1);
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn(async move { api.upload_media_bytes(bytes, &filename, mime_type).await })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.adjust_uploading_attachments(&target, -1);
                match res {
                    Ok(Ok(media)) => {
                        this.push_attachment(&target, media);
                    }
                    Ok(Err(err)) => {
                        this.set_banner(format!("图片粘贴失败：{err}"), true, cx);
                    }
                    Err(err) => {
                        this.set_banner(format!("图片粘贴失败：{err}"), true, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn import_pasted_image_paths_for(
        &mut self,
        target: AttachmentTarget,
        paths: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let api = self.api.clone();
        let rt = self.rt.clone();
        let count = paths.len();
        self.adjust_uploading_attachments(&target, count as isize);
        cx.notify();

        cx.spawn(async move |this, cx| {
            let results = rt
                .spawn(async move {
                    let mut out = Vec::with_capacity(paths.len());
                    for path in paths {
                        out.push(api.import_local_media(&path).await);
                    }
                    out
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.adjust_uploading_attachments(&target, -(count as isize));
                match results {
                    Ok(items) => {
                        let mut first_err = None;
                        for res in items {
                            match res {
                                Ok(media) => this.push_attachment(&target, media),
                                Err(err) => {
                                    if first_err.is_none() {
                                        first_err = Some(err);
                                    }
                                }
                            }
                        }
                        if let Some(err) = first_err {
                            this.set_banner(format!("图片粘贴失败：{err}"), true, cx);
                        }
                    }
                    Err(err) => {
                        this.set_banner(format!("图片粘贴失败：{err}"), true, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn composer_menu(&self, model: &str, cx: &Context<Self>) -> impl IntoElement + use<> {
        let app = cx.weak_entity();
        let (images, files) = self
            .attachment_support
            .get(model)
            .copied()
            .unwrap_or((true, true));
        let images = self.chat_models.supports_images(model).unwrap_or(images);
        let key = self.current_composer_key();
        Button::new(gpui::SharedString::from(format!("attach-file-btn:{key}")))
            .accessibility_id("tuka.chat.composer.attach")
            .accessibility_label("添加附件与切换模式")
            .secondary()
            .small()
            .rounded_full()
            .icon(Icon::new(IconName::Plus).small())
            .dropdown_menu_with_anchor(gpui::Anchor::BottomLeft, move |mut menu, _, cx| {
                let Some(entity) = app.upgrade() else {
                    return menu;
                };
                let this = entity.read(cx);
                let plan = this.work.plan_mode;
                let locked = this.session_loading;
                let compact_disabled = !this.can_compact_current_session();
                menu = menu.check_side(Side::Right);
                for (show, label, icon, images_only) in [
                    (images, "图片", IconName::Image, true),
                    (files, "文件", IconName::File, false),
                ] {
                    if !show {
                        continue;
                    }
                    let app = app.clone();
                    let key = key.clone();
                    menu = menu.item(PopupMenuItem::new(label).icon(icon).on_click(
                        move |_, _, cx| {
                            let _ = app.update(cx, |this, cx| {
                                if this.current_composer_key() == key {
                                    this.pick_attachment(images_only, cx);
                                }
                            });
                        },
                    ));
                }
                if images || files {
                    menu = menu.separator();
                }
                let app_plan = app.clone();
                let key_plan = key.clone();
                menu = menu.item(
                    PopupMenuItem::new("计划模式")
                        .icon(IconName::FilePen)
                        .checked(plan)
                        .disabled(locked)
                        .on_click(move |_, window, cx| {
                            let _ = app_plan.update(cx, |this, cx| {
                                if this.current_composer_key() != key_plan || this.session_loading {
                                    return;
                                }
                                this.work.plan_mode = !this.work.plan_mode;
                                this.composer_input.focus_handle(cx).focus(window, cx);
                                cx.notify();
                            });
                        }),
                );
                let app_compact = app.clone();
                let key_compact = key.clone();
                menu.item(
                    PopupMenuItem::new("压缩上下文")
                        .icon(IconName::Layers)
                        .disabled(compact_disabled)
                        .on_click(move |_, _, cx| {
                            let _ = app_compact.update(cx, |this, cx| {
                                if this.current_composer_key() != key_compact {
                                    return;
                                }
                                this.trigger_manual_compaction(cx);
                            });
                        }),
                )
            })
    }

    fn can_compact_current_session(&self) -> bool {
        let sid = &self.current_vm.session_id;
        !sid.is_empty()
            && !self.session_loading
            && !self.current_vm.running
            && !self.running_sessions.contains(sid)
            && !self.compacting_sessions.contains(sid)
            && !self.pending_questions.contains_key(sid)
            && !self.shared.blocks_compaction(sid)
            && self.current_vm.has_compactable_history()
    }

    fn trigger_manual_compaction(&mut self, cx: &mut Context<Self>) {
        if !self.can_compact_current_session() {
            return;
        }
        let sid = self.current_vm.session_id.clone();
        self.compacting_sessions.insert(sid.clone());
        let api = self.api.clone();
        let sid_req = sid.clone();
        let task = self.rt.spawn(async move { api.compact_session(&sid_req).await });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(anyhow::Error::from).and_then(|res| res);
            let _ = this.update(cx, |this, cx| {
                // The event stream may already have started (and even finished) this run.
                if !this.compacting_sessions.contains(&sid) {
                    return;
                }
                if let Err(err) = result {
                    this.compacting_sessions.remove(&sid);
                    this.run_notices.insert(sid.clone(), err.to_string());
                    this.send_next_queued_message(sid, cx);
                } else {
                    this.running_sessions.insert(sid.clone());
                    this.run_notices.remove(&sid);
                    if this.current_vm.session_id == sid
                        && !this.current_vm.running
                        && !this.session_loading
                    {
                        if this.api.shared_runs() { this.sync_run(&sid, cx); }
                        else { this.attach_running_session_stream(sid, cx); }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn pick_attachment(&mut self, images_only: bool, cx: &mut Context<Self>) {
        self.pick_attachment_for(
            AttachmentTarget::Main(self.current_composer_key()),
            images_only,
            cx,
        );
    }

    pub(super) fn pick_attachment_for(
        &mut self,
        target: AttachmentTarget,
        images_only: bool,
        cx: &mut Context<Self>,
    ) {
        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let paths = rt
                .spawn_blocking(move || {
                    let dialog = rfd::FileDialog::new();
                    if images_only {
                        dialog
                            .set_title("选择图片")
                            .add_filter("图片", &["jpg", "jpeg", "png", "webp", "gif", "bmp", "tif", "tiff"])
                            .pick_files()
                    } else {
                        dialog.set_title("选择文件").pick_files()
                    }
                })
                .await
                .ok()
                .flatten();
            let _ = this.update(cx, |this, cx| {
                if let Some(paths) = paths {
                    this.import_attachments_for(paths, target, cx);
                } else {
                    this.attachment_focus = Some(target);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn import_attachments(&mut self, paths: Vec<PathBuf>, target: String, cx: &mut Context<Self>) {
        self.import_attachments_for(paths, AttachmentTarget::Main(target), cx);
    }

    pub(super) fn import_attachments_for(
        &mut self,
        paths: Vec<PathBuf>,
        target: AttachmentTarget,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let api = self.api.clone();
        let rt = self.rt.clone();
        self.adjust_uploading_attachments(&target, 1);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    let mut imported = Vec::new();
                    let mut errors = Vec::new();
                    for path in paths {
                        match api.import_local_media(&path).await {
                            Ok(media) => imported.push(media),
                            Err(err) => errors.push(format!("{}：{err}", path.display())),
                        }
                    }
                    (imported, errors)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.adjust_uploading_attachments(&target, -1);
                match result {
                    Ok((items, errors)) => {
                        for media in items {
                            this.push_attachment(&target, media);
                        }
                        if !errors.is_empty() {
                            this.set_banner(
                                format!("附件导入失败：{}", errors.join("；")),
                                true,
                                cx,
                            );
                        }
                    }
                    Err(err) => this.set_banner(format!("附件导入失败：{err}"), true, cx),
                }
                this.attachment_focus = Some(target);
                cx.notify();
            });
        })
        .detach();
    }

    fn rename_session(
        &mut self,
        sid: String,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.deleting_sessions.contains(&sid) {
            return;
        }
        cx.notify();
        let entity = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            if window.has_active_dialog(cx) {
                return;
            }
            let input = cx.new(|cx| InputState::new(window, cx).default_value(title));
            window.open_alert_dialog(cx, move |alert, _, _| {
                let field = input.clone();
                let entity = entity.clone();
                let sid = sid.clone();
                alert
                    .title("重命名对话")
                    .child(Input::new(&input).aria_label("对话名称"))
                    .confirm()
                    .ok_text("保存")
                    .cancel_text("取消")
                    .on_ok(move |_, _, cx| {
                        let name = field.read(cx).value().trim().to_owned();
                        if name.is_empty() {
                            return false;
                        }
                        let sid = sid.clone();
                        let _ = entity.update(cx, |this, cx| {
                            let api = this.api.clone();
                            let rt = this.rt.clone();
                            cx.spawn(async move |this, cx| {
                                let updated_name = name.clone();
                                let result = rt
                                    .spawn(async move {
                                        api.rename_session(&sid, &name).await.map(|_| sid)
                                    })
                                    .await;
                                let _ = this.update(cx, |this, cx| match result {
                                    Ok(Ok(sid)) => {
                                        if this.current_vm.session_id == sid {
                                            this.current_vm.title = updated_name.clone();
                                        }
                                        this.apply_session_title_locally(&sid, &updated_name);
                                        this.load_sessions(Intent::Reload, cx);
                                        this.set_banner("对话已重命名", false, cx);
                                    }
                                    Ok(Err(err)) => {
                                        this.set_banner(format!("重命名失败：{err}"), true, cx)
                                    }
                                    Err(err) => {
                                        this.set_banner(format!("重命名失败：{err}"), true, cx)
                                    }
                                });
                            })
                            .detach();
                        });
                        true
                    })
            });
        });
    }

    fn copy_session_id(&mut self, session_id: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(session_id.clone()));
        self.set_banner(format!("已复制会话 ID：{session_id}"), false, cx);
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

    fn default_use_openai_oauth(&self) -> bool {
        if self.api.remote.is_some() && !self.api.caps().can("manageOAuth") {
            return false;
        }
        if self.settings.openai.auth_mode.is_empty()
            && let Some(model) = self.chat_models.defaults.get("openai")
        {
            return model.catalog_provider == "openaiOAuth";
        }
        default_use_openai_oauth(&self.settings)
    }

    fn default_use_google_ai_studio(&self) -> bool {
        if let Some(model) = self.chat_models.defaults.get("gemini") {
            return model.catalog_provider == "googleAiStudio";
        }
        default_use_google_ai_studio(&self.settings)
    }

    fn confirm_database_action(
        &mut self,
        action: crate::database::Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::database::Action;
        if self.settings_saving || !self.api.is_managed_local() || window.has_active_dialog(cx) {
            return;
        }
        let (title, body, button) = match action {
            Action::Encrypt => (
                "开启数据库加密？",
                "本地引擎和定时任务将短暂停止。完成后请单独导出恢复密钥，丢失系统凭据和恢复密钥将无法找回会话。",
                "开启加密",
            ),
            Action::Decrypt => (
                "关闭数据库加密？",
                "本地引擎将短暂停止。关闭后，任何可以复制数据库的人均可直接读取聊天记录。",
                "关闭加密",
            ),
            Action::Export => (
                "导出恢复密钥？",
                "持有恢复密钥及数据库文件即可读取全部会话。请保存到数据目录和工作区之外的安全位置。",
                "选择保存位置",
            ),
        };
        let entity = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let entity = entity.clone();
            alert
                .title(title)
                .description(body)
                .confirm()
                .ok_text(button)
                .cancel_text("取消")
                .on_ok(move |_, _, cx| {
                    let _ = entity.update(cx, |this, cx| this.run_database_action(action, cx));
                    true
                })
        });
    }

    fn run_database_action(&mut self, action: crate::database::Action, cx: &mut Context<Self>) {
        if !self.api.is_managed_local() || self.settings_saving {
            return;
        }
        let converting = action != crate::database::Action::Export;
        if converting
            && (!self.running_sessions.is_empty()
                || !self.pending_questions.is_empty()
                || Self::live_terminals(cx))
        {
            self.set_banner("请先结束运行中的任务和终端，再更改加密设置", true, cx);
            return;
        }
        self.settings_saving = true;
        self.database_progress = Some(if converting {
            "正在停止本地引擎并检查数据库…"
        } else {
            "请选择恢复密钥保存位置…"
        });
        cx.notify();
        let sidecar = self.sidecar.clone();
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let dir = std::path::PathBuf::from(api.endpoint().data_dir);
            let job = rt.spawn_blocking(move || {
                let _maintenance = converting.then(|| api.begin_conversion());
                let (endpoint, result) = sidecar.database_action(action)?;
                if converting {
                    api.update_endpoint(endpoint);
                }
                result
            });
            while converting && !job.is_finished() {
                cx.background_executor()
                    .timer(Duration::from_millis(350))
                    .await;
                let phase = cx
                    .background_executor()
                    .spawn({
                        let dir = dir.clone();
                        async move { crate::database::migration_status(&dir) }
                    })
                    .await;
                if let Some(phase) = phase {
                    let _ = this.update(cx, |this, cx| {
                        if this.database_progress != Some(phase) {
                            this.database_progress = Some(phase);
                            cx.notify();
                        }
                    });
                }
            }
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                this.settings_saving = false;
                this.database_progress = None;
                this.database_encrypted =
                    crate::database::encrypted(std::path::Path::new(&this.api.endpoint().data_dir));
                if converting {
                    this.load_sessions(Intent::Reload, cx);
                }
                match result {
                    Ok(Ok(message)) => this.set_banner(message, false, cx),
                    Ok(Err(err)) => this.set_banner(format!("数据库操作失败，{err:#}"), true, cx),
                    Err(err) => this.set_banner(err.to_string(), true, cx),
                }
            });
        })
        .detach();
    }

    fn restart_sidecar_for_openai_oauth(&mut self, cx: &mut Context<Self>) {
        if self.api.remote.is_some() || !self.api.endpoint().managed {
            return;
        }
        if self.settings_saving {
            return;
        }
        let sidecar = self.sidecar.clone();
        let api = self.api.clone();
        let rt = self.rt.clone();
        let handle = self.window_handle;
        self.set_banner(
            "ChatGPT 订阅授权成功，正在重启本地引擎启用 OpenAI…",
            false,
            cx,
        );
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn(async move {
                    let new_ep = tokio::task::spawn_blocking(move || sidecar.restart()).await??;
                    api.update_endpoint(new_ep);
                    let updated = api.get_settings().await.ok();
                    Ok::<_, anyhow::Error>(updated)
                })
                .await;
            let mut should_refresh_window = false;
            let _ = this.update(cx, |this, cx| match res {
                Ok(Ok(updated)) => {
                    if let Some(settings) = updated {
                        this.settings = settings;
                    }
                    this.load_models(Intent::Reload, None, cx);
                    should_refresh_window = true;
                    this.set_banner("ChatGPT 订阅授权成功，OpenAI 已就绪", false, cx);
                    cx.notify();
                }
                Ok(Err(err)) => {
                    this.set_banner(format!("重启本地引擎失败：{err}"), true, cx);
                }
                Err(err) => {
                    this.set_banner(format!("重启本地引擎失败：{err}"), true, cx);
                }
            });
            if should_refresh_window {
                let _ = handle.update(cx, |_, window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.refresh_settings_and_feishu(window, cx);
                    });
                });
            }
        })
        .detach();
    }

    fn start_openai_oauth(
        &mut self,
        add_account: bool,
        account_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.openai_oauth_busy {
            return;
        }
        self.openai_oauth_busy = true;
        cx.notify();
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = rt
                .spawn(async move {
                    api.start_openai_oauth(add_account, account_id.as_deref())
                        .await
                })
                .await;
            let _ = this.update_in(cx, |this, _window, cx| {
                this.openai_oauth_busy = false;
                match res {
                    Ok(Ok(started)) => {
                        let has_existing = !started.status.accounts.is_empty();
                        this.settings.open_ai_oauth = Some(started.status);
                        this.openai_oauth_authorize_url = Some(started.authorize_url.clone());
                        if !started.authorize_url.is_empty() {
                            cx.open_url(&started.authorize_url);
                        }
                        this.set_banner(
                            if add_account && has_existing {
                                "已在系统浏览器打开 ChatGPT 登录页以添加新账号（也可复制链接到其他浏览器完成登录）"
                            } else {
                                "已在系统浏览器打开 ChatGPT 登录页，请在浏览器中完成授权"
                            },
                            false,
                            cx,
                        );
                    }
                    Ok(Err(err)) => {
                        this.set_banner(format!("发起 ChatGPT 登录失败：{err}"), true, cx);
                    }
                    Err(err) => {
                        this.set_banner(format!("发起 ChatGPT 登录失败：{err}"), true, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn switch_openai_oauth_account(
        &mut self,
        account_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.openai_oauth_busy || account_id.trim().is_empty() {
            return;
        }
        self.openai_oauth_busy = true;
        cx.notify();
        let api = self.api.clone();
        let sidecar = self.sidecar.clone();
        let rt = self.rt.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = rt
                .spawn(async move {
                    let (status, restart_required) =
                        api.switch_openai_oauth_account(&account_id).await?;
                    if restart_required && api.remote.is_none() && api.endpoint().managed {
                        let new_ep =
                            tokio::task::spawn_blocking(move || sidecar.restart()).await??;
                        api.update_endpoint(new_ep);
                    }
                    Ok::<_, anyhow::Error>((status, restart_required))
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.openai_oauth_busy = false;
                match res {
                    Ok(Ok((status, restarted))) => {
                        let label = if !status.email.trim().is_empty() {
                            status.email.trim().to_string()
                        } else if !status.name.trim().is_empty() {
                            status.name.trim().to_string()
                        } else {
                            "ChatGPT 账号".to_string()
                        };
                        let ready =
                            status.connected && status.plan_usage_granted && !status.needs_reauth;
                        this.set_oauth_status(status);
                        if ready {
                            this.settings.openai.auth_mode = "chatgpt_oauth".to_string();
                            this.openai_oauth_mode_draft = None;
                        }
                        if restarted && !this.api.endpoint().managed {
                            this.pending_restart(cx)
                        } else if restarted {
                            this.load_models(Intent::Reload, None, cx);
                            this.refresh_settings_and_feishu(window, cx);
                            this.set_banner(
                                format!("已切换 ChatGPT 账号至 {label}，本地引擎已重启"),
                                false,
                                cx,
                            );
                        } else {
                            this.set_banner(format!("已切换 ChatGPT 账号至 {label}"), false, cx);
                        }
                    }
                    Ok(Err(err)) => {
                        this.set_banner(format!("切换 ChatGPT 账号失败：{err}"), true, cx);
                    }
                    Err(err) => {
                        this.set_banner(format!("切换 ChatGPT 账号失败：{err}"), true, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn cancel_openai_oauth(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.openai_oauth_busy {
            return;
        }
        self.openai_oauth_busy = true;
        cx.notify();
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = rt
                .spawn(async move { api.cancel_openai_oauth().await })
                .await;
            let _ = this.update_in(cx, |this, _window, cx| {
                this.openai_oauth_busy = false;
                this.openai_oauth_authorize_url = None;
                match res {
                    Ok(Ok(status)) => {
                        this.set_oauth_status(status);
                        this.set_banner("已取消 ChatGPT 登录授权", false, cx);
                    }
                    Ok(Err(err)) => {
                        this.set_banner(format!("取消登录失败：{err}"), true, cx);
                    }
                    Err(err) => {
                        this.set_banner(format!("取消登录失败：{err}"), true, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn logout_openai_oauth(
        &mut self,
        account_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.openai_oauth_busy {
            return;
        }
        self.openai_oauth_busy = true;
        cx.notify();
        let api = self.api.clone();
        let sidecar = self.sidecar.clone();
        let rt = self.rt.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = rt
                .spawn(async move {
                    let (status, restart_required) = api
                        .logout_openai_oauth(account_id.as_deref(), false)
                        .await?;
                    if restart_required && api.remote.is_none() && api.endpoint().managed {
                        let new_ep =
                            tokio::task::spawn_blocking(move || sidecar.restart()).await??;
                        api.update_endpoint(new_ep);
                    }
                    Ok::<_, anyhow::Error>((status, restart_required))
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.openai_oauth_busy = false;
                this.openai_oauth_authorize_url = None;
                match res {
                    Ok(Ok((status, restarted))) => {
                        let remaining_active = if status.connected {
                            if !status.email.trim().is_empty() {
                                Some(status.email.trim().to_string())
                            } else if !status.name.trim().is_empty() {
                                Some(status.name.trim().to_string())
                            } else {
                                Some("其他 ChatGPT 账号".to_string())
                            }
                        } else {
                            None
                        };
                        this.set_oauth_status(status);
                        if restarted && !this.api.endpoint().managed {
                            this.pending_restart(cx)
                        } else if restarted {
                            this.load_models(Intent::Reload, None, cx);
                            this.refresh_settings_and_feishu(window, cx);
                            this.set_banner("已退出 ChatGPT 订阅登录，本地引擎已重启", false, cx);
                        } else if let Some(next_label) = remaining_active {
                            this.set_banner(
                                format!("已退出该 ChatGPT 账号，当前使用：{next_label}"),
                                false,
                                cx,
                            );
                        } else {
                            this.set_banner("已退出 ChatGPT 订阅登录", false, cx);
                        }
                    }
                    Ok(Err(err)) => {
                        this.set_banner(format!("退出 ChatGPT 登录失败：{err}"), true, cx);
                    }
                    Err(err) => {
                        this.set_banner(format!("退出 ChatGPT 登录失败：{err}"), true, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_oauth_status(&mut self, status: OpenAiOAuthStatus) {
        if self.settings.open_ai_oauth.as_ref().map(|s| &s.active_account_id)
            != Some(&status.active_account_id)
        {
            self.settings_inputs.pickers.remove("openaiOAuth");
            self.chat_models.invalidate("openaiOAuth");
        }
        self.settings.open_ai_oauth = Some(status);
    }

    fn model_sources(&self) -> [&'static str; 5] {
        active_model_sources(
            self.openai_oauth_mode_draft
                .unwrap_or_else(|| self.default_use_openai_oauth()),
            self.gemini_mode_draft
                .unwrap_or_else(|| self.default_use_google_ai_studio()),
        )
    }

    fn model_settings_dirty(&self, cx: &App) -> bool {
        let sources = self.model_sources();
        self.settings_inputs.models_dirty(
            &self.settings,
            sources[0] == "openaiOAuth",
            sources[3] == "googleAiStudio",
            &self.keys_to_clear,
            cx,
        ) || self.gemini_mode_draft.is_some()
            || self.openai_oauth_mode_draft.is_some()
    }

    fn prefill_provider_models(&mut self, cx: &mut Context<Self>) {
        self.sync_chat_catalogs(cx);
        for source in self
            .model_sources()
            .into_iter()
            .filter(|source| *source != "deepseek")
        {
            if self
                .settings_inputs
                .pickers
                .get(source)
                .is_none_or(|picker| picker.catalog.is_none() && picker.error.is_none())
                && !self.chat_models.workers.contains_key(source)
                && self.settings_inputs.will_be_configured(
                    source,
                    &self.settings,
                    &self.keys_to_clear,
                    false,
                    cx,
                )
                && !self
                    .settings_inputs
                    .provider_connection_dirty(source, &self.settings, cx)
            {
                self.fetch_provider_models(source, true, cx);
            }
        }
    }

    fn refresh_opencode_usage(&mut self, trigger: UsageRefresh, cx: &mut Context<Self>) {
        if !self.window_visible
            || self.active_page != ActivePage::Settings
            || self.settings_tab != SettingsTab::Models
            || self.settings_saving
            || self.keys_to_clear.contains("opencode-go")
        {
            return;
        }
        // Runtime credentials may come from the environment. After a key is cleared,
        // wait for the new model list rather than trusting the old runtime profile.
        let running = !self.models_loading
            && self
                .chat_models
                .defaults
                .get("opencode-go")
                .is_some_and(|model| model.catalog_provider == "opencode-go");
        let inputs = &mut self.settings_inputs;
        let generation = inputs.catalog_generation + 1;
        if !(self.settings.opencode_go.has_api_key || running)
            || inputs.provider_connection_dirty("opencode-go", &self.settings, cx)
            || !inputs
                .opencode_usage
                .begin(trigger, Instant::now(), generation)
        {
            return;
        }
        inputs.catalog_generation = generation;
        let api = self.api.clone();
        let task = self.rt.spawn(async move { api.opencode_usage().await });
        cx.spawn(async move |this, cx| {
            let result = match task.await {
                Ok(result) => result.map_err(|err| err.to_string()),
                Err(_) => Err("查询已中止".into()),
            };
            let _ = this.update(cx, |this, cx| {
                if this
                    .settings_inputs
                    .opencode_usage
                    .finish(generation, result)
                    && this.active_page == ActivePage::Settings
                    && this.settings_tab == SettingsTab::Models
                {
                    this.notify_if_visible(cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn refresh_codex_usage(&mut self, trigger: UsageRefresh, cx: &mut Context<Self>) {
        if !self.window_visible
            || self.active_page != ActivePage::Settings
            || self.settings_tab != SettingsTab::Models
        {
            return;
        }
        let use_openai_oauth = self
            .openai_oauth_mode_draft
            .unwrap_or_else(|| self.default_use_openai_oauth());
        let has_accounts = self
            .settings
            .open_ai_oauth
            .as_ref()
            .is_some_and(|s| !s.accounts.is_empty());
        if !use_openai_oauth || !has_accounts {
            return;
        }
        let inputs = &mut self.settings_inputs;
        let generation = inputs.catalog_generation + 1;
        if !inputs
            .codex_usage
            .begin(trigger, Instant::now(), generation)
        {
            return;
        }
        inputs.catalog_generation = generation;
        let api = self.api.clone();
        let task = self.rt.spawn(async move { api.openai_oauth_usage().await });
        cx.spawn(async move |this, cx| {
            let result = match task.await {
                Ok(result) => result.map_err(|err| err.to_string()),
                Err(_) => Err("查询已中止".into()),
            };
            let _ = this.update(cx, |this, cx| {
                if this
                    .settings_inputs
                    .codex_usage
                    .finish(generation, result)
                    && this.active_page == ActivePage::Settings
                    && this.settings_tab == SettingsTab::Models
                {
                    this.notify_if_visible(cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn fetch_provider_models(
        &mut self,
        provider: &'static str,
        prefer_cache: bool,
        cx: &mut Context<Self>,
    ) {
        let inputs = &mut self.settings_inputs;
        let connection = inputs.provider_connection_id(provider, &self.settings, cx);
        let key = inputs.provider_key(provider, cx).trim().to_owned();
        let patch = inputs.provider_patch(provider, &self.settings, &self.keys_to_clear, cx);
        let base_url = patch
            .get("baseUrl")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        let picker = inputs.pickers.entry(provider.to_owned()).or_default();
        if picker.pending.is_some() {
            return;
        }
        if (connection.is_some() && key.is_empty())
            || (key.is_empty() && self.keys_to_clear.contains(provider))
            || base_url.as_deref() == Some("")
        {
            if !prefer_cache {
                picker.error = Some("请先保存连接设置（或填写新 API Key）再拉取模型".into());
                cx.notify();
            }
            return;
        }
        inputs.catalog_generation += 1;
        let generation = inputs.catalog_generation;
        picker.pending = Some(generation);
        picker.error = None;
        let api = self.api.clone();
        let task = self.rt.spawn(async move {
            api.discover_models(provider, &key, base_url.as_deref(), prefer_cache)
                .await
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                let current_connection =
                    this.settings_inputs
                        .provider_connection_id(provider, &this.settings, cx);
                let Some(picker) = this.settings_inputs.pickers.get_mut(provider) else {
                    return;
                };
                if picker.pending != Some(generation) {
                    return;
                }
                picker.pending = None;
                if connection == current_connection {
                    match result {
                        Ok(Ok(catalog)) => {
                            let catalog = Arc::new(catalog);
                            if let Some(connection) = connection {
                                picker.preview = Some((connection, catalog));
                            } else {
                                picker.catalog = Some(catalog.clone());
                                if this.chat_models.workers.contains_key(provider) {
                                    this.chat_models.failed.remove(provider);
                                    this.chat_models
                                        .catalogs
                                        .insert(provider.to_owned(), catalog);
                                }
                            }
                        }
                        Ok(Err(err)) if !prefer_cache => picker.error = Some(err.to_string()),
                        Err(_) if !prefer_cache => picker.error = Some("模型列表请求已中止".into()),
                        _ => {}
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn save_default_model_fast(&mut self, dm: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_saving {
            return;
        }
        if dm == self.default_model {
            self.default_model_draft = None;
        } else if self.models.contains(&dm) && !self.model_settings_dirty(cx) {
            self.apply_settings_update(json!({"defaultModel": dm}), window, cx);
        } else {
            self.default_model_draft = Some(dm);
        }
        cx.notify();
    }

    fn save_models_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let has_model_changes = self.model_settings_dirty(cx) || self.default_model_draft.is_some();
        let context_dirty = self.settings_inputs.context_dirty(&self.settings, cx);
        if !has_model_changes && context_dirty {
            self.save_idle_compaction_settings(None, window, cx);
            return;
        }
        let sources = self.model_sources();
        let inputs = &self.settings_inputs;
        let providers = ["openai", "deepseek", "opencode-go", "gemini", "grok"];
        let available = std::array::from_fn::<_, 5, _>(|index| {
            let source = sources[index];
            let running = self
                .chat_models
                .defaults
                .get(providers[index])
                .is_some_and(|model| model.catalog_provider == source);
            inputs.will_be_configured(source, &self.settings, &self.keys_to_clear, running, cx)
        });
        if self.gemini_mode_draft == Some(true) && !available[3] {
            self.settings_inputs.studio_key_required = true;
            self.settings_inputs
                .google_ai_studio_key
                .focus_handle(cx)
                .focus(window, cx);
            cx.notify();
            return;
        }
        let mut provider_changes = serde_json::Map::new();
        for source in MODEL_SOURCES {
            let mut patch = inputs.provider_patch(source, &self.settings, &self.keys_to_clear, cx);
            let oauth = source == "openaiOAuth";
            if !sources.contains(&source) {
                patch.remove(if oauth {
                    "oauthThinkingLevel"
                } else {
                    "thinkingLevel"
                });
            }
            if !patch.is_empty() {
                let entry = provider_changes
                    .entry(if oauth { "openai" } else { source })
                    .or_insert_with(|| json!({}));
                entry.as_object_mut().unwrap().extend(patch);
            }
        }
        let mut payload = serde_json::Value::Object(provider_changes);
        if let Err(error) = inputs.connections.apply(&mut payload, cx) {
            self.set_banner(error, true, cx);
            return;
        }
        if let Some(use_oauth) = self.openai_oauth_mode_draft {
            if payload.get("openai").is_none() {
                payload["openai"] = json!({});
            }
            payload["openai"]["authMode"] = json!(if use_oauth {
                "chatgpt_oauth"
            } else {
                "api_key"
            });
        }
        if let Some(use_studio) = self.gemini_mode_draft.or_else(|| {
            (sources[3] == "googleAiStudio"
                && !self.settings.use_google_ai_studio
                && payload.get("googleAiStudio").is_some())
            .then_some(true)
        }) {
            payload["useGoogleAiStudio"] = json!(use_studio);
        }
        let third_party_will_be_available = |c: &ResponsesConnection| {
            let draft = inputs.connections.draft(&c.id);
            let removed = draft.is_some_and(|d| d.remove);
            let cleared = draft.is_some_and(|d| d.clear);
            let new_key = draft.is_some_and(|d| d.has_new_key(cx));
            !removed && !cleared && (c.has_api_key || new_key)
        };
        let wanted = self
            .default_model_draft
            .as_deref()
            .unwrap_or(&self.default_model);
        let first_available_fallback = || {
            providers
                .into_iter()
                .zip(available)
                .find_map(|(provider, configured)| configured.then(|| provider.to_owned()))
                .or_else(|| {
                    self.settings
                        .third_party_responses
                        .iter()
                        .find(|c| third_party_will_be_available(c))
                        .map(|c| c.id.clone())
                })
        };
        let builtin_lost = providers
            .iter()
            .position(|provider| *provider == wanted)
            .is_some_and(|index| !available[index]);
        let third_party_lost = self
            .settings
            .third_party_responses
            .iter()
            .find(|c| c.id == wanted)
            .is_some_and(|c| !third_party_will_be_available(c));
        let fallback = (builtin_lost || third_party_lost).then(first_available_fallback).flatten();
        if let Some(default) = fallback {
            payload["defaultModel"] = json!(default);
        } else if let Some(default) = &self.default_model_draft {
            if !self
                .settings
                .third_party_responses
                .iter()
                .any(|c| &c.id == default && third_party_will_be_available(c))
                && !providers
                    .into_iter()
                    .zip(available)
                    .any(|(provider, configured)| provider == default && configured)
            {
                self.set_banner("请先配置默认模型凭据", true, cx);
                return;
            }
            payload["defaultModel"] = json!(default);
        }
        let provider_changes = payload
            .as_object()
            .is_some_and(|fields| fields.keys().any(|key| key != "defaultModel"));
        if has_model_changes && context_dirty {
            let Some((minutes, min_tokens)) = self.validated_idle_parameters(window, cx) else {
                return;
            };
            payload["context"] = json!({
                "idleCompactionEnabled": self.settings.context.idle_compaction_enabled,
                "idleCompactionMinutes": minutes,
                "idleCompactionMinTokens": min_tokens,
            });
        }
        if payload.as_object().is_some_and(|fields| fields.is_empty()) {
            self.set_banner("当前没有未保存的模型配置修改", false, cx);
            return;
        }
        if provider_changes {
            self.confirm_remote_settings(payload, window, cx);
        } else {
            self.apply_settings_update(payload, window, cx);
        }
    }

    fn confirm_remote_settings(
        &mut self,
        payload: serde_json::Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.api.remote.is_some() {
            let title = "保存至远端实例？";
            let description = "配置会影响所有客户端；清空的密钥不能恢复。更改监听或 Relay 可能断开当前连接，请确保可在目标本机恢复配对。引擎不会自动重启。";
            let ok_text = "确认保存";
            let cancel_text = "取消";
            let entity = cx.entity().downgrade();
            window.open_alert_dialog(cx, move |alert, _, _| {
                let entity = entity.clone();
                let payload = payload.clone();
                alert
                    .title(title)
                    .description(description)
                    .confirm()
                    .ok_text(ok_text)
                    .cancel_text(cancel_text)
                    .on_ok(move |_, window, cx| {
                        let _ = entity.update(cx, |this, cx| {
                            this.apply_settings_update(payload.clone(), window, cx)
                        });
                        true
                    })
            });
        } else {
            self.apply_settings_update(payload, window, cx);
        }
    }

    fn validated_idle_parameters(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(i32, i32)> {
        let inputs = &self.settings_inputs;
        let minutes = inputs.idle_compaction_minutes.read(cx).value();
        let tokens = inputs.idle_compaction_min_tokens.read(cx).value();
        let values = parse_idle_compaction_parameters(&minutes, &tokens);
        inputs.idle_validation.set(values.is_err());
        if values.is_err() {
            let field = if parse_idle_minutes(&minutes).is_err() {
                &inputs.idle_compaction_minutes
            } else {
                &inputs.idle_compaction_min_tokens
            };
            field.focus_handle(cx).focus(window, cx);
            cx.notify();
        }
        values.ok()
    }

    fn save_idle_compaction_settings(
        &mut self,
        enabled_override: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if enabled_override == Some(false) {
            let payload = json!({
                "context": {
                    "idleCompactionEnabled": false,
                }
            });
            self.apply_settings_update(payload, window, cx);
            return;
        }
        let Some((minutes, min_tokens)) = self.validated_idle_parameters(window, cx) else {
            return;
        };
        let enabled = enabled_override.unwrap_or(self.settings.context.idle_compaction_enabled);
        let payload = json!({
            "context": {
                "idleCompactionEnabled": enabled,
                "idleCompactionMinutes": minutes,
                "idleCompactionMinTokens": min_tokens,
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

    fn save_remote_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let addr = self
            .settings_inputs
            .remote_addr
            .read(cx)
            .value()
            .trim()
            .to_string();
        let public_base_url = self
            .settings_inputs
            .remote_public_url
            .read(cx)
            .value()
            .trim()
            .to_string();
        let origins: Vec<String> = self
            .settings_inputs
            .remote_allowed_origins
            .read(cx)
            .value()
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        let relay_url = self
            .settings_inputs
            .remote_relay_url
            .read(cx)
            .value()
            .trim()
            .to_string();
        let access_token = self
            .settings_inputs
            .remote_relay_access_token
            .read(cx)
            .value();
        let payload = build_remote_access_payload(
            self.remote_enabled_draft,
            (self.remote_terminal_draft != self.settings.remote_access.allow_remote_terminal)
                .then_some(self.remote_terminal_draft),
            &addr,
            &public_base_url,
            &origins,
            self.remote_tunnel_enabled_draft,
            &relay_url,
            &access_token,
            self.remote_clear_access_token,
        );
        self.clear_remote_sensitive();
        self.confirm_remote_settings(payload, window, cx);
    }

    fn handle_relay_v2_action(
        &mut self,
        action: RelayV2Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            RelayV2Action::RefreshDevices => self.refresh_settings_and_feishu(window, cx),
            RelayV2Action::RequestRevokeDevice { id, label } => {
                if window.has_active_dialog(cx) {
                    return;
                }
                let entity = cx.entity().downgrade();
                window.open_alert_dialog(cx, move |alert, _, _| {
                    let entity = entity.clone();
                    let id = id.clone();
                    alert
                        .title("撤销此设备的公网中继授权？")
                        .description(format!(
                            "{label}\n撤销后，此设备的中继连接将立即断开，需重新配对才能再次连接。其他设备不受影响。"
                        ))
                        .confirm()
                        .ok_text("确认撤销")
                        .ok_variant(ButtonVariant::Danger)
                        .cancel_text("取消")
                        .on_ok(move |_, window, cx| {
                            let _ = entity.update(cx, |this, cx| {
                                this.revoke_relay_device(id.clone(), window, cx);
                            });
                            true
                        })
                });
            }
            RelayV2Action::ToggleClearAccessToken(clear) => {
                self.remote_clear_access_token = clear;
                self.settings_inputs.remote_relay_access_token.update(cx, |s, cx| {
                    s.set_value("", window, cx);
                });
                cx.notify();
            }
        }
    }

    fn revoke_relay_device(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let task = self.rt.spawn(async move { api.revoke_device(&id).await });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if matches!(result, Ok(Ok(()))) {
                    this.set_banner("已撤销中继设备", false, cx);
                } else {
                    this.set_banner("撤销失败，请刷新后重试", true, cx);
                }
                this.refresh_settings_and_feishu(window, cx);
            });
        })
        .detach();
    }

    fn confirm_rotate_remote_token(&mut self, cx: &mut Context<Self>) {
        let target = self.api.label();
        let handle = self.window_handle;
        let entity = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                if window.has_active_dialog(cx) {
                    return;
                }
                window.open_alert_dialog(cx, move |alert, _, _| {
                    let entity = entity.clone();
                    alert
                        .title(format!("重置「{target}」共享配对 Token？"))
                        .description("重置将撤销所有中继设备和原有局域网访问凭据，需重新配对。设备公钥保持不变。")
                        .confirm()
                        .ok_text("重置 Token")
                        .ok_variant(ButtonVariant::Danger)
                        .cancel_text("取消")
                        .on_ok(move |_, window, cx| {
                            let _ = entity.update(cx, |this, cx| {
                                this.fetch_remote_pairing(true, window, cx);
                            });
                            true
                        })
                });
            });
        });
    }

    fn toggle_remote_relay_pairing(
        &mut self,
        show: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remote_relay_pairing_open = show;
        if show {
            self.fetch_remote_pairing(false, window, cx);
        } else {
            self.maybe_clear_remote_pairing();
            cx.notify();
        }
    }

    fn toggle_remote_lan_pairing(
        &mut self,
        show: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remote_lan_pairing_open = show;
        if show {
            if self.remote_revealed.is_none() {
                self.fetch_remote_pairing(false, window, cx);
            } else {
                cx.notify();
            }
        } else {
            self.maybe_clear_remote_pairing();
            cx.notify();
        }
    }

    fn toggle_remote_token_reveal(
        &mut self,
        show: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remote_token_open = show;
        if show {
            if self.remote_revealed.is_none() {
                self.fetch_remote_pairing(false, window, cx);
            } else {
                cx.notify();
            }
        } else {
            self.maybe_clear_remote_pairing();
            cx.notify();
        }
    }

    fn fetch_remote_pairing(&mut self, rotate: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.remote_pairing_seq = self.remote_pairing_seq.wrapping_add(1);
        let request_seq = self.remote_pairing_seq;
        let request_generation = self.remote_sensitive_generation;
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = rt
                .spawn(async move {
                    if rotate {
                        api.rotate_remote_token().await
                    } else {
                        api.reveal_remote_token().await
                    }
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let on_remote_page = this.active_page == ActivePage::Settings
                    && this.settings_tab == SettingsTab::RemoteAccess;
                if !accept_remote_sensitive_response(
                    this.remote_sensitive_generation,
                    request_generation,
                    request_seq,
                    this.remote_pairing_seq,
                    on_remote_page,
                ) {
                    return;
                }
                match res {
                    Ok(Ok(info)) => {
                        let ((_, relay_uri), (_, lan_uri)) =
                            resolve_remote_pairing_targets(&info, &this.settings);
                        let relay_qr = if relay_uri.is_empty() {
                            None
                        } else {
                            encode_qr(&relay_uri).map(|m| m.to_gpui_image(5))
                        };
                        let lan_qr = if lan_uri.is_empty() {
                            None
                        } else {
                            encode_qr(&lan_uri).map(|m| m.to_gpui_image(5))
                        };
                        this.settings.remote_access.has_token = true;
                        this.settings.remote_access.token_masked =
                            mask_remote_secret(&info.token);
                        this.remote_revealed = Some(info);
                        this.remote_relay_qr_image = relay_qr;
                        this.remote_lan_qr_image = lan_qr;
                        this.refresh_settings_and_feishu(window, cx);
                        if rotate {
                            this.set_banner(
                                "已重置配对 Token，旧设备将立即失效",
                                false,
                                cx,
                            );
                        } else {
                            cx.notify();
                        }
                    }
                    Ok(Err(err)) => {
                        if this.remote_revealed.is_none() {
                            this.remote_relay_pairing_open = false;
                            this.remote_lan_pairing_open = false;
                            this.remote_token_open = false;
                        }
                        this.set_banner(format!("获取远程凭据失败：{err}"), true, cx);
                    }
                    Err(err) => {
                        if this.remote_revealed.is_none() {
                            this.remote_relay_pairing_open = false;
                            this.remote_lan_pairing_open = false;
                            this.remote_token_open = false;
                        }
                        this.set_banner(format!("获取远程凭据失败：{err}"), true, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn apply_weixin_login_state(&mut self, state: WeixinLoginState, cx: &mut Context<Self>) {
        if !state.qrcode_url.is_empty() && state.qrcode_url != self.weixin_qr_url {
            self.weixin_qr_url = state.qrcode_url.clone();
            self.weixin_qr_image = encode_qr(&state.qrcode_url).map(|m| m.to_gpui_image(5));
        }
        let terminal = matches!(
            state.status.as_str(),
            "confirmed" | "already_connected" | "expired" | "error"
        );
        if terminal {
            self.weixin_poll_task = None;
        }
        let confirmed = matches!(state.status.as_str(), "confirmed" | "already_connected");
        self.weixin_login = Some(state);
        if confirmed {
            self.weixin_qr_image = None;
            self.weixin_qr_url.clear();
            let api = self.api.clone();
            let rt = self.rt.clone();
            cx.spawn(async move |this, cx| {
                if let Ok(Ok(st)) = rt.spawn(async move { api.get_weixin_status().await }).await {
                    let _ = this.update(cx, |this, cx| {
                        this.weixin_status = st;
                        this.set_banner("个人微信连接成功！", false, cx);
                        cx.notify();
                    });
                }
            })
            .detach();
        }
    }

    fn start_weixin_login_poll(&mut self, session_id: String, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        self.weixin_poll_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let res = rt
                    .spawn({
                        let api = api.clone();
                        let session_id = session_id.clone();
                        async move {
                            tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
                            api.get_weixin_login_status(&session_id).await
                        }
                    })
                    .await;
                let keep_going = match res {
                    Ok(Ok(st)) => {
                        let cont = matches!(
                            st.status.as_str(),
                            "wait" | "scaned" | "need_verifycode"
                        );
                        let _ = this.update(cx, |this, cx| {
                            if st.status != "none" {
                                this.apply_weixin_login_state(st, cx);
                                cx.notify();
                            }
                        });
                        cont
                    }
                    _ => false,
                };
                if !keep_going {
                    break;
                }
            }
        }));
    }

    fn start_weixin_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        self.settings_inputs
            .weixin_verify_code
            .update(cx, |s, cx| s.set_value("", window, cx));
        cx.spawn_in(window, async move |this, cx| {
            let res = rt.spawn(async move { api.start_weixin_login().await }).await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(Ok(st)) => {
                    let sid = st.session_id.clone();
                    this.apply_weixin_login_state(st, cx);
                    if !sid.is_empty() {
                        this.start_weixin_login_poll(sid, cx);
                    }
                    cx.notify();
                }
                Ok(Err(err)) => {
                    this.set_banner(format!("获取微信登录二维码失败：{err}"), true, cx);
                }
                Err(err) => {
                    this.set_banner(format!("获取微信登录二维码失败：{err}"), true, cx);
                }
            });
        })
        .detach();
    }

    fn submit_weixin_verify_code(
        &mut self,
        code: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let trimmed = code.trim().to_string();
        if trimmed.is_empty() {
            self.set_banner("请输入手机微信上显示的数字验证码", true, cx);
            return;
        }
        let session_id = self
            .weixin_login
            .as_ref()
            .map(|s| s.session_id.clone())
            .unwrap_or_default();
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = rt
                .spawn(async move { api.submit_weixin_verify_code(&session_id, &trimmed).await })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match res {
                Ok(Ok(st)) => {
                    this.settings_inputs
                        .weixin_verify_code
                        .update(cx, |s, cx| s.set_value("", window, cx));
                    this.apply_weixin_login_state(st, cx);
                    cx.notify();
                }
                Ok(Err(err)) => {
                    this.set_banner(format!("提交验证码失败：{err}"), true, cx);
                }
                Err(err) => {
                    this.set_banner(format!("提交验证码失败：{err}"), true, cx);
                }
            });
        })
        .detach();
    }

    fn reconnect_weixin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = rt.spawn(async move { api.reconnect_weixin().await }).await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(Ok(st)) => {
                    this.weixin_status = st;
                    this.set_banner("已触发微信重连", false, cx);
                    cx.notify();
                }
                Ok(Err(err)) => {
                    this.set_banner(format!("触发微信重连失败：{err}"), true, cx);
                }
                Err(err) => {
                    this.set_banner(format!("触发微信重连失败：{err}"), true, cx);
                }
            });
        })
        .detach();
    }

    fn logout_weixin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = rt.spawn(async move { api.logout_weixin().await }).await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(Ok(st)) => {
                    this.weixin_poll_task = None;
                    this.weixin_login = None;
                    this.weixin_qr_image = None;
                    this.weixin_qr_url.clear();
                    this.weixin_status = st;
                    this.set_banner("已退出个人微信连接", false, cx);
                    cx.notify();
                }
                Ok(Err(err)) => {
                    this.set_banner(format!("退出微信连接失败：{err}"), true, cx);
                }
                Err(err) => {
                    this.set_banner(format!("退出微信连接失败：{err}"), true, cx);
                }
            });
        })
        .detach();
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
        let default_changed = payload.get("defaultModel").is_some();
        let openai = payload.get("openai");
        let openai_patch = openai.and_then(serde_json::Value::as_object);
        let openai_mode_changed = openai.is_some_and(|patch| patch.get("authMode").is_some());
        let gemini_mode_changed = payload.get("useGoogleAiStudio").is_some();
        let saved_sources: Vec<_> = [
            ("deepseek", payload.get("deepseek").is_some()),
            (
                "openai",
                openai_patch.is_some_and(|fields| {
                    fields
                        .keys()
                        .any(|key| key != "authMode" && !key.starts_with("oauth"))
                }),
            ),
            (
                "openaiOAuth",
                openai_patch
                    .is_some_and(|fields| fields.keys().any(|key| key.starts_with("oauth"))),
            ),
            ("grok", payload.get("grok").is_some()),
            ("opencode-go", payload.get("opencode-go").is_some()),
            ("gemini", payload.get("gemini").is_some()),
            ("googleAiStudio", payload.get("googleAiStudio").is_some()),
        ]
        .into_iter()
        .filter_map(|(source, saved)| saved.then_some(source))
        .collect();
        let saved_connections = payload.get("thirdPartyResponses").is_some();
        let saved_search = payload.get("webSearch").is_some();
        let saved_subagent_models = payload.get("subagentModels").is_some();
        let saved_models = saved_connections
            || saved_search
            || saved_subagent_models
            || !saved_sources.is_empty()
            || openai_mode_changed
            || gemini_mode_changed;
        let default_only =
            default_changed && payload.as_object().is_some_and(|fields| fields.len() == 1);
        let fallback_default = default_changed
            && saved_models
            && self.default_model_draft.as_deref() != payload["defaultModel"].as_str();
        let saved_context = payload.get("context").is_some();
        let saved_idle_compaction = payload
            .get("context")
            .and_then(serde_json::Value::as_object)
            .is_some_and(|fields| {
                fields.contains_key("idleCompactionEnabled")
                    || fields.contains_key("idleCompactionMinutes")
                    || fields.contains_key("idleCompactionMinTokens")
            });
        let saved_memory_enabled = payload
            .get("memory")
            .and_then(|memory| memory.get("enabled"))
            .is_some();
        let saved_feishu = payload.get("feishu").is_some();
        let saved_remote = payload.get("remoteAccess").is_some();
        let memory_only = saved_memory_enabled
            && !saved_models
            && !saved_context
            && !saved_feishu
            && !saved_remote;
        self.settings_saving = true;
        self.settings_saving_inline = default_only;
        if !memory_only && !default_only {
            self.focus_handle.focus(window, cx);
        }
        self.set_banner("正在保存设置…", false, cx);
        let api = self.api.clone();
        let sidecar = self.sidecar.clone();
        let revision = self.settings.revision.clone();
        // Dispatch immediately on tokio so settings updates do not queue behind ForegroundExecutor.
        let task = self.rt.spawn(async move {
            if api.remote.is_none() {
                let sidecar_check = sidecar.clone();
                if let Some(new_ep) =
                    tokio::task::spawn_blocking(move || sidecar_check.ensure_running()).await??
                {
                    api.update_endpoint(new_ep);
                } else {
                    api.update_endpoint(sidecar.endpoint());
                }
            }
            let (updated, restart) = api.update_settings(payload, &revision).await?;
            if restart && api.remote.is_none() && api.endpoint().managed {
                let new_ep = tokio::task::spawn_blocking(move || sidecar.restart()).await??;
                api.update_endpoint(new_ep);
            }
            Ok::<_, anyhow::Error>((updated, restart))
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            match res {
                Ok(Ok((updated, restarted))) => {
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.settings_saving = false;
                        this.settings_saving_inline = false;
                        if default_changed {
                            this.default_model_draft = None;
                        }
                        if gemini_mode_changed {
                            this.gemini_mode_draft = None;
                            this.settings_inputs.studio_key_required = false;
                        }
                        if openai_mode_changed {
                            this.openai_oauth_mode_draft = None;
                        }
                        if saved_sources.contains(&"opencode-go") {
                            this.settings_inputs.opencode_usage = OpenCodeUsage::default();
                        }
                        if saved_search {
                            this.settings_inputs.connections.search = None;
                        }
                        if saved_subagent_models {
                            this.settings_inputs.connections.subagent_models = None;
                        }
                        if saved_connections {
                            this.reset_connections();
                        }
                        if saved_models {
                            for source in &saved_sources {
                                this.keys_to_clear.remove(*source);
                                this.settings_inputs.pickers.remove(*source);
                                this.chat_models.invalidate(source);
                            }
                            this.settings_inputs.hydrate_model_sources(
                                &updated,
                                &saved_sources,
                                window,
                                cx,
                            );
                        }
                        if saved_context {
                            this.settings_inputs.hydrate_context(&updated, window, cx);
                        }
                        if saved_feishu {
                            this.settings_inputs.hydrate_feishu(&updated, window, cx);
                            this.allow_unbound_dm_draft = updated.feishu.allow_unbound_dm;
                        }
                        if saved_remote {
                            this.settings_inputs.hydrate_remote(&updated, window, cx);
                            this.remote_enabled_draft = updated.remote_access.enabled;
                            this.remote_terminal_draft =
                                updated.remote_access.allow_remote_terminal;
                            this.remote_tunnel_enabled_draft = updated.remote_access.tunnel.enabled;
                            this.clear_remote_sensitive();
                            this.remote_clear_access_token = false;
                        }
                        if default_changed && !restarted {
                            this.apply_synced_default_model(&updated.default_model);
                        }
                        this.settings = updated;
                        if !this.settings.memory.enabled {
                            if !this.memories.is_empty() {
                                this.memories.clear();
                                this.memories_version = this.memories_version.wrapping_add(1);
                            }
                            this.memory_search_task = None;
                            this.memory_workspace.clear_remote_search();
                            this.memory_workspace
                                .reset(&this.settings_inputs, window, cx);
                        }
                        if memory_only && !restarted {
                            if this.settings.memory.enabled {
                                this.load_memories(Intent::Reload, false, cx);
                            }
                        } else if !default_only || restarted {
                            this.load_models(Intent::Reload, None, cx);
                            this.refresh_opencode_usage(UsageRefresh::Automatic, cx);
                            this.refresh_settings_and_feishu(window, cx);
                            if saved_memory_enabled || restarted {
                                this.load_management_tabs(Intent::Reload, cx);
                            }
                        }
                        if restarted && !this.api.endpoint().managed {
                            this.pending_restart(cx);
                            return;
                        }
                        this.set_banner(
                            if fallback_default {
                                "配置已保存，已切换到可用的默认模型"
                            } else if default_only {
                                "默认模型已切换"
                            } else if restarted {
                                "配置已保存，本地引擎已重启并生效"
                            } else if saved_memory_enabled && !saved_models && !saved_context {
                                if this.settings.memory.enabled {
                                    "长期记忆已启用"
                                } else {
                                    "长期记忆已关闭"
                                }
                            } else if saved_idle_compaction && !saved_models {
                                if this.settings.context.idle_compaction_enabled {
                                    "闲时自动压缩已启用并实时生效"
                                } else {
                                    "闲时自动压缩已关闭"
                                }
                            } else {
                                "配置已保存"
                            },
                            false,
                            cx,
                        );
                    });
                }
                Ok(Err(err)) => {
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.settings_saving = false;
                        this.settings_saving_inline = false;
                        if saved_remote {
                            this.clear_remote_sensitive();
                            this.settings_inputs.remote_relay_access_token.update(cx, |s, cx| {
                                s.set_value("", window, cx);
                            });
                        }
                        this.set_banner(format!("保存配置失败：{err}"), true, cx);
                    });
                }
                Err(err) => {
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.settings_saving = false;
                        this.settings_saving_inline = false;
                        if saved_remote {
                            this.clear_remote_sensitive();
                            this.settings_inputs.remote_relay_access_token.update(cx, |s, cx| {
                                s.set_value("", window, cx);
                            });
                        }
                        this.set_banner(format!("保存未完成：{err}"), true, cx);
                    });
                }
            }
        })
        .detach();
    }

    fn apply_appearance(&self, window: &mut Window, cx: &mut Context<Self>) {
        crate::ui::theme::apply(
            if self.is_dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            },
            self.ui_scale_pct,
            self.ui_font_preset,
            self.ui_text_smoothing,
            window,
            cx,
        );
    }

    fn set_theme(&mut self, dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.is_dark = dark;
        self.apply_appearance(window, cx);
        Self::sync_terminal_appearance(cx);
        cx.notify();
    }

    fn set_ui_scale(&mut self, ui_scale_pct: u16, window: &mut Window, cx: &mut Context<Self>) {
        self.ui_scale_pct = normalize_ui_scale_pct(ui_scale_pct);
        self.apply_appearance(window, cx);
        cx.notify();
    }

    fn set_ui_text_smoothing(
        &mut self,
        smoothing: UiTextSmoothing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ui_text_smoothing = smoothing;
        self.apply_appearance(window, cx);
        cx.notify();
    }

    fn set_conversation_steps_mode(
        &mut self,
        mode: ConversationStepsMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.conversation_steps_mode == mode {
            return;
        }
        self.conversation_steps_mode = mode;
        self.activity_overrides.clear();
        self.expanded_tools.retain(|key| !key.starts_with("todos:"));
        self.timeline_plan_cache.invalidate_activity_rows();
        self.save_window_preferences(window, false, cx);
        cx.notify();
    }

    fn open_in_finder(&self, path: String) {
        if self.api.remote.is_some() {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("open").arg(path).spawn();
        }
        #[cfg(target_os = "windows")]
        {
            let normalized = path.replace('/', "\\");
            let _ = std::process::Command::new("explorer.exe")
                .arg(normalized)
                .spawn();
        }
        #[cfg(target_os = "linux")]
        {
            let _ = std::process::Command::new("xdg-open").arg(path).spawn();
        }
    }

    fn open_in_terminal(&self, path: String) {
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("open")
                .args(["-a", "Terminal", &path])
                .spawn();
        }
        #[cfg(target_os = "windows")]
        {
            let normalized = path.replace('/', "\\");
            if std::process::Command::new("wt.exe")
                .args(["-d", &normalized])
                .spawn()
                .is_ok()
            {
                return;
            }
            let _ = std::process::Command::new("cmd.exe")
                .args(["/c", "start", "", "/D", &normalized, "pwsh.exe"])
                .spawn()
                .or_else(|_| {
                    std::process::Command::new("cmd.exe")
                        .args(["/c", "start", "", "/D", &normalized, "powershell.exe"])
                        .spawn()
                });
        }
    }

    fn confirm_delete(
        &mut self,
        target: DeleteTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let DeleteTarget::Session(ref id) = target
            && self.shared.deleting.contains(id)
        {
            return;
        }
        let project_name_for_dialog = match &target {
            DeleteTarget::Project(id) => self
                .projects
                .iter()
                .find(|p| p.id == *id)
                .map(|p| p.name.clone()),
            _ => None,
        };
        let title = match &target {
            DeleteTarget::Project(_) => match &project_name_for_dialog {
                Some(name) if !name.is_empty() => format!("删除项目「{name}」？"),
                _ => "删除此项目？".to_string(),
            },
            _ => "确认删除？".to_string(),
        };
        let description = match &target {
            DeleteTarget::Session(_) => "任务和执行记录将被删除，已保存的 Artifact 文件仍保留。",
            DeleteTarget::Project(_) => {
                "此项目将从项目列表中移除，本地代码文件不受影响；已有历史对话会保留目录快照。"
            }
            DeleteTarget::Schedule(_) => "任务将停止调度，已有对话结果会保留。",
            DeleteTarget::Memory { .. } => "此记忆文件将被删除，无法恢复。",
        };
        // Trigger a re-render and defer dialog creation until after the invoking
        // DropdownMenu/ContextMenu has finished dismissing in the current event pass.
        cx.notify();
        let entity = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            if window.has_active_dialog(cx) {
                return;
            }
            window.open_alert_dialog(cx, move |alert, _, _| {
                let target = target.clone();
                let entity = entity.clone();
                let project_name_done = project_name_for_dialog.clone();
                alert
                    .title(title.clone())
                    .description(description)
                    .confirm()
                    .ok_text("删除")
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text("取消")
                    .on_ok(move |_, window, cx| {
                        let target = target.clone();
                        let project_name_done = project_name_done.clone();
                        let _ = entity.update(cx, |this, cx| {
                            if matches!(target, DeleteTarget::Memory { .. }) {
                                if this.memory_workspace.saving {
                                    return;
                                }
                                this.memory_workspace.saving = true;
                                cx.notify();
                            }
                            if let DeleteTarget::Session(ref id) = target {
                                if !this.api.shared_runs() && this.shared.snapshots.0.get(id).is_some_and(|s| !s.queue.is_empty()) {
                                    this.set_banner("请先移除或核对共享队列中的消息再删除", true, cx);
                                    return;
                                }
                                if !this.shared.deleting.insert(id.clone()) { return; }
                            }
                            let api = this.api.clone();
                            let rt = this.rt.clone();
                            let request = target.clone();
                            let task = rt.spawn(async move {
                                match request {
                                    DeleteTarget::Session(id) => {
                                        api.delete_session(&id).await.map(|_| ())
                                    }
                                    DeleteTarget::Project(id) => {
                                        api.delete_project(&id).await
                                    }
                                    DeleteTarget::Schedule(id) => {
                                        api.delete_schedule(id).await
                                    }
                                    DeleteTarget::Memory { path, revision } => {
                                        api.delete_memory_file(&path, &revision).await
                                    }
                                }
                            });
                            cx.spawn_in(window, async move |this, cx| {
                                let result = task.await;
                                let _ = this.update_in(cx, |this, window, cx| {
                                    if let DeleteTarget::Session(ref id) = target {
                                        this.shared.deleting.remove(id);
                                    }
                                    if matches!(target, DeleteTarget::Memory { .. }) {
                                        this.memory_workspace.saving = false;
                                    }
                                    match result {
                                        Ok(Ok(())) => {
                                            let mut banner = "已删除".to_string();
                                            let is_memory_delete =
                                                matches!(target, DeleteTarget::Memory { .. });
                                            match target {
                                                DeleteTarget::Session(id) => {
                                                    this.remove_session_locally(&id, cx);
                                                    this.banner_message = None;
                                                }
                                                DeleteTarget::Project(id) => {
                                                    this.projects.retain(|p| p.id != id);
                                                    for entry in &mut this.nav_history {
                                                        if let NavEntry::Home { project_id } = entry
                                                            && project_id == &id
                                                        {
                                                            project_id.clear();
                                                        }
                                                    }
                                                    let was_selected = this.selected_project == id;
                                                    if was_selected {
                                                        this.selected_project.clear();
                                                    }
                                                    this.collapsed_projects.remove(&id);
                                                    this.pinned_projects.remove(&id);
                                                    this.remove_task_list(&TaskListScope::Project(id.clone()));
                                                    if this.active_page == ActivePage::Projects
                                                        && this.project_edit_id == id
                                                    {
                                                        this.project_edit_id.clear();
                                                        this.project_roots.clear();
                                                        this.return_to_chat(window, cx);
                                                    }
                                                    this.load_projects(Intent::Reload, cx);
                                                    if was_selected {
                                                        if !this.current_vm.running {
                                                            this.start_new_chat(cx);
                                                        } else {
                                                            this.load_workspace(Intent::Reload, cx);
                                                        }
                                                    }
                                                    if let Some(name) = project_name_done.as_deref()
                                                        && !name.is_empty()
                                                    {
                                                        banner = format!("已删除项目「{name}」");
                                                    }
                                                }
                                                DeleteTarget::Memory { path, .. } => {
                                                    let query = this
                                                        .settings_inputs
                                                        .memory_search
                                                        .read(cx)
                                                        .value();
                                                    let trimmed = query.trim();
                                                    let extra = if !trimmed.is_empty()
                                                        && this.memory_workspace.remote_search_query
                                                            == trimmed
                                                        && !this
                                                            .memory_workspace
                                                            .remote_search_paths
                                                            .is_empty()
                                                    {
                                                        Some(
                                                            &this
                                                                .memory_workspace
                                                                .remote_search_paths,
                                                        )
                                                    } else {
                                                        None
                                                    };
                                                    let next_path = pick_next_memory_after_delete(
                                                        &this.memories,
                                                        &path,
                                                        &this.memory_workspace.category_filter,
                                                        trimmed,
                                                        extra,
                                                    );
                                                    this.memories
                                                        .retain(|entry| entry.path != path);
                                                    this.memories_version =
                                                        this.memories_version.wrapping_add(1);
                                                    if this.memory_workspace.active_path()
                                                        == Some(path.as_str())
                                                    {
                                                        this.memory_workspace.reset(
                                                            &this.settings_inputs,
                                                            window,
                                                            cx,
                                                        );
                                                        if let Some(next) = next_path {
                                                            this.fetch_memory_file(next, true, cx);
                                                        }
                                                    }
                                                }
                                                _ => {}
                                            }
                                            if is_memory_delete {
                                                this.load_memories(Intent::Reload, false, cx);
                                            } else {
                                                this.load_sessions(Intent::Reload, cx);
                                                this.load_management_tabs(Intent::Reload, cx);
                                            }
                                            this.set_banner(banner, false, cx);
                                        }
                                        Ok(Err(err)) => {
                                            if matches!(target, DeleteTarget::Session(_)) {
                                                this.load_sessions(Intent::Reload, cx);
                                            }
                                            this.set_banner(format!("删除失败：{err}"), true, cx)
                                        }
                                        Err(err) => {
                                            if matches!(target, DeleteTarget::Session(_)) {
                                                this.load_sessions(Intent::Reload, cx);
                                            }
                                            this.set_banner(format!("删除未完成：{err}"), true, cx)
                                        }
                                    }
                                });
                            })
                            .detach();
                        });
                        true
                    })
            });
        });
    }

    fn refresh_projects(&mut self, cx: &mut Context<Self>) {
        self.load_projects(Intent::Read, cx);
    }

    fn load_projects(&mut self, intent: Intent, cx: &mut Context<Self>) {
        let key = self.view_key();
        let generation = key.target;
        let Some(ticket) = self.reads.projects.begin(key, intent) else { return };
        let api = self.api.clone();
        self.projects_generation = generation.0;
        if let Some(previous) = self.projects_error.take()
            && self.banner_message.as_ref() == Some(&previous)
        {
            self.banner_message = None;
        }
        let request = ticket;
        let window_id = self.window_handle.window_id();
        let start = Instant::now();
        let task = self.rt.spawn(async move { api.list_projects().await });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                let Some(_) = this.reads.projects.finish(ticket) else { return };
                let current = this.api.read_generation() == generation;
                let count = result.as_ref().ok().map(Vec::len);
                let total_ms = start.elapsed().as_millis();
                this.rt.spawn_blocking(move || {
                    tracing::info!(
                        target: "tuka::bootstrap",
                        operation = "project_list", ?window_id, generation = generation.0, request,
                        applied = current, ok = count.is_some(), ?count, total_ms,
                        "desktop_bootstrap"
                    );
                });
                if !current {
                    return;
                }
                match result {
                    Ok(projects) => {
                        let bootstrap = !this.projects_loaded && intent == Intent::Read;
                        this.projects_loaded = true;
                        let selected_removed = !this.selected_project.is_empty()
                            && !projects.iter().any(|p| p.id == this.selected_project);
                        let removed = this.projects.iter().filter(|previous| {
                            !projects.iter().any(|project| project.id == previous.id)
                        });
                        for project in removed {
                            this.collapsed_projects.remove(&project.id);
                            this.pinned_projects.remove(&project.id);
                            let scope = TaskListScope::Project(project.id.clone());
                            clear_task_list_error(&mut this.task_lists, &scope, &mut this.banner_message);
                            this.task_lists.remove(&scope);
                        }
                        this.projects = projects;
                        let valid_projects: HashSet<_> =
                            this.projects.iter().map(|p| p.id.clone()).collect();
                        for entry in &mut this.nav_history {
                            if let NavEntry::Home { project_id } = entry
                                && !project_id.is_empty()
                                && !valid_projects.contains(project_id)
                            {
                                project_id.clear();
                            }
                        }
                        if selected_removed {
                            let _ = std::mem::take(&mut this.selected_project);
                            if this.current_vm.session_id.is_empty() {
                                this.refresh_workspace(cx);
                            }
                        }
                        if let Some(pending) = this.pending_restore_project.take() {
                            if this.selected_project.is_empty()
                                && this.current_vm.session_id.is_empty()
                                && valid_projects.contains(&pending)
                            {
                                this.selected_project = pending.clone();
                                if let Some(NavEntry::Home { project_id }) =
                                    this.nav_history.get_mut(this.nav_index)
                                {
                                    *project_id = pending;
                                }
                                this.refresh_workspace(cx);
                            }
                        }
                        if this.sidebar_group_by == SidebarGroupBy::Project
                            && this.search.server_query(cx).is_empty()
                        {
                            if bootstrap {
                                // bootstrap_data already started the pinned, unread and
                                // unbound previews in parallel with the project request.
                                this.refresh_sidebar_lists(true, Intent::Read, cx);
                            } else {
                                this.load_sessions(intent, cx);
                            }
                        } else {
                            cx.notify();
                        }
                    }
                    Err(err) => {
                        // Keep the previous snapshot and pending restore until a successful GET.
                        let message = format!("加载项目失败：{err}");
                        this.projects_error = Some(message.clone());
                        this.set_banner(message, true, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn refresh_workspace(&mut self, cx: &mut Context<Self>) {
        self.load_workspace(Intent::Read, cx);
    }

    fn load_workspace(&mut self, intent: Intent, cx: &mut Context<Self>) {
        let key = self.view_key();
        let generation = key.target;
        self.load_git_status(intent, cx);
        let Some(ticket) = self.reads.workspace.begin(key, intent) else { return };
        let api = self.api.clone();
        let project = self.selected_project.clone();
        let session = self.current_vm.session_id.clone();
        self.terminal.route = None;
        self.terminal.detach(cx);
        self.context_request += 1;
        let request = self.context_request;
        let source = self.terminal_source();
        self.workspace_loading = true;
        cx.notify();
        let task = self
            .rt
            .spawn(async move { api.workspace_context(&project, &session).await });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                let Some(_) = this.reads.workspace.finish(ticket) else { return };
                if this.context_request != request {
                    return;
                }
                this.workspace_loading = false;
                if this.terminal_source() != source || this.api.read_generation() != generation {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(Ok(context)) => {
                        this.workspace.context = context;
                        this.resolve_terminal_roots(cx);
                        cx.notify();
                    }
                    Ok(Err(err)) => this.set_banner(format!("加载工作区失败：{err}"), true, cx),
                    Err(err) => this.set_banner(format!("加载工作区失败：{err}"), true, cx),
                }
            });
        })
        .detach();
    }

    fn refresh_git_status(&mut self, cx: &mut Context<Self>) {
        self.load_git_status(Intent::Read, cx);
    }

    fn load_git_status(&mut self, intent: Intent, cx: &mut Context<Self>) {
        let key = self.view_key();
        let generation = key.target;
        let Some(ticket) = self.reads.git.begin(key, intent) else { return };
        let api = self.api.clone();
        let project = self.selected_project.clone();
        let session = self.current_vm.session_id.clone();
        let request = self.workspace.begin_git(&project, &session, generation);
        self.git_loading = true;
        cx.notify();
        let task = self
            .rt
            .spawn(async move { api.workspace_git_status(&project, &session).await });
        cx.spawn(async move |this, cx| {
            let status = task.await.ok().and_then(Result::ok);
            let loaded = status.is_some();
            let _ = this.update(cx, |this, cx| {
                let Some(dirty) = this.reads.git.finish(ticket) else { return };
                if this.api.read_generation() != generation
                    || !this.workspace.finish_git(request, status)
                {
                    return;
                }
                this.git_loading = false;
                if loaded
                    && let Some(right_workbench::WorkbenchTabKind::GitDiff { repo_root, path, .. }) =
                        this.right_wb.active_tab().map(|t| t.kind.clone())
                {
                    this.fetch_git_diff_for_tab(repo_root, path, cx);
                }
                if dirty {
                    if this.window_visible {
                        this.refresh_git_status(cx);
                    } else {
                        this.hidden_refresh_git = true;
                    }
                }
                this.notify_if_visible(cx);
            });
        })
        .detach();
    }

    fn load_file_diff(&mut self, file_path: String, cx: &mut Context<Self>) {
        let cleaned = file_path.trim().to_string();
        if cleaned.is_empty() {
            return;
        }
        let cleaned_norm = cleaned.replace('\\', "/");
        let strip_root = |root: &str| -> Option<String> {
            let root_norm = root.replace('\\', "/").trim_end_matches('/').to_string();
            if root_norm.is_empty() {
                return None;
            }
            let prefix = format!("{root_norm}/");
            #[cfg(target_os = "windows")]
            if cleaned_norm
                .to_ascii_lowercase()
                .starts_with(&prefix.to_ascii_lowercase())
            {
                return Some(cleaned_norm[prefix.len()..].to_string());
            }
            #[cfg(not(target_os = "windows"))]
            if let Some(rest) = cleaned_norm.strip_prefix(&prefix) {
                return Some(rest.to_string());
            }
            None
        };

        let mut matched_repo = String::new();
        let mut matched_len = 0usize;
        let mut rel = cleaned_norm.clone();
        for repo in &self.workspace.git.repos {
            if let Some(stripped) = strip_root(&repo.root) {
                let root_len = repo.root.trim_end_matches(['/', '\\']).len();
                if root_len >= matched_len {
                    matched_repo = repo.root.clone();
                    matched_len = root_len;
                    rel = stripped;
                }
            }
        }
        if matched_repo.is_empty() {
            if let Some(stripped) = strip_root(&self.workspace.git.root) {
                matched_repo = self.workspace.git.root.clone();
                rel = stripped;
            } else {
                // Match against repo file lists by relative path if a multi-repo workspace has the file.
                for repo in &self.workspace.git.repos {
                    if repo.files.iter().any(|f| f.path == rel) {
                        matched_repo = repo.root.clone();
                        break;
                    }
                }
            }
        }
        self.open_git_diff_tab(matched_repo, rel, true, cx);
    }

    fn edit_project(&mut self, project: Option<Project>, _: &mut Window, cx: &mut Context<Self>) {
        let target = project.clone();
        if self.confirm_discard(
            move |this, _, cx| this.show_project_editor(target.clone(), cx),
            cx,
        ) {
            return;
        }
        self.show_project_editor(project, cx);
    }

    fn show_project_editor(&mut self, project: Option<Project>, cx: &mut Context<Self>) {
        if self.project_saving {
            return;
        }
        let (id, name, roots) = project.map(|p| (p.id, p.name, p.roots)).unwrap_or_default();
        self.record_nav(NavEntry::Projects(id.clone()));
        self.project_edit_id = id;
        self.project_roots = roots;
        self.pending_project_name = Some(name);
        self.mcp_panel.clear();
        self.active_page = ActivePage::Projects;
        cx.notify();
    }

    fn pick_project_folders(&mut self, cx: &mut Context<Self>) {
        if self.api.remote.is_some() {
            return self.pick_remote(directory_picker::Purpose::Edit, cx);
        }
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

    /// Antigravity-style one-step workspace addition: immediately open the native
    /// folder picker, derive a readable name from the chosen folder automatically,
    /// deduplicate against existing projects, and switch straight into the workspace.
    fn quick_add_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm_discard(|this, window, cx| this.quick_add_project(window, cx), cx) {
            return;
        }
        if self.project_saving {
            return;
        }
        if self.api.remote.is_some() {
            return self.pick_remote(directory_picker::Purpose::New, cx);
        }
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn_in(window, async move |this, cx| {
            let selected = rt
                .spawn_blocking(|| {
                    rfd::FileDialog::new()
                        .set_title("打开本地文件夹作为项目（可多选）")
                        .pick_folders()
                })
                .await
                .ok()
                .flatten();
            let Some(paths) = selected else {
                return;
            };
            let mut roots = Vec::new();
            for path in paths {
                let s = path.to_string_lossy().into_owned();
                if !s.trim().is_empty() && !roots.contains(&s) {
                    roots.push(s);
                }
            }
            if roots.is_empty() {
                return;
            }
            let next_action = this
                .update_in(cx, |this, window, cx| {
                    if let Some(existing) =
                        find_existing_project_by_roots(&this.projects, &roots).cloned()
                    {
                        this.collapsed_projects.remove(&existing.id);
                        this.selected_project = existing.id.clone();
                        if !this.current_vm.running {
                            this.start_new_chat(cx);
                        } else {
                            this.return_to_chat(window, cx);
                            this.refresh_workspace(cx);
                        }
                        this.composer_input.focus_handle(cx).focus(window, cx);
                        this.set_banner(
                            format!("已切换到现有项目「{}」", existing.name),
                            false,
                            cx,
                        );
                        return None;
                    }
                    if this.project_saving {
                        return None;
                    }
                    let name = suggest_unique_project_name(&roots, &this.projects, "");
                    this.project_saving = true;
                    cx.notify();
                    Some((name, roots))
                })
                .ok()
                .flatten();
            let Some((name, roots)) = next_action else {
                return;
            };
            let result = rt
                .spawn(async move { api.save_project("", &name, &roots).await })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.project_saving = false;
                match result {
                    Ok(Ok(project)) => {
                        let project_name = project.name.clone();
                        this.collapsed_projects.remove(&project.id);
                        this.selected_project = project.id.clone();
                        if !this.projects.iter().any(|p| p.id == project.id) {
                            this.projects.push(project);
                            this.projects.sort_by(|a, b| a.name.cmp(&b.name));
                        }
                        this.load_projects(Intent::Reload, cx);
                        if !this.current_vm.running {
                            this.start_new_chat(cx);
                        } else {
                            this.return_to_chat(window, cx);
                            this.load_workspace(Intent::Reload, cx);
                        }
                        this.composer_input.focus_handle(cx).focus(window, cx);
                        this.set_banner(format!("已打开项目「{project_name}」"), false, cx);
                    }
                    Ok(Err(err)) => this.set_banner(format!("添加项目失败：{err}"), true, cx),
                    Err(err) => this.set_banner(format!("添加项目失败：{err}"), true, cx),
                }
            });
        })
        .detach();
    }

    /// Antigravity-style "Add Folder to Workspace": directly appends picked folders
    /// to an existing project without navigating away from the current conversation.
    fn append_folders_to_project(&mut self, project: Project, cx: &mut Context<Self>) {
        if self.project_saving {
            return;
        }
        if self.api.remote.is_some() {
            return self.pick_remote(directory_picker::Purpose::Append(project), cx);
        }
        let api = self.api.clone();
        let rt = self.rt.clone();
        let title = format!("向「{}」添加文件夹（可多选）", project.name);
        cx.spawn(async move |this, cx| {
            let selected = rt
                .spawn_blocking(move || rfd::FileDialog::new().set_title(title).pick_folders())
                .await
                .ok()
                .flatten();
            let Some(paths) = selected else {
                return;
            };
            let mut merged = project.roots.clone();
            let mut existing_canonical: HashSet<String> =
                merged.iter().map(|r| canonical_root_key(r)).collect();
            let mut added_count = 0usize;
            for path in paths {
                let s = path.to_string_lossy().into_owned();
                if s.trim().is_empty() {
                    continue;
                }
                let key = canonical_root_key(&s);
                if existing_canonical.insert(key) {
                    merged.push(s);
                    added_count += 1;
                }
            }
            if added_count == 0 {
                let _ = this.update(cx, |this, cx| {
                    this.set_banner("所选目录已在当前项目中", false, cx);
                });
                return;
            }
            let pid = project.id.clone();
            let pname = project.name.clone();
            let proceed = this
                .update(cx, |this, cx| {
                    if this.project_saving {
                        return false;
                    }
                    this.project_saving = true;
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !proceed {
                return;
            }
            let result = rt
                .spawn(async move { api.save_project(&pid, &pname, &merged).await })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.project_saving = false;
                match result {
                    Ok(Ok(updated)) => {
                        if let Some(slot) = this.projects.iter_mut().find(|p| p.id == updated.id) {
                            *slot = updated.clone();
                        }
                        if this.active_page == ActivePage::Projects
                            && this.project_edit_id == updated.id
                        {
                            this.project_roots = updated.roots.clone();
                        }
                        if this.selected_project == updated.id {
                            this.load_workspace(Intent::Reload, cx);
                        }
                        this.load_projects(Intent::Reload, cx);
                        this.set_banner(
                            format!("已向「{}」添加 {added_count} 个目录", updated.name),
                            false,
                            cx,
                        );
                    }
                    Ok(Err(err)) => this.set_banner(format!("添加目录失败：{err}"), true, cx),
                    Err(err) => this.set_banner(format!("添加目录失败：{err}"), true, cx),
                }
            });
        })
        .detach();
    }

    fn save_project(&mut self, cx: &mut Context<Self>) {
        if self.project_saving || self.project_roots.is_empty() {
            return;
        }
        let api = self.api.clone();
        let rt = self.rt.clone();
        let id = self.project_edit_id.clone();
        let raw_name = self.project_name.read(cx).value().to_string();
        let roots = self.project_roots.clone();
        let name = if raw_name.trim().is_empty() {
            suggest_unique_project_name(&roots, &self.projects, &id)
        } else {
            raw_name.trim().to_string()
        };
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
                        let project_name = project.name.clone();
                        this.collapsed_projects.remove(&project.id);
                        this.selected_project = project.id;
                        this.load_projects(Intent::Reload, cx);
                        this.start_new_chat(cx);
                        this.set_banner(
                            format!("项目「{project_name}」已保存。已有任务继续使用原工作区。"),
                            false,
                            cx,
                        );
                    }
                    Ok(Err(err)) => this.set_banner(format!("保存项目失败：{err}"), true, cx),
                    Err(err) => this.set_banner(format!("保存项目失败：{err}"), true, cx),
                }
            });
        })
        .detach();
    }

    fn active_project_name(&self) -> String {
        if !self.projects_loaded && self.pending_restore_project.is_some() {
            if self.projects_error.is_some() {
                return "工作区加载失败".into();
            }
            return "正在加载工作区…".into();
        }
        self.projects
            .iter()
            .find(|p| p.id == self.selected_project)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "默认工作区".into())
    }

    fn toggle_sidebar_section(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.collapsed_sections.remove(key) {
            self.collapsed_sections.insert(key.to_string());
        }
        cx.notify();
    }

    fn render_collapsible_section_header(
        &self,
        key: &str,
        label: &str,
        count: usize,
        icon: IconName,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let collapsed = self.collapsed_sections.contains(key);
        let click_key = key.to_string();
        let keyboard_key = key.to_string();
        h_flex()
            .id(named_id(format!("sidebar-section:{key}")))
            .role(Role::Button)
            .aria_label(format!("{label}，{count} 项"))
            .aria_expanded(!collapsed)
            .focusable()
            .tab_stop(true)
            .w_full()
            .items_center()
            .gap_1p5()
            .mt_1()
            .px_2()
            .py_1()
            .rounded(px(8.))
            .text_size(typography::SIDEBAR_SECTION)
            .text_color(theme.muted_foreground)
            .hover(|style| style.bg(theme.popover.opacity(0.65)))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_sidebar_section(&click_key, cx);
            }))
            .on_key_down(cx.listener(move |this, event, _, cx| {
                if is_activation_key(event) {
                    cx.stop_propagation();
                    this.toggle_sidebar_section(&keyboard_key, cx);
                }
            }))
            .child(
                Icon::new(if collapsed {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                })
                .size(px(11.))
                .text_color(theme.muted_foreground.opacity(0.65)),
            )
            .child(
                Icon::new(icon)
                    .size(px(12.5))
                    .text_color(theme.muted_foreground.opacity(0.85)),
            )
            .child(div().flex_1().min_w_0().truncate().child(label.to_string()))
            .child(
                div()
                    .text_size(typography::META)
                    .text_color(theme.muted_foreground.opacity(0.72))
                    .child(count.to_string()),
            )
    }

    fn render_incremental_list_controls(
        &self,
        scope: TaskListScope,
        id_suffix: &str,
        controls: sidebar_model::TaskListControls,
        loaded_visible_count: usize,
        loading_more: bool,
        cx: &Context<Self>,
    ) -> Option<gpui::AnyElement> {
        if !controls.can_show_more && !controls.can_collapse {
            return None;
        }
        let theme = cx.theme();
        let quiet = theme.muted_foreground;
        let mut row = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .px_0p5()
            .pt_0p5()
            .gap_1();

        if controls.can_show_more {
            let label = if loading_more {
                "加载中…"
            } else {
                "查看更多"
            };
            let click_scope = scope.clone();
            let keyboard_scope = scope.clone();
            let leading = if loading_more {
                Spinner::new().xsmall().color(quiet).into_any_element()
            } else {
                Icon::new(IconName::ChevronDown)
                    .size(px(11.))
                    .into_any_element()
            };
            row = row.child(
                h_flex()
                    .id(named_id(format!("task-list-size{id_suffix}")))
                    .accessibility_id(format!("tuka.sidebar.show-more-less{id_suffix}"))
                    .role(Role::Button)
                    .aria_label(label)
                    .focusable()
                    .tab_stop(true)
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .py_1()
                    .rounded(px(6.))
                    .text_size(typography::META)
                    .font_weight(gpui::FontWeight::NORMAL)
                    .text_color(quiet.opacity(0.82))
                    .hover(|style| {
                        style
                            .text_color(theme.foreground)
                            .bg(theme.popover.opacity(0.65))
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.show_more_task_list(click_scope.clone(), loaded_visible_count, cx);
                    }))
                    .on_key_down(cx.listener(move |this, event, _, cx| {
                        if is_activation_key(event) {
                            cx.stop_propagation();
                            this.show_more_task_list(
                                keyboard_scope.clone(),
                                loaded_visible_count,
                                cx,
                            );
                        }
                    }))
                    .child(leading)
                    .child(label),
            );
        }

        if controls.can_collapse {
            let click_scope = scope.clone();
            let keyboard_scope = scope;
            row = row.child(
                h_flex()
                    .id(named_id(format!("task-list-collapse{id_suffix}")))
                    .accessibility_id(format!("tuka.sidebar.collapse{id_suffix}"))
                    .role(Role::Button)
                    .aria_label("收起")
                    .focusable()
                    .tab_stop(true)
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .py_1()
                    .rounded(px(6.))
                    .text_size(typography::META)
                    .font_weight(gpui::FontWeight::NORMAL)
                    .text_color(quiet.opacity(0.75))
                    .hover(|style| {
                        style
                            .text_color(theme.foreground)
                            .bg(theme.popover.opacity(0.65))
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.collapse_task_list(click_scope.clone(), cx);
                    }))
                    .on_key_down(cx.listener(move |this, event, _, cx| {
                        if is_activation_key(event) {
                            cx.stop_propagation();
                            this.collapse_task_list(keyboard_scope.clone(), cx);
                        }
                    }))
                    .child(Icon::new(IconName::ChevronUp).size(px(11.)))
                    .child("收起"),
            );
        }

        Some(row.into_any_element())
    }

    fn render_global_list_toggle(
        &self,
        filtered_total: usize,
        cx: &Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let tasks = self.task_lists.get(&TaskListScope::Global)?;
        let controls = sidebar_model::task_list_controls(
            filtered_total,
            !tasks.page.next_cursor.is_empty(),
            FLAT_TASK_PREVIEW_LIMIT,
            tasks.visible_limit,
        );
        self.render_incremental_list_controls(
            TaskListScope::Global,
            ".global",
            controls,
            filtered_total,
            tasks.loading_more,
            cx,
        )
    }

    fn render_project_navigation(&self, window: &mut Window, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let ring = theme.ring;
        let app_filter = cx.weak_entity();
        let current_filter = self.task_filter;
        let merge_active = self.sidebar_group_by != SidebarGroupBy::Project;
        let filter_modified = current_filter != TaskFilter::Active;
        let pending_ids: HashSet<_> = self
            .pending_questions
            .keys()
            .filter(|sid| !self.has_side_chat_session(sid))
            .cloned()
            .collect();
        let active_candidates = sidebar_model::build_active_float_items(
            &self.running_sessions,
            &pending_ids,
            self.task_lists
                .iter()
                .filter(|(scope, _)| **scope != TaskListScope::Search)
                .flat_map(|(_, list)| &list.page.sessions),
            &self.deleting_sessions,
            &self.archived_active_sessions,
            |id| {
                self.task_lists
                    .values()
                    .flat_map(|list| &list.page.sessions)
                    .find(|item| item.id == id)
                    .cloned()
                    .or_else(|| self.active_session_cache.get(id).cloned())
                    .or_else(|| {
                        (self.current_vm.session_id == id).then(|| SessionListItem {
                            project_id: self.selected_project.clone(),
                            id: id.to_string(),
                            title: self.current_vm.title.clone(),
                            source: self.current_vm.source.clone(),
                            model: self.current_vm.model.clone(),
                            updated_at: String::new(),
                            unread: false,
                            pinned: false,
                            archived: false,
                        })
                    })
            },
        );
        let pinned_candidates = self
            .task_lists
            .get(&TaskListScope::Pinned)
            .map(|list| list.page.sessions.clone())
            .unwrap_or_default();
        let top_sections = sidebar_model::plan_sidebar_top_sections(
            self.task_filter,
            active_candidates,
            pinned_candidates,
            &self.deleting_sessions,
        );

        let mut tree = v_flex()
            .id("project-list")
            .accessibility_id("tuka.sidebar.projects")
            .role(Role::Region)
            .aria_label("项目与会话")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_2()
            .pb_2()
            .gap_0p5();
        if self.projects_error.is_some() {
            tree = tree.child(
                Button::new("retry-projects")
                    .ghost()
                    .small()
                    .icon(IconName::RefreshCw)
                    .label("项目加载失败，点击重试")
                    .on_click(cx.listener(|this, _, _, cx| this.refresh_projects(cx))),
            );
        } else if !self.projects_loaded && self.api.remote.is_some() {
            tree = tree.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("正在加载工作区…"),
            );
        }
        if !top_sections.active_items.is_empty() {
            tree = tree.child(self.render_collapsible_section_header(
                sidebar_model::SECTION_ACTIVE,
                "进行中 / 待处理",
                top_sections.active_items.len(),
                IconName::Sparkles,
                cx,
            ));
            if !self
                .collapsed_sections
                .contains(sidebar_model::SECTION_ACTIVE)
            {
                tree = tree.child(div().pl_2().child(self.render_task_list(
                    TaskListScope::Global,
                    "active",
                    false,
                    &HashSet::new(),
                    Some(top_sections.active_items.clone()),
                    window,
                    cx,
                )));
            }
        }
        if !top_sections.pinned_items.is_empty() {
            tree = tree.child(self.render_collapsible_section_header(
                sidebar_model::SECTION_PINNED,
                "已置顶",
                top_sections.pinned_items.len(),
                IconName::Pin,
                cx,
            ));
            if !self
                .collapsed_sections
                .contains(sidebar_model::SECTION_PINNED)
            {
                tree = tree.child(div().pl_2().child(self.render_task_list(
                    TaskListScope::Pinned,
                    "pinned",
                    false,
                    &HashSet::new(),
                    Some(top_sections.pinned_items.clone()),
                    window,
                    cx,
                )));
            }
        }

        let tree = if merge_active {
            let raw_global = self
                .task_lists
                .get(&TaskListScope::Global)
                .map(|list| list.page.sessions.as_slice())
                .unwrap_or_default();
            let global_visible_limit = self
                .task_lists
                .get(&TaskListScope::Global)
                .map(|list| list.visible_limit)
                .unwrap_or_default();
            let (global_items, filtered_total) = sidebar_model::select_global_items(
                raw_global,
                &self.deleting_sessions,
                &top_sections.excluded_from_main,
                global_visible_limit,
            );
            let has_top_sections =
                !top_sections.active_items.is_empty() || !top_sections.pinned_items.is_empty();
            if has_top_sections && !global_items.is_empty() {
                tree = tree.child(
                    div()
                        .h(px(1.))
                        .mx_2()
                        .my_1()
                        .bg(theme.border.opacity(0.55)),
                );
            }
            tree = tree.child(self.render_task_list(
                TaskListScope::Global,
                "flat",
                true,
                &top_sections.excluded_from_main,
                Some(global_items.clone()),
                window,
                cx,
            ));
            if global_items.is_empty()
                && top_sections.active_items.is_empty()
                && top_sections.pinned_items.is_empty()
                && self
                    .task_lists
                    .get(&TaskListScope::Global)
                    .is_none_or(|list| list.loading.is_none())
            {
                let empty = match self.task_filter {
                    TaskFilter::Active => "暂无对话",
                    TaskFilter::Unread => "没有未读任务",
                    TaskFilter::Archived => "没有归档任务",
                };
                tree = tree.child(
                    div()
                        .id("global-task-list-empty")
                        .role(Role::Status)
                        .px_2()
                        .py_2()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(empty),
                );
            }
            if let Some(toggle) = self.render_global_list_toggle(filtered_total, cx) {
                tree = tree.child(toggle);
            }
            tree
        } else {
            let mut projects: Vec<(String, String, Option<Project>)> =
                vec![(String::new(), "默认工作区".to_string(), None)];
            projects.extend(
                self.projects
                    .iter()
                    .cloned()
                    .map(|project| (project.id.clone(), project.name.clone(), Some(project))),
            );
            let latest_session = |project_id: &str| {
                self.task_lists
                    .iter()
                    .filter(|(scope, _)| **scope != TaskListScope::Search)
                    .flat_map(|(_, list)| &list.page.sessions)
                    .chain(self.active_session_cache.values())
                    .filter(|item| item.project_id == project_id)
                    .filter_map(|item| {
                        parse_rfc3339_unix_secs(&item.updated_at).map(|value| value.0)
                    })
                    .max()
            };
            let mut order_inputs: Vec<_> = projects
                .iter()
                .map(|(id, name, project)| sidebar_model::ProjectOrderInput {
                    id,
                    name,
                    updated_at: project
                        .as_ref()
                        .map(|project| project.updated_at.as_str())
                        .unwrap_or_default(),
                    latest_session_ts: latest_session(id),
                    pinned: self.pinned_projects.contains(id),
                })
                .collect();
            sidebar_model::sort_projects(&mut order_inputs);
            let order: HashMap<_, _> = order_inputs
                .iter()
                .enumerate()
                .map(|(index, project)| (project.id.to_string(), index))
                .collect();
            projects.sort_by_key(|(id, _, _)| order.get(id).copied().unwrap_or(usize::MAX));

            let has_top_sections =
                !top_sections.active_items.is_empty() || !top_sections.pinned_items.is_empty();
            let mut shown_any_project = false;
            let mut any_loading = false;
            for (id, name, project) in projects {
                let scope = TaskListScope::Project(id.clone());
                let tasks = self.task_lists.get(&scope);
                let is_loading = tasks.is_some_and(|list| list.loading.is_some());
                any_loading |= is_loading;
                let visible_count = tasks
                    .map(|list| {
                        list.page
                            .sessions
                            .iter()
                            .filter(|item| {
                                !self.deleting_sessions.contains(&item.id)
                                    && !top_sections.excluded_from_main.contains(&item.id)
                            })
                            .count()
                    })
                    .unwrap_or_default();
                if !sidebar_model::should_show_project_group(
                    self.task_filter,
                    is_loading,
                    visible_count,
                ) {
                    continue;
                }
                if !shown_any_project && has_top_sections {
                    tree = tree.child(
                        div()
                            .h(px(1.))
                            .mx_2()
                            .my_1()
                            .bg(theme.border.opacity(0.55)),
                    );
                }
                let is_first_project = !shown_any_project;
                shown_any_project = true;
                let id = id.as_str();
                let name = name.as_str();
                let expanded = !self.collapsed_projects.contains(id);
                let project_pinned = self.pinned_projects.contains(id);
                let folder_click = id.to_owned();
                let folder_key = id.to_owned();
                let target = id.to_owned();
                let proj_group: SharedString = format!("proj-row:{id}").into();
                let mut actions = h_flex()
                    .id(named_id(format!("project-actions:{id}")))
                    .absolute()
                    .right(px(4.))
                    .top_0()
                    .bottom_0()
                    .items_center()
                    .gap_0p5()
                    .pl_1()
                    .rounded(px(6.))
                    .bg(theme.popover.opacity(0.92))
                    .opacity(0.0)
                    .group_hover(proj_group.clone(), |s| s.opacity(1.0))
                    .in_focus(|s| s.opacity(1.0))
                    .child(
                        Button::new(named_id(format!("project-new:{id}")))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::Plus).xsmall())
                            .tooltip(format!("在 {name} 中新建对话"))
                            .accessibility_label(format!("在 {name} 中新建对话"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.selected_project = target.clone();
                                this.collapsed_projects.remove(&target);
                                this.start_new_chat(cx);
                                this.composer_input.focus_handle(cx).focus(window, cx);
                            })),
                    );
                let row = h_flex()
                    .id(named_id(format!("project-row:{id}")))
                    .group(proj_group.clone())
                    .relative()
                    .w_full()
                    .items_center()
                    .px_1()
                    .when(!is_first_project, |row| row.mt_1p5())
                    .when(is_first_project && !has_top_sections, |row| row.mt_0p5())
                    .rounded(px(8.))
                    .hover(|s| s.bg(theme.popover.opacity(0.65)))
                    .child(
                        h_flex()
                            .id(named_id(format!("project:{id}")))
                            .role(Role::Button)
                            .focusable()
                            .tab_stop(true)
                            .aria_expanded(expanded)
                            .aria_label(format!("{name}，项目会话"))
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_1p5()
                            .px_1()
                            .py_1()
                            .rounded_lg()
                            .border_1()
                            .border_color(theme.transparent)
                            .focus_visible(move |s| s.border_color(ring))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_project(&folder_click, cx);
                            }))
                            .on_key_down(cx.listener(move |this, event, _, cx| {
                                if is_activation_key(event) {
                                    cx.stop_propagation();
                                    this.toggle_project(&folder_key, cx);
                                }
                            }))
                            .child(
                                Icon::new(if expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .size(px(11.))
                                .text_color(theme.muted_foreground.opacity(0.65)),
                            )
                            .child(
                                Icon::new(if expanded {
                                    IconName::FolderOpen
                                } else {
                                    IconName::Folder
                                })
                                .size(px(13.))
                                .text_color(if expanded {
                                    theme.foreground.opacity(0.82)
                                } else {
                                    theme.muted_foreground
                                }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(typography::SIDEBAR_ITEM)
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(if expanded {
                                        theme.foreground.opacity(0.92)
                                    } else {
                                        theme.muted_foreground
                                    })
                                    .child(name.to_owned()),
                            )
                            .children(project_pinned.then(|| {
                                Icon::new(IconName::Pin)
                                    .size(px(11.5))
                                    .text_color(theme.muted_foreground.opacity(0.8))
                            })),
                    );
                if let Some(project) = project {
                    let app_menu = cx.weak_entity();
                    let project_for_btn = project.clone();
                    let project_for_ctx = project;
                    let app_ctx = app_menu.clone();
                    actions = actions.child(
                        Button::new(named_id(format!("project-menu:{id}")))
                            .accessibility_id(format!("tuka.sidebar.project.{id}.menu"))
                            .accessibility_label(format!("项目操作：{name}"))
                            .tooltip("项目操作")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::Ellipsis).xsmall())
                            .dropdown_menu(move |menu, _, _| {
                                populate_project_popup_menu(
                                    menu,
                                    app_menu.clone(),
                                    project_for_btn.clone(),
                                    project_pinned,
                                )
                            }),
                    );
                    tree = tree.child(row.child(actions).context_menu(move |menu, _, _| {
                        populate_project_popup_menu(
                            menu,
                            app_ctx.clone(),
                            project_for_ctx.clone(),
                            project_pinned,
                        )
                    }));
                } else {
                    let app_default_ctx = cx.weak_entity();
                    let default_dir = self.settings.workspace_dir.clone();
                    tree = tree.child(row.child(actions).context_menu(move |mut menu, _, _| {
                        let app_new = app_default_ctx.clone();
                        menu = menu.item(
                            PopupMenuItem::new("新建对话")
                                .icon(IconName::Plus)
                                .on_click(move |_, window, cx| {
                                    let _ = app_new.update(cx, |this, cx| {
                                        this.selected_project.clear();
                                        this.collapsed_projects.remove("");
                                        this.start_new_chat(cx);
                                        this.composer_input.focus_handle(cx).focus(window, cx);
                                    });
                                }),
                        );
                        let app_pin = app_default_ctx.clone();
                        menu = menu.item(
                            PopupMenuItem::new(if project_pinned {
                                "取消置顶项目"
                            } else {
                                "置顶项目"
                            })
                            .icon(IconName::Pin)
                            .on_click(move |_, _, cx| {
                                let _ = app_pin.update(cx, |this, cx| {
                                    if !this.pinned_projects.remove("") {
                                        this.pinned_projects.insert(String::new());
                                    }
                                    cx.notify();
                                });
                            }),
                        );
                        if !default_dir.trim().is_empty() {
                            let app_open = app_default_ctx.clone();
                            let dir = default_dir.clone();
                            menu = menu.item(
                                PopupMenuItem::new(open_in_file_manager_label())
                                    .icon(IconName::ExternalLink)
                                    .on_click(move |_, _, cx| {
                                        let _ = app_open.update(cx, |this, _| {
                                            this.open_in_finder(dir.clone());
                                        });
                                    }),
                            );
                        }
                        let app_add = app_default_ctx.clone();
                        menu.separator().item(
                            PopupMenuItem::new("打开本地文件夹…")
                                .icon(IconName::FolderPlus)
                                .on_click(move |_, window, cx| {
                                    let _ = app_add.update(cx, |this, cx| {
                                        this.quick_add_project(window, cx);
                                    });
                                }),
                        )
                    }));
                }
                if expanded {
                    tree = tree.child(div().pl_2().child(self.render_task_list(
                        TaskListScope::Project(id.to_string()),
                        &format!("proj:{id}"),
                        false,
                        &top_sections.excluded_from_main,
                        None,
                        window,
                        cx,
                    )));
                }
            }
            if !shown_any_project
                && !any_loading
                && top_sections.active_items.is_empty()
                && top_sections.pinned_items.is_empty()
            {
                let empty = match self.task_filter {
                    TaskFilter::Active => "暂无对话",
                    TaskFilter::Unread => "没有未读任务",
                    TaskFilter::Archived => "没有归档任务",
                };
                tree = tree.child(
                    div()
                        .id("project-task-list-empty")
                        .role(Role::Status)
                        .px_2()
                        .py_2()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(empty),
                );
            }
            tree
        };

        let header_base = match self.sidebar_group_by {
            SidebarGroupBy::Project => "项目",
            SidebarGroupBy::Flat => "全部对话",
        };
        let header_title = match current_filter {
            TaskFilter::Active => header_base.to_string(),
            TaskFilter::Unread => format!("{header_base} · 未读"),
            TaskFilter::Archived => format!("{header_base} · 已归档"),
        };
        let group_by = self.sidebar_group_by;

        v_flex()
            .flex_1()
            .min_h_0()
            .child(
                h_flex()
                    .px_3()
                    .pt_3()
                    .pb_1()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .child(
                        a11y_heading("projects-heading", 2, header_title)
                            .text_size(typography::SIDEBAR_SECTION)
                            .font_weight(gpui::FontWeight::NORMAL)
                            .text_color(theme.muted_foreground),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_0p5()
                            .child(
                                Button::new("sidebar-filter-menu")
                                    .accessibility_id("tuka.sidebar.filter-menu")
                                    .accessibility_label("切换视图与筛选")
                                    .tooltip("视图与筛选")
                                    .toggled(filter_modified)
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(IconName::ListFilter).xsmall().text_color(
                                        if filter_modified {
                                            theme.foreground
                                        } else {
                                            theme.muted_foreground
                                        },
                                    ))
                                    .dropdown_menu(move |menu, _, _| {
                                        populate_sidebar_view_menu(
                                            menu,
                                            app_filter.clone(),
                                            group_by,
                                            current_filter,
                                        )
                                    }),
                            )
                            .child(
                                Button::new("create-project")
                                    .accessibility_id("tuka.sidebar.add-project")
                                    .ghost()
                                    .xsmall()
                                    .icon(
                                        Icon::new(IconName::FolderPlus)
                                            .xsmall()
                                            .text_color(theme.muted_foreground),
                                    )
                                    .tooltip("打开本地文件夹 / 添加项目")
                                    .accessibility_label("打开本地文件夹作为项目")
                                    .disabled(self.project_saving)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.quick_add_project(window, cx)
                                    })),
                            ),
                    ),
            )
            .child(tree)
    }

    fn render_project_editor(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let editing_existing = !self.project_edit_id.is_empty();
        let edit_id_for_del = self.project_edit_id.clone();
        let editor_title = if editing_existing {
            "编辑项目"
        } else {
            "新建项目"
        };

        let root_count = self.project_roots.len();
        let mut folders = v_flex()
            .id("project-roots-list")
            .accessibility_id("tuka.project.roots")
            .role(Role::List)
            .aria_label("项目工作区目录列表")
            .gap_2();
        if self.project_roots.is_empty() {
            let empty_msg = "尚未选择目录。点击下方按钮添加一个或多个本地代码仓库文件夹。";
            folders = folders.child(
                a11y_status("project-roots-empty", empty_msg, empty_msg)
                    .p_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary.opacity(0.3))
                    .text_xs()
                    .text_color(theme.muted_foreground),
            );
        }
        for (index, path) in self.project_roots.iter().enumerate() {
            let role_label = if index == 0 {
                "默认工作目录"
            } else {
                "附加工作区"
            };
            folders = folders.child(
                h_flex()
                    .id(named_id(format!("project-root:{index}")))
                    .role(Role::ListItem)
                    .aria_position_in_set(index)
                    .aria_size_of_set(root_count)
                    .items_center()
                    .gap_2()
                    .p_3()
                    .rounded_lg()
                    .bg(theme.sidebar)
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        Icon::new(if index == 0 {
                            IconName::FolderGit2
                        } else {
                            IconName::Folder
                        })
                        .small()
                        .text_color(if index == 0 {
                            theme.primary
                        } else {
                            theme.muted_foreground
                        }),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                a11y_label(
                                    named_id(format!("project-root:{index}:kind")),
                                    role_label,
                                )
                                .text_xs()
                                .font_semibold()
                                .text_color(if index == 0 {
                                    theme.primary
                                } else {
                                    theme.muted_foreground
                                }),
                            )
                            .child(
                                a11y_label(
                                    named_id(format!("project-root:{index}:path")),
                                    path.clone(),
                                )
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .truncate(),
                            ),
                    )
                    .child(
                        Button::new(named_id(SharedString::from(format!(
                            "primary-root:{index}"
                        ))))
                        .accessibility_id(format!("tuka.project.root.{index}.primary"))
                        .accessibility_label(format!("将 {path} 设为默认目录"))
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
                        Button::new(named_id(SharedString::from(format!("remove-root:{index}"))))
                            .accessibility_id(format!("tuka.project.root.{index}.remove"))
                            .accessibility_label(format!("移除目录 {path}"))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::X).xsmall())
                            .disabled(self.project_saving)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.project_roots.remove(index);
                                cx.notify();
                            })),
                    ),
            );
        }

        let mut action_row = h_flex()
            .w_full()
            .justify_between()
            .items_center()
            .pt_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("save-project")
                            .accessibility_id("tuka.project.save")
                            .accessibility_label(if self.project_saving {
                                "正在保存项目"
                            } else {
                                "保存项目"
                            })
                            .primary()
                            .label(if self.project_saving {
                                "保存中…"
                            } else {
                                "保存项目"
                            })
                            .disabled(self.project_saving || self.project_roots.is_empty())
                            .on_click(cx.listener(|this, _, _, cx| this.save_project(cx))),
                    )
                    .child(
                        Button::new("cancel-project")
                            .accessibility_id("tuka.project.cancel")
                            .accessibility_label("取消并返回任务")
                            .ghost()
                            .label("返回任务")
                            .disabled(self.project_saving)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.return_to_chat(window, cx)),
                            ),
                    ),
            );

        if editing_existing {
            action_row = action_row.child(
                Button::new("delete-project-btn")
                    .accessibility_id("tuka.project.delete")
                    .accessibility_label("删除当前项目")
                    .danger()
                    .small()
                    .label("删除项目")
                    .disabled(self.project_saving)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.confirm_delete(
                            DeleteTarget::Project(edit_id_for_del.clone()),
                            window,
                            cx,
                        );
                    })),
            );
        }

        v_flex()
            .id("project-editor-page")
            .accessibility_id("tuka.project.editor")
            .role(Role::Main)
            .aria_label(editor_title)
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(
                h_flex()
                    .h(px(46.))
                    .flex_shrink_0()
                    .justify_between()
                    .items_center()
                    .px_4()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        a11y_label("project-editor-bar-title", editor_title)
                            .text_sm()
                            .font_semibold(),
                    )
                    .child(
                        Button::new("proj-back-top")
                            .accessibility_id("tuka.project.back")
                            .secondary()
                            .xsmall()
                            .label("返回工作台")
                            .disabled(self.project_saving)
                            .on_click(cx.listener(|this, _, window, cx| this.return_to_chat(window, cx))),
                    ),
            )
            .child(
                div()
                    .id("project-editor")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(px(720.))
                            .mx_auto()
                            .p_8()
                            .gap_4()
                            .child(
                                a11y_heading("project-editor-heading", 1, editor_title)
                                    .text_size(typography::PAGE_TITLE)
                                    .font_semibold(),
                            )
                            .child(
                                a11y_label(
                                    "project-editor-desc",
                                    "第一个目录用于运行终端命令和查看 Git 变更。可添加其他目录供任务读取。",
                                )
                                .text_sm()
                                .text_color(theme.muted_foreground),
                            )
                            .child(
                                a11y_label("project-name-label", "项目名称（可选）")
                                    .text_sm()
                                    .font_medium(),
                            )
                            .child(
                                Input::new(&self.project_name)
                                    .accessibility_id("tuka.project.name")
                                    .aria_label("项目名称，留空则自动使用主目录名称"),
                            )
                            .children(
                                (self.project_name.read(cx).value().trim().is_empty()
                                    && !self.project_roots.is_empty())
                                .then(|| {
                                    let derived = suggest_unique_project_name(
                                        &self.project_roots,
                                        &self.projects,
                                        &self.project_edit_id,
                                    );
                                    a11y_label(
                                        "project-name-derived-hint",
                                        format!("留空将自动使用主目录名称：「{derived}」"),
                                    )
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                }),
                            )
                            .child(a11y_heading("project-folders-heading", 2, "工作目录").text_sm().font_medium())
                            .child(folders)
                            .child(
                                Button::new("pick-project-roots")
                                    .accessibility_id("tuka.project.pick-roots")
                                    .accessibility_label("选择本地代码仓库文件夹，可多选")
                                    .secondary()
                                    .icon(Icon::new(IconName::FolderPlus).small())
                                    .label("选择文件夹（可多选）")
                                    .disabled(self.project_saving)
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.pick_project_folders(cx)),
                                    ),
                            )
                            .child(
                                a11y_label(
                                    "project-editor-note",
                                    "保存后用于新任务；已有任务保留创建时的目录快照。AGENTS.md、TUKA.md 与本地 skills 会自动从磁盘加载。",
                                )
                                .text_xs()
                                .text_color(theme.muted_foreground),
                            )
                            .child(action_row),
                    ),
            )
    }

    fn render_workspace_inspector(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let border_color = cx.theme().border;
        let sidebar_bg = cx.theme().sidebar;
        let is_dark = self.is_dark;
        let (_, inspector_w, _) = self.pane_widths();
        let dirty_count = right_workbench::total_git_change_count(&self.workspace.git);
        let touched = self.current_vm.touched_files();

        let close_inspector_tooltip = if cfg!(target_os = "macos") {
            "关闭右侧边栏 (⌘⇧B)"
        } else {
            "关闭右侧边栏 (Ctrl+Shift+B)"
        };
        let tab_bar = h_flex()
            .id("inspector-tab-list")
            .accessibility_id("tuka.inspector.tabs")
            .role(Role::TabList)
            .aria_orientation(Orientation::Horizontal)
            .aria_label("工作区检视器分类")
            .w_full()
            .h(px(46.))
            .flex_shrink_0()
            .items_center()
            .gap_1p5()
            .px_2p5()
            .border_b_1()
            .border_color(border_color.opacity(0.75))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_0p5()
                    .p_0p5()
                    .rounded(px(9.))
                    .bg(cx.theme().accent.opacity(if is_dark { 0.55 } else { 0.65 }))
                    .child(self.render_inspector_tab_btn(
                        InspectorTab::Changes,
                        if dirty_count > 0 {
                            format!("Git ({dirty_count})")
                        } else {
                            "Git".into()
                        },
                        if dirty_count > 0 {
                            format!("Git 变更，共 {dirty_count} 个文件")
                        } else {
                            "Git 变更".into()
                        },
                        cx,
                    ))
                    .child(self.render_inspector_tab_btn(
                        InspectorTab::Context,
                        "上下文".into(),
                        "工作区上下文".into(),
                        cx,
                    ))
                    .child(self.render_inspector_tab_btn(
                        InspectorTab::Touched,
                        if touched.is_empty() {
                            "文件".into()
                        } else {
                            format!("文件 ({})", touched.len())
                        },
                        if touched.is_empty() {
                            "本轮改动文件".into()
                        } else {
                            format!("本轮改动文件，共 {} 个", touched.len())
                        },
                        cx,
                    )),
            )
            .child(
                Button::new("close-inspector")
                    .accessibility_id("tuka.inspector.close")
                    .tooltip(close_inspector_tooltip)
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(IconName::X).xsmall())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_inspector();
                        this.restore_focus_after_inspector_hide(window, cx);
                        cx.notify();
                    })),
            );

        let (panel_key, panel_label, body): (&str, &str, gpui::AnyElement) =
            match self.inspector_tab {
                InspectorTab::Changes => (
                    "changes",
                    "Git 变更",
                    self.render_git_changes_tab(cx).into_any_element(),
                ),
                InspectorTab::Context => (
                    "context",
                    "工作区上下文",
                    self.render_context_tab(cx).into_any_element(),
                ),
                InspectorTab::Touched => (
                    "touched",
                    "本轮改动文件",
                    self.render_touched_files_tab(&touched, cx)
                        .into_any_element(),
                ),
            };

        v_flex()
            .id("workspace-inspector")
            .accessibility_id("tuka.inspector")
            .role(Role::Complementary)
            .aria_label("工作区检视器")
            .w(px(inspector_w))
            .flex_shrink_0()
            .h_full()
            .min_h_0()
            .border_l_1()
            .border_color(border_color)
            .bg(sidebar_bg)
            .child(tab_bar)
            .child(
                v_flex()
                    .id("inspector-tab-panel")
                    .accessibility_id(format!("tuka.inspector.panel.{panel_key}"))
                    .role(Role::TabPanel)
                    .aria_label(panel_label)
                    .flex_1()
                    .min_h_0()
                    .child(body),
            )
    }

    fn render_inspector_tab_btn(
        &self,
        tab: InspectorTab,
        label: String,
        aria_label: String,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let (id, key, icon) = match tab {
            InspectorTab::Changes => ("itab-changes", "changes", IconName::FileDiff),
            InspectorTab::Context => ("itab-context", "context", IconName::Layers),
            InspectorTab::Touched => ("itab-touched", "touched", IconName::FilePen),
        };
        let active = self.inspector_tab == tab;
        let is_dark = self.is_dark;
        let active_bg = cx.theme().popover;
        let card_border = crate::ui::theme::subtle_card_border(is_dark);
        let hover_bg = cx.theme().popover.opacity(0.55);
        let transparent_bg = cx.theme().transparent;
        let fg = cx.theme().foreground;
        let muted_fg = cx.theme().muted_foreground;
        let ring = cx.theme().ring;
        let mut btn = h_flex()
            .id(id)
            .accessibility_id(format!("tuka.inspector.tab.{key}"))
            .role(Role::Tab)
            .aria_label(aria_label)
            .aria_selected(active)
            .aria_position_in_set(tab.index())
            .aria_size_of_set(InspectorTab::ALL.len())
            .track_focus(&self.inspector_tab_focus[tab.index()])
            .tab_stop(true)
            .cursor_pointer()
            .flex_1()
            .min_w_0()
            .justify_center()
            .items_center()
            .gap_1()
            .px_1p5()
            .py_1()
            .rounded(px(7.))
            .border_1()
            .border_color(if active { card_border } else { transparent_bg })
            .focus_visible(move |s| s.border_color(ring))
            .text_size(typography::CHROME_LABEL)
            .font_weight(if active {
                gpui::FontWeight::SEMIBOLD
            } else {
                gpui::FontWeight::MEDIUM
            })
            .bg(if active { active_bg } else { transparent_bg })
            .text_color(if active { fg } else { muted_fg })
            .hover(move |s| {
                if active {
                    s.bg(active_bg)
                } else {
                    s.bg(hover_bg)
                }
            })
            .child(Icon::new(icon).xsmall())
            .child(div().truncate().child(label))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.inspector_tab = tab;
                if tab == InspectorTab::Changes {
                    this.refresh_git_status(cx);
                }
                cx.notify();
            }))
            .on_key_down(cx.listener(move |this, event, window, cx| {
                if is_activation_key(event) {
                    cx.stop_propagation();
                    this.inspector_tab = tab;
                    if tab == InspectorTab::Changes {
                        this.refresh_git_status(cx);
                    }
                    cx.notify();
                } else if !event.keystroke.modifiers.modified()
                    && matches!(event.keystroke.key.as_str(), "left" | "right")
                {
                    cx.stop_propagation();
                    let next_tab = tab.adjacent(event.keystroke.key == "right");
                    this.inspector_tab = next_tab;
                    this.inspector_tab_focus[next_tab.index()].focus(window, cx);
                    if next_tab == InspectorTab::Changes {
                        this.refresh_git_status(cx);
                    }
                    cx.notify();
                }
            }));
        if active {
            btn = btn.shadow_xs();
        }
        btn
    }

    fn render_git_changes_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let ring = theme.ring;
        let mut col = v_flex()
            .id("inspector-git-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_3()
            .gap_2p5();

        if !self.workspace.git.is_repo {
            let card_border = crate::ui::theme::subtle_card_border(self.is_dark);
            return col.child(
                v_flex()
                    .id("inspector-git-no-repo")
                    .role(Role::Status)
                    .aria_label("未检测到 Git 仓库。选择一个 Git 仓库目录，即可查看分支、变更文件和逐行差异。")
                    .p_5()
                    .gap_3()
                    .items_center()
                    .rounded(px(12.))
                    .border_1()
                    .border_color(card_border)
                    .bg(theme.popover)
                    .shadow_xs()
                    .child(
                        h_flex()
                            .size(px(38.))
                            .justify_center()
                            .items_center()
                            .rounded(px(10.))
                            .bg(theme.muted)
                            .border_1()
                            .border_color(card_border)
                            .child(
                                Icon::new(IconName::GitBranch)
                                    .small()
                                    .text_color(theme.muted_foreground),
                            ),
                    )
                    .child(
                        v_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .text_color(theme.foreground)
                                    .child("未检测到 Git 仓库"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("打开一个 Git 仓库作为项目，即可在此查看分支、改动文件与逐行 Diff。"),
                            ),
                    )
                    .child(
                        Button::new("inspector-git-open-folder")
                            .accessibility_id("tuka.inspector.git.open-folder")
                            .accessibility_label("打开本地 Git 仓库目录")
                            .secondary()
                            .small()
                            .icon(Icon::new(IconName::FolderPlus).xsmall())
                            .label("打开本地项目文件夹…")
                            .disabled(self.project_saving)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.quick_add_project(window, cx);
                            })),
                    ),
            );
        }

        let mut repo_summary = format!("Git 分支 {}", self.workspace.git.branch);
        if self.workspace.git.ahead > 0 {
            repo_summary.push_str(&format!("，领先 {} 个提交", self.workspace.git.ahead));
        }
        if self.workspace.git.behind > 0 {
            repo_summary.push_str(&format!("，落后 {} 个提交", self.workspace.git.behind));
        }
        if self.workspace.git.total_added > 0 || self.workspace.git.total_removed > 0 {
            repo_summary.push_str(&format!(
                "，新增 {} 行，删除 {} 行",
                self.workspace.git.total_added, self.workspace.git.total_removed
            ));
        }

        // Repo branch & diff stat header
        let mut stat_row = h_flex()
            .id("inspector-git-summary")
            .accessibility_id("tuka.inspector.git.summary")
            .role(Role::Status)
            .aria_label(repo_summary)
            .items_center()
            .gap_2()
            .flex_1()
            .min_w_0()
            .child(
                h_flex()
                    .items_center()
                    .gap_1p5()
                    .min_w_0()
                    .child(
                        Icon::new(IconName::GitBranch)
                            .xsmall()
                            .text_color(theme.primary),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .font_family(theme.mono_font_family.clone())
                            .truncate()
                            .child(self.workspace.git.branch.clone()),
                    ),
            );

        if self.workspace.git.ahead > 0 {
            stat_row = stat_row.child(
                div()
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.info)
                    .child(format!("↑{}", self.workspace.git.ahead)),
            );
        }
        if self.workspace.git.behind > 0 {
            stat_row = stat_row.child(
                div()
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.warning)
                    .child(format!("↓{}", self.workspace.git.behind)),
            );
        }
        if self.workspace.git.total_added > 0 {
            stat_row = stat_row.child(
                div()
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.success)
                    .child(format!("+{}", self.workspace.git.total_added)),
            );
        }
        if self.workspace.git.total_removed > 0 {
            stat_row = stat_row.child(
                div()
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.danger)
                    .child(format!("-{}", self.workspace.git.total_removed)),
            );
        }

        col = col.child(
            h_flex()
                .justify_between()
                .items_center()
                .gap_1()
                .child(stat_row)
                .child(
                    Button::new("refresh-git-btn")
                        .accessibility_id("tuka.inspector.git.refresh")
                        .accessibility_label("刷新 Git 变更状态")
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(IconName::RefreshCw).xsmall())
                        .disabled(self.git_loading)
                        .on_click(cx.listener(|this, _, _, cx| this.refresh_git_status(cx))),
                ),
        );

        if !self.workspace.git.error.is_empty() {
            col = col.child(
                a11y_alert("inspector-git-error", self.workspace.git.error.clone())
                    .p_2()
                    .rounded_md()
                    .bg(theme.danger.opacity(0.1))
                    .text_xs()
                    .text_color(theme.danger),
            );
        }

        if self.workspace.git.files.is_empty() {
            col = col.child(
                h_flex()
                    .id("inspector-git-clean")
                    .role(Role::Status)
                    .aria_label("工作树干净，暂无未提交改动")
                    .items_center()
                    .gap_2()
                    .p_3()
                    .rounded_lg()
                    .bg(theme.success.opacity(0.08))
                    .border_1()
                    .border_color(theme.success.opacity(0.3))
                    .child(
                        Icon::new(IconName::CircleCheck)
                            .xsmall()
                            .text_color(theme.success),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("工作树干净，暂无未提交改动"),
                    ),
            );
            return col;
        }

        // One-click ask agent to review current diff
        let review_disabled = self.current_vm.running || self.models.is_empty();
        let review_border = crate::ui::theme::subtle_card_border(self.is_dark);
        let review_hover_border = crate::ui::theme::focused_card_border(self.is_dark);
        let review_bg = theme.popover;
        let review_hover_bg = theme.secondary;
        col = col.child(
            h_flex()
                .id("ask-review-git-btn")
                .accessibility_id("tuka.inspector.git.review")
                .role(Role::Button)
                .aria_label("让 Agent 审查当前 Git 变更")
                .focusable()
                .tab_stop(!review_disabled)
                .w_full()
                .h(px(30.))
                .px_2p5()
                .gap_1p5()
                .items_center()
                .justify_center()
                .rounded(px(8.))
                .border_1()
                .border_color(review_border)
                .bg(review_bg)
                .shadow_xs()
                .text_xs()
                .font_medium()
                .text_color(if review_disabled {
                    theme.muted_foreground.opacity(0.6)
                } else {
                    theme.foreground
                })
                .when(!review_disabled, |btn| {
                    btn.cursor_pointer()
                        .hover(move |s| s.bg(review_hover_bg).border_color(review_hover_border))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.dispatch_message(
                                "请检查当前工作区的 git status 和 git diff，逐文件做一次代码审查，指出潜在缺陷、边界问题和改进建议。".into(),
                                cx,
                            );
                        }))
                        .on_key_down(cx.listener(|this, event, _, cx| {
                            if is_activation_key(event) {
                                cx.stop_propagation();
                                this.dispatch_message(
                                    "请检查当前工作区的 git status 和 git diff，逐文件做一次代码审查，指出潜在缺陷、边界问题和改进建议。".into(),
                                    cx,
                                );
                            }
                        }))
                })
                .child(
                    Icon::new(IconName::Sparkles)
                        .xsmall()
                        .text_color(if review_disabled {
                            theme.muted_foreground.opacity(0.6)
                        } else {
                            theme.primary
                        }),
                )
                .child("让 Agent 审查当前变更"),
        );

        // Changed files list (filename-first so basenames are never truncated)
        let file_count = self.workspace.git.files.len();
        let mut files_box = v_flex()
            .id("git-changed-files-list")
            .accessibility_id("tuka.inspector.git.files")
            .role(Role::List)
            .aria_label("Git 变更文件列表")
            .gap_0p5();
        for (idx, file) in self.workspace.git.files.iter().enumerate() {
            let active = self.selected_diff_path == file.path;
            let file_path_click = file.path.clone();
            let file_path_key = file.path.clone();
            let (filename, parent_dir) = right_workbench::git_change_labels(file);
            let status_color = match file.status.as_str() {
                "A" | "?" => theme.success,
                "D" => theme.danger,
                "R" => theme.info,
                _ => theme.warning,
            };
            let status_word = match file.status.as_str() {
                "A" => "新增",
                "?" => "未跟踪",
                "D" => "删除",
                "R" => "重命名",
                "M" => "修改",
                other => other,
            };
            let mut file_aria = format!("{status_word} {}", file.path);
            if !file.original_path.is_empty() {
                file_aria.push_str(&format!("，原路径 {}", file.original_path));
            }
            if file.staged {
                file_aria.push_str("，已暂存");
            }
            if file.added > 0 {
                file_aria.push_str(&format!("，新增 {} 行", file.added));
            }
            if file.removed > 0 {
                file_aria.push_str(&format!("，删除 {} 行", file.removed));
            }

            let mut path_col = v_flex().flex_1().min_w_0().child(
                div()
                    .text_xs()
                    .font_medium()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.foreground)
                    .truncate()
                    .child(filename.to_string()),
            );
            if !parent_dir.is_empty() {
                path_col = path_col.child(
                    div()
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(theme.muted_foreground)
                        .truncate()
                        .child(parent_dir),
                );
            }

            files_box = files_box.child(
                h_flex()
                    .id(named_id(SharedString::from(format!("gfile:{idx}"))))
                    .accessibility_id(format!("tuka.inspector.git.file.{idx}"))
                    .role(Role::ListItem)
                    .aria_label(file_aria)
                    .aria_selected(active)
                    .aria_position_in_set(idx)
                    .aria_size_of_set(file_count)
                    .focusable()
                    .tab_stop(true)
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.transparent)
                    .focus_visible(move |s| s.border_color(ring))
                    .cursor_pointer()
                    .bg(if active {
                        theme.secondary
                    } else {
                        theme.transparent
                    })
                    .hover(|s| s.bg(theme.secondary.opacity(0.65)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.load_file_diff(file_path_click.clone(), cx);
                    }))
                    .on_key_down(cx.listener(move |this, event, _, cx| {
                        if is_activation_key(event) {
                            cx.stop_propagation();
                            this.load_file_diff(file_path_key.clone(), cx);
                        }
                    }))
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .w(px(18.))
                                    .flex_shrink_0()
                                    .text_center()
                                    .rounded_sm()
                                    .bg(status_color.opacity(0.16))
                                    .font_family(theme.mono_font_family.clone())
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(status_color)
                                    .child(file.status.clone()),
                            )
                            .child(path_col),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .flex_shrink_0()
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .child(if file.staged {
                                div()
                                    .px_1()
                                    .rounded_sm()
                                    .bg(theme.info.opacity(0.14))
                                    .text_color(theme.info)
                                    .child("S")
                            } else {
                                div()
                            })
                            .child(if file.added > 0 {
                                div()
                                    .text_color(theme.success)
                                    .child(format!("+{}", file.added))
                            } else {
                                div()
                            })
                            .child(if file.removed > 0 {
                                div()
                                    .text_color(theme.danger)
                                    .child(format!("-{}", file.removed))
                            } else {
                                div()
                            }),
                    ),
            );
        }

        if !self.selected_diff_path.is_empty() && !self.diff_fullscreen {
            col = col.child(
                div()
                    .id("git-files-bounded")
                    .max_h(px(230.))
                    .overflow_y_scrollbar()
                    .child(files_box),
            );
        } else {
            col = col.child(files_box);
        }

        // Selected file Diff preview pane (hidden in sidebar when fullscreen diff is open in center)
        if !self.selected_diff_path.is_empty() && !self.diff_fullscreen {
            let path_for_copy = self.selected_diff_path.clone();
            let (diff_file, _) = split_filename_dir(&self.selected_diff_path);
            let mut diff_card = v_flex()
                .id("inspector-diff-preview")
                .accessibility_id("tuka.inspector.git.diff-preview")
                .role(Role::Region)
                .aria_label(format!("文件 {} 的 Diff 预览", self.selected_diff_path))
                .w_full()
                .rounded_lg()
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .overflow_hidden()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .gap_1()
                        .px_2p5()
                        .py_1p5()
                        .bg(theme.secondary.opacity(0.6))
                        .border_b_1()
                        .border_color(theme.border)
                        .child(
                            a11y_label_with(
                                "inspector-diff-title",
                                self.selected_diff_path.clone(),
                                diff_file.to_string(),
                            )
                            .flex_1()
                            .text_xs()
                            .font_medium()
                            .font_family(theme.mono_font_family.clone())
                            .truncate(),
                        )
                        .child(
                            h_flex()
                                .gap_0p5()
                                .flex_shrink_0()
                                .child(
                                    Button::new("expand-diff-btn")
                                        .accessibility_id("tuka.inspector.git.diff.expand")
                                        .accessibility_label(if self.diff_fullscreen {
                                            "退出全屏 Diff"
                                        } else {
                                            "全屏查看 Diff"
                                        })
                                        .ghost()
                                        .xsmall()
                                        .icon(
                                            Icon::new(if self.diff_fullscreen {
                                                IconName::Minimize
                                            } else {
                                                IconName::Maximize
                                            })
                                            .xsmall(),
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.diff_fullscreen = !this.diff_fullscreen;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    copy_button(
                                        "cp-diff-path",
                                        path_for_copy,
                                        "复制当前差异文件路径",
                                        None,
                                        cx,
                                    )
                                    .accessibility_id("tuka.inspector.git.diff.copy-path"),
                                )
                                .child(
                                    Button::new("close-diff-btn")
                                        .accessibility_id("tuka.inspector.git.diff.close")
                                        .accessibility_label("关闭 Diff 预览")
                                        .ghost()
                                        .xsmall()
                                        .icon(Icon::new(IconName::X).xsmall())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.selected_diff_path.clear();
                                            this.selected_diff = None;
                                            this.diff_fullscreen = false;
                                            cx.notify();
                                        })),
                                ),
                        ),
                );

            if self.diff_loading {
                diff_card = diff_card.child(
                    h_flex()
                        .id("inspector-diff-loading")
                        .role(Role::Status)
                        .aria_label("正在加载 Diff")
                        .items_center()
                        .gap_2()
                        .p_3()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(Spinner::new().xsmall())
                        .child("正在加载 Diff…"),
                );
            } else if let Some(diff) = &self.selected_diff {
                if diff.diff.trim().is_empty() {
                    diff_card = diff_card.child(
                        a11y_status(
                            "inspector-diff-empty",
                            "无文本差异内容",
                            "（无文本差异内容）",
                        )
                        .p_3()
                        .text_xs()
                        .text_color(theme.muted_foreground),
                    );
                } else {
                    diff_card = diff_card.child(
                        div()
                            .id("insp-diff-scroll")
                            .max_h(px(380.))
                            .overflow_y_scrollbar()
                            .child(render_unified_diff_view(
                                SharedString::from(format!("insp-diff:{}", diff.path)),
                                &diff.diff,
                                Some(200),
                                cx,
                            )),
                    );
                    if diff.truncated {
                        diff_card = diff_card.child(
                            a11y_status(
                                "inspector-diff-truncated",
                                "Diff 内容较长，已截断至 128 KiB",
                                "Diff 内容较长，已截断至 128 KiB",
                            )
                            .px_2p5()
                            .py_1()
                            .border_t_1()
                            .border_color(theme.border)
                            .text_xs()
                            .text_color(theme.warning),
                        );
                    }
                }
            }
            col = col.child(diff_card);
        }

        col
    }

    fn render_context_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let selected = self
            .projects
            .iter()
            .find(|p| p.id == self.selected_project)
            .cloned();
        let name = self.active_project_name();

        let mut panel = v_flex()
            .id("inspector-context-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_3()
            .gap_3();

        // Project header
        if self.workspace_loading {
            panel = panel.child(
                h_flex()
                    .gap_2()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(Spinner::new().xsmall())
                    .child("正在刷新工作区上下文…"),
            );
        }

        let mut header = h_flex().justify_between().items_center().child(
            h_flex()
                .items_center()
                .gap_1p5()
                .child(
                    Icon::new(IconName::FolderOpen)
                        .xsmall()
                        .text_color(theme.primary),
                )
                .child(
                    a11y_heading("inspector-context-project-name", 2, name)
                        .accessibility_id("tuka.inspector.context.project-name")
                        .text_sm()
                        .font_semibold(),
                ),
        );
        if let Some(project) = selected {
            let project_for_add = project.clone();
            let project_for_edit = project.clone();
            let project_id_for_del = project.id.clone();
            let project_name_for_del = project.name.clone();
            header = header.child(
                h_flex()
                    .items_center()
                    .gap_0p5()
                    .child(
                        Button::new("context-add-project-root")
                            .accessibility_id("tuka.inspector.context.add-root")
                            .accessibility_label("向当前项目添加文件夹")
                            .tooltip("添加文件夹到项目")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::FolderPlus).xsmall())
                            .disabled(self.project_saving)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.append_folders_to_project(project_for_add.clone(), cx);
                            })),
                    )
                    .child(
                        Button::new("edit-project")
                            .accessibility_id("tuka.inspector.context.edit-project")
                            .accessibility_label("编辑项目目录")
                            .tooltip("编辑项目")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::Pencil).xsmall())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.edit_project(Some(project_for_edit.clone()), window, cx)
                            })),
                    )
                    .child(
                        Button::new("context-delete-project")
                            .accessibility_id("tuka.inspector.context.delete-project")
                            .accessibility_label(format!("删除项目 {project_name_for_del}"))
                            .tooltip("删除项目")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::Trash).xsmall().text_color(theme.danger))
                            .disabled(self.project_saving)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.confirm_delete(
                                    DeleteTarget::Project(project_id_for_del.clone()),
                                    window,
                                    cx,
                                );
                            })),
                    ),
            );
        } else {
            header = header.child(
                Button::new("context-quick-add-project")
                    .accessibility_id("tuka.inspector.context.add-project")
                    .accessibility_label("打开本地文件夹作为项目")
                    .tooltip("打开本地文件夹作为项目")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(IconName::FolderPlus).xsmall())
                    .label("打开目录")
                    .disabled(self.project_saving)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.quick_add_project(window, cx);
                    })),
            );
        }
        panel = panel.child(header);

        if !self.current_vm.session_id.is_empty() {
            panel = panel.child(
                a11y_label(
                    "inspector-context-snapshot",
                    "此任务锁定创建时的工作区目录快照",
                )
                .text_xs()
                .text_color(theme.muted_foreground),
            );
        }

        // Workspace roots with quick actions (Finder, Terminal, Copy)
        let card_border = crate::ui::theme::subtle_card_border(self.is_dark);
        if !self.workspace.context.roots.is_empty() {
            let root_count = self.workspace.context.roots.len();
            let mut roots_list = v_flex()
                .id("inspector-roots-list")
                .accessibility_id("tuka.inspector.context.roots")
                .role(Role::List)
                .aria_label("工作区目录")
                .gap_2();
            for (index, path) in self.workspace.context.roots.iter().enumerate() {
                let p_finder = path.clone();
                let p_term = path.clone();
                let p_copy = path.clone();
                let copy_key = format!("insp-root-copy:{index}");
                let is_copied = cx
                    .try_global::<CopyFeedback>()
                    .is_some_and(|feedback| feedback.copied_key.as_deref() == Some(copy_key.as_str()));
                let kind = if index == 0 {
                    "默认工作目录"
                } else {
                    "附加目录"
                };
                let short_path = if self.api.remote.is_some() {
                    path.clone()
                } else {
                    abbreviate_home(path)
                };
                roots_list = roots_list.child(
                    v_flex()
                        .id(named_id(format!("insp-root:{index}")))
                        .role(Role::ListItem)
                        .aria_position_in_set(index)
                        .aria_size_of_set(root_count)
                        .gap_1()
                        .p_3()
                        .rounded(px(10.))
                        .border_1()
                        .border_color(card_border)
                        .bg(theme.popover)
                        .shadow_xs()
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(
                                    a11y_label(named_id(format!("insp-root:{index}:kind")), kind)
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(if index == 0 {
                                            theme.foreground
                                        } else {
                                            theme.muted_foreground
                                        }),
                                )
                                .child(
                                    h_flex()
                                        .gap_0p5()
                                        .child(self.terminal_directory(index, path.clone(), cx))
                                        .child(
                                            Button::new(named_id(SharedString::from(format!(
                                                "root-term:{index}"
                                            ))))
                                            .accessibility_id(format!(
                                                "tuka.inspector.context.root.{index}.terminal"
                                            ))
                                            .accessibility_label(format!(
                                                "在外部终端打开 {short_path}"
                                            ))
                                            .tooltip("在外部终端打开")
                                            .ghost()
                                            .xsmall()
                                            .icon(
                                                Icon::new(IconName::Terminal)
                                                    .xsmall()
                                                    .text_color(theme.muted_foreground),
                                            )
                                            .on_click(cx.listener(move |this, _, _, _| {
                                                this.open_in_terminal(p_term.clone());
                                            })),
                                        )
                                        .child(
                                            Button::new(named_id(SharedString::from(format!(
                                                "root-finder:{index}"
                                            ))))
                                            .accessibility_id(format!(
                                                "tuka.inspector.context.root.{index}.finder"
                                            ))
                                            .accessibility_label(if cfg!(target_os = "windows") {
                                                format!("在资源管理器中打开 {short_path}")
                                            } else {
                                                format!("在访达中打开 {short_path}")
                                            })
                                            .tooltip(if cfg!(target_os = "windows") {
                                                "在资源管理器中打开"
                                            } else {
                                                "在访达中打开"
                                            })
                                            .ghost()
                                            .xsmall()
                                            .icon(
                                                Icon::new(IconName::ExternalLink)
                                                    .xsmall()
                                                    .text_color(theme.muted_foreground),
                                            )
                                            .on_click(cx.listener(move |this, _, _, _| {
                                                this.open_in_finder(p_finder.clone());
                                            })),
                                        )
                                        .child(
                                            Button::new(named_id(SharedString::from(format!(
                                                "root-copy:{index}"
                                            ))))
                                            .accessibility_id(format!(
                                                "tuka.inspector.context.root.{index}.copy"
                                            ))
                                            .accessibility_label(format!(
                                                "复制目录路径 {short_path}"
                                            ))
                                            .tooltip(if is_copied {
                                                "已复制路径"
                                            } else {
                                                "复制路径"
                                            })
                                            .ghost()
                                            .xsmall()
                                            .icon(
                                                Icon::new(if is_copied {
                                                    IconName::CircleCheck
                                                } else {
                                                    IconName::Copy
                                                })
                                                .xsmall()
                                                .text_color(if is_copied {
                                                    theme.success
                                                } else {
                                                    theme.muted_foreground
                                                }),
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.copy_with_feedback(
                                                    copy_key.clone(),
                                                    p_copy.clone(),
                                                    cx,
                                                );
                                            })),
                                        ),
                                ),
                        )
                        .child(
                            a11y_label(named_id(format!("insp-root:{index}:path")), short_path)
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.muted_foreground)
                                .truncate(),
                        ),
                );
            }
            panel = panel.child(roots_list);
        }

        // AGENTS.md / TUKA.md rules
        let rule_count = self.workspace.context.instructions.len();
        panel = panel.child(
            h_flex()
                .justify_between()
                .items_center()
                .pt_1()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(IconName::BookOpen)
                                .xsmall()
                                .text_color(theme.muted_foreground),
                        )
                        .child(
                            a11y_heading_with(
                                "inspector-rules-heading",
                                3,
                                format!("工作区规则，共 {rule_count} 条"),
                                format!("工作区规则 · {rule_count}"),
                            )
                            .text_xs()
                            .font_semibold(),
                        ),
                )
                .child(
                    Button::new("refresh-context")
                        .accessibility_id("tuka.inspector.context.refresh")
                        .accessibility_label("刷新工作区规则与本地技能")
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(IconName::RefreshCw).xsmall())
                        .on_click(cx.listener(|this, _, _, cx| this.refresh_workspace(cx))),
                ),
        );

        if self.workspace.context.instructions.is_empty() {
            panel = panel.child(
                a11y_status(
                    "inspector-rules-empty",
                    "未发现根级 AGENTS.md / TUKA.md 规则",
                    "未发现根级 AGENTS.md / TUKA.md 规则",
                )
                .text_xs()
                .text_color(theme.muted_foreground),
            );
        } else {
            let mut rules_list = v_flex()
                .id("inspector-rules-list")
                .accessibility_id("tuka.inspector.context.rules")
                .role(Role::List)
                .aria_label("已加载规则文件")
                .gap_2();
            for (idx, rule) in self.workspace.context.instructions.iter().enumerate() {
                rules_list = rules_list.child(
                    v_flex()
                        .id(named_id(format!("insp-rule:{idx}")))
                        .role(Role::ListItem)
                        .aria_position_in_set(idx)
                        .aria_size_of_set(rule_count)
                        .gap_1()
                        .px_3()
                        .py_2()
                        .rounded(px(10.))
                        .border_1()
                        .border_color(card_border)
                        .bg(theme.popover)
                        .child(
                            a11y_label(
                                named_id(format!("insp-rule:{idx}:path")),
                                abbreviate_home(&rule.path),
                            )
                            .text_xs()
                            .font_medium()
                            .font_family(theme.mono_font_family.clone())
                            .truncate(),
                        )
                        .child(
                            a11y_label(
                                named_id(format!("insp-rule:{idx}:scope")),
                                format!("范围：{}", abbreviate_home(&rule.scope)),
                            )
                            .text_xs()
                            .text_color(theme.muted_foreground),
                        ),
                );
            }
            panel = panel.child(rules_list);
        }

        // Local skills
        let skill_count = self.workspace.context.skills.len();
        panel = panel.child(
            h_flex()
                .items_center()
                .gap_1p5()
                .pt_1()
                .child(
                    Icon::new(IconName::Sparkles)
                        .xsmall()
                        .text_color(theme.muted_foreground),
                )
                .child(
                    a11y_heading_with(
                        "inspector-skills-heading",
                        3,
                        format!("本地技能，共 {skill_count} 个"),
                        format!("本地技能 · {skill_count}"),
                    )
                    .text_xs()
                    .font_semibold(),
                ),
        );

        if !self.workspace.context.skills.is_empty() {
            let mut skills_list = v_flex()
                .id("inspector-skills-list")
                .accessibility_id("tuka.inspector.context.skills")
                .role(Role::List)
                .aria_label("本地技能列表")
                .gap_1p5();
            let skill_hover_bg = theme.secondary.opacity(0.75);
            for (idx, skill) in self.workspace.context.skills.iter().enumerate() {
                let key = skill.path.clone();
                let key_kb = key.clone();
                let expanded = self.expanded_skills.contains(&key);
                let skill_ref = format!("请读取并使用技能 {} ({})：", skill.name, skill.path);
                let mut row = v_flex()
                    .id(named_id(format!("insp-skill:{idx}")))
                    .role(Role::ListItem)
                    .aria_position_in_set(idx)
                    .aria_size_of_set(skill_count)
                    .gap_1p5()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(card_border)
                    .bg(theme.popover)
                    .px_2()
                    .py_1p5()
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .gap_1p5()
                            .child(
                                h_flex()
                                    .id(named_id(SharedString::from(format!(
                                        "context-skill:{idx}:{key}"
                                    ))))
                                    .accessibility_id(format!(
                                        "tuka.inspector.context.skill.{idx}.toggle"
                                    ))
                                    .role(Role::Button)
                                    .aria_label(format!("技能 {}", skill.name))
                                    .aria_expanded(expanded)
                                    .focusable()
                                    .tab_stop(true)
                                    .cursor_pointer()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .justify_start()
                                    .gap_1p5()
                                    .px_1p5()
                                    .py_1()
                                    .rounded(px(6.))
                                    .hover(move |s| s.bg(skill_hover_bg))
                                    .text_xs()
                                    .font_medium()
                                    .text_color(theme.foreground)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if !this.expanded_skills.remove(&key) {
                                            this.expanded_skills.insert(key.clone());
                                        }
                                        cx.notify();
                                    }))
                                    .on_key_down(cx.listener(move |this, event, _, cx| {
                                        if is_activation_key(event) {
                                            cx.stop_propagation();
                                            if !this.expanded_skills.remove(&key_kb) {
                                                this.expanded_skills.insert(key_kb.clone());
                                            }
                                            cx.notify();
                                        }
                                    }))
                                    .child(
                                        Icon::new(if expanded {
                                            IconName::ChevronDown
                                        } else {
                                            IconName::ChevronRight
                                        })
                                        .xsmall()
                                        .text_color(theme.muted_foreground),
                                    )
                                    .child(div().flex_1().min_w_0().truncate().child(skill.name.clone())),
                            )
                            .child(
                                Button::new(named_id(SharedString::from(format!(
                                    "use-skill:{idx}:{}",
                                    skill.name
                                ))))
                                .accessibility_id(format!("tuka.inspector.context.skill.{idx}.use"))
                                .accessibility_label(format!("在指令中引用技能 {}", skill.name))
                                .tooltip("插入技能引用到输入框")
                                .secondary()
                                .xsmall()
                                .label("引用")
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.pending_composer_insert = Some(skill_ref.clone());
                                        cx.notify();
                                    },
                                )),
                            ),
                    );
                if expanded {
                    row = row
                        .child(
                            a11y_label(
                                named_id(format!("insp-skill:{idx}:desc")),
                                skill.description.clone(),
                            )
                            .text_xs()
                            .text_color(theme.muted_foreground),
                        )
                        .child(
                            a11y_label(
                                named_id(format!("insp-skill:{idx}:path")),
                                abbreviate_home(&skill.path),
                            )
                            .text_xs()
                            .font_family(theme.mono_font_family.clone())
                            .text_color(theme.muted_foreground),
                        );
                }
                skills_list = skills_list.child(row);
            }
            panel = panel.child(skills_list);
        }

        for (idx, warning) in self.workspace.context.warnings.iter().enumerate() {
            panel = panel.child(
                a11y_alert(named_id(format!("insp-warning:{idx}")), warning.clone())
                    .p_2()
                    .rounded_md()
                    .bg(theme.danger.opacity(0.1))
                    .text_xs()
                    .text_color(theme.danger),
            );
        }
        panel
    }

    fn render_touched_files_tab(
        &self,
        touched: &[crate::state::session_vm::TouchedFileItem],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let mut col = v_flex()
            .id("inspector-touched-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_3()
            .gap_2();

        if touched.is_empty() {
            let empty_msg = "当前任务尚未修改任何文件。";
            let card_border = crate::ui::theme::subtle_card_border(self.is_dark);
            return col.child(
                v_flex()
                    .id("inspector-touched-empty")
                    .role(Role::Status)
                    .aria_label(empty_msg)
                    .p_5()
                    .gap_2p5()
                    .items_center()
                    .rounded(px(12.))
                    .border_1()
                    .border_color(card_border)
                    .bg(theme.popover)
                    .shadow_xs()
                    .child(
                        h_flex()
                            .size(px(38.))
                            .justify_center()
                            .items_center()
                            .rounded(px(10.))
                            .bg(theme.muted)
                            .border_1()
                            .border_color(card_border)
                            .child(
                                Icon::new(IconName::FilePen)
                                    .small()
                                    .text_color(theme.muted_foreground),
                            ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .text_color(theme.foreground)
                            .child("暂无本轮改动文件"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(empty_msg),
                    ),
            );
        }

        let touched_count = touched.len();
        let mut list = v_flex()
            .id("inspector-touched-list")
            .accessibility_id("tuka.inspector.touched.list")
            .role(Role::List)
            .aria_label("本轮已修改文件列表")
            .gap_2();

        let ws_root_norm = self
            .workspace
            .context
            .roots
            .first()
            .map(String::as_str)
            .unwrap_or("")
            .trim_end_matches(['/', '\\']);
        for (idx, item) in touched.iter().enumerate() {
            let p_diff = item.path.clone();
            let p_copy = item.path.clone();
            let full_path = item.path.clone();
            let (filename, raw_parent_dir) = split_filename_dir(&item.path);
            let short_dir = if raw_parent_dir.is_empty() {
                String::new()
            } else if !ws_root_norm.is_empty()
                && let Some(rel) = raw_parent_dir
                    .strip_prefix(ws_root_norm)
                    .map(|s| s.trim_start_matches(['/', '\\']))
            {
                if rel.is_empty() {
                    ".".to_string()
                } else {
                    rel.to_string()
                }
            } else {
                abbreviate_home(raw_parent_dir)
            };
            let (label, icon, badge_color) = crate::ui::chat_view::file_op_style(item.op, cx);
            let op_badge = if item.count > 1 {
                format!("{label} ×{}", item.count)
            } else {
                label.to_string()
            };
            list = list.child(
                h_flex()
                    .id(named_id(format!("insp-touched:{idx}")))
                    .role(Role::ListItem)
                    .aria_position_in_set(idx)
                    .aria_size_of_set(touched_count)
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .p_2()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(crate::ui::theme::subtle_card_border(self.is_dark))
                    .bg(theme.background)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .flex_1()
                            .min_w_0()
                            .child(Icon::new(icon).xsmall().text_color(badge_color))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .min_w_0()
                                            .child(
                                                a11y_label_with(
                                                    named_id(format!("insp-touched:{idx}:name")),
                                                    item.path.clone(),
                                                    filename.to_string(),
                                                )
                                                .flex_1()
                                                .min_w_0()
                                                .text_xs()
                                                .font_medium()
                                                .font_family(theme.mono_font_family.clone())
                                                .text_color(theme.foreground)
                                                .tooltip(move |window, cx| {
                                                    Tooltip::new(full_path.clone())
                                                        .build(window, cx)
                                                })
                                                .truncate(),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .px_1p5()
                                                    .py_px()
                                                    .rounded_full()
                                                    .bg(badge_color.opacity(0.12))
                                                    .text_size(gpui::rems(10.5 / typography::REM_BASE_PX))
                                                    .font_medium()
                                                    .text_color(badge_color)
                                                    .child(op_badge),
                                            ),
                                    )
                                    .when(!short_dir.is_empty(), |col| {
                                        col.child(
                                            a11y_label(
                                                named_id(format!("insp-touched:{idx}:meta")),
                                                short_dir.clone(),
                                            )
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .truncate(),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_0p5()
                            .flex_shrink_0()
                            .child(
                                Button::new(named_id(SharedString::from(format!("tf-diff:{idx}"))))
                                    .accessibility_id(format!("tuka.inspector.touched.{idx}.diff"))
                                    .accessibility_label(format!("查看 {} 的 Diff", item.path))
                                    .ghost()
                                    .xsmall()
                                    .label("Diff")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.load_file_diff(p_diff.clone(), cx);
                                    })),
                            )
                            .child(
                                copy_button(
                                    format!("tf-cp:{idx}:{}", item.path),
                                    p_copy,
                                    "复制文件路径",
                                    None,
                                    cx,
                                )
                                .accessibility_id(format!("tuka.inspector.touched.{idx}.copy")),
                            ),
                    ),
            );
        }
        col = col.child(list);
        col
    }

    fn render_task_list(
        &self,
        scope: TaskListScope,
        row_id_prefix: &str,
        show_project_subtitle: bool,
        excluded_ids: &HashSet<String>,
        override_items: Option<Vec<SessionListItem>>,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let ring = theme.ring;
        let is_dark = self.is_dark;
        let quiet = crate::ui::theme::quiet_text(is_dark);
        let card_border = crate::ui::theme::subtle_card_border(is_dark);
        let tasks = self.task_lists.get(&scope);
        let search_query_active = matches!(scope, TaskListScope::Search);
        let project = match &scope {
            TaskListScope::Project(id) => Some(id.clone()),
            _ => None,
        };
        let has_excluded_project_items = project.as_deref().is_some_and(|project_id| {
            self.task_lists
                .values()
                .flat_map(|list| &list.page.sessions)
                .chain(self.active_session_cache.values())
                .any(|item| {
                    item.project_id == project_id && excluded_ids.contains(&item.id)
                })
        });
        let source_items = override_items.as_deref().unwrap_or_else(|| {
            tasks
                .map(|tasks| tasks.page.sessions.as_slice())
                .unwrap_or_default()
        });
        let sessions: Vec<_> = source_items
            .iter()
            .filter(|item| {
                !self.deleting_sessions.contains(&item.id) && !excluded_ids.contains(&item.id)
            })
            .collect();
        let show_all = tasks.is_some_and(|tasks| tasks.show_all);
        let project_controls = if override_items.is_none() && matches!(&scope, TaskListScope::Project(_)) {
            Some(sidebar_model::task_list_controls(
                sessions.len(),
                tasks.is_some_and(|tasks| !tasks.page.next_cursor.is_empty()),
                PROJECT_TASK_PREVIEW_LIMIT,
                tasks.map(|tasks| tasks.visible_limit).unwrap_or_default(),
            ))
        } else {
            None
        };
        let preview_limit = if override_items.is_some() {
            usize::MAX
        } else {
            match &scope {
                TaskListScope::Project(_) => PROJECT_TASK_PREVIEW_LIMIT,
                TaskListScope::Global => FLAT_TASK_PREVIEW_LIMIT,
                TaskListScope::Search | TaskListScope::Pinned | TaskListScope::Unread => {
                    TASK_PREVIEW_LIMIT
                }
            }
        };
        let total_sessions = if let Some(controls) = project_controls {
            controls.visible_count
        } else if show_all {
            sessions.len()
        } else {
            sessions.len().min(preview_limit)
        };
        let suffix = format!(".{row_id_prefix}");

        let mut list = v_flex()
            .id(named_id(format!("sidebar-sessions{suffix}")))
            .accessibility_id(format!("tuka.sidebar.sessions{suffix}"))
            .role(Role::List)
            .aria_label("开发任务列表")
            .w_full()
            .flex_shrink_0()
            .gap_0p5();

        let active_session_id = self
            .loading_session_id
            .as_deref()
            .unwrap_or(self.current_vm.session_id.as_str());
        for (idx, item) in sessions.iter().copied().take(total_sessions).enumerate() {
            let active = self.active_page == ActivePage::Chat && active_session_id == item.id;
            let is_running = self.running_sessions.contains(&item.id);
            let waiting_answer = self.pending_questions.contains_key(&item.id);
            let sid_open_click = item.id.clone();
            let sid_open_key = item.id.clone();
            let pinned = item.pinned;
            let title = if item.title.is_empty() {
                "新对话".to_string()
            } else {
                item.title.clone()
            };

            let badge = match item.source.as_str() {
                "feishu" => Some("飞书"),
                "weixin" => Some("微信"),
                "schedule" => Some("定时"),
                _ => None,
            };

            let mut meta_parts = Vec::new();
            if waiting_answer {
                meta_parts.push("等待回复".to_string());
            } else if is_running {
                meta_parts.push("运行中".to_string());
            }
            if let Some(b) = badge {
                meta_parts.push(format!("来源：{b}"));
            }
            if !item.model.is_empty() {
                meta_parts.push(format!("模型：{}", self.chat_models.label(&item.model)));
            }
            let project_name = show_project_subtitle.then(|| {
                self.projects
                    .iter()
                    .find(|p| p.id == item.project_id)
                    .map(|p| p.name.as_str())
                    .unwrap_or(if item.project_id.is_empty() {
                        "默认工作区"
                    } else {
                        "未知项目"
                    })
            });
            if let Some(name) = project_name {
                meta_parts.push(name.to_string());
            }
            if pinned {
                meta_parts.push("已置顶".into());
            }
            if item.unread {
                meta_parts.push("未读".into());
            }
            let rel_time = format_relative_time(&item.updated_at);
            if !rel_time.is_empty() {
                meta_parts.push(rel_time.clone());
            }
            let spoken_meta = meta_parts.join("，");

            // Keep rows uniform single-line height by default; only show a second line
            // when "merge projects" is enabled so project context stays visible.
            let mut sub_row = h_flex().gap_1p5().min_w_0().items_center().pt_0p5();
            if let Some(name) = project_name {
                sub_row = sub_row.child(
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(quiet)
                        .child(name.to_owned()),
                );
            }
            let has_sub = project_name.is_some();

            let mut open =
                v_flex()
                    .id(named_id(format!("sess:{row_id_prefix}:{}", item.id)))
                    .accessibility_id(format!("tuka.sidebar.session.{}", item.id))
                    .role(Role::ListItem)
                    .aria_label(title.clone())
                    .aria_selected(active)
                    .aria_position_in_set(idx)
                    .aria_size_of_set(total_sessions)
                    .focusable()
                    .tab_stop(true)
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .pl_2()
                    .pr_1()
                    .py_1()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.transparent)
                    .focus_visible(move |s| s.border_color(ring))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.load_session(sid_open_click.clone(), cx)
                    }))
                    .on_key_down(cx.listener(move |this, event, _, cx| {
                        if is_activation_key(event) {
                            cx.stop_propagation();
                            this.load_session(sid_open_key.clone(), cx);
                        }
                    }));
            if !spoken_meta.is_empty() {
                open = open.aria_description(spoken_meta);
            }

            let full_title = title.clone();
            let mut title_row = h_flex().min_w_0().items_center().gap_1p5();
            if item.unread {
                title_row = title_row.child(
                    div()
                        .size(px(6.))
                        .rounded_full()
                        .flex_shrink_0()
                        .bg(theme.ring),
                );
            }
            if pinned && scope != TaskListScope::Pinned {
                title_row = title_row.child(
                    Icon::new(IconName::Pin)
                        .size(px(11.5))
                        .text_color(theme.muted_foreground.opacity(0.8)),
                );
            }
            title_row = title_row.child(
                div()
                    .id(named_id(format!(
                        "session-title:{row_id_prefix}:{}",
                        item.id
                    )))
                    .tooltip(move |window, cx| Tooltip::new(full_title.clone()).build(window, cx))
                    .flex_1()
                    .min_w_0()
                    .text_size(typography::SIDEBAR_ITEM)
                    .font_weight(gpui::FontWeight::NORMAL)
                    .text_color(if active || item.unread {
                        theme.foreground
                    } else {
                        theme.foreground.opacity(0.84)
                    })
                    .truncate()
                    .child(title.clone()),
            );
            if let Some(b) = badge {
                let (badge_icon, badge_tip, badge_colors) = match item.source.as_str() {
                    "feishu" => (
                        IconName::MessageSquare,
                        "来自飞书",
                        crate::ui::theme::feishu_badge_colors(is_dark),
                    ),
                    "weixin" => (
                        IconName::MessageSquare,
                        "来自微信",
                        crate::ui::theme::weixin_badge_colors(is_dark),
                    ),
                    _ => (
                        IconName::Clock,
                        "定时任务",
                        crate::ui::theme::schedule_badge_colors(is_dark),
                    ),
                };
                title_row = title_row.child(
                    h_flex()
                        .id(named_id(format!("sess-src:{row_id_prefix}:{}", item.id)))
                        .tooltip(move |window, cx| Tooltip::new(badge_tip).build(window, cx))
                        .size(px(18.))
                        .flex_shrink_0()
                        .justify_center()
                        .items_center()
                        .rounded(px(5.))
                        .border_1()
                        .border_color(badge_colors.border)
                        .bg(badge_colors.bg)
                        .aria_label(b)
                        .child(
                            Icon::new(badge_icon)
                                .size(px(11.5))
                                .text_color(badge_colors.fg),
                        ),
                );
            }

            let row_group: SharedString = format!("sess-row:{row_id_prefix}:{}", item.id).into();
            // Only the button's own focus should reveal it. An ancestor can have
            // focus across the entire sidebar, including every session row.
            let menu_id = named_id(format!("task-menu:{row_id_prefix}:{}", item.id));
            let menu_focus = window.with_global_id(menu_id.clone(), |id, window| {
                window.with_element_state(id, |prior: Option<FocusHandle>, _| {
                    let handle = prior.unwrap_or_else(|| cx.focus_handle());
                    (handle.clone(), handle)
                })
            });
            let menu_focused = menu_focus.is_focused(window);
            let has_status_trailing = waiting_answer || is_running;
            let trailing = if waiting_answer {
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py_px()
                    .rounded_full()
                    .bg(theme.warning.opacity(0.16))
                    .text_size(typography::META)
                    .font_medium()
                    .text_color(theme.warning)
                    .child("待回复")
                    .into_any_element()
            } else if is_running {
                div()
                    .flex_shrink_0()
                    .pr_0p5()
                    .child(Spinner::new().xsmall().color(theme.primary))
                    .into_any_element()
            } else {
                h_flex()
                    .flex_shrink_0()
                    .min_w_5()
                    .justify_end()
                    .text_size(typography::META)
                    .text_color(quiet.opacity(0.8))
                    .when(menu_focused, |s| s.invisible())
                    .group_hover(row_group.clone(), |s| s.invisible())
                    .child(rel_time)
                    .into_any_element()
            };

            let menu_button = Button::new(menu_id)
                .track_focus(&menu_focus)
                .accessibility_id(format!("tuka.sidebar.session.{}.menu", item.id))
                .accessibility_label(format!("任务操作：{title}"))
                .tooltip("任务操作")
                .ghost()
                .xsmall()
                .icon(Icon::new(IconName::Ellipsis).xsmall())
                .dropdown_menu({
                    let app = cx.weak_entity();
                    let item = (*item).clone();
                    move |menu, _, _| populate_session_popup_menu(menu, app.clone(), item.clone())
                });

            let menu_slot = h_flex()
                .flex_shrink_0()
                .when(!has_status_trailing, |slot| {
                    slot.absolute().right(px(4.)).top_0().bottom_0().items_center()
                })
                .opacity(if menu_focused { 1.0 } else { 0.0 })
                .group_hover(row_group.clone(), |s| s.opacity(0.95))
                .child(menu_button);

            let mut row_el = h_flex()
                .id(named_id(format!(
                    "session-context:{row_id_prefix}:{}",
                    item.id
                )))
                .group(row_group)
                .relative()
                .w_full()
                .items_center()
                .when(has_status_trailing, |row| row.pr_1())
                .when(!has_status_trailing, |row| row.pr_2())
                .rounded(px(8.))
                .border_1()
                .border_color(if active {
                    card_border
                } else {
                    theme.transparent
                })
                .bg(if active {
                    theme.popover
                } else {
                    theme.transparent
                })
                .hover(|s| {
                    if active {
                        s.bg(theme.popover)
                    } else {
                        s.bg(theme.popover.opacity(0.6))
                    }
                })
                .child(open.child(title_row).children(has_sub.then_some(sub_row)))
                .child(trailing)
                .child(menu_slot);
            if active {
                row_el = row_el.shadow_xs().child(
                    div()
                        .absolute()
                        .left(px(2.))
                        .top(px(5.))
                        .bottom(px(5.))
                        .w(px(2.5))
                        .rounded_full()
                        .bg(theme.primary.opacity(0.85)),
                );
            }
            let app = cx.weak_entity();
            let context_item = (*item).clone();
            let context_menu =
                move |menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
                    populate_session_popup_menu(menu, app.clone(), context_item.clone())
            };
            list = list.child(row_el.context_menu(context_menu));
        }

        if let Some(controls) = project_controls {
            if let Some(control_row) = self.render_incremental_list_controls(
                scope.clone(),
                &suffix,
                controls,
                sessions.len(),
                tasks.is_some_and(|tasks| tasks.loading_more),
                cx,
            ) {
                list = list.child(control_row);
            }
        } else if scope != TaskListScope::Global
            && override_items.is_none()
            && (sessions.len() > preview_limit
                || tasks.is_some_and(|tasks| !tasks.page.next_cursor.is_empty()))
        {
            let label = if show_all {
                "收起".to_string()
            } else {
                format!("查看全部 ({total_sessions}+)")
            };
            let click_scope = scope.clone();
            let keyboard_scope = scope.clone();
            list = list.child(
                h_flex()
                    .id(named_id(format!("task-list-size{suffix}")))
                    .accessibility_id(format!("tuka.sidebar.show-more-less{suffix}"))
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .aria_expanded(show_all)
                    .focusable()
                    .tab_stop(true)
                    .items_center()
                    .gap_1p5()
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(8.))
                    .text_size(typography::SIDEBAR_SECTION)
                    .font_weight(gpui::FontWeight::NORMAL)
                    .text_color(quiet)
                    .hover(|s| {
                        s.text_color(theme.foreground)
                            .bg(theme.popover.opacity(0.65))
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_task_list(click_scope.clone(), cx);
                    }))
                    .on_key_down(cx.listener(move |this, event, _, cx| {
                        if is_activation_key(event) {
                            cx.stop_propagation();
                            this.toggle_task_list(keyboard_scope.clone(), cx);
                        }
                    }))
                    .child(
                        Icon::new(if show_all {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        })
                        .xsmall(),
                    )
                    .child(label),
            );
        }

        if override_items.is_none()
            && sessions.is_empty()
            && matches!(&scope, TaskListScope::Search | TaskListScope::Project(_))
            && !source_items
                .iter()
                .any(|item| excluded_ids.contains(&item.id))
            && !has_excluded_project_items
            && project
                .as_deref()
                .is_none_or(|id| id == self.selected_project)
        {
            let empty_title = if tasks.is_some_and(|tasks| tasks.loading.is_some()) {
                "正在加载对话…"
            } else if search_query_active {
                "没有找到对话"
            } else if self.task_filter == TaskFilter::Archived {
                "没有归档任务"
            } else if self.task_filter == TaskFilter::Unread {
                "没有未读任务"
            } else {
                "暂无对话"
            };
            list = list.child(
                div()
                    .id(named_id(format!("sidebar-sessions-empty{suffix}")))
                    .accessibility_id(format!("tuka.sidebar.sessions.empty{suffix}"))
                    .role(Role::Status)
                    .aria_label(empty_title)
                    .px_2()
                    .py_2()
                    .text_xs()
                    .text_color(quiet)
                    .child(empty_title),
            );
        }

        list
    }

    fn render_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let ring = theme.ring;
        let is_dark = self.is_dark;
        let quiet = crate::ui::theme::quiet_text(is_dark);
        let card_border = crate::ui::theme::subtle_card_border(is_dark);
        let search_query_active = !self.search.server_query(cx).is_empty();

        let on_automations =
            self.active_page == ActivePage::Settings && self.settings_tab == SettingsTab::Schedules;
        let on_memory =
            self.active_page == ActivePage::Settings && self.settings_tab == SettingsTab::Memory;
        let on_settings = self.active_page == ActivePage::Settings && !on_automations && !on_memory;

        let (feishu_tip, feishu_color) = match self.feishu_status.state.as_str() {
            "connected" => ("飞书长连接在线", theme.success),
            "connecting" | "reconnecting" => ("飞书重连中", theme.warning),
            "error" => ("飞书连接异常", theme.danger),
            _ => ("飞书未启用", quiet),
        };
        let (weixin_tip, weixin_color) = match self.weixin_status.state.as_str() {
            "connected" => ("个人微信在线", theme.success),
            "connecting" | "reconnecting" => ("微信重连中", theme.warning),
            "paused_cooldown" => ("微信凭据过期冷却中", theme.warning),
            "error" => ("微信连接异常", theme.danger),
            _ => ("微信未连接", quiet),
        };
        let channels_tip =
            SharedString::from(format!("{feishu_tip} · {weixin_tip} · 点击管理消息渠道"));
        let channels_tip_tooltip = channels_tip.clone();
        let (browser_tip, browser_color) = if self.browser_bridge_status_unavailable {
            ("浏览器扩展状态暂不可用 · 点击查看安装指引", quiet)
        } else {
            match self.browser_bridge_connected {
                Some(true) => ("浏览器扩展已连接 · 点击查看说明", theme.success),
                Some(false) => ("浏览器扩展尚未连接 · 点击查看安装指引", theme.warning),
                None => ("正在检测浏览器扩展 · 点击查看安装指引", quiet),
            }
        };

        let (sidebar_w, _, _) = self.pane_widths();
        let hover_border = crate::ui::theme::focused_card_border(is_dark);
        let new_chat_shortcut = if cfg!(target_os = "macos") {
            "⌘N"
        } else {
            "Ctrl+N"
        };
        let mut sidebar = v_flex()
            .id("sidebar")
            .accessibility_id("tuka.sidebar")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if this.right_wb.focus_handle.contains_focused(window, cx) {
                        this.focus_handle.focus(window, cx);
                    }
                }),
            )
            .role(Role::Navigation)
            .aria_label("侧边栏导航")
            .w(px(sidebar_w))
            .flex_shrink_0()
            .h_full()
            .min_h_0()
            .bg(theme.sidebar)
            // 1. Elevated crisp white "+ New Conversation" card with subtle shortcut hint
            .child(
                div().px_2p5().pb_2().child(
                    h_flex()
                        .id("new-chat-btn")
                        .accessibility_id("tuka.sidebar.new-task")
                        .role(Role::Button)
                        .aria_label("新建对话")
                        .focusable()
                        .tab_stop(true)
                        .w_full()
                        .h(px(38.))
                        .justify_between()
                        .items_center()
                        .px_3()
                        .rounded(px(10.))
                        .bg(theme.popover)
                        .border_1()
                        .border_color(card_border)
                        .shadow_xs()
                        .text_size(typography::SIDEBAR_ITEM)
                        .font_weight(gpui::FontWeight::NORMAL)
                        .text_color(theme.foreground)
                        .focus_visible(move |s| s.border_color(ring))
                        .hover(move |s| s.bg(theme.popover).border_color(hover_border))
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.new_task_from_sidebar(window, cx);
                        }))
                        .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                            if is_activation_key(event) {
                                cx.stop_propagation();
                                this.new_task_from_sidebar(window, cx);
                            }
                        }))
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Icon::new(IconName::Plus)
                                        .small()
                                        .text_color(theme.foreground.opacity(0.78)),
                                )
                                .child("新建对话"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::NORMAL)
                                .text_color(quiet)
                                .child(new_chat_shortcut),
                        ),
                ),
            );

        // 2. Quick search is presented as a centered ⌘K / Ctrl+K overlay (see render_quick_search_overlay)

        // 3. Primary nav links: Automations (定时任务) & Memory (长期记忆)
        let mut nav_automations = h_flex()
            .id("nav-automations")
            .accessibility_id("tuka.sidebar.automations")
            .role(Role::Button)
            .aria_label("定时任务")
            .aria_selected(on_automations)
            .focusable()
            .tab_stop(true)
            .w_full()
            .items_center()
            .gap_2p5()
            .px_2p5()
            .py_2()
            .rounded(px(9.))
            .border_1()
            .border_color(if on_automations {
                card_border
            } else {
                theme.transparent
            })
            .focus_visible(move |s| s.border_color(ring))
            .bg(if on_automations {
                theme.popover
            } else {
                theme.transparent
            })
            .hover(|s| {
                if on_automations {
                    s.bg(theme.popover)
                } else {
                    s.bg(theme.popover.opacity(0.55))
                }
            })
            .cursor_pointer()
            .text_size(typography::SIDEBAR_ITEM)
            .font_weight(gpui::FontWeight::NORMAL)
            .text_color(if on_automations {
                theme.foreground
            } else {
                theme.foreground.opacity(0.86)
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.open_settings_tab(SettingsTab::Schedules, cx);
            }))
            .on_key_down(cx.listener(|this, event, _, cx| {
                if is_activation_key(event) {
                    cx.stop_propagation();
                    this.open_settings_tab(SettingsTab::Schedules, cx);
                }
            }))
            .child(
                Icon::new(IconName::Clock)
                    .small()
                    .text_color(if on_automations {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    }),
            )
            .child("定时任务");
        if on_automations {
            nav_automations = nav_automations.shadow_xs();
        }

        let mut nav_memory = h_flex()
            .id("nav-memory")
            .accessibility_id("tuka.sidebar.memory")
            .role(Role::Button)
            .aria_label("长期记忆")
            .aria_selected(on_memory)
            .focusable()
            .tab_stop(true)
            .w_full()
            .items_center()
            .gap_2p5()
            .px_2p5()
            .py_2()
            .rounded(px(9.))
            .border_1()
            .border_color(if on_memory {
                card_border
            } else {
                theme.transparent
            })
            .focus_visible(move |s| s.border_color(ring))
            .bg(if on_memory {
                theme.popover
            } else {
                theme.transparent
            })
            .hover(|s| {
                if on_memory {
                    s.bg(theme.popover)
                } else {
                    s.bg(theme.popover.opacity(0.55))
                }
            })
            .cursor_pointer()
            .text_size(typography::SIDEBAR_ITEM)
            .font_weight(gpui::FontWeight::NORMAL)
            .text_color(if on_memory {
                theme.foreground
            } else {
                theme.foreground.opacity(0.86)
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.open_settings_tab(SettingsTab::Memory, cx);
            }))
            .on_key_down(cx.listener(|this, event, _, cx| {
                if is_activation_key(event) {
                    cx.stop_propagation();
                    this.open_settings_tab(SettingsTab::Memory, cx);
                }
            }))
            .child(Icon::new(IconName::Brain).small().text_color(if on_memory {
                theme.foreground
            } else {
                theme.muted_foreground
            }))
            .child("长期记忆");
        if on_memory {
            nav_memory = nav_memory.shadow_xs();
        }

        let settings_tip = if cfg!(target_os = "macos") {
            "打开设置 (⌘,)"
        } else {
            "打开设置 (Ctrl+,)"
        };
        let mut settings_nav = h_flex()
            .id("open-settings-btn")
            .accessibility_id("tuka.sidebar.settings")
            .role(Role::Button)
            .aria_label(if cfg!(target_os = "macos") {
                "设置，快捷键 Command 逗号"
            } else {
                "设置，快捷键 Ctrl 逗号"
            })
            .aria_selected(on_settings)
            .tooltip(move |window, cx| Tooltip::new(settings_tip).build(window, cx))
            .focusable()
            .tab_stop(true)
            .h(px(28.))
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_1p5()
            .px_2()
            .rounded(px(7.))
            .border_1()
            .border_color(if on_settings {
                card_border
            } else {
                theme.transparent
            })
            .focus_visible(move |s| s.border_color(ring))
            .bg(if on_settings {
                theme.popover
            } else {
                theme.transparent
            })
            .hover(|s| {
                if on_settings {
                    s.bg(theme.popover)
                } else {
                    s.bg(theme.popover.opacity(0.65))
                }
            })
            .cursor_pointer()
            .text_size(typography::SIDEBAR_ITEM)
            .font_weight(gpui::FontWeight::NORMAL)
            .text_color(if on_settings {
                theme.foreground
            } else {
                theme.foreground.opacity(0.84)
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.open_settings_tab(SettingsTab::Models, cx);
            }))
            .on_key_down(cx.listener(|this, event, _, cx| {
                if is_activation_key(event) {
                    cx.stop_propagation();
                    this.open_settings_tab(SettingsTab::Models, cx);
                }
            }))
            .child(
                Icon::new(IconName::Settings)
                    .xsmall()
                    .text_color(if on_settings {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    }),
            )
            .child("设置");
        if on_settings {
            settings_nav = settings_nav.shadow_xs();
        }

        sidebar = sidebar
            .child(
                v_flex()
                    .px_2()
                    .pb_2()
                    .gap_0p5()
                    .border_b_1()
                    .border_color(theme.border.opacity(0.65))
                    .child(nav_automations)
                    .child(nav_memory),
            )
            // 4. Projects & Conversations
            .when(self.task_filter != TaskFilter::Active, |sidebar| {
                let filter_label = match self.task_filter {
                    TaskFilter::Active => "",
                    TaskFilter::Unread => "未读",
                    TaskFilter::Archived => "已归档",
                };
                    sidebar.child(
                    h_flex()
                        .px_3()
                        .py_1()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(format!("当前筛选：{filter_label}")),
                        )
                        .child(
                        Button::new("clear-session-filters")
                            .ghost()
                            .xsmall()
                                .label("重置")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_task_filter(TaskFilter::Active, cx);
                            })),
                        ),
                    )
            })
            .child(if search_query_active {
                div()
                    .id("global-search-results")
                    .flex_1()
                    .min_h_0()
                    .px_2()
                    .overflow_y_scrollbar()
                    .child(self.render_task_list(
                        TaskListScope::Search,
                        "search",
                        true,
                        &HashSet::new(),
                        None,
                        window,
                        cx,
                    ))
                    .into_any_element()
            } else {
                self.render_project_navigation(window, cx).into_any_element()
            })
            // 5. Pinned bottom Settings footer + subtle status indicators & theme switch
            .child(
                h_flex()
                    .id("sidebar-footer")
                    .w_full()
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .px_2()
                    .pt_1p5()
                    .pb_1()
                    .gap_0p5()
                    .border_t_1()
                    .border_color(theme.border.opacity(0.55))
                    .child(settings_nav)
                    .child(
                        h_flex()
                            .items_center()
                            .flex_shrink_0()
                            .gap_0p5()
                            .when(
                                !(self.api.remote.is_some()
                                    && self.api.caps().mode == "headless"),
                                |footer| {
                                    footer.child(
                                        h_flex()
                                            .id("sidebar-browser-status")
                                            .accessibility_id("tuka.statusbar.browser")
                                            .role(Role::Button)
                                            .aria_label(browser_tip)
                                            .tooltip(move |window, cx| {
                                                Tooltip::new(browser_tip).build(window, cx)
                                            })
                                            .focusable()
                                            .tab_stop(true)
                                            .h(px(28.))
                                            .px_1p5()
                                            .gap_1()
                                            .justify_center()
                                            .items_center()
                                            .rounded(px(7.))
                                            .hover(move |s| s.bg(theme.popover.opacity(0.75)))
                                            .cursor_pointer()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.open_settings_tab(SettingsTab::Browser, cx);
                                            }))
                                            .on_key_down(cx.listener(|this, event, _, cx| {
                                                if is_activation_key(event) {
                                                    cx.stop_propagation();
                                                    this.open_settings_tab(
                                                        SettingsTab::Browser,
                                                        cx,
                                                    );
                                                }
                                            }))
                                            .child(
                                                div()
                                                    .size(px(6.))
                                                    .rounded_full()
                                                    .bg(browser_color),
                                            )
                                            .child(
                                                div()
                                                    .text_size(typography::META)
                                                    .text_color(theme.muted_foreground)
                                                    .child("插件"),
                                            ),
                                    )
                                },
                            )
                            .child(
                                h_flex()
                                    .id("sidebar-channels-status")
                                    .accessibility_id("tuka.statusbar.channels")
                                    .role(Role::Button)
                                    .aria_label(channels_tip)
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(channels_tip_tooltip.clone()).build(window, cx)
                                    })
                                    .focusable()
                                    .tab_stop(true)
                                    .h(px(28.))
                                    .px_1p5()
                                    .gap_1()
                                    .justify_center()
                                    .items_center()
                                    .rounded(px(7.))
                                    .hover(move |s| s.bg(theme.popover.opacity(0.75)))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_settings_tab(SettingsTab::Channels, cx);
                                    }))
                                    .on_key_down(cx.listener(|this, event, _, cx| {
                                        if is_activation_key(event) {
                                            cx.stop_propagation();
                                            this.open_settings_tab(SettingsTab::Channels, cx);
                                        }
                                    }))
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap(px(2.5))
                                            .child(
                                                div()
                                                    .size(px(6.))
                                                    .rounded_full()
                                                    .bg(feishu_color),
                                            )
                                            .child(
                                                div()
                                                    .size(px(6.))
                                                    .rounded_full()
                                                    .bg(weixin_color),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(typography::META)
                                            .text_color(theme.muted_foreground)
                                            .child("渠道"),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .id("theme-toggle-btn")
                                    .accessibility_id("tuka.statusbar.theme-toggle")
                                    .role(Role::Button)
                                    .aria_label(if is_dark {
                                        "切换到浅色主题"
                                    } else {
                                        "切换到深色主题"
                                    })
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(if is_dark {
                                            "切换到浅色模式"
                                        } else {
                                            "切换到深色模式"
                                        })
                                        .build(window, cx)
                                    })
                                    .focusable()
                                    .tab_stop(true)
                                    .size(px(28.))
                                    .justify_center()
                                    .items_center()
                                    .rounded(px(7.))
                                    .hover(move |s| s.bg(theme.popover.opacity(0.75)))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.set_theme(!this.is_dark, window, cx)
                                    }))
                                    .on_key_down(cx.listener(|this, event, window, cx| {
                                        if is_activation_key(event) {
                                            cx.stop_propagation();
                                            this.set_theme(!this.is_dark, window, cx);
                                        }
                                    }))
                                    .child(
                                        Icon::new(if is_dark {
                                            IconName::Sun
                                        } else {
                                            IconName::Moon
                                        })
                                        .xsmall()
                                        .text_color(theme.muted_foreground),
                                    ),
                            ),
                    ),
            );

        sidebar
    }

    fn work_handler(&self, cx: &Context<Self>) -> OnWorkAction {
        self.work_handler_for(&self.current_vm.session_id, cx)
    }

    fn work_handler_for(&self, sid: &str, cx: &Context<Self>) -> OnWorkAction {
        let sid = sid.to_owned();
        let work_entity = cx.entity();
        let work_session = self.current_vm.session_id.clone();
        Rc::new(move |action, key, window, cx| {
            work_entity.update(cx, |this, cx| {
                if this.current_vm.session_id == work_session && !this.session_loading {
                    this.handle_work_action(&sid, action, key, window, cx);
                }
            });
        })
    }
    fn work_preview(cx: &Context<Self>) -> OnPreviewImage {
        let e10 = cx.entity();
        let e10_prewarm = e10.clone();
        OnPreviewImage::new(
            move |key, fallback, cx| {
                e10.update(cx, |this, cx| {
                    this.open_conversation_image(key, fallback, cx);
                });
            },
            move |source, cx| {
                e10_prewarm.update(cx, |this, cx| {
                    this.prewarm_preview_image(source, ImageGallerySource::Session, cx);
                });
            },
        )
    }
    fn run_notice_element(&self, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        let theme = cx.theme();
        self.run_notices
            .get(&self.current_vm.session_id)
            .map(|message| {
                chat_content_column()
                    .pb_4()
                    .child(
                        h_flex()
                            .id("run-termination")
                            .role(Role::Alert)
                            .w_full()
                            .px_3()
                            .py_2()
                            .gap_2()
                            .rounded_md()
                            .bg(theme.danger.opacity(0.12))
                            .child(div().flex_1().min_w_0().text_sm().child(message.clone()))
                            .when_some(
                                self.chat_models
                                    .switch_back
                                    .get(&self.current_vm.session_id)
                                    .cloned(),
                                |row, choice| {
                                    row.child(
                                        Button::new("restore-previous-model")
                                            .secondary()
                                            .xsmall()
                                            .label(format!("切回 {}", choice.id))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.chat_models.select(choice.clone());
                                                this.run_notices
                                                    .remove(&this.current_vm.session_id);
                                                this.chat_models
                                                    .switch_back
                                                    .remove(&this.current_vm.session_id);
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new("new-chat-after-switch")
                                            .secondary()
                                            .xsmall()
                                            .label("新建对话")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let provider = this.selected_model.clone();
                                                let model = this.chat_models.selection.clone();
                                                this.start_new_chat(cx);
                                                if this.current_vm.session_id.is_empty() {
                                                    this.selected_model = provider;
                                                    this.chat_models.restore(model);
                                                }
                                            })),
                                    )
                                },
                            ),
                    )
                    .into_any_element()
            })
    }

    // The callback bundle includes subagent summaries. Keep it in window state:
    // storing it on TukaApp would form a strong reference cycle with its listeners.
    fn workspace_callbacks(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Rc<ChatTimelineCallbacks> {
        if !virtual_enabled() {
            return self.timeline_callbacks(cx);
        }
        struct Cached {
            dirty: Rc<std::cell::Cell<bool>>,
            _observer: Subscription,
            value: Rc<ChatTimelineCallbacks>,
        }
        let owner = cx.entity();
        window.with_global_id("timeline-callbacks".into(), |id, window| {
            window.with_element_state(id, |last: Option<Cached>, _| {
                let mut cached = last.unwrap_or_else(|| {
                    let dirty = Rc::new(std::cell::Cell::new(false));
                    let flag = dirty.clone();
                    Cached {
                        dirty,
                        _observer: App::observe(cx, &owner, move |_, _| flag.set(true)),
                        value: self.timeline_callbacks(cx),
                    }
                });
                if cached.dirty.replace(false) {
                    cached.value = self.timeline_callbacks(cx);
                }
                (cached.value.clone(), cached)
            })
        })
    }

    fn has_side_chat_session(&self, sid: &str) -> bool {
        !sid.is_empty()
            && self
                .right_wb
                .side_chat_tabs
                .values()
                .any(|st| st.session_id.as_deref() == Some(sid))
    }

    fn collect_subagent_timeline_state(
        &self,
        sid: &str,
    ) -> (
        HashMap<(String, String), String>,
        HashMap<(String, String), SubagentLiveStats>,
        HashMap<(String, String), ReplyUsage>,
        HashMap<(String, String), SubagentCompactionStatus>,
        Option<(String, String)>,
    ) {
        if sid.is_empty() {
            return (
                HashMap::new(),
                HashMap::new(),
                HashMap::new(),
                HashMap::new(),
                None,
            );
        }
        let latest_steps = latest_agent_steps(&self.agent_steps, &self.agent_status, sid);
        let subagent_live_stats = self
            .agent_steps
            .iter()
            .filter(|((s, _, _), _)| s == sid)
            .map(|((_, inv, call), steps)| {
                let screenshot_paths = steps
                    .values()
                    .filter(|entry| is_screenshot_step(&entry.action))
                    .filter_map(|entry| {
                        entry
                            .screenshot_path
                            .as_ref()
                            .map(|p| p.to_string_lossy().trim().to_owned())
                            .filter(|s| !s.is_empty())
                    })
                    .collect();
                (
                    (inv.clone(), call.clone()),
                    SubagentLiveStats {
                        steps_count: steps.keys().next_back().copied().unwrap_or(0),
                        screenshot_paths,
                    },
                )
            })
            .collect();
        let subagent_usage = self
            .agent_usage
            .iter()
            .filter(|((s, _, _), _)| s == sid)
            .map(|((_, inv, call), usage)| ((inv.clone(), call.clone()), usage.clone()))
            .collect();
        let subagent_compaction = self
            .agent_compaction
            .iter()
            .filter(|((s, _, _), _)| s == sid)
            .map(|((_, inv, call), status)| ((inv.clone(), call.clone()), status.clone()))
            .collect();
        let selected_agent = self
            .selected_agent
            .as_ref()
            .filter(|(s, _, _)| self.inspector_visible && s == sid)
            .map(|(_, inv, call)| (inv.clone(), call.clone()));
        (
            latest_steps,
            subagent_live_stats,
            subagent_usage,
            subagent_compaction,
            selected_agent,
        )
    }

    fn timeline_callbacks(&self, cx: &Context<Self>) -> Rc<ChatTimelineCallbacks> {
        let entity = cx.entity().clone();
        let e1 = entity.clone();
        let e2 = entity.clone();
        let e3 = entity.clone();
        let e5 = entity.clone();
        let e7 = entity.clone();

        let agent_entity = entity.clone();
        let shell_entity = entity.clone();
        let bg_task_entity = entity.clone();
        let (
            latest_steps,
            subagent_live_stats,
            subagent_usage,
            subagent_compaction,
            selected_agent,
        ) = self.collect_subagent_timeline_state(&self.current_vm.session_id);
        let selected_shell = self.active_shell_call_for(&self.current_vm.session_id, cx);
        let background_tasks = self.background_task_brief_map(&self.current_vm.session_id, cx);
        let copy_entity = entity.clone();
        Rc::new(ChatTimelineCallbacks {
            on_stage_terminal: self.stage_callback(cx),
            on_work_action: self.work_handler(cx),
            latest_steps,
            subagent_live_stats,
            subagent_usage,
            subagent_compaction,
            background_tasks,
            selected_agent,
            selected_shell,
            running: self.current_vm.running,
            steps_mode: self.conversation_steps_mode,
            copied_key: cx
                .try_global::<CopyFeedback>()
                .and_then(|feedback| feedback.copied_key.clone()),
            on_copy_text: Rc::new(move |key, text, cx| {
                copy_entity.update(cx, |app, cx| {
                    app.copy_with_feedback(key, text, cx);
                });
            }),
            on_open_agent: Rc::new(move |inv, call, cx| {
                agent_entity.update(cx, |app, cx| {
                    let sid = app.current_vm.session_id.clone();
                    app.open_subagent_workbench_tab(sid, inv, call, cx);
                })
            }),
            on_cancel_subagent: {
                let app = cx.entity().clone();
                let parent = self.current_vm.session_id.clone();
                Rc::new(move |task, cx| app.update(cx, |app, cx| {
                    app.cancel_background_subagent(parent.clone(), task, cx);
                }))
            },
            on_open_shell: Some(Rc::new(move |inv, call, cx| {
                shell_entity.update(cx, |app, cx| {
                    let sid = app.current_vm.session_id.clone();
                    app.open_shell_workbench_tab(sid, inv, call, cx);
                })
            })),
            on_open_background_task: Rc::new(move |task_id, cx| {
                bg_task_entity.update(cx, |app, cx| {
                    let sid = app.current_vm.session_id.clone();
                    app.open_background_task_workbench_tab(sid, task_id, cx);
                })
            }),
            on_toggle_thinking: Rc::new(move |key, cx| {
                e1.update(cx, |this, cx| {
                    if !this.expanded_thinking.remove(&key) {
                        this.expanded_thinking.insert(key);
                    }
                    this.timeline_plan_cache.invalidate_disclosures();
                    cx.notify();
                });
            }),
            on_toggle_tool: Rc::new(move |key, cx| {
                e2.update(cx, |this, cx| {
                    if key.starts_with("todos:") {
                        this.follow_output = false;
                        if let Some(state) = &this.timeline_plan_cache.rows.state {
                            state.pause_following_tail();
                        }
                    }
                    if !this.expanded_tools.remove(&key) {
                        this.expanded_tools.insert(key);
                    }
                    this.timeline_plan_cache.invalidate_disclosures();
                    cx.notify();
                });
            }),
            on_toggle_activity: {
                let view = entity.clone();
                Rc::new(move |key, current_expansion, is_tail_range, action, cx| {
                    view.update(cx, |this, cx| {
                        toggle_activity_override(
                            &mut this.activity_overrides,
                            key,
                            current_expansion,
                            is_tail_range,
                            this.conversation_steps_mode,
                            action,
                        );
                        this.timeline_plan_cache.invalidate_activity_rows();
                        cx.notify();
                    });
                })
            },
            expanded_tools: self.expanded_tools.clone(),
            pending_call_id: self.pending_questions.get(&self.current_vm.session_id).map(
                |question| {
                    if question.call_id.is_empty() {
                        question.request_id.clone()
                    } else {
                        question.call_id.clone()
                    }
                },
            ),
            on_focus_question: {
                let view = entity.clone();
                Rc::new(move |window, cx| {
                    view.update(cx, |this, cx| {
                        this.focus_question(&this.current_vm.session_id, window, cx)
                    })
                })
            },
            on_rollback: Rc::new(move |event_id, window, cx| {
                let entity = e3.clone();
                let (sid, initial_restore) = {
                    let app = entity.read(cx);
                    let sid = app.current_vm.session_id.clone();
                    if sid.is_empty()
                        || app.compacting_sessions.contains(&sid)
                        || app.rolling_back_sessions.contains(&sid)
                    {
                        return;
                    }
                    let restore = app
                        .current_vm
                        .turns
                        .iter()
                        .find(|turn| turn.is_user() && turn.event_id == event_id)
                        .map(rollback_draft_from_turn);
                    (sid, restore)
                };
                window.open_alert_dialog(cx, move |alert, _, _| {
                    let entity = entity.clone();
                    let sid = sid.clone();
                    let event_id = event_id.clone();
                    let initial_restore = initial_restore.clone();
                    alert
                        .title("回滚到此轮？")
                        .description("此轮及后续对话和当前待发队列将被移除，正在运行的任务也会停止，本轮输入和附件将恢复到输入框（会替换当前草稿）。")
                        .confirm()
                        .ok_text("回滚")
                        .ok_variant(ButtonVariant::Danger)
                        .cancel_text("取消")
                        .on_ok(move |_, _, cx| {
                            let sid = sid.clone();
                            let event_id = event_id.clone();
                            let initial_restore = initial_restore.clone();
                            entity.update(cx, |this, cx| {
                                if this.current_vm.session_id != sid
                                    || this.compacting_sessions.contains(&sid)
                                    || this.rolling_back_sessions.contains(&sid)
                                {
                                    return;
                                }
                                let restore = this
                                    .current_vm
                                    .turns
                                    .iter()
                                    .find(|turn| turn.is_user() && turn.event_id == event_id)
                                    .map(rollback_draft_from_turn)
                                    .or(initial_restore);
                                this.rolling_back_sessions.insert(sid.clone());
                                this.message_queue.pause(&sid);
                                let was_running = this.current_vm.running;
                                if was_running {
                                    this.run_stream_gen += 1;
                                    this.cancelling_sessions.insert(sid.clone());
                                    this.set_banner("正在停止当前任务并回滚到此轮…", false, cx);
                                }
                                let api = this.api.clone();
                                let rt = this.rt.clone();
                                let sid_req = sid.clone();
                                let observed = this.shared.snapshots.0.get(&sid)
                                    .map(|s| (s.history_epoch, s.revision));
                                let task = rt.spawn(async move {
                                    let detail =
                                        api.rollback_session(&sid_req, &event_id, observed).await?;
                                    let primary_root = detail
                                        .session
                                        .workspace_roots
                                        .first()
                                        .map(String::as_str)
                                        .unwrap_or("");
                                    let mut vm = SessionViewModel::from_replay(
                                        detail.session.id.clone(),
                                        detail.session.title.clone(),
                                        detail.session.model.clone(),
                                        detail.session.source.clone(),
                                        detail.running,
                                        &detail.events,
                                    );
                                    vm.can_compact = detail.can_compact;
                                    vm.workspace_roots =
                                        detail.session.workspace_roots.clone();
                                    seed_session_image_dimensions(
                                        &detail,
                                        &vm,
                                        primary_root,
                                        &api,
                                    );
                                    Ok::<_, anyhow::Error>((detail, vm))
                                });
                                cx.spawn(async move |this, cx| {
                                    let res = task.await;
                                    let _ = this.update(cx, |this, cx| match res {
                                        Ok(Ok((detail, vm))) => {
                                            this.sync_run(&detail.session.id, cx);
                                            this.rolling_back_sessions.remove(&sid);
                                            this.running_sessions.remove(&sid);
                                            this.cancelling_sessions.remove(&sid);
                                            this.pending_steers.remove(&sid);
                                            this.message_queue.clear_session(&sid);
                                            this.run_notices.remove(&sid);
                                            resolve_pending_question_state(
                                                &mut this.pending_questions,
                                                &mut this.question_drafts,
                                                &mut this.action_banners,
                                                &sid,
                                                "",
                                            );
                                            if this.current_vm.session_id == sid {
                                                this.view_epoch += 1;
                                                this.run_stream_gen += 1;
                                                this.session_loading = false;
                                                this.loading_session_id = None;
                                                if !this.chat_models.dirty {
                                                    this.chat_models.restore(detail.chat_model);
                                                }
                                                this.selected_model = detail.session.model.clone();
                                                this.pending_read =
                                                    Some(detail.session.updated_at.clone());
                                                this.apply_session_replay(vm);
                                                for item in &detail.early_tool_results {
                                                    this.current_vm.apply_early_tool_result(
                                                        &item.invocation_id,
                                                        &item.call_id,
                                                        item.result.clone(),
                                                    );
                                                }
                                                if let Some(pq) = detail.pending_question {
                                                    this.pending_questions.insert(sid.clone(), pq);
                                                }
                                                if !detail.pending_steers.is_empty() {
                                                    this.pending_steers
                                                        .insert(sid.clone(), detail.pending_steers);
                                                }
                                                if let Some(restore) = restore {
                                                    this.pending_rollback_restore
                                                        .insert(sid.clone(), restore);
                                                }
                                                this.load_workspace(Intent::Reload, cx);
                                            } else if let Some(restore) = restore {
                                                this.drafts.insert(
                                                    sid.clone(),
                                                    (
                                                        restore.text.clone(),
                                                        restore.attachments.clone(),
                                                    ),
                                                );
                                                this.pending_rollback_restore
                                                    .insert(sid.clone(), restore);
                                            }
                                            this.load_sessions(Intent::Reload, cx);
                                            this.set_banner("已回滚到选定轮次", false, cx);
                                        }
                                        Ok(Err(err)) => {
                                            this.rolling_back_sessions.remove(&sid);
                                            this.sync_run(&sid, cx);
                                            this.cancelling_sessions.remove(&sid);
                                            if was_running && this.current_vm.session_id == sid {
                                                this.reload_session(sid.clone(), None, cx);
                                            }
                                            this.set_banner(format!("回滚失败：{err}"), true, cx);
                                        }
                                        Err(err) => {
                                            this.rolling_back_sessions.remove(&sid);
                                            this.sync_run(&sid, cx);
                                            this.cancelling_sessions.remove(&sid);
                                            if was_running && this.current_vm.session_id == sid {
                                                this.reload_session(sid.clone(), None, cx);
                                            }
                                            this.set_banner(format!("回滚失败：{err}"), true, cx);
                                        }
                                    });
                                })
                                .detach();
                            });
                            true
                        })
                });
            }),
            on_open_settings: Rc::new(move |cx| {
                e5.update(cx, |this, cx| {
                    this.open_settings_tab(SettingsTab::Models, cx);
                });
            }),
            on_inspect_file: Rc::new(move |path, cx| {
                e7.update(cx, |this, cx| {
                    this.load_file_diff(path, cx);
                });
            }),
            on_preview_image: Self::work_preview(cx),
            id_prefix: None,
            a11y_prefix: None,
            allow_rollback: true,
        })
    }

    fn chat_header(&mut self, cx: &Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let touched_count = self.timeline_plan_cache.touched_count(&self.current_vm);
        let active_proj_name = self.active_project_name();
        let chat_title = if self.current_vm.title.is_empty() {
            "新对话".to_string()
        } else {
            self.current_vm.title.clone()
        };

        // Lightweight Header Bar with crisp breadcrumb (Project / Task Title) — zero duplication with top chrome
        let header_left = h_flex()
            .items_center()
            .gap_1p5()
            .flex_1()
            .min_w_0()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .text_size(typography::CHAT_HEADER_TITLE)
                    .font_weight(gpui::FontWeight::NORMAL)
                    .text_color(theme.muted_foreground)
                    .child(Icon::new(IconName::Folder).xsmall())
                    .child(active_proj_name),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(typography::CHAT_HEADER_TITLE)
                    .text_color(crate::ui::theme::quiet_text(self.is_dark))
                    .child("/"),
            )
            .child(
                a11y_heading("chat-title", 1, chat_title)
                    .accessibility_id("tuka.chat.title")
                    .min_w_0()
                    .text_size(typography::CHAT_HEADER_TITLE)
                    .font_weight(gpui::FontWeight::NORMAL)
                    .text_color(theme.foreground)
                    .truncate(),
            );

        let mut header_right = h_flex().items_center().gap_1p5();
        if self.workspace.git.is_repo && !self.workspace.git.branch.is_empty() {
            let dirty = right_workbench::total_git_change_count(&self.workspace.git);
            header_right = header_right.child(
                Button::new("header-git-pill")
                    .accessibility_id("tuka.chat.header-git")
                    .accessibility_label(if dirty > 0 {
                        format!(
                            "Git 分支 {}，{} 处改动，点击打开变更检视器",
                            self.workspace.git.branch, dirty
                        )
                    } else {
                        format!("Git 分支 {}，点击打开变更检视器", self.workspace.git.branch)
                    })
                    .ghost()
                    .xsmall()
                    .icon(
                        Icon::new(IconName::GitBranch)
                            .xsmall()
                            .text_color(theme.muted_foreground),
                    )
                    .label(if dirty > 0 {
                        format!("{} ({dirty})", self.workspace.git.branch)
                    } else {
                        self.workspace.git.branch.clone()
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_overview(window, cx);
                    })),
            );
        }
        if touched_count > 0 {
            header_right = header_right.child(
                Button::new("header-touched-pill")
                    .accessibility_id("tuka.chat.header-touched")
                    .accessibility_label(format!("本轮已改动 {touched_count} 个文件，点击查看"))
                    .secondary()
                    .xsmall()
                    .icon(Icon::new(IconName::FilePen).xsmall())
                    .label(format!("{touched_count} 个文件"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_overview(window, cx);
                    })),
            );
        }
        if !self.current_vm.session_id.is_empty() {
            let sid_exp = self.current_vm.session_id.clone();
            header_right = header_right.child(
                Button::new("export-md-btn")
                    .accessibility_id("tuka.chat.export-md")
                    .accessibility_label("导出任务记录为 Markdown")
                    .tooltip("导出 Markdown")
                    .ghost()
                    .xsmall()
                    .icon(
                        Icon::new(IconName::Download)
                            .xsmall()
                            .text_color(theme.muted_foreground),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.export_session(sid_exp.clone(), cx);
                    })),
            );
        }

        h_flex()
            .id("chat-header")
            .role(Role::Region)
            .aria_label("任务标题栏")
            .h(px(46.))
            .flex_shrink_0()
            .justify_between()
            .items_center()
            .gap_2()
            .px_5()
            .border_b_1()
            .border_color(theme.border.opacity(0.65))
            .child(header_left)
            .child(header_right)
            .into_any_element()
    }

    pub(super) fn render_openai_account_switcher(
        &self,
        effective_model: &str,
        btn_id: SharedString,
        a11y_id: String,
        cx: &Context<Self>,
    ) -> Option<gpui::AnyElement> {
        if !self.default_use_openai_oauth() {
            return None;
        }
        self.settings.open_ai_oauth.as_ref().and_then(|oauth| {
            let badge = resolve_chatgpt_account_badge(effective_model, oauth)?;
            let accounts = oauth.accounts.clone();
            let full_label = badge.identity_label();
            let app_acct = cx.weak_entity();
            Some(
                Button::new(btn_id)
                    .accessibility_id(a11y_id)
                    .accessibility_label(format!("切换 ChatGPT 账号，当前：{full_label}"))
                    .secondary()
                    .small()
                    .rounded_full()
                    .label(badge.compact_label())
                    .dropdown_caret(true)
                    .disabled(self.openai_oauth_busy || oauth.pending)
                    .dropdown_menu(move |mut menu, _, _| {
                        menu = menu
                            .check_side(Side::Right)
                            .label("ChatGPT 订阅账号")
                            .scrollable(true)
                            .max_h(px(280.));
                        for acct in &accounts {
                            let acct_id = acct.id.clone();
                            let is_active = acct.active;
                            let plan =
                                crate::ui::settings_view::format_openai_plan_label(&acct.plan_type);
                            let mut item_label = acct.display_label();
                            if !plan.is_empty() {
                                item_label.push_str(&format!(" · {plan}"));
                            }
                            if acct.needs_reauth {
                                item_label.push_str("（需重登）");
                            } else if !acct.plan_usage_granted {
                                item_label.push_str("（无额度权限）");
                            }
                            let app = app_acct.clone();
                            menu = menu.item(
                                PopupMenuItem::new(item_label).checked(is_active).on_click(
                                    move |_, window, cx| {
                                        if !is_active {
                                            let _ = app.update(cx, |this, cx| {
                                                this.switch_openai_oauth_account(
                                                    acct_id.clone(),
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }
                                    },
                                ),
                            );
                        }
                        let app_add = app_acct.clone();
                        menu = menu.separator().item(
                            PopupMenuItem::new("添加 ChatGPT 账号…")
                                .icon(IconName::Plus)
                                .on_click(move |_, window, cx| {
                                    let _ = app_add.update(cx, |this, cx| {
                                        this.start_openai_oauth(true, None, window, cx);
                                    });
                                }),
                        );
                        menu
                    })
                    .into_any_element(),
            )
        })
    }

    pub(super) fn render_attachments_bar(
        &self,
        attachments: &[PendingAttachment],
        uploading: usize,
        id_prefix: &str,
        a11y_prefix: &str,
        target: AttachmentTarget,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let theme = cx.theme();
        let att_count = attachments.len();
        let mut attachments_bar = h_flex()
            .id(named_id(format!("{id_prefix}composer-attachments")))
            .accessibility_id(format!("{a11y_prefix}.attachments"))
            .role(Role::List)
            .aria_label("待发送附件")
            .items_center()
            .flex_wrap()
            .gap_1p5();
        let pending_image_gallery: Vec<ImagePreviewItem> = attachments
            .iter()
            .enumerate()
            .filter(|(_, att)| att.is_image && !att.media.url.is_empty())
            .map(|(i, att)| {
                let full_url = self.api.authenticated_media_url(&att.media.url);
                ImagePreviewItem {
                    key: format!("{id_prefix}pending-img:{i}"),
                    source: full_url.clone().into(),
                    title: if att.media.name.trim().is_empty() {
                        format!("待发送图片 {}", i + 1)
                    } else {
                        att.media.name.clone()
                    },
                    open_target: None,
                }
            })
            .collect();

        for (idx, att) in attachments.iter().enumerate() {
            let can_preview = att.is_image && !att.media.url.is_empty();
            let remove_target = target.clone();
            if can_preview {
                let gallery = pending_image_gallery.clone();
                let key = format!("{id_prefix}pending-img:{idx}");
                let full_url = self.api.authenticated_media_url(&att.media.url);
                let title = if att.media.name.trim().is_empty() {
                    format!("待发送图片 {}", idx + 1)
                } else {
                    att.media.name.clone()
                };
                let fallback = ImagePreviewItem {
                    key: key.clone(),
                    source: full_url.clone().into(),
                    title: title.clone(),
                    open_target: None,
                };
                let hover_border = theme.primary.opacity(0.65);
                let ring = theme.ring;
                let gallery_key = gallery.clone();
                let key_key = key.clone();
                let fallback_key = fallback.clone();
                let fallback_label = title.clone();

                attachments_bar = attachments_bar.child(
                    div()
                        .id(named_id(format!("{id_prefix}att-item:{idx}")))
                        .role(Role::ListItem)
                        .aria_position_in_set(idx)
                        .aria_size_of_set(att_count)
                        .relative()
                        .size(px(64.))
                        .rounded_lg()
                        .overflow_hidden()
                        .bg(theme.secondary)
                        .border_1()
                        .border_color(theme.border)
                        .hover(move |s| s.border_color(hover_border))
                        .child(
                            div()
                                .id(named_id(format!("{id_prefix}att-item:{idx}:preview")))
                                .role(Role::Image)
                                .aria_label(format!("图片附件：{title}，点击预览大图"))
                                .focusable()
                                .tab_stop(true)
                                .size_full()
                                .cursor_pointer()
                                .focus_visible(move |s| s.border_1().border_color(ring))
                                .on_mouse_down(MouseButton::Left, {
                                    let prewarm_source = fallback.source.clone();
                                    cx.listener(move |this, _, _, cx| {
                                        GlobalState::suppress_text_selection(cx);
                                        this.prewarm_preview_image(
                                            prewarm_source.clone(),
                                            ImageGallerySource::Session,
                                            cx,
                                        );
                                    })
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_gallery_image(
                                        gallery.clone(),
                                        key.clone(),
                                        fallback.clone(),
                                        ImageGallerySource::Session,
                                        cx,
                                    );
                                }))
                                .on_key_down(cx.listener(move |this, event, _, cx| {
                                    if is_activation_key(event) {
                                        cx.stop_propagation();
                                        this.open_gallery_image(
                                            gallery_key.clone(),
                                            key_key.clone(),
                                            fallback_key.clone(),
                                            ImageGallerySource::Session,
                                            cx,
                                        );
                                    }
                                }))
                                .child(
                                    img(full_url)
                                        .image_cache(&self.session_image_cache)
                                        .size_full()
                                        .object_fit(ObjectFit::Cover)
                                        .with_fallback(move || {
                                            h_flex()
                                                .size_full()
                                                .items_center()
                                                .justify_center()
                                                .px_1()
                                                .text_xs()
                                                .child(fallback_label.clone())
                                                .into_any_element()
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .absolute()
                                .top(px(3.))
                                .right(px(3.))
                                .rounded_full()
                                .bg(theme.background.opacity(0.85))
                                .border_1()
                                .border_color(theme.border.opacity(0.8))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .child(
                                    Button::new(named_id(SharedString::from(format!(
                                        "{id_prefix}rm-att:{idx}"
                                    ))))
                                    .accessibility_id(format!(
                                        "{a11y_prefix}.attachment.{idx}.remove"
                                    ))
                                    .accessibility_label(format!("移除图片附件 {title}"))
                                    .ghost()
                                    .xsmall()
                                    .rounded_full()
                                    .icon(Icon::new(IconName::X).xsmall())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.remove_attachment_at(&remove_target, idx, cx);
                                    })),
                                ),
                        ),
                );
                continue;
            }

            let kind_word = if att.is_image { "图片" } else { "文件" };
            let preview_label = a11y_label_with(
                named_id(format!("{id_prefix}att-item:{idx}:label")),
                format!("{kind_word}附件：{}", att.media.name),
                att.media.name.clone(),
            );
            attachments_bar = attachments_bar.child(
                h_flex()
                    .id(named_id(format!("{id_prefix}att-item:{idx}")))
                    .role(Role::ListItem)
                    .aria_position_in_set(idx)
                    .aria_size_of_set(att_count)
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_0p5()
                    .rounded_lg()
                    .bg(theme.secondary)
                    .border_1()
                    .border_color(theme.border)
                    .text_xs()
                    .child(
                        Icon::new(if att.is_image {
                            IconName::File
                        } else {
                            IconName::Paperclip
                        })
                        .xsmall(),
                    )
                    .child(preview_label)
                    .child(
                        Button::new(named_id(SharedString::from(format!(
                            "{id_prefix}rm-att:{idx}"
                        ))))
                        .accessibility_id(format!("{a11y_prefix}.attachment.{idx}.remove"))
                        .accessibility_label(format!("移除附件 {}", att.media.name))
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(IconName::X).xsmall())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.remove_attachment_at(&remove_target, idx, cx);
                        })),
                    ),
            );
        }

        if uploading > 0 {
            let status_text = if uploading == 1 {
                "正在导入附件…".to_string()
            } else {
                format!("正在导入 {uploading} 个附件…")
            };
            attachments_bar = attachments_bar.child(
                h_flex()
                    .id(named_id(format!(
                        "{id_prefix}composer-attachments-uploading"
                    )))
                    .role(Role::Status)
                    .aria_label(status_text.clone())
                    .items_center()
                    .gap_1p5()
                    .px_2p5()
                    .py_1()
                    .rounded_lg()
                    .bg(theme.secondary)
                    .border_1()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(Spinner::new().xsmall())
                    .child(status_text),
            );
        }
        attachments_bar.into_any_element()
    }

    fn remove_attachment_at(
        &mut self,
        target: &AttachmentTarget,
        idx: usize,
        cx: &mut Context<Self>,
    ) {
        match target {
            AttachmentTarget::Main(_) => {
                if idx < self.pending_attachments.len() {
                    self.pending_attachments.remove(idx);
                    cx.notify();
                }
            }
            AttachmentTarget::SideChat(id) => {
                if let Some(st) = self.right_wb.side_by_composer(*id)
                    && idx < st.pending_attachments.len()
                {
                    st.pending_attachments.remove(idx);
                    cx.notify();
                }
            }
        }
    }

    fn render_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let primary_root = self
            .workspace
            .context
            .roots
            .first()
            .cloned()
            .unwrap_or_default();
        let theme = cx.theme();
        let provider_locked = !self.current_vm.session_id.is_empty();
        let effective_model = if provider_locked {
            self.current_vm.model.as_str()
        } else {
            self.selected_model.as_str()
        };
        let card_border = crate::ui::theme::subtle_card_border(self.is_dark);
        let provider_selector = (!provider_locked).then(|| {
            let models = self.models.clone();
            let selected = self.selected_model.clone();
            let names = self.chat_models.names.clone();
            let label = if selected.trim().is_empty() {
                "选择提供商".to_string()
            } else {
                names
                    .get(&selected)
                    .cloned()
                    .unwrap_or_else(|| model_display_name(&selected))
            };
            let app = cx.weak_entity();
            Button::new("chat-model-selector")
                .accessibility_id("tuka.chat.model-selector")
                .accessibility_label(format!("选择模型提供商，当前：{label}"))
                .secondary()
                .small()
                .rounded_full()
                .icon(model_logo_icon(&selected, cx))
                .label(label)
                .dropdown_caret(true)
                .disabled(
                    models.is_empty()
                        || self.models_loading
                        || self.models_error.is_some()
                        || self.current_vm.running
                        || self.session_loading,
                )
                .dropdown_menu(move |mut menu, _, cx| {
                    menu = menu
                        .check_side(Side::Right)
                        .label("新对话使用的模型提供商")
                        .scrollable(true)
                        .max_h(px(300.));
                    for model in &models {
                        let value = model.clone();
                        let display = names
                            .get(model)
                            .cloned()
                            .unwrap_or_else(|| model_display_name(model));
                        let app = app.clone();
                        menu = menu.item(
                            PopupMenuItem::new(display)
                                .icon(model_logo_icon(model, cx).size(px(14.)))
                                .checked(model == &selected)
                                .on_click(move |_, _, cx| {
                                    let _ = app.update(cx, |this, cx| {
                                        if this.current_vm.session_id.is_empty()
                                            && !this.current_vm.running
                                            && this.selected_model != value
                                        {
                                            this.chat_models.restore(None);
                                            this.selected_model = value.clone();
                                            cx.notify();
                                        }
                                    });
                                }),
                        );
                    }
                    menu
                })
                .into_any_element()
        });
        let chat_selectors = self.render_chat_models(effective_model, provider_locked, cx);
        let openai_account_switcher = self.render_openai_account_switcher(
            effective_model,
            "chat-openai-account-selector".into(),
            "tuka.chat.openai-account-selector".to_string(),
            cx,
        );

        // Antigravity Composer Top Context Strip: Environment · Project Picker · Git Branch
        let project_name = self.active_project_name();
        let project_picker: gpui::AnyElement = if provider_locked {
            h_flex()
                .items_center()
                .gap_1()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(Icon::new(IconName::Folder).xsmall())
                .child(div().truncate().max_w(px(160.)).child(project_name))
                .into_any_element()
        } else {
            let projects_list = self.projects.clone();
            let offer_refresh = self.api.remote.is_some() || self.projects_error.is_some();
            let current_pid = self.selected_project.clone();
            let app_proj = cx.weak_entity();
            Button::new("composer-project-picker")
                .accessibility_id("tuka.chat.composer.project")
                .accessibility_label(format!("切换项目，当前：{project_name}"))
                .ghost()
                .xsmall()
                .icon(
                    Icon::new(IconName::Folder)
                        .xsmall()
                        .text_color(theme.muted_foreground),
                )
                .label(project_name)
                .dropdown_caret(true)
                .dropdown_menu(move |mut menu, _, _| {
                    let app_default = app_proj.clone();
                    menu = menu.item(
                        PopupMenuItem::new("默认工作区")
                            .icon(IconName::Folder)
                            .checked(current_pid.is_empty())
                            .on_click(move |_, _, cx| {
                                let _ = app_default.update(cx, |this, cx| {
                                    this.select_project_for_new_chat(String::new(), cx);
                                    this.collapsed_projects.remove("");
                                });
                            }),
                    );
                    for proj in &projects_list {
                        let pid = proj.id.clone();
                        let pname = proj.name.clone();
                        let app_item = app_proj.clone();
                        menu = menu.item(
                            PopupMenuItem::new(pname)
                                .icon(IconName::Folder)
                                .checked(current_pid == pid)
                                .on_click(move |_, _, cx| {
                                    let _ = app_item.update(cx, |this, cx| {
                                        this.select_project_for_new_chat(pid.clone(), cx);
                                        this.collapsed_projects.remove(&pid);
                                    });
                                }),
                        );
                    }
                    if offer_refresh {
                        let refresh = app_proj.clone();
                        menu = menu.separator().item(
                            PopupMenuItem::new("刷新项目列表")
                                .icon(IconName::RefreshCw)
                                .on_click(move |_, _, cx| {
                                    let _ =
                                        refresh.update(cx, |this, cx| this.refresh_projects(cx));
                                }),
                        );
                    }
                    let app_new = app_proj.clone();
                    let selected_custom =
                        projects_list.iter().find(|p| p.id == current_pid).cloned();
                    menu = menu.separator().item(
                        PopupMenuItem::new("打开本地文件夹…")
                            .icon(IconName::FolderPlus)
                            .on_click(move |_, window, cx| {
                                let _ = app_new.update(cx, |this, cx| {
                                    this.quick_add_project(window, cx);
                                });
                            }),
                    );
                    if let Some(active_proj) = selected_custom {
                        let app_append = app_proj.clone();
                        let proj_append = active_proj.clone();
                        let app_edit = app_proj.clone();
                        let proj_edit = active_proj.clone();
                        let app_del = app_proj.clone();
                        let del_id = active_proj.id.clone();
                        menu = menu
                            .item(
                                PopupMenuItem::new("添加文件夹到当前项目…")
                                    .icon(IconName::Plus)
                                    .on_click(move |_, _, cx| {
                                        let _ = app_append.update(cx, |this, cx| {
                                            this.append_folders_to_project(proj_append.clone(), cx);
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("编辑当前项目…")
                                    .icon(IconName::Pencil)
                                    .on_click(move |_, window, cx| {
                                        let _ = app_edit.update(cx, |this, cx| {
                                            this.edit_project(Some(proj_edit.clone()), window, cx);
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("删除当前项目…")
                                    .icon(IconName::Trash)
                                    .on_click(move |_, window, cx| {
                                        let _ = app_del.update(cx, |this, cx| {
                                            this.confirm_delete(
                                                DeleteTarget::Project(del_id.clone()),
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                            );
                    }
                    menu
                })
                .into_any_element()
        };

        let quiet_sep = crate::ui::theme::quiet_text(self.is_dark).opacity(0.55);
        let mut context_strip_left = h_flex()
            .items_center()
            .gap_1()
            .min_w_0()
            .flex_wrap()
            .child(
                Button::new("composer-env-pill")
                    .accessibility_id("tuka.chat.composer.env")
                    .accessibility_label(format!(
                        "当前运行环境：{}，点击配置项目目录",
                        self.api.label()
                    ))
                    .ghost()
                    .xsmall()
                    .icon(
                        Icon::new(self.instance_icon())
                            .xsmall()
                            .text_color(if self.api.remote.is_some() {
                                theme.primary
                            } else {
                                theme.muted_foreground
                            }),
                    )
                    .label(self.instance_short_name())
                    .on_click(cx.listener(|this, _, window, cx| {
                        let project = this
                            .projects
                            .iter()
                            .find(|p| p.id == this.selected_project)
                            .cloned();
                        match project {
                            Some(proj) => this.edit_project(Some(proj), window, cx),
                            None => this.quick_add_project(window, cx),
                        }
                    })),
            )
            .child(div().text_xs().text_color(quiet_sep).child("·"))
            .child(project_picker);

        if self.workspace.git.is_repo && !self.workspace.git.branch.is_empty() {
            let dirty = right_workbench::total_git_change_count(&self.workspace.git);
            let branch_label = if dirty > 0 {
                format!("{} · {dirty} 改动", self.workspace.git.branch)
            } else {
                self.workspace.git.branch.clone()
            };
            context_strip_left =
                context_strip_left
                    .child(div().text_xs().text_color(quiet_sep).child("·"))
                    .child(
                        Button::new("composer-git-pill")
                            .accessibility_id("tuka.chat.composer.git")
                            .accessibility_label(format!("Git 分支 {branch_label}，点击查看变更"))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::GitBranch).xsmall().text_color(
                                if dirty > 0 {
                                    theme.warning
                                } else {
                                    theme.muted_foreground
                                },
                            ))
                            .label(branch_label)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_inspector_responsive();
                                this.selected_agent = None;
                                this.inspector_tab = InspectorTab::Changes;
                                this.refresh_git_status(cx);
                                cx.notify();
                            })),
                    );
        } else if !primary_root.is_empty() {
            context_strip_left = context_strip_left
                .child(div().text_xs().text_color(quiet_sep).child("·"))
                .child(
                    div()
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(crate::ui::theme::quiet_text(self.is_dark))
                        .truncate()
                        .max_w(px(240.))
                        .child(abbreviate_home(&primary_root)),
                );
        }

        let attachments_bar = self.render_attachments_bar(
            &self.pending_attachments,
            self.uploading_attachments,
            "",
            "tuka.chat",
            AttachmentTarget::Main(self.current_composer_key()),
            cx,
        );

        // Unified crisp floating white Composer with an integrated subtle top context bar
        let composer_focused = self.composer_input.focus_handle(cx).is_focused(window);
        let focused_border = crate::ui::theme::focused_card_border(self.is_dark);

        let mut inner_card = v_flex()
            .w_full()
            .px_3p5()
            .pt_2p5()
            .pb_2p5()
            .gap_2()
            .capture_action(
                cx.listener(|this, _: &gpui_component::input::Paste, _window, cx| {
                    if cx.read_from_clipboard().is_none() && this.handle_clipboard_paste(None, cx) {
                        cx.stop_propagation();
                    }
                }),
            );

        if !self.pending_attachments.is_empty() || self.uploading_attachments > 0 {
            inner_card = inner_card.child(attachments_bar);
        }

        let send_disabled = self.models.is_empty()
            || self.models_loading
            || self.models_error.is_some()
            || self.session_loading
            || (self.current_vm.session_id.is_empty()
                && !self.projects_loaded
                && self.pending_restore_project.is_some())
            || self.uploading_attachments > 0
            || (self.composer_input.read(cx).value().trim().is_empty()
                && self.pending_attachments.is_empty());

        let mut bottom_right = h_flex().items_center().gap_1p5().flex_shrink_0();
        if self.models_error.is_some() {
            bottom_right = bottom_right.child(
                Button::new("retry-models")
                    .accessibility_id("tuka.chat.retry-models")
                    .accessibility_label("重新加载可用模型")
                    .secondary()
                    .xsmall()
                    .icon(Icon::new(IconName::RefreshCw).xsmall())
                    .label("重试模型")
                    .on_click(cx.listener(|this, _, _, cx| this.refresh_models(cx))),
            );
        } else if self.models_loading {
            bottom_right = bottom_right.child(
                a11y_status("composer-hint", "正在加载可用模型", "加载模型中…")
                    .accessibility_id("tuka.chat.composer.hint")
                    .text_xs()
                    .text_color(theme.muted_foreground),
            );
        }

        // Enter queues a follow-up; the secondary Enter shortcut explicitly steers.
        if self.current_vm.running {
            let queue_disabled = send_disabled || self.current_vm.session_id.is_empty();
            let is_cancelling = self
                .cancelling_sessions
                .contains(&self.current_vm.session_id);
            bottom_right = bottom_right
                .child(
                    Button::new("steer-message-btn")
                        .ghost()
                        .xsmall()
                        .label("实时引导")
                        .disabled(queue_disabled || is_cancelling)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.submit_current_message(true, window, cx)
                        })),
                )
                .child(
                    Button::new("queue-message-btn")
                        .accessibility_id("tuka.chat.composer.queue")
                        .accessibility_label("加入消息队列，当前任务结束后发送")
                        .secondary()
                        .small()
                        .icon(Icon::new(IconName::ArrowUp).small())
                        .rounded_full()
                        .tooltip("加入队列（Enter），当前任务结束后发送")
                        .disabled(queue_disabled)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.send_current_message(window, cx);
                        })),
                )
                .child(
                    Button::new("stop-run-btn")
                        .accessibility_id("tuka.chat.composer.stop")
                        .accessibility_label("停止当前任务，快捷键 Esc")
                        .primary()
                        .small()
                        .icon(Icon::new(IconName::Square).xsmall())
                        .rounded_full()
                        .tooltip(if is_cancelling {
                            "正在停止…（点击可重试）"
                        } else {
                            "停止（Esc）"
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_current_run(cx))),
                );
        } else {
            bottom_right = bottom_right.child(
                Button::new("send-msg-btn")
                    .accessibility_id("tuka.chat.composer.send")
                    .accessibility_label("发送并执行任务")
                    .primary()
                    .small()
                    .icon(Icon::new(IconName::ArrowUp).small())
                    .rounded_full()
                    .tooltip("发送（Enter）")
                    .disabled(send_disabled)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.send_current_message(window, cx);
                    })),
            );
        }

        let paste_entity = cx.entity().clone();
        inner_card = inner_card
            .child(
                div()
                    .w_full()
                    .capture_action(cx.listener(
                        |this, _: &gpui_component::input::MoveDown, window, cx| {
                            if this.move_slash_selection(1, window, cx) {
                                cx.stop_propagation();
                            }
                        },
                    ))
                    .capture_action(cx.listener(
                        |this, _: &gpui_component::input::MoveUp, window, cx| {
                            if this.move_slash_selection(-1, window, cx) {
                                cx.stop_propagation();
                            }
                        },
                    ))
                    .capture_action(cx.listener(
                        |this, _: &gpui_component::input::Escape, window, cx| {
                            if this.dismiss_slash_menu_if_open(window, cx) {
                                cx.stop_propagation();
                            }
                        },
                    ))
                    .capture_action(cx.listener(
                        |this, _: &gpui_component::input::IndentInline, window, cx| {
                            if this.execute_selected_slash_command(window, cx) {
                                cx.stop_propagation();
                            }
                        },
                    ))
                    .capture_action(cx.listener(
                        |this, event: &gpui_component::input::Enter, window, cx| {
                            if !event.shift
                                && !event.secondary
                                && this.execute_selected_slash_command(window, cx)
                            {
                                cx.stop_propagation();
                            }
                        },
                    ))
                    .child(
                        Textarea::new(&self.composer_input)
                            .accessibility_id("tuka.chat.composer.input")
                            .appearance(false)
                            .text_size(typography::COMPOSER)
                            .aria_label(if self.work.plan_mode {
                                "计划模式输入"
                            } else {
                                "任务指令"
                            })
                            .on_paste(move |clipboard, _window, cx| {
                                paste_entity.update(cx, |this, cx| {
                                    this.handle_clipboard_paste(Some(clipboard), cx)
                                })
                            }),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .pt_1()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        h_flex()
                            .min_w_0()
                            .items_center()
                            .gap_1p5()
                            .flex_wrap()
                            .child(self.composer_menu(effective_model, cx))
                            .when_some(provider_selector, |row, el| row.child(el))
                            .children(chat_selectors)
                            .when_some(openai_account_switcher, |row, el| row.child(el)),
                    )
                    .child(bottom_right),
            );

        let mut composer_box = v_flex()
            .id("chat-composer")
            .accessibility_id("tuka.chat.composer")
            .role(Role::Region)
            .aria_label("任务输入区")
            .w_full()
            .overflow_hidden()
            .rounded(px(16.))
            .bg(crate::ui::theme::composer_card_bg(self.is_dark))
            .border_1()
            .border_color(if composer_focused {
                focused_border
            } else {
                card_border
            });
        composer_box = if composer_focused {
            composer_box.shadow_md()
        } else {
            composer_box.shadow_sm()
        };
        let composer_bounds = self.slash_menu.composer_bounds.clone();
        let app_for_bounds = cx.weak_entity();
        let strip_border = theme.border.opacity(0.65);
        let slash_open = self.slash_menu_is_open(window, cx);
        let composer_box = composer_box
            .when(self.current_vm.session_id.is_empty(), |composer| {
                composer.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .px_3()
                        .py_1p5()
                        .gap_2()
                        .bg(crate::ui::theme::composer_shell_bg(self.is_dark))
                        .border_b_1()
                        .border_color(strip_border)
                        .child(context_strip_left),
                )
            })
            .child(inner_card)
            .on_prepaint(move |bounds, _, cx| {
                let prev = composer_bounds.replace(bounds);
                if prev != bounds && slash_open {
                    let owner = app_for_bounds.clone();
                    cx.defer(move |cx| {
                        let _ = owner.update(cx, |_, cx| cx.notify());
                    });
                }
            });

        composer_box.into_any_element()
    }

    fn question_card(&self, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        self.question_card_for(&self.current_vm.session_id, cx)
    }

    fn question_card_for(&self, sid: &str, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        if let Some(pending_q) = self.pending_questions.get(sid)
            && let Some(draft) = self.question_drafts.get(&pending_q.request_id)
        {
            let tab = pending_q.request_id.clone();
            let option = tab.clone();
            let submit = tab.clone();
            let dismiss = tab.clone();
            let enter = tab.clone();
            let entity = cx.entity();
            let q_ent1 = entity.clone();
            let q_ent2 = entity.clone();
            let q_ent3 = entity.clone();
            let q_ent4 = entity.clone();
            let q_enter = entity.clone();
            let q_callbacks = QuestionPanelCallbacks {
                on_select_tab: Rc::new(move |idx, cx| {
                    q_ent1.update(cx, |this, cx| this.select_question_tab(&tab, idx, cx));
                }),
                on_toggle_option: Rc::new(move |qid, label, cx| {
                    q_ent2.update(cx, |this, cx| {
                        this.toggle_question_option(&option, qid, label, cx)
                    });
                }),
                on_submit: Rc::new(move |cx| {
                    q_ent3.update(cx, |this, cx| this.submit_current_question(&submit, cx));
                }),
                on_dismiss: Rc::new(move |cx| {
                    q_ent4.update(cx, |this, cx| this.dismiss_current_question(&dismiss, cx));
                }),
            };
            return Some(
                chat_content_column()
                    .when(sid != self.current_vm.session_id, |card| card.px_2().pb_2())
                    .pt_2()
                    .pb_1()
                    .child(render_question_panel(
                        pending_q,
                        draft,
                        self.is_dark,
                        &q_callbacks,
                        self.question_panel_focus(sid),
                        sid != self.current_vm.session_id,
                        move |submit, cx| {
                            q_enter.update(cx, |this, cx| this.advance_question(&enter, submit, cx))
                        },
                        cx,
                    ))
                    .into_any_element(),
            );
        }

        None
    }

    fn render_chat_workspace(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let async_cards = self.async_cards(cx);
        let placeholder = if self.work.plan_mode {
            "Plan 模式：描述需求或修改意见，仅调研并编写方案…"
        } else {
            "输入任务指令，粘贴图片、代码或报错信息…"
        };
        if self
            .composer_input
            .read(cx)
            .presentation()
            .placeholder()
            .as_ref()
            != placeholder
        {
            self.composer_input.update(cx, |state, cx| {
                state.set_placeholder(placeholder, window, cx)
            });
        }
        let is_home = self.current_vm.turns.is_empty()
            && !self.current_vm.running
            && !self.session_loading
            && !(self.diff_fullscreen && !self.selected_diff_path.is_empty());

        let mut composer = Some(if is_home || !virtual_enabled() {
            self.render_composer(window, cx)
        } else {
            self.chat_pane(ChatPane::Composer, window, cx)
        });
        let callbacks = self.workspace_callbacks(window, cx);
        let header = (!is_home).then(|| self.chat_pane(ChatPane::Header, window, cx));
        let artifacts = if self.work.plan_mode || !virtual_enabled() {
            self.current_vm.work_artifacts()
        } else {
            Default::default()
        };
        let latest_plan = artifacts.latest_plan();
        let theme = cx.theme();
        let primary_root = self
            .workspace
            .context
            .roots
            .first()
            .cloned()
            .unwrap_or_default();
        let empty_ctx = ChatEmptyStateContext {
            primary_root: primary_root.clone(),
            show_model_setup_hint: !self.models_loading
                && self.models_error.is_none()
                && self.models.is_empty(),
        };

        let mut root = v_flex()
            .id("chat-main")
            .accessibility_id("tuka.chat.main")
            .role(Role::Main)
            .aria_label("任务工作区")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if this.right_wb.focus_handle.contains_focused(window, cx) {
                        this.focus_handle.focus(window, cx);
                    }
                }),
            )
            .flex_1()
            .h_full()
            .min_h_0()
            .min_w_0()
            .bg(theme.background)
            .children(header);

        let run_notice = self.run_notices.get(&self.current_vm.session_id);

        if self.diff_fullscreen && !self.selected_diff_path.is_empty() {
            let copy_path = self.selected_diff_path.clone();
            let diff_body: gpui::AnyElement = if self.diff_loading {
                h_flex()
                    .id("full-diff-loading")
                    .role(Role::Status)
                    .aria_label("正在加载完整 Diff")
                    .items_center()
                    .gap_2()
                    .p_6()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(Spinner::new().small())
                    .child("正在加载完整 Diff…")
                    .into_any_element()
            } else if let Some(diff) = &self.selected_diff {
                if diff.diff.trim().is_empty() {
                    a11y_status("full-diff-empty", "无文本差异内容", "（无文本差异内容）")
                        .p_6()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .into_any_element()
                } else {
                    render_unified_diff_view(
                        SharedString::from(format!("full-diff:{}", diff.path)),
                        &diff.diff,
                        None,
                        cx,
                    )
                }
            } else {
                div().into_any_element()
            };

            root = root.child(
                v_flex()
                    .id("full-diff-region")
                    .accessibility_id("tuka.chat.full-diff")
                    .role(Role::Region)
                    .aria_label(format!("全屏代码差异：{}", self.selected_diff_path))
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .px_4()
                            .py_2()
                            .bg(theme.secondary.opacity(0.45))
                            .border_b_1()
                            .border_color(theme.border)
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .min_w_0()
                                    .child(
                                        Icon::new(IconName::FileDiff)
                                            .small()
                                            .text_color(theme.primary),
                                    )
                                    .child(
                                        a11y_heading(
                                            "full-diff-path",
                                            2,
                                            self.selected_diff_path.clone(),
                                        )
                                        .text_xs()
                                        .font_semibold()
                                        .font_family(theme.mono_font_family.clone())
                                        .truncate(),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .flex_shrink_0()
                                    .child(
                                        copy_button(
                                            "full-diff-copy",
                                            copy_path,
                                            "复制当前差异文件路径",
                                            Some("复制路径"),
                                            cx,
                                        )
                                        .accessibility_id("tuka.chat.full-diff.copy-path"),
                                    )
                                    .child(
                                        Button::new("full-diff-close")
                                            .accessibility_id("tuka.chat.full-diff.close")
                                            .accessibility_label("退出全屏 Diff 并返回对话")
                                            .secondary()
                                            .xsmall()
                                            .icon(Icon::new(IconName::Minimize).xsmall())
                                            .label("返回对话 (Esc)")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.diff_fullscreen = false;
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("full-diff-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scrollbar()
                            .py_2()
                            .child(diff_body),
                    ),
            );
        } else if self.current_vm.turns.is_empty()
            && run_notice.is_none()
            && !self.current_vm.running
            && !self.session_loading
            && !self
                .pending_questions
                .contains_key(&self.current_vm.session_id)
        {
            root = root.child(
                v_flex()
                    .id("new-task-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scrollbar()
                    .child(div().w_full().my_auto().child(render_empty_workbench(
                        &empty_ctx,
                        &callbacks,
                        composer.take().unwrap().into_any_element(),
                        cx,
                    ))),
            );
        } else {
            let select_owner = cx.weak_entity();
            let mut scroll_area = div()
                .id("chat-timeline-scroll")
                .accessibility_id("tuka.chat.timeline")
                .role(Role::Log)
                .aria_label("任务对话与执行记录")
                .size_full();
            let virtual_state = if virtual_enabled() {
                // Track offscreen stream frames independently of TukaApp::notify.
                self.stream_frame.read(cx);
                let state = self.timeline_plan_cache.prepare_list(
                    &self.current_vm,
                    callbacks.running,
                    run_notice.is_some(),
                    &self.activity_overrides,
                    self.conversation_steps_mode,
                    window,
                );
                if self.follow_output && !state.is_following_tail() {
                    state.set_follow_mode(gpui::FollowMode::Tail);
                }
                let weak = cx.weak_entity();
                let mut following = self.follow_output;
                state.set_scroll_handler(move |event, _, cx| {
                    if following != event.is_following_tail {
                        following = event.is_following_tail;
                        let _ = weak.update(cx, |app, cx| {
                            if app.follow_output != following {
                                app.follow_output = following;
                                cx.notify();
                            }
                        });
                    }
                });
                let parent = cx.weak_entity();
                let callbacks = callbacks.clone();
                let model = parent.clone();
                let view = ChatTimelineView::element(
                    state.clone(),
                    self.timeline_plan_cache.rows.selection.clone(),
                    Rc::new(move |range, cx| {
                        let Some(entity) = model.upgrade() else {
                            return String::new();
                        };
                        let app = entity.read(cx);
                        app.timeline_plan_cache
                            .copy_range(&app.current_vm, range, &app.expanded_thinking, &app.expanded_tools)
                    }),
                    window,
                    cx,
                    move |i, cx| {
                        let Some(owner) = parent.upgrade() else {
                            return div().into_any_element();
                        };
                        let app = owner.read(cx);
                        let plan = &app.timeline_plan_cache;
                        if plan.is_notice(i) {
                            return owner.update(cx, |app, cx| {
                                app.run_notice_element(cx)
                                    .unwrap_or_else(|| div().into_any_element())
                            });
                        }
                        let mut cards = HashMap::new();
                        if let Some(key) = plan.artifact_key(i) {
                            let docs = app.current_vm.work_artifacts();
                            if let Some(doc) = docs.documents.iter().find(|d| d.key == key) {
                                cards.insert(
                                    key.to_string(),
                                    Self::render_inline_work_document(
                                        doc,
                                        &callbacks.on_work_action,
                                        docs.latest_plan().is_some_and(|p| p.key == key),
                                        cx,
                                    ),
                                );
                            }
                        }
                        plan.render_row(
                            i,
                            &app.current_vm,
                            &app.api,
                            &empty_ctx,
                            &app.expanded_thinking,
                            &app.expanded_tools,
                            &app.activity_overrides,
                            &callbacks,
                            &mut cards,
                            cx,
                        )
                    },
                );
                scroll_area = scroll_area.child(
                    gpui::image_cache(self.session_image_cache.clone())
                        .size_full()
                        .child(view),
                );
                if !self.follow_output {
                    let list = state.clone();
                    let owner = cx.weak_entity();
                    scroll_area = scroll_area.child(
                        gpui::canvas(
                            move |_, _, cx| {
                                if list.is_following_tail() {
                                    cx.defer(move |cx| {
                                        let _ = owner.update(cx, |app, cx| {
                                            if !app.follow_output && list.is_following_tail() {
                                                app.follow_output = true;
                                                cx.notify();
                                            }
                                        });
                                    });
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute(),
                    );
                }
                Some(state)
            } else {
                let mut inline_artifacts: HashMap<_, _> = artifacts
                    .documents
                    .iter()
                    .map(|doc| {
                        (
                            doc.key.clone(),
                            Self::render_inline_work_document(
                                doc,
                                &callbacks.on_work_action,
                                latest_plan.is_some_and(|p| p.key == doc.key),
                                cx,
                            ),
                        )
                    })
                    .collect();

                scroll_area = scroll_area
                    .track_scroll(&self.timeline_scroll)
                    .overflow_y_scroll()
                    .restrict_scroll_to_axis()
                    .on_scroll(cx.listener(|this, event: &gpui::ScrollEvent, window, cx| {
                        let delta = event.delta.pixel_delta(px(20.));
                        if delta.y.abs() < delta.x.abs() || delta.y == px(0.) {
                            return;
                        }
                        if this.follow_output
                            && delta.y > px(0.)
                            && this.timeline_scroll.max_offset().y > px(0.)
                        {
                            this.follow_output = false;
                            cx.notify();
                        } else if delta.y < px(0.) && !this.follow_output {
                            let view = cx.entity();
                            window.on_next_frame(move |_, cx| {
                                view.update(cx, |this, cx| {
                                    if !this.follow_output && this.near_timeline_end() {
                                        this.follow_output = true;
                                        cx.notify();
                                    }
                                })
                            });
                        }
                    }))
                    .child(
                        v_flex()
                            .child(
                                gpui::image_cache(self.session_image_cache.clone())
                                    .w_full()
                                    .min_w_0()
                                    .child(render_chat_timeline(
                                        &self.current_vm,
                                        &mut self.timeline_plan_cache,
                                        &self.api,
                                        &empty_ctx,
                                        &self.expanded_thinking,
                                        &self.expanded_tools,
                                        &self.activity_overrides,
                                        &callbacks,
                                        &mut inline_artifacts,
                                        cx,
                                    )),
                            )
                            .children(
                                self.run_notice_element(cx)
                                    .map(|notice| div().w_full().child(notice)),
                            ),
                    );
                None
            };
            let scrollbar = TimelineScrollbar {
                list: virtual_state,
                handle: self.timeline_scroll.clone(),
                used: self.timeline_scrollbar_used.clone(),
            };
            let scrollbar = window.with_global_id("chat-scrollbar-layer".into(), |id, window| {
                window.with_element_state(id, |prior: Option<Entity<TimelineScrollbar>>, _| {
                    let layer = if let Some(layer) = prior {
                        layer.update(cx, |current, _| *current = scrollbar);
                        layer
                    } else {
                        cx.new(|_| scrollbar)
                    };
                    (layer.clone(), layer)
                })
            });
            let quote = self.quote_overlay(cx);
            let context_menu_open = self.timeline_context_menu_open.clone();
            let theme = cx.theme();
            root = root.child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(scroll_area.context_menu(move |menu, window, cx| {
                        context_menu_open.set(true);
                        let close_on_dismiss = context_menu_open.clone();
                        cx.subscribe_self(move |_, _: &gpui::DismissEvent, _| {
                            close_on_dismiss.set(false);
                        })
                        .detach();
                        let close_on_release = context_menu_open.clone();
                        cx.on_release(move |_, _| {
                            close_on_release.set(false);
                        })
                        .detach();
                        let select_owner = select_owner.clone();
                        let quote_owner = select_owner.clone();
                        let banner_owner = select_owner.clone();
                        let mut menu = menu;
                        if let Some(target) =
                            crate::ui::selectable_text::take_pending_context_link()
                        {
                            menu = crate::ui::markdown_view::prepend_link_context_menu_items(
                                menu,
                                target,
                                Some(Arc::new(move |msg, cx| {
                                    let _ = banner_owner.update(cx, |this, cx| {
                                        this.set_banner(msg, false, cx);
                                    });
                                })),
                                true,
                            );
                        }
                        let selected = TextSelection::selected_text(window, cx);
                        let copy_text = selected;
                        let has_selection = !copy_text.is_empty();
                        let can_quote = !copy_text.trim().is_empty()
                            && quote_owner
                                .upgrade()
                                .is_some_and(|owner| owner.read(cx).can_quote_selection(cx));
                        let quote_shortcut = quote::quote_shortcut_label();
                        if has_selection {
                            menu = menu.item(
                                PopupMenuItem::new("复制选中内容")
                                    .icon(IconName::Copy)
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy_text.clone(),
                                        ));
                                    }),
                            );
                        }
                        if can_quote {
                            menu = menu.item(
                                PopupMenuItem::new(format!("引用选中内容 ({quote_shortcut})"))
                                    .icon(quote::quote_menu_icon())
                                    .on_click(move |_, window, cx| {
                                        TukaApp::quote_selection(&quote_owner, window, cx);
                                    }),
                            );
                        }
                        menu = menu.item(PopupMenuItem::new("全选").on_click(
                            move |_, window, cx| {
                                if virtual_enabled() {
                                    let _ = select_owner
                                        .update(cx, |app, cx| app.select_timeline(window, cx));
                                } else {
                                    TextSelection::select_all(window, cx)
                                }
                            },
                        ));
                        if has_selection {
                            menu = menu.item(
                                PopupMenuItem::new("清除选区")
                                    .icon(IconName::X)
                                    .on_click(|_, window, cx| {
                                        TextSelection::clear(window, cx);
                                    }),
                            );
                        }
                        menu
                    }))
                    .child(scrollbar)
                    .child(
                        div()
                            .absolute()
                            .bottom_0()
                            .left_0()
                            .right_0()
                            .h(px(22.))
                            .bg(gpui::linear_gradient(
                                180.,
                                gpui::linear_color_stop(theme.background.opacity(0.0), 0.0),
                                gpui::linear_color_stop(theme.background, 1.0),
                            )),
                    )
                    .child(if !self.follow_output {
                        div()
                            .absolute()
                            .bottom_5()
                            .right_5()
                            .rounded_full()
                            .shadow_sm()
                            .child(
                                Button::new("jump-to-latest")
                                    .accessibility_id("tuka.chat.jump-to-latest")
                                    .accessibility_label("回到最新消息")
                                    .secondary()
                                    .small()
                                    .rounded_full()
                                    .icon(Icon::new(IconName::ArrowDown).xsmall())
                                    .label("回到最新")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.follow_output = true;
                                        cx.notify();
                                    })),
                            )
                            .into_any_element()
                    } else {
                        div().into_any_element()
                    })
                    .child(quote),
            );
        }

        let theme = cx.theme();
        // Live execution activity indicator
        let status_banner = resolve_chat_status_banner(
            self.session_loading,
            self.loading_session_id.as_deref(),
            &self.current_vm.session_id,
            self.current_vm.running,
            &self.running_sessions,
            &self.current_vm.active_status_label(),
        );
        if let Some(banner) = status_banner {
            let status_text = banner.status_text;
            let active_agent = if banner.show_running_controls {
                self.current_vm
                    .turns
                    .iter()
                    .rev()
                    .take_while(|t| !t.is_user())
                    .flat_map(|t| t.tool_calls.iter().rev())
                    .find(|tc| {
                        tc.is_subagent()
                            && !tc.completed
                            && self.current_vm.running
                    })
            } else {
                None
            };
            let activity = if let Some(tc) = active_agent {
                let inv = tc.invocation_id.clone();
                let call = tc.call_id.clone();
                let open = callbacks.on_open_agent.clone();
                let agent_label = if tc.name == "coding_agent" {
                    "编码子代理"
                } else if tc.name == "computer_agent" {
                    "桌面操控子代理"
                } else {
                    "浏览器子代理"
                };
                let step = callbacks
                    .latest_steps
                    .get(&(inv.clone(), call.clone()))
                    .map(|step| status_first_line(step))
                    .unwrap_or("正在准备");
                Button::new("active-agent-details")
                    .ghost()
                    .xsmall()
                    .min_w_0()
                    .truncate()
                    .label(format!("{agent_label} · {step}"))
                    .icon(Icon::new(IconName::ChevronRight).xsmall())
                    .on_click(move |_, _, cx| open(inv.clone(), call.clone(), cx))
                    .into_any_element()
            } else {
                div()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(theme.foreground)
                    .child(status_text.clone())
                    .into_any_element()
            };
            let aria_label = if banner.show_running_controls {
                format!("{status_text}，按 Esc 可随时停止")
            } else {
                status_text.clone()
            };
            let mut status_row = chat_content_column()
                .h_flex()
                .id("chat-run-status")
                .accessibility_id("tuka.chat.run-status")
                .role(Role::Status)
                .aria_label(aria_label)
                .py_1p5()
                .justify_between()
                .items_center()
                .gap_x_3()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .items_center()
                        .gap_2()
                        .child(Spinner::new().xsmall().color(theme.primary))
                        .child(activity),
                );
            if banner.show_running_controls {
                status_row = status_row.child(
                    div()
                        .min_w_0()
                        .max_w(gpui::relative(0.6))
                        .truncate()
                        .text_xs()
                        .text_color(crate::ui::theme::quiet_text(self.is_dark))
                        .child(
                            if self
                                .cancelling_sessions
                                .contains(&self.current_vm.session_id)
                            {
                                "正在停止当前任务…"
                            } else if cfg!(target_os = "macos") {
                                "Enter 排队 · ⌘Enter 实时引导 · Shift+Enter 换行"
                            } else {
                                "Enter 排队 · Ctrl+Enter 实时引导 · Shift+Enter 换行"
                            },
                        ),
                );
            }
            root = root.child(status_row);
            let queued_steers = if banner.show_running_controls {
                self.pending_steers
                    .get(&self.current_vm.session_id)
                    .cloned()
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            if !queued_steers.is_empty() {
                let mut steer_strip = chat_content_column().v_flex().pb_1().gap_1();
                for s in &queued_steers {
                    steer_strip = steer_strip.child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .px_2p5()
                            .py_1()
                            .rounded_md()
                            .bg(theme.secondary)
                            .border_1()
                            .border_color(theme.border)
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("实时引导（正在切换）：")
                            .child(
                                div()
                                    .text_color(theme.foreground)
                                    .child(s.preview()),
                            ),
                    );
                }
                root = root.child(steer_strip);
            }
        }

        if let Some(strip) = self.pending_strip(cx) {
            root = root.child(chat_content_column().child(strip));
        }
        if let Some(strip) = self.shared_strip(&self.current_vm.session_id, cx) {
            root = root.child(chat_content_column().child(strip));
        }
        let queued_messages = self.message_queue.messages(&self.current_vm.session_id);
        if !queued_messages.is_empty() {
            let mut queue_strip = chat_content_column()
                .v_flex()
                .id("queued-messages")
                .accessibility_id("tuka.chat.queue")
                .role(Role::List)
                .aria_label("待发送消息队列，当前任务结束后按顺序发送")
                .pb_1()
                .max_h(px(180.))
                .overflow_y_scroll()
                .gap_1();
            let paused = self.message_queue.is_paused(&self.current_vm.session_id);
            let question_pending = self
                .pending_questions
                .contains_key(&self.current_vm.session_id);
            queue_strip = queue_strip.child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "待发送（{}）{}",
                                queued_messages.len(),
                                if self.api.shared_runs() {
                                    " · 旧版本地待发，逐条确认导入"
                                } else if paused {
                                    " · 已暂停"
                                } else {
                                    ""
                                }
                            )),
                    )
                    .when(paused && !self.api.shared_runs(), |header| {
                        header.child(
                            Button::new("resume-message-queue")
                                .secondary()
                                .xsmall()
                                .label("继续发送队列")
                                .disabled(
                                    self.current_vm.running
                                        || self.session_loading
                                        || question_pending,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let sid = this.current_vm.session_id.clone();
                                    this.message_queue.resume(&sid);
                                    this.send_next_queued_message(sid, cx);
                                    cx.notify();
                                })),
                        )
                    }),
            );
            for message in queued_messages {
                let id = message.id;
                let sid = self.current_vm.session_id.clone();
                let remove_sid = sid.clone();
                let request = &message.request;
                let attachment_count = request.images.len() + request.files.len();
                let preview: String = request.message.chars().take(96).collect();
                let suffix = if request.message.chars().count() > 96 {
                    "…"
                } else {
                    ""
                };
                let attachments = if attachment_count > 0 {
                    format!(" · {attachment_count} 个附件")
                } else {
                    String::new()
                };
                let running = self.current_vm.running;
                queue_strip = queue_strip.child(
                    h_flex()
                        .id(("queued-message", id))
                        .role(Role::ListItem)
                        .items_center()
                        .gap_1p5()
                        .px_2p5()
                        .py_1()
                        .rounded_md()
                        .bg(theme.secondary)
                        .border_1()
                        .border_color(theme.border)
                        .text_xs()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(format!("{preview}{suffix}{attachments}")),
                        )
                        .child(
                            Button::new(("send-queued", id))
                                .ghost()
                                .xsmall()
                                .accessibility_label(if self.api.shared_runs() {
                                    "导入此条"
                                } else if running {
                                    "立即发送此消息以引导当前任务"
                                } else {
                                    "立即发送此条"
                                })
                                .when(self.api.shared_runs(), |b| b.label("导入"))
                                .icon(Icon::new(IconName::ArrowUp).xsmall())
                                .tooltip(if self.api.shared_runs() {
                                    "将此条导入共享队列，空闲时会立即执行"
                                } else if message.sending {
                                    "正在发送…"
                                } else if running {
                                    "立即发送，实时引导当前任务"
                                } else {
                                    "立即发送此条"
                                })
                                .disabled(
                                    message.sending || (!self.api.shared_runs() &&
                                        (question_pending || self.session_loading)),
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if this.api.shared_runs() {
                                        this.import_legacy_message(&sid, id, cx);
                                    } else if this.current_vm.running {
                                        this.steer_queued_message(sid.clone(), id, cx);
                                    } else {
                                        this.send_queued_message(sid.clone(), id, cx);
                                    }
                                })),
                        )
                        .child(
                            Button::new(("edit-queued", id))
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::Pencil).xsmall())
                                .tooltip("放回输入框编辑")
                                .disabled(
                                    message.sending || question_pending || self.session_loading,
                                )
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.edit_queued_message(id, window, cx)
                                })),
                        )
                        .child(
                            Button::new(("remove-queued", id))
                                .ghost()
                                .xsmall()
                                .tooltip("移除排队消息")
                                .icon(Icon::new(IconName::X).xsmall())
                                .disabled(message.sending)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.message_queue.remove(&remove_sid, id);
                                    cx.notify();
                                })),
                        ),
                );
            }
            root = root.child(queue_strip);
        }

        if let Some(cards) = async_cards { root = root.child(chat_content_column().child(cards)); }
        if let Some(panel) = self.question_card(cx) {
            root = root.child(panel);
        }

        if self
            .pending_questions
            .contains_key(&self.current_vm.session_id)
        {
            root = root.child(
                chat_content_column().pb_3().child(
                    h_flex()
                        .id("composer-question-lock")
                        .role(Role::Status)
                        .w_full()
                        .px_3()
                        .py_2()
                        .gap_2()
                        .rounded_md()
                        .bg(cx.theme().secondary)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .child("请先在上方回答 Agent 的提问，或选择跳过。"),
                        )
                        .child(
                            Button::new("stop-awaiting-question")
                                .xsmall()
                                .secondary()
                                .label("停止任务")
                                .disabled(
                                    self.cancelling_sessions
                                        .contains(&self.current_vm.session_id),
                                )
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.cancel_current_run(cx)),
                                ),
                        ),
                ),
            );
        } else if let Some(composer) = composer {
            root = root.child(
                chat_content_column().pb_4().pt_1p5().child(
                    v_flex()
                        .w_full()
                        .gap_2()
                        .children(self.work_strip(latest_plan, &callbacks.on_work_action, cx))
                        .child(composer),
                ),
            );
        }

        let mut workspace_row = h_flex()
            .id("chat-file-drop")
            .relative()
            .when(
                !self.diff_fullscreen
                    && !self.session_loading
                    && !self
                        .pending_questions
                        .contains_key(&self.current_vm.session_id),
                |row| {
                    row.drag_over::<gpui::ExternalPaths>(|style, _, _, cx| {
                        style
                            .bg(cx.theme().primary.opacity(0.13))
                            .border_2()
                            .border_color(cx.theme().primary)
                    })
                    .on_drop(cx.listener(
                        |this, paths: &gpui::ExternalPaths, _, cx| {
                            this.import_attachments(
                                paths.paths().to_vec(),
                                this.current_composer_key(),
                                cx,
                            );
                        },
                    ))
                },
            )
            .flex_1()
            .h_full()
            .min_h_0()
            .min_w_0()
            .items_start()
            .overflow_hidden();

        let hide_main_for_expand =
            self.right_wb.workbench_open && self.right_wb.workbench_expanded;
        if !hide_main_for_expand {
            let main_el = if virtual_enabled() {
                root.into_any_element()
            } else {
                root.contain_text_selection("legacy-selection")
                    .into_any_element()
            };
            workspace_row = workspace_row.child(main_el);
        }

        if self.right_wb.workbench_open {
            workspace_row = workspace_row.child(self.render_right_workbench(window, cx));
            if self.right_wb.overview_open {
                workspace_row = workspace_row.child(self.render_overview_popover(cx));
            }
        } else if self.right_wb.overview_open {
            workspace_row = workspace_row.child(self.render_overview_drawer(window, cx));
        }
        let workspace_row = self.attach_workbench_resize_tracker(workspace_row, cx);
        self.with_terminal(workspace_row.into_any_element(), window, cx)
    }

    fn cancel_background_subagent(
        &mut self,
        session_id: String,
        task_id: String,
        cx: &mut Context<Self>,
    ) {
        if session_id.is_empty() || task_id.is_empty() {
            return;
        }
        let api = self.api.clone();
        let generation = api.generation();
        let job = self
            .rt
            .spawn(async move { api.cancel_task(&session_id, &task_id).await });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                if this.api.generation() != generation {
                    return;
                }
                if !matches!(result, Ok(Ok(()))) {
                    this.set_banner("停止子代理任务失败，请重试".to_string(), true, cx);
                }
            });
        })
        .detach();
    }

    fn render_subagent_detail_panel(
        &self,
        tc: &ToolCallItem,
        vm: &SessionViewModel,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let sid = vm.session_id.as_str();
        let workspace_root = vm
            .workspace_roots
            .first()
            .or_else(|| self.current_vm.workspace_roots.first())
            .or_else(|| self.workspace.context.roots.first())
            .map(String::as_str)
            .unwrap_or("");
        let bg_task_id = tc.active_background_subagent_task_id().map(str::to_owned);
        let bg_active = bg_task_id.is_some();
        let bg_status = tc.active_background_subagent_status();
        let done = !bg_active && (tc.completed || !vm.running);
        let interrupted = !bg_active && ((done && !tc.completed) || tc.is_interrupted_result());
        let is_err = !bg_active
            && !interrupted
            && (tc.result.as_ref().is_some_and(|r| r.get("error").is_some())
                || tc.is_failed_subagent_status());
        let agent_key = (sid.to_owned(), tc.invocation_id.clone(), tc.call_id.clone());
        let steps_live = self.agent_steps.get(&agent_key);
        let resolved_steps = resolve_subagent_steps(steps_live, tc.result.as_ref());
        let steps_from_res = tc
            .result
            .as_ref()
            .and_then(|r| r.get("steps").or_else(|| r.get("step")))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let max_steps = steps_from_res.max(resolved_steps.len() as u64);
        let steps_count = (max_steps > 0).then_some(max_steps);
        let path_available = |p: &Path| {
            self.api.remote.is_some()
                || p.to_string_lossy().starts_with("/__tuka_async__/")
                || p.exists()
        };
        let screenshot_paths: Vec<PathBuf> = tc
            .result
            .as_ref()
            .and_then(|r| r.get("screenshots"))
            .and_then(|v| v.as_array())
            .map(|shots| {
                shots
                    .iter()
                    .filter_map(|v| v.as_str())
                    .map(PathBuf::from)
                    .filter(|p| path_available(p))
                    .collect()
            })
            .unwrap_or_default();
        let step_screenshots: Vec<(u64, String, PathBuf)> = resolved_steps
            .iter()
            .filter_map(|(n, step)| {
                if !is_screenshot_step(&step.action) {
                    return None;
                }
                let path = step.screenshot_path.as_ref()?;
                path_available(path).then(|| (*n, step.action.clone(), path.clone()))
            })
            .collect();
        let inline_shot_keys: HashSet<String> = step_screenshots
            .iter()
            .map(|(_, _, p)| normalize_screenshot_path_key(&p.to_string_lossy()))
            .collect();
        let mut seen_remaining_keys: HashSet<String> = HashSet::new();
        let remaining_screenshot_paths: Vec<PathBuf> = screenshot_paths
            .iter()
            .filter(|p| {
                let key = normalize_screenshot_path_key(&p.to_string_lossy());
                !inline_shot_keys.contains(&key) && seen_remaining_keys.insert(key)
            })
            .cloned()
            .collect();
        let total_screenshot_count = step_screenshots.len() + remaining_screenshot_paths.len();

        let is_partial = !bg_active && tc.is_partial_subagent_status();
        let status_badge = if !done {
            let running_label = match bg_status {
                Some("queued") => "排队中",
                Some("cancelling") => "正在停止",
                _ => "运行中",
            };
            let running_color = if bg_status == Some("cancelling") {
                theme.warning
            } else {
                theme.primary
            };
            h_flex()
                .items_center()
                .gap_1()
                .px_2()
                .py_0p5()
                .rounded_full()
                .bg(running_color.opacity(0.14))
                .text_xs()
                .text_color(running_color)
                .child(Spinner::new().xsmall().color(running_color))
                .child(running_label)
                .into_any_element()
        } else if interrupted {
            h_flex()
                .items_center()
                .gap_1()
                .px_2()
                .py_0p5()
                .rounded_full()
                .bg(theme.warning.opacity(0.14))
                .text_xs()
                .text_color(theme.warning)
                .child(Icon::new(IconName::Square).xsmall())
                .child("已停止")
                .into_any_element()
        } else if is_err {
            h_flex()
                .items_center()
                .gap_1()
                .px_2()
                .py_0p5()
                .rounded_full()
                .bg(theme.danger.opacity(0.14))
                .text_xs()
                .text_color(theme.danger)
                .child(Icon::new(IconName::CircleAlert).xsmall())
                .child("执行失败")
                .into_any_element()
        } else if tc.is_expired_subagent() || is_partial {
            h_flex()
                .items_center()
                .gap_1()
                .px_2()
                .py_0p5()
                .rounded_full()
                .bg(theme.warning.opacity(0.16))
                .text_xs()
                .text_color(theme.warning)
                .child(Icon::new(IconName::CircleAlert).xsmall())
                .child(if tc.is_expired_subagent() { "记录已过期" } else { "部分完成" })
                .into_any_element()
        } else {
            h_flex()
                .items_center()
                .gap_1()
                .px_2()
                .py_0p5()
                .rounded_full()
                .bg(theme.success.opacity(0.14))
                .text_xs()
                .text_color(theme.success)
                .child(Icon::new(IconName::CircleCheck).xsmall())
                .child("已完成")
                .into_any_element()
        };

        let is_computer = tc.name == "computer_agent";
        let agent_title = if is_computer {
            "桌面操控子代理"
        } else {
            "浏览器子代理"
        };
        let mut header_left = h_flex()
            .flex_1()
            .items_center()
            .gap_2()
            .min_w_0()
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(24.))
                    .rounded_md()
                    .flex_shrink_0()
                    .bg(theme.primary.opacity(0.14))
                    .child(Icon::new(IconName::Bot).xsmall().text_color(theme.primary)),
            )
            .child(
                a11y_heading("agent-detail", 2, agent_title)
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_semibold(),
            )
            .child(div().flex_shrink_0().child(status_badge));

        if let Some(count) = steps_count.filter(|c| *c > 0) {
            header_left = header_left.child(
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py_px()
                    .rounded_sm()
                    .bg(theme.secondary)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!("{count} 步")),
            );
        }
        if total_screenshot_count > 0 {
            header_left = header_left.child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .py_px()
                    .rounded_sm()
                    .bg(theme
                        .primary
                        .opacity(if self.is_dark { 0.16 } else { 0.10 }))
                    .border_1()
                    .border_color(
                        theme
                            .primary
                            .opacity(if self.is_dark { 0.30 } else { 0.22 }),
                    )
                    .text_xs()
                    .text_color(theme.primary)
                    .child(
                        Icon::new(IconName::Image)
                            .xsmall()
                            .text_color(theme.primary),
                    )
                    .child(format!("{total_screenshot_count} 张截图")),
            );
        }

        let mut body = v_flex().w_full().min_w_0().gap_3().p_3();

        // 1. Task Goal section
        if let Some(task) = tc.args.as_ref().and_then(|v| v["task"].as_str()) {
            let task = task.trim();
            if !task.is_empty() {
                let task_for_copy = task.to_owned();
                body = body.child(
                    v_flex()
                        .w_full()
                        .flex_shrink_0()
                        .rounded_lg()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.background)
                        .overflow_hidden()
                        .child(
                            h_flex()
                                .px_2p5()
                                .py_1p5()
                                .justify_between()
                                .items_center()
                                .bg(theme.secondary.opacity(0.45))
                                .border_b_1()
                                .border_color(theme.border.opacity(0.75))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(theme.muted_foreground)
                                        .child("任务目标"),
                                )
                                .child(copy_button(
                                    "agent-copy-task",
                                    task_for_copy,
                                    "复制任务指令",
                                    None,
                                    cx,
                                )),
                        )
                        .child(
                            div()
                                .id(named_id(format!(
                                    "agent-task-scroll:{}:{}",
                                    tc.invocation_id, tc.call_id
                                )))
                                .w_full()
                                .max_h(px(160.))
                                .overflow_y_scrollbar()
                                .child(
                                    div()
                                        .w_full()
                                        .px_3()
                                        .py_2()
                                        .text_xs()
                                        .line_height(px(19.))
                                        .text_color(theme.foreground)
                                        .child(selectable_text(
                                            named_id(format!(
                                                "agent-task-text:{}:{}",
                                                tc.invocation_id, tc.call_id
                                            )),
                                            task.to_owned(),
                                        )),
                                ),
                        ),
                );
            }
        }

        // 2. Environment & Target section (Browser or Desktop Computer Control)
        if is_computer {
            let platform = tc
                .result
                .as_ref()
                .and_then(|r| r["platform"].as_str())
                .unwrap_or("")
                .trim();
            let target_app = tc
                .result
                .as_ref()
                .and_then(|r| r["target_app"].as_str())
                .filter(|s| !s.trim().is_empty())
                .or_else(|| tc.args.as_ref().and_then(|a| a["app"].as_str()))
                .unwrap_or("")
                .trim();
            let target_title = tc
                .args
                .as_ref()
                .and_then(|a| a["title"].as_str())
                .unwrap_or("")
                .trim();
            let window_id = tc.args.as_ref().and_then(|a| a["window_id"].as_u64());

            if !platform.is_empty()
                || !target_app.is_empty()
                || !target_title.is_empty()
                || window_id.is_some()
            {
                let mut pills = h_flex().flex_wrap().items_center().gap_1p5();
                if !platform.is_empty() {
                    let platform_label = match platform.to_ascii_lowercase().as_str() {
                        "windows" => "Windows",
                        "darwin" | "macos" => "macOS",
                        _ => platform,
                    };
                    pills = pills.child(
                        div()
                            .px_1p5()
                            .py_px()
                            .rounded_sm()
                            .bg(theme.primary.opacity(0.12))
                            .text_xs()
                            .font_medium()
                            .text_color(theme.primary)
                            .child(platform_label.to_owned()),
                    );
                }
                if !target_app.is_empty() {
                    pills = pills.child(
                        div()
                            .px_1p5()
                            .py_px()
                            .rounded_sm()
                            .bg(theme.secondary)
                            .text_xs()
                            .text_color(theme.foreground)
                            .child(target_app.to_owned()),
                    );
                }
                if let Some(wid) = window_id {
                    pills = pills.child(
                        div()
                            .px_1p5()
                            .py_px()
                            .rounded_sm()
                            .bg(theme.secondary)
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("window #{wid}")),
                    );
                }
                let mut target_card = v_flex()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .p_2p5()
                    .gap_1p5()
                    .child(pills);
                if !target_title.is_empty() {
                    target_card = target_card.child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .line_height(px(18.))
                            .text_color(theme.foreground)
                            .child(selectable_text(
                                named_id(format!(
                                    "agent-target-title:{}:{}",
                                    tc.invocation_id, tc.call_id
                                )),
                                target_title.to_owned(),
                            )),
                    );
                }
                body = body.child(target_card);
            }
        } else if let Some(result) = &tc.result {
            let browser = result["browser"].as_str().unwrap_or("").trim();
            let profile = result["profile"].as_str().unwrap_or("").trim();
            let mode = result["mode"].as_str().unwrap_or("").trim();
            let page_title = result["page_title"].as_str().unwrap_or("").trim();
            let current_url = result["current_url"].as_str().unwrap_or("").trim();

            if !browser.is_empty()
                || !profile.is_empty()
                || !page_title.is_empty()
                || !current_url.is_empty()
            {
                let mut pills = h_flex().flex_wrap().items_center().gap_1p5();
                if !browser.is_empty() {
                    let lower = browser.to_ascii_lowercase();
                    let browser_label = match lower.as_str() {
                        "edge" => "Microsoft Edge",
                        "chrome" => "Google Chrome",
                        _ => browser,
                    };
                    pills = pills.child(
                        div()
                            .px_1p5()
                            .py_px()
                            .rounded_sm()
                            .bg(theme.primary.opacity(0.12))
                            .text_xs()
                            .font_medium()
                            .text_color(theme.primary)
                            .child(browser_label.to_owned()),
                    );
                }
                if !profile.is_empty() {
                    pills = pills.child(
                        div()
                            .px_1p5()
                            .py_px()
                            .rounded_sm()
                            .bg(theme.secondary)
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(profile.to_owned()),
                    );
                }
                if !mode.is_empty() {
                    let mode_label = match mode {
                        "extension_bridge" | "extension" | "attached" => "扩展接管",
                        "direct_cdp" => "直连 CDP",
                        "launched" | "staged" => "独立会话",
                        other => other,
                    };
                    pills = pills.child(
                        div()
                            .px_1p5()
                            .py_px()
                            .rounded_sm()
                            .bg(theme.secondary)
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(mode_label.to_owned()),
                    );
                }

                let mut page_card = v_flex()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .p_2p5()
                    .gap_1p5()
                    .child(pills);

                if !page_title.is_empty() {
                    page_card = page_card.child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .line_height(px(18.))
                            .text_color(theme.foreground)
                            .child(selectable_text(
                                named_id(format!(
                                    "agent-page-title:{}:{}",
                                    tc.invocation_id, tc.call_id
                                )),
                                page_title.to_owned(),
                            )),
                    );
                }
                if !current_url.is_empty() {
                    let short = format_short_url(current_url);
                    let open_url = current_url.to_owned();
                    let copy_url = current_url.to_owned();
                    let ctx_url = current_url.to_owned();
                    let ctx_owner = cx.weak_entity();
                    page_card = page_card.child(
                        h_flex()
                            .id(named_id(format!(
                                "agent-current-url:{}:{}",
                                tc.invocation_id, tc.call_id
                            )))
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .justify_between()
                            .gap_1()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(theme.muted.opacity(0.6))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_color(theme.muted_foreground)
                                    .child(short),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_0p5()
                                    .child(copy_button(
                                        "agent-copy-url",
                                        copy_url,
                                        "复制完整链接",
                                        None,
                                        cx,
                                    ))
                                    .child(
                                        Button::new("agent-open-url")
                                            .ghost()
                                            .xsmall()
                                            .icon(Icon::new(IconName::ExternalLink).xsmall())
                                            .tooltip("在浏览器中打开")
                                            .accessibility_label("在浏览器中打开当前页面")
                                            .on_click(move |_, _, cx| {
                                                cx.open_url(&open_url);
                                            }),
                                    ),
                            )
                            .context_menu(move |menu, _, _| {
                                let banner_owner = ctx_owner.clone();
                                let target = crate::ui::markdown_view::MarkdownLinkTarget {
                                    kind: crate::ui::markdown_view::MarkdownLinkKind::Url,
                                    copy_text: ctx_url.clone(),
                                    open_url: crate::ui::markdown_view::safe_markdown_url(
                                        "", &ctx_url,
                                    )
                                    .map(|u| u.to_string()),
                                    reveal_path: None,
                                    can_preview_markdown: false,
                                    fallback_preview_path: None,
                                };
                                crate::ui::markdown_view::prepend_link_context_menu_items(
                                    menu,
                                    target,
                                    Some(Arc::new(move |msg, cx| {
                                        let _ = banner_owner.update(cx, |this, cx| {
                                            this.set_banner(msg, false, cx);
                                        });
                                    })),
                                    false,
                                )
                            }),
                    );
                }
                body = body.child(page_card);
            }
        }

        let agent_prefix = format!("agent:{}:{}", tc.invocation_id, tc.call_id);

        let summary_pair = (!bg_active).then(|| tc.result.as_ref()).flatten().and_then(|result| {
            if result.get("error").is_none() {
                let summary_raw = result["summary"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        serde_json::to_string_pretty(result).unwrap_or_else(|_| result.to_string())
                    });
                let summary_doc = IncrementalMarkdownDoc::from_complete(&summary_raw);
                Some((summary_raw, summary_doc))
            } else {
                None
            }
        });

        let subagent_gallery = collect_subagent_images_with_steps(
            &agent_prefix,
            &step_screenshots,
            summary_pair.as_ref().map(|(_, doc)| doc),
            &remaining_screenshot_paths,
            workspace_root,
            &self.api,
        );
        let subagent_preview_entity = cx.entity().clone();
        let subagent_prewarm_entity = cx.entity().clone();
        let subagent_gallery_for_cb = subagent_gallery.clone();
        let on_preview_subagent_image = OnPreviewImage::new(
            move |key, fallback, cx| {
                let gallery = subagent_gallery_for_cb.clone();
                subagent_preview_entity.update(cx, |this, cx| {
                    this.open_gallery_image(
                        gallery,
                        key,
                        fallback,
                        ImageGallerySource::Subagent,
                        cx,
                    );
                });
            },
            move |source, cx| {
                subagent_prewarm_entity.update(cx, |this, cx| {
                    this.prewarm_preview_image(source, ImageGallerySource::Subagent, cx);
                });
            },
        );

        // 3. Live / Recorded Step Timeline
        if !resolved_steps.is_empty() {
            let ring = theme.ring;
            let hover_border = theme.primary.opacity(0.65);
            let timeline = v_flex()
                .w_full()
                .rounded_lg()
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .overflow_hidden()
                .child(
                    h_flex()
                        .px_2p5()
                        .py_1p5()
                        .justify_between()
                        .items_center()
                        .bg(theme.secondary.opacity(0.45))
                        .border_b_1()
                        .border_color(theme.border.opacity(0.75))
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .text_color(theme.muted_foreground)
                                .child("执行轨迹"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(format!("{} 步", resolved_steps.len())),
                        ),
                );
            let mut rows = v_flex().p_2p5().gap_2();
            for (n, step) in &resolved_steps {
                let mut step_content = v_flex().flex_1().min_w_0().gap_1p5().child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_xs()
                        .line_height(px(18.))
                        .text_color(theme.foreground)
                        .child(selectable_text(
                            named_id(format!(
                                "agent-step:{}:{}:{n}",
                                tc.invocation_id, tc.call_id
                            )),
                            step.action.clone(),
                        )),
                );
                if is_screenshot_step(&step.action)
                    && let Some(path) = step
                        .screenshot_path
                        .as_ref()
                        .filter(|p| path_available(p))
                {
                    let shot_key = subagent_step_shot_key(&agent_prefix, *n);
                    let shot_title = format!("第 {n:02} 步 · {}", step.action);
                    let open_target = self
                        .api
                        .remote
                        .is_none()
                        .then(|| path.to_string_lossy().into_owned());
                    let fallback_item = ImagePreviewItem {
                        key: shot_key.clone(),
                        source: self.api.screenshot(&path),
                        title: shot_title.clone(),
                        open_target,
                    };
                    let cb_down = on_preview_subagent_image.clone();
                    let source_down = fallback_item.source.clone();
                    let cb_click = on_preview_subagent_image.clone();
                    let key_click = shot_key.clone();
                    let item_click = fallback_item.clone();
                    let cb_key = on_preview_subagent_image.clone();
                    let key_key = shot_key.clone();
                    let item_key = fallback_item;

                    let known_dims = lookup_image_dimensions(&source_down);
                    let mut shot_card = div()
                        .id(named_id(shot_key))
                        .role(Role::Image)
                        .aria_label(format!("{shot_title}，点击查看大图"))
                        .focusable()
                        .tab_stop(true)
                        .w_full()
                        .rounded_md()
                        .overflow_hidden()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.muted.opacity(0.35))
                        .cursor_pointer()
                        .focus_visible(move |s| s.border_color(ring))
                        .hover(move |s| s.border_color(hover_border))
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            GlobalState::suppress_text_selection(cx);
                            cb_down.prewarm(source_down.clone(), cx);
                        })
                        .on_click(move |_, _, cx| {
                            cb_click.open(key_click.clone(), item_click.clone(), cx);
                        })
                        .on_key_down(move |event, _, cx| {
                            if is_activation_key(event) {
                                cx.stop_propagation();
                                cb_key.open(key_key.clone(), item_key.clone(), cx);
                            }
                        });
                    if let Some((w, h)) = known_dims {
                        shot_card = shot_card.max_h(px(180.));
                        shot_card.style().aspect_ratio = Some((w as f32) / (h as f32).max(1.0));
                        shot_card = shot_card.child(
                            img(self.api.screenshot(&path))
                                .image_cache(&self.subagent_image_cache)
                                .size_full()
                                .object_fit(gpui::ObjectFit::Contain),
                        );
                    } else {
                        shot_card = shot_card.child(
                            img(self.api.screenshot(&path))
                                .image_cache(&self.subagent_image_cache)
                                .w_full()
                                .max_h(px(180.)),
                        );
                    }
                    step_content = step_content.child(shot_card);
                }
                rows = rows.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_start()
                        .gap_2()
                        .child(
                            div()
                                .flex_shrink_0()
                                .px_1p5()
                                .py_px()
                                .rounded_sm()
                                .bg(theme.secondary)
                                .font_family(theme.mono_font_family.clone())
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(format!("{n:02}")),
                        )
                        .child(step_content),
                );
            }
            body = body.child(timeline.child(rows));
        } else if !done {
            let status = self
                .agent_status
                .get(&agent_key)
                .map(String::as_str)
                .unwrap_or("正在准备");
            body = body.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .p_2p5()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(Spinner::new().xsmall().color(theme.primary))
                    .child(status.to_owned()),
            );
        }

        // 4. Rendered Markdown Summary or Error + unified subagent image gallery
        if !bg_active && let Some(result) = &tc.result {
            if let Some(err_val) = result.get("error") {
                let err_text = err_val
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| err_val.to_string());
                if interrupted {
                    body = body.child(
                        v_flex()
                            .w_full()
                            .gap_1()
                            .p_3()
                            .rounded_lg()
                            .border_1()
                            .border_color(theme.warning.opacity(0.4))
                            .bg(theme.warning.opacity(0.08))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(theme.warning)
                                    .child(Icon::new(IconName::Square).xsmall())
                                    .child("任务已停止（工具返回前被中止，可能已部分执行）"),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .text_xs()
                                    .line_height(px(18.))
                                    .text_color(theme.muted_foreground)
                                    .child(selectable_text(
                                        named_id(format!("{agent_prefix}:err:sel")),
                                        err_text,
                                    )),
                            ),
                    );
                } else {
                    body = body.child(
                        h_flex()
                            .w_full()
                            .items_start()
                            .gap_2()
                            .p_3()
                            .rounded_lg()
                            .border_1()
                            .border_color(theme.danger.opacity(0.5))
                            .bg(theme.danger.opacity(0.08))
                            .child(
                                Icon::new(IconName::CircleAlert)
                                    .small()
                                    .text_color(theme.danger),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .line_height(px(18.))
                                    .text_color(theme.danger)
                                    .child(selectable_text(
                                        named_id(format!("{agent_prefix}:err:sel")),
                                        err_text,
                                    )),
                            ),
                    );
                }
            } else if let Some((summary_raw, summary_doc)) = &summary_pair {
                let summary_for_copy = summary_raw.clone();
                body = body.child(
                    v_flex()
                        .w_full()
                        .rounded_lg()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.background)
                        .overflow_hidden()
                        .child(
                            h_flex()
                                .px_2p5()
                                .py_1p5()
                                .justify_between()
                                .items_center()
                                .bg(theme.secondary.opacity(0.45))
                                .border_b_1()
                                .border_color(theme.border.opacity(0.75))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(theme.muted_foreground)
                                        .child("执行总结"),
                                )
                                .child(copy_button(
                                    "agent-copy-summary",
                                    summary_for_copy,
                                    "复制子代理执行总结",
                                    Some("复制"),
                                    cx,
                                )),
                        )
                        .child(
                            gpui::image_cache(self.subagent_image_cache.clone())
                                .w_full()
                                .min_w_0()
                                .px_3()
                                .py_2p5()
                                .child(render_compact_markdown_doc(
                                    &agent_prefix,
                                    summary_doc,
                                    workspace_root,
                                    &self.api,
                                    Some(&on_preview_subagent_image),
                                    cx,
                                )),
                        ),
                );
            }

            // 5. Remaining screenshots gallery if any (e.g. zoomed crops or legacy runs without step metadata)
            if !remaining_screenshot_paths.is_empty() {
                let ring = theme.ring;
                let hover_border = theme.primary.opacity(0.65);
                let mut gallery = v_flex()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .p_2p5()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(theme.muted_foreground)
                            .child(format!("页面截图（{}）", remaining_screenshot_paths.len())),
                    );
                for (idx, path) in remaining_screenshot_paths.into_iter().enumerate() {
                    let shot_key = format!("{agent_prefix}:shot:{idx}");
                    let shot_title = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("页面截图 {}", idx + 1));
                    let open_target = self
                        .api
                        .remote
                        .is_none()
                        .then(|| path.to_string_lossy().into_owned());
                    let fallback_item = ImagePreviewItem {
                        key: shot_key.clone(),
                        source: self.api.screenshot(&path),
                        title: shot_title.clone(),
                        open_target,
                    };
                    let cb_down = on_preview_subagent_image.clone();
                    let source_down = fallback_item.source.clone();
                    let cb_click = on_preview_subagent_image.clone();
                    let key_click = shot_key.clone();
                    let item_click = fallback_item.clone();
                    let cb_key = on_preview_subagent_image.clone();
                    let key_key = shot_key.clone();
                    let item_key = fallback_item;

                    let known_dims = lookup_image_dimensions(&source_down);
                    let mut gallery_card = div()
                        .id(named_id(shot_key))
                        .role(Role::Image)
                        .aria_label(format!("{shot_title}，点击查看大图"))
                        .focusable()
                        .tab_stop(true)
                        .w_full()
                        .rounded_md()
                        .overflow_hidden()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.muted.opacity(0.35))
                        .cursor_pointer()
                        .focus_visible(move |s| s.border_color(ring))
                        .hover(move |s| s.border_color(hover_border))
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            GlobalState::suppress_text_selection(cx);
                            cb_down.prewarm(source_down.clone(), cx);
                        })
                        .on_click(move |_, _, cx| {
                            cb_click.open(key_click.clone(), item_click.clone(), cx);
                        })
                        .on_key_down(move |event, _, cx| {
                            if is_activation_key(event) {
                                cx.stop_propagation();
                                cb_key.open(key_key.clone(), item_key.clone(), cx);
                            }
                        });
                    if let Some((w, h)) = known_dims {
                        gallery_card = gallery_card.max_h(px(220.));
                        gallery_card.style().aspect_ratio = Some((w as f32) / (h as f32).max(1.0));
                        gallery_card = gallery_card.child(
                            img(self.api.screenshot(&path))
                                .image_cache(&self.subagent_image_cache)
                                .size_full()
                                .object_fit(gpui::ObjectFit::Contain),
                        );
                    } else {
                        gallery_card = gallery_card.child(
                            img(self.api.screenshot(&path))
                                .image_cache(&self.subagent_image_cache)
                                .w_full()
                                .max_h(px(220.)),
                        );
                    }
                    gallery = gallery.child(gallery_card);
                }
                body = body.child(gallery);
            }
        } else if done {
            body = body.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .p_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted.opacity(0.45))
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(Icon::new(IconName::CircleAlert).xsmall())
                    .child("执行已结束，未收到返回结果。"),
            );
        }

        let stop_button = bg_task_id.map(|tid| {
            let sid_stop = sid.to_owned();
            Button::new(named_id(format!(
                "agent-bg-stop:{}:{}",
                tc.invocation_id, tc.call_id
            )))
            .secondary()
            .xsmall()
            .icon(Icon::new(IconName::Square).xsmall())
            .label(if bg_status == Some("cancelling") {
                "停止中…"
            } else {
                "停止"
            })
            .disabled(bg_status == Some("cancelling"))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.cancel_background_subagent(sid_stop.clone(), tid.clone(), cx);
            }))
        });

        v_flex()
            .flex_1()
            .w_full()
            .h_full()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .bg(theme.background)
            .child(
                h_flex()
                    .px_3()
                    .h(px(36.))
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .border_b_1()
                    .border_color(theme.border.opacity(0.75))
                    .child(header_left)
                    .when_some(stop_button, |h, btn| h.child(btn)),
            )
            .child(
                div()
                    .id(named_id(format!(
                        "agent-log:{}:{}",
                        tc.invocation_id, tc.call_id
                    )))
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scrollbar()
                    .child(body)
                    .context_menu({
                        let banner_owner = cx.weak_entity();
                        move |menu, window, cx| {
                            let banner_owner = banner_owner.clone();
                            crate::ui::markdown_view::populate_markdown_context_menu(
                                menu,
                                window,
                                cx,
                                Some(Arc::new(move |msg, cx| {
                                    let _ = banner_owner.update(cx, |this, cx| {
                                        this.set_banner(msg, false, cx);
                                    });
                                })),
                            )
                        }
                    }),
            )
            .contain_text_selection("subagent-selection")
    }

    fn render_top_chrome(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let ring = theme.ring;
        let is_dark = self.is_dark;
        let card_border = crate::ui::theme::subtle_card_border(is_dark);
        let hover_border = crate::ui::theme::focused_card_border(is_dark);
        let quiet = crate::ui::theme::quiet_text(is_dark);
        let app_menu = cx.weak_entity();
        let in_session =
            self.active_page == ActivePage::Chat && !self.current_vm.session_id.is_empty();
        let export_sid = self.current_vm.session_id.clone();
        let chatgpt_account_badge = resolve_session_chatgpt_account_badge(
            in_session,
            &self.current_vm.model,
            &self.settings,
        );
        let session_usage = if in_session {
            let live_subagent_usage: HashMap<(String, String), ReplyUsage> = self
                .agent_usage
                .iter()
                .filter(|((sid, _, _), _)| sid == &self.current_vm.session_id)
                .map(|((_, inv, call), usage)| ((inv.clone(), call.clone()), usage.clone()))
                .collect();
            ReplyUsage::for_session(&self.current_vm.turns, &live_subagent_usage)
        } else {
            None
        };
        let search_shortcut = if cfg!(target_os = "macos") {
            "⌘K"
        } else {
            "Ctrl+K"
        };

        let left_cluster = h_flex()
            .items_center()
            .gap_1()
            .flex_shrink_0()
            .child(
                Button::new("top-toggle-sidebar")
                    .accessibility_id("tuka.chat.toggle-sidebar")
                    .accessibility_label(match (self.sidebar_visible, cfg!(target_os = "macos")) {
                        (true, true) => "收起侧边栏，快捷键 Command B",
                        (false, true) => "展开侧边栏，快捷键 Command B",
                        (true, false) => "收起侧边栏，快捷键 Ctrl B",
                        (false, false) => "展开侧边栏，快捷键 Ctrl B",
                    })
                    .aria_expanded(self.sidebar_visible)
                    .tooltip(if cfg!(target_os = "macos") {
                        "切换侧边栏 (⌘B)"
                    } else {
                        "切换侧边栏 (Ctrl+B)"
                    })
                    .ghost()
                    .xsmall()
                    .icon(
                        Icon::new(if self.sidebar_visible {
                            IconName::PanelLeft
                        } else {
                            IconName::PanelLeftOpen
                        })
                        .small()
                        .text_color(theme.muted_foreground),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_sidebar_responsive();
                        cx.notify();
                    })),
            )
            .child(
                Button::new("top-nav-back")
                    .accessibility_id("tuka.top.back")
                    .accessibility_label("后退")
                    .tooltip(if cfg!(target_os = "macos") {
                        "后退 (⌘←)"
                    } else {
                        "后退 (Alt+←)"
                    })
                    .ghost()
                    .xsmall()
                    .disabled(!self.can_go_back())
                    .icon(
                        Icon::new(IconName::ArrowLeft)
                            .xsmall()
                            .text_color(theme.muted_foreground),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.navigate_back(cx);
                    })),
            )
            .child(
                Button::new("top-nav-forward")
                    .accessibility_id("tuka.top.forward")
                    .accessibility_label("前进")
                    .tooltip(if cfg!(target_os = "macos") {
                        "前进 (⌘→)"
                    } else {
                        "前进 (Alt+→)"
                    })
                    .ghost()
                    .xsmall()
                    .disabled(!self.can_go_forward())
                    .icon(
                        Icon::new(IconName::ArrowRight)
                            .xsmall()
                            .text_color(theme.muted_foreground),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.navigate_forward(cx);
                    })),
            )
            .child(self.render_instance_pill(cx))
            .child(
                h_flex()
                    .id("top-search-btn")
                    .accessibility_id("tuka.top.search")
                    .role(Role::Button)
                    .aria_label("搜索对话")
                    .focusable()
                    .tab_stop(true)
                    .h(px(28.))
                    .ml_1()
                    .px_2p5()
                    .gap_1p5()
                    .items_center()
                    .rounded_full()
                    .bg(if self.search_visible {
                        theme.popover
                    } else {
                        theme.popover.opacity(0.72)
                    })
                    .border_1()
                    .border_color(if self.search_visible {
                        hover_border
                    } else {
                        card_border
                    })
                    .focus_visible(move |s| s.border_color(ring))
                    .hover(move |s| s.bg(theme.popover).border_color(hover_border))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.search_visible {
                            this.close_search_overlay(window, cx);
                        } else {
                            this.open_search_overlay(window, cx);
                        }
                    }))
                    .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                        if is_activation_key(event) {
                            cx.stop_propagation();
                            if this.search_visible {
                                this.close_search_overlay(window, cx);
                            } else {
                                this.open_search_overlay(window, cx);
                            }
                        }
                    }))
                    .child(
                        Icon::new(IconName::Search)
                            .xsmall()
                            .text_color(theme.muted_foreground),
                    )
                    .child(
                        div()
                            .text_size(typography::CHROME_LABEL)
                            .text_color(theme.muted_foreground)
                            .child("搜索"),
                    )
                    .child(div().text_xs().text_color(quiet).child(search_shortcut)),
            );

        let is_windows = cfg!(target_os = "windows");
        let is_macos = cfg!(target_os = "macos");
        let macos_traffic_lights = is_macos && !window.is_fullscreen();
        let title = match self.active_page {
            ActivePage::Settings => Some(match self.settings_tab {
                SettingsTab::Schedules => "定时任务",
                SettingsTab::Memory => "长期记忆",
                _ => "设置",
            }),
            ActivePage::Projects => Some("项目管理"),
            ActivePage::Chat => None,
        };
        let center_cluster = h_flex()
            .flex_1()
            .h_full()
            .min_w_0()
            .justify_center()
            .when(is_windows, |el| {
                el.window_control_area(gpui::WindowControlArea::Drag)
            })
            .when_some(title, |el, title| {
                el.px_4().child(
                    div()
                        .text_size(typography::CHROME_LABEL)
                        .font_medium()
                        .text_color(theme.muted_foreground)
                        .child(title),
                )
            });
        // AppKit doesn't use WindowControlArea::Drag. Only the non-interactive
        // center should move the window and honor the system double-click action.
        #[cfg(target_os = "macos")]
        let center_cluster = div().flex_1().min_w_0().child(
            gpui_component::TitleBar::new()
                .window_controls(false)
                .h(TOP_CHROME_HEIGHT)
                .p_0()
                .border_0()
                .rounded_none()
                .bg(theme.sidebar)
                .child(center_cluster),
        );

        let mut right_cluster = h_flex().items_center().gap_1().flex_shrink_0();
        if let Some(chatgpt_account) = chatgpt_account_badge {
            right_cluster = right_cluster.child(
                div()
                    .when(session_usage.is_none(), |d| d.mr_1p5())
                    .flex_shrink_0()
                    .child(render_session_chatgpt_account_pill(
                        &chatgpt_account,
                        is_dark,
                        cx,
                    )),
            );
        }
        if let Some(session_usage) = session_usage {
            right_cluster = right_cluster.child(div().mr_1p5().flex_shrink_0().child(
                render_usage_compact_pill("session-token-count", &session_usage, cx),
            ));
        }
        if self.active_page == ActivePage::Chat {
            right_cluster = right_cluster.child(self.render_right_chrome_controls(cx));
        }

        let data_dir_for_menu = self.api.endpoint().data_dir;
        right_cluster = right_cluster.child(
            Button::new("top-more-menu")
                .accessibility_id("tuka.top.more")
                .tooltip("更多选项")
                .ghost()
                .xsmall()
                .icon(
                    Icon::new(IconName::EllipsisVertical)
                        .small()
                        .text_color(theme.muted_foreground),
                )
                .dropdown_menu(move |mut menu, _, _| {
                    let app_new = app_menu.clone();
                    let app_search = app_menu.clone();
                    let app_export = app_menu.clone();
                    let app_updates = app_menu.clone();
                    let app_settings = app_menu.clone();
                    let app_dir = app_menu.clone();
                    let sid = export_sid.clone();
                    let dir = data_dir_for_menu.clone();
                    menu = menu
                        .item(
                            PopupMenuItem::new(if cfg!(target_os = "macos") {
                                "新建对话 (⌘N)"
                            } else {
                                "新建对话 (Ctrl+N)"
                            })
                            .icon(IconName::Plus)
                            .on_click(move |_, window, cx| {
                                let _ = app_new.update(cx, |this, cx| {
                                    this.new_task_from_sidebar(window, cx)
                                });
                            }),
                        )
                        .item(
                            PopupMenuItem::new(if cfg!(target_os = "macos") {
                                "搜索对话与跳转 (⌘K)"
                            } else {
                                "搜索对话与跳转 (Ctrl+K)"
                            })
                            .icon(IconName::Search)
                            .on_click(move |_, window, cx| {
                                let _ = app_search.update(cx, |this, cx| {
                                    this.open_search_overlay(window, cx)
                                });
                            }),
                        );
                    if in_session {
                        menu = menu.item(
                            PopupMenuItem::new("导出当前对话为 Markdown")
                                .icon(IconName::Download)
                                .on_click(move |_, _, cx| {
                                    let _ = app_export.update(cx, |this, cx| {
                                        this.export_session(sid.clone(), cx)
                                    });
                                }),
                        );
                    }
                    menu = menu
                        .separator()
                        .item(
                            PopupMenuItem::new("检查应用更新")
                                .icon(IconName::Download)
                                .on_click(move |_, _, cx| {
                                    let _ = app_updates.update(cx, |this, cx| {
                                        this.open_updates_from_external(cx)
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new(if cfg!(target_os = "macos") {
                                "设置 (⌘,)"
                            } else {
                                "设置 (Ctrl+,)"
                            })
                            .icon(IconName::Settings)
                            .on_click(move |_, _, cx| {
                                let _ = app_settings.update(cx, |this, cx| {
                                    this.open_settings_tab(SettingsTab::Models, cx)
                                });
                            }),
                        );
                    if !dir.trim().is_empty() {
                        menu = menu.item(
                            PopupMenuItem::new(if cfg!(target_os = "windows") {
                                "打开数据目录"
                            } else {
                                "在访达中打开数据目录"
                            })
                            .icon(IconName::FolderOpen)
                            .on_click(move |_, _, cx| {
                                let _ = app_dir.update(cx, |this, _| {
                                    this.open_in_finder(dir.clone())
                                });
                            }),
                        );
                    }
                    menu
                }),
        );

        if is_windows {
            let is_maximized = window.is_maximized();
            let controls = window.window_controls();
            let ctrl_fg = theme.foreground.opacity(0.76);
            let ctrl_hover_fg = theme.foreground;
            let ctrl_hover_bg = theme.secondary_hover;
            let ctrl_active_bg = theme.secondary_active;
            let close_hover_bg = theme.danger;
            let close_active_bg = theme.danger_active;
            let close_hover_fg = theme.danger_foreground;

            let mut win_controls = h_flex().items_center().h_full().flex_shrink_0();
            if controls.minimize {
                win_controls = win_controls.child(
                    div()
                        .id("win-ctrl-minimize")
                        .accessibility_id("tuka.window.minimize")
                        .role(Role::Button)
                        .aria_label("最小化窗口")
                        .flex()
                        .w(px(46.))
                        .h_full()
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .text_color(ctrl_fg)
                        .hover(move |s| s.bg(ctrl_hover_bg).text_color(ctrl_hover_fg))
                        .active(move |s| s.bg(ctrl_active_bg).text_color(ctrl_hover_fg))
                        .window_control_area(gpui::WindowControlArea::Min)
                        .child(Icon::new(IconName::WindowMinimize).small()),
                );
            }
            if controls.maximize {
                win_controls = win_controls.child(
                    div()
                        .id("win-ctrl-maximize")
                        .accessibility_id("tuka.window.maximize")
                        .role(Role::Button)
                        .aria_label(if is_maximized {
                            "还原窗口"
                        } else {
                            "最大化窗口"
                        })
                        .flex()
                        .w(px(46.))
                        .h_full()
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .text_color(ctrl_fg)
                        .hover(move |s| s.bg(ctrl_hover_bg).text_color(ctrl_hover_fg))
                        .active(move |s| s.bg(ctrl_active_bg).text_color(ctrl_hover_fg))
                        .window_control_area(gpui::WindowControlArea::Max)
                        .child(
                            Icon::new(if is_maximized {
                                IconName::WindowRestore
                            } else {
                                IconName::WindowMaximize
                            })
                            .small(),
                        ),
                );
            }
            win_controls = win_controls.child(
                div()
                    .id("win-ctrl-close")
                    .accessibility_id("tuka.window.close")
                    .role(Role::Button)
                    .aria_label("关闭窗口")
                    .flex()
                    .w(px(46.))
                    .h_full()
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .text_color(ctrl_fg)
                    .hover(move |s| s.bg(close_hover_bg).text_color(close_hover_fg))
                    .active(move |s| s.bg(close_active_bg).text_color(close_hover_fg))
                    .window_control_area(gpui::WindowControlArea::Close)
                    .child(Icon::new(IconName::WindowClose).small()),
            );

            right_cluster = right_cluster
                .h_full()
                .child(
                    div()
                        .h(px(14.))
                        .w(px(1.))
                        .mx_1p5()
                        .bg(card_border.opacity(0.8)),
                )
                .child(win_controls);
        }

        h_flex()
            .id("top-chrome")
            .accessibility_id("tuka.top-chrome")
            .role(Role::Banner)
            .aria_label("顶部导航栏")
            .w_full()
            .h(TOP_CHROME_HEIGHT)
            .flex_shrink_0()
            .justify_between()
            .items_center()
            .when(macos_traffic_lights, |el| el.pl(px(78.)))
            .when(!macos_traffic_lights, |el| el.pl_2p5())
            .when(!is_windows, |el| el.pr_2p5())
            .bg(theme.sidebar)
            .child(left_cluster)
            .child(center_cluster)
            .child(right_cluster)
    }

    fn memory_storage_dir(&self) -> Option<String> {
        let data_dir = self.api.endpoint().data_dir;
        if data_dir.trim().is_empty() {
            return None;
        }
        Some(
            Path::new(&data_dir)
                .join("sessions")
                .join("memory")
                .to_string_lossy()
                .into_owned(),
        )
    }

    fn resolve_memory_source_titles(&self) -> HashMap<String, String> {
        let mut titles = HashMap::new();
        let MemoryDocState::Viewing { entry, .. } = &self.memory_workspace.doc else {
            return titles;
        };
        if entry.sources.is_empty() {
            return titles;
        }
        let needed: HashSet<&str> = entry
            .sources
            .iter()
            .map(|src| src.session_id.as_str())
            .filter(|sid| !sid.trim().is_empty())
            .collect();
        if needed.is_empty() {
            return titles;
        }
        for list in self.task_lists.values() {
            for item in &list.page.sessions {
                if needed.contains(item.id.as_str())
                    && !item.title.trim().is_empty()
                    && !titles.contains_key(&item.id)
                {
                    titles.insert(item.id.clone(), item.title.trim().to_string());
                    if titles.len() == needed.len() {
                        return titles;
                    }
                }
            }
        }
        titles
    }

    fn sync_active_memory_with_visible(&mut self, cx: &mut Context<Self>) {
        if self.memory_workspace.is_editing() || self.memory_workspace.saving {
            return;
        }
        let query = self
            .settings_inputs
            .memory_search
            .read(cx)
            .value()
            .to_string();
        self.memory_workspace
            .ensure_list_cache(&self.memories, self.memories_version, &query);
        let active_visible = self.memory_workspace.active_path().is_some_and(|p| {
            self.memory_workspace
                .visible_indices
                .iter()
                .any(|&idx| self.memories[idx].path == p)
        });
        if !active_visible
            && let Some(&first_idx) = self.memory_workspace.visible_indices.first()
        {
            let next = self.memories[first_idx].path.clone();
            self.fetch_memory_file(next, true, cx);
        }
    }

    fn on_memory_search_changed(&mut self, cx: &mut Context<Self>) {
        self.memory_workspace
            .list_scroll
            .set_offset(gpui::point(px(0.), px(0.)));
        let query = self
            .settings_inputs
            .memory_search
            .read(cx)
            .value()
            .trim()
            .to_string();
        self.memory_search_request = self.memory_search_request.wrapping_add(1);
        let req_id = self.memory_search_request;

        if query.is_empty() {
            self.memory_search_task = None;
            self.memory_workspace.clear_remote_search();
            self.sync_active_memory_with_visible(cx);
            if self.active_page == ActivePage::Settings && self.settings_tab == SettingsTab::Memory
            {
                cx.notify();
            }
            return;
        }

        // Immediate local metadata filter + active selection sync; follow up with debounced
        // backend `/memories/search` so body-text matches also surface seamlessly.
        self.sync_active_memory_with_visible(cx);
        if self.active_page == ActivePage::Settings && self.settings_tab == SettingsTab::Memory {
            cx.notify();
        }
        let api = self.api.clone();
        let rt = self.rt.clone();
        let search_query = query.clone();
        self.memory_search_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(180))
                .await;
            let res = rt
                .spawn(async move { api.search_memories(&search_query).await })
                .await;
            if let Ok(Ok(matches)) = res {
                let paths: HashSet<String> = matches.into_iter().map(|m| m.path).collect();
                let _ = this.update(cx, |this, cx| {
                    if this.memory_search_request != req_id {
                        return;
                    }
                    let current = this
                        .settings_inputs
                        .memory_search
                        .read(cx)
                        .value()
                        .trim()
                        .to_string();
                    if current != query {
                        return;
                    }
                    this.memory_workspace
                        .set_remote_search_results(query, paths);
                    this.sync_active_memory_with_visible(cx);
                    if this.active_page == ActivePage::Settings
                        && this.settings_tab == SettingsTab::Memory
                    {
                        cx.notify();
                    }
                });
            }
        }));
    }

    fn reset_memory_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.memory_workspace.category_filter = "all".into();
        self.memory_search_request = self.memory_search_request.wrapping_add(1);
        self.memory_search_task = None;
        self.memory_workspace.clear_remote_search();
        self.settings_inputs.memory_search.update(cx, |input, cx| {
            if !input.value().is_empty() {
                input.set_value(String::new(), window, cx);
            }
        });
        self.memory_workspace
            .list_scroll
            .set_offset(gpui::point(px(0.), px(0.)));
        self.sync_active_memory_with_visible(cx);
        cx.notify();
    }

    fn step_memory_selection(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.memory_workspace.saving || self.memories.is_empty() {
            return;
        }
        let query = self
            .settings_inputs
            .memory_search
            .read(cx)
            .value()
            .to_string();
        self.memory_workspace
            .ensure_list_cache(&self.memories, self.memories_version, &query);
        let visible = &self.memory_workspace.visible_indices;
        if visible.is_empty() {
            return;
        }
        let current_pos = self.memory_workspace.active_path().and_then(|active| {
            visible
                .iter()
                .position(|&idx| self.memories[idx].path == active)
        });
        let next_pos = match current_pos {
            Some(pos) => (pos as isize + delta).clamp(0, (visible.len() - 1) as isize) as usize,
            None if delta >= 0 => 0,
            None => visible.len() - 1,
        };
        if current_pos == Some(next_pos) {
            return;
        }
        let next_path = self.memories[visible[next_pos]].path.clone();
        self.memory_workspace.list_scroll.scroll_to_item(next_pos);
        self.select_memory(next_path, window, cx);
    }

    fn copy_current_memory_body(&mut self, cx: &mut Context<Self>) {
        let body = match &self.memory_workspace.doc {
            MemoryDocState::Viewing { form, .. } => Some(form.body.clone()),
            _ => None,
        };
        if let Some(text) = body {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.set_banner("已复制记忆正文", false, cx);
        }
    }

    fn copy_current_memory_path(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.memory_workspace.active_path().map(str::to_string) {
            cx.write_to_clipboard(ClipboardItem::new_string(path));
            self.set_banner("已复制文件路径", false, cx);
        }
    }

    fn auto_select_first_memory(&mut self, cx: &mut Context<Self>) {
        if self.memory_workspace.saving || self.memories.is_empty() {
            return;
        }
        let query = self
            .settings_inputs
            .memory_search
            .read(cx)
            .value()
            .to_string();
        self.memory_workspace
            .ensure_list_cache(&self.memories, self.memories_version, &query);
        if let Some(&first_idx) = self.memory_workspace.visible_indices.first() {
            let path = self.memories[first_idx].path.clone();
            self.fetch_memory_file(path, true, cx);
        }
    }

    fn fetch_memory_file(&mut self, path: String, show_loading: bool, cx: &mut Context<Self>) {
        self.memory_request = self.memory_request.wrapping_add(1);
        let request_id = self.memory_request;
        let entry = self
            .memories
            .iter()
            .find(|e| e.path == path)
            .cloned()
            .unwrap_or_else(|| MemoryEntryView {
                path: path.clone(),
                name: String::new(),
                summary: String::new(),
                category: String::new(),
                scope: String::new(),
                revision: String::new(),
                updated_at: String::new(),
                sources: Vec::new(),
            });
        self.memory_workspace.conflict_notice = None;
        if show_loading {
            self.memory_workspace.doc = MemoryDocState::Loading {
                entry: entry.clone(),
            };
            self.memory_workspace.recompute_edit_metrics(&self.settings_inputs, cx);
            self.memory_workspace
                .preview_scroll
                .set_offset(gpui::point(px(0.), px(0.)));
            cx.notify();
        }
        // Dispatch HTTP request on tokio immediately before hopping to ForegroundExecutor.
        let api = self.api.clone();
        let requested = path.clone();
        let task = self
            .rt
            .spawn(async move { api.read_memory_file(&requested).await });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.memory_request != request_id {
                    return;
                }
                match result {
                    Ok(Ok(file)) if file.path == path => {
                        let latest_entry = this
                            .memories
                            .iter()
                            .find(|e| e.path == path)
                            .cloned()
                            .unwrap_or(entry);
                        let stale_list = !latest_entry.revision.is_empty()
                            && !file.revision.is_empty()
                            && latest_entry.revision != file.revision;
                        let form = memory_form_from_file(Some(&latest_entry), &file.content);
                        let doc = IncrementalMarkdownDoc::from_complete(&form.body);
                        this.memory_workspace.category_draft = form.category.clone();
                        this.memory_workspace.doc = MemoryDocState::Viewing {
                            entry: latest_entry,
                            revision: file.revision,
                            form,
                            doc,
                        };
                        this.memory_workspace
                            .recompute_edit_metrics(&this.settings_inputs, cx);
                        if stale_list {
                            this.load_memories(Intent::Reload, false, cx);
                        }
                        cx.notify();
                    }
                    Ok(Ok(_)) => {
                        this.memory_workspace.doc = MemoryDocState::LoadError {
                            entry,
                            message: "返回的文件路径与请求不匹配".into(),
                        };
                        cx.notify();
                    }
                    Ok(Err(err)) => {
                        this.memory_workspace.doc = MemoryDocState::LoadError {
                            entry,
                            message: err.to_string(),
                        };
                        cx.notify();
                    }
                    Err(err) => {
                        this.memory_workspace.doc = MemoryDocState::LoadError {
                            entry,
                            message: err.to_string(),
                        };
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn select_memory(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.memory_workspace.saving {
            return;
        }
        if self.memory_workspace.active_path() == Some(path.as_str())
            && !matches!(self.memory_workspace.doc, MemoryDocState::LoadError { .. })
        {
            return;
        }
        let target = path.clone();
        if self.confirm_discard(
            move |this, window, cx| this.select_memory(target.clone(), window, cx),
            cx,
        ) {
            return;
        }
        if self.memory_workspace.is_editing() {
            clear_memory_inputs(&self.settings_inputs, window, cx);
        }
        self.fetch_memory_file(path, true, cx);
    }

    fn start_create_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.memory_workspace.saving || !self.settings.memory.enabled {
            return;
        }
        if self.memories.len() >= MEMORY_MAX_FILES {
            self.set_banner("已达 200 条记忆上限，请先删除或合并旧记忆", true, cx);
            return;
        }
        if self.memory_workspace.is_creating() {
            return;
        }
        if self.confirm_discard(|this, window, cx| this.start_create_memory(window, cx), cx) {
            return;
        }
        self.memory_request = self.memory_request.wrapping_add(1);
        let previous_path = self.memory_workspace.active_path().map(str::to_string);
        let form = MemoryForm::default();
        self.memory_workspace.category_draft = form.category.clone();
        self.memory_workspace.conflict_notice = None;
        self.memory_workspace
            .list_scroll
            .set_offset(gpui::point(px(0.), px(0.)));
        self.memory_workspace.validation = None;
        self.memory_workspace.doc = MemoryDocState::Editing {
            target: MemoryEditTarget::New { previous_path },
            previewing: false,
            preview_doc: IncrementalMarkdownDoc::new(),
        };
        hydrate_memory_inputs(&self.settings_inputs, &form, window, cx);
        self.memory_workspace
            .recompute_edit_metrics(&self.settings_inputs, cx);
        let focus = self.settings_inputs.memory_name.focus_handle(cx);
        window.on_next_frame(move |window, cx| focus.focus(window, cx));
        cx.notify();
    }

    fn start_edit_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.memory_workspace.saving {
            return;
        }
        let (entry, revision, form) = match &self.memory_workspace.doc {
            MemoryDocState::Viewing {
                entry,
                revision,
                form,
                ..
            } => (entry.clone(), revision.clone(), form.clone()),
            _ => return,
        };
        self.memory_workspace.category_draft = form.category.clone();
        self.memory_workspace.conflict_notice = None;
        self.memory_workspace.validation = None;
        self.memory_workspace.doc = MemoryDocState::Editing {
            target: MemoryEditTarget::Existing {
                entry: Box::new(entry),
                revision,
                saved: form.clone(),
            },
            previewing: false,
            preview_doc: IncrementalMarkdownDoc::from_complete(&form.body),
        };
        hydrate_memory_inputs(&self.settings_inputs, &form, window, cx);
        self.memory_workspace
            .recompute_edit_metrics(&self.settings_inputs, cx);
        let focus = self.settings_inputs.memory_editor.focus_handle(cx);
        window.on_next_frame(move |window, cx| focus.focus(window, cx));
        cx.notify();
    }

    fn discard_memory_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut restore_path: Option<String> = None;
        let next_doc = match std::mem::replace(&mut self.memory_workspace.doc, MemoryDocState::Empty)
        {
            MemoryDocState::Editing {
                target:
                    MemoryEditTarget::Existing {
                        entry,
                        revision,
                        saved,
                    },
                ..
            } => {
                let doc = IncrementalMarkdownDoc::from_complete(&saved.body);
                self.memory_workspace.category_draft = saved.category.clone();
                MemoryDocState::Viewing {
                    entry: *entry,
                    revision,
                    form: saved,
                    doc,
                }
            }
            MemoryDocState::Editing {
                target: MemoryEditTarget::New { previous_path },
                ..
            } => {
                restore_path = previous_path;
                MemoryDocState::Empty
            }
            other => other,
        };
        self.memory_workspace.conflict_notice = None;
        self.memory_workspace.doc = next_doc;
        clear_memory_inputs(&self.settings_inputs, window, cx);
        self.memory_workspace
            .recompute_edit_metrics(&self.settings_inputs, cx);
        if matches!(self.memory_workspace.doc, MemoryDocState::Empty)
            && self.settings.memory.enabled
        {
            if let Some(prev) = restore_path.filter(|p| self.memories.iter().any(|e| &e.path == p))
            {
                self.fetch_memory_file(prev, true, cx);
            } else {
                self.auto_select_first_memory(cx);
            }
        }
        cx.notify();
    }

    fn cancel_memory_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.memory_workspace.saving || !self.memory_workspace.is_editing() {
            return;
        }
        if self.confirm_discard(|this, window, cx| this.discard_memory_edit(window, cx), cx) {
            return;
        }
        self.discard_memory_edit(window, cx);
    }

    fn toggle_memory_edit_preview(
        &mut self,
        previewing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.memory_workspace.is_editing() {
            return;
        }
        let body = if previewing {
            Some(self.settings_inputs.memory_editor.read(cx).value().to_string())
        } else {
            None
        };
        if let MemoryDocState::Editing {
            previewing: current,
            preview_doc,
            ..
        } = &mut self.memory_workspace.doc
        {
            if let Some(body) = body {
                *preview_doc = IncrementalMarkdownDoc::from_complete(&body);
            }
            *current = previewing;
            if !previewing {
                let focus = self.settings_inputs.memory_editor.focus_handle(cx);
                window.on_next_frame(move |window, cx| focus.focus(window, cx));
            }
            cx.notify();
        }
    }

    fn save_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.memory_workspace.saving || !self.memory_workspace.is_editing() {
            return;
        }
        let form = memory_form_from_inputs(
            &self.settings_inputs,
            &self.memory_workspace.category_draft,
            cx,
        );
        if let Err(err) = validate_memory_form(&form) {
            self.memory_workspace.validation = Some(err.clone());
            cx.notify();
            let focus = match err.field {
                MemoryFormField::Name => Some(self.settings_inputs.memory_name.focus_handle(cx)),
                MemoryFormField::Summary => {
                    Some(self.settings_inputs.memory_summary.focus_handle(cx))
                }
                MemoryFormField::Scope => Some(self.settings_inputs.memory_scope.focus_handle(cx)),
                MemoryFormField::Body => Some(self.settings_inputs.memory_editor.focus_handle(cx)),
                MemoryFormField::Category => Some(self.settings_inputs.category_focus.clone()),
            };
            if let Some(handle) = focus {
                // Switch back to write tab if user triggered save from preview.
                if let MemoryDocState::Editing { previewing, .. } = &mut self.memory_workspace.doc {
                    *previewing = false;
                }
                window.on_next_frame(move |window, cx| handle.focus(window, cx));
            }
            return;
        }
        self.memory_workspace.validation = None;
        #[cfg(all(debug_assertions, feature = "ui-driver"))]
        if self.driver.is_some() {
            return;
        }
        let (creating, path, revision) = match &self.memory_workspace.doc {
            MemoryDocState::Editing {
                target: MemoryEditTarget::New { .. },
                ..
            } => (
                true,
                memory_path_for_name(
                    &form.name,
                    self.memories.iter().map(|entry| entry.path.as_str()),
                ),
                String::new(),
            ),
            MemoryDocState::Editing {
                target:
                    MemoryEditTarget::Existing {
                        entry, revision, ..
                    },
                ..
            } => (false, entry.path.clone(), revision.clone()),
            _ => return,
        };
        let content = build_memory_content(&form);
        self.memory_workspace.saving = true;
        self.memory_workspace.conflict_notice = None;
        cx.notify();

        let api = self.api.clone();
        let saved_form = form.clone();
        let task = self.rt.spawn(async move {
            api.write_memory_file(&path, &content, &revision).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.memory_workspace.saving = false;
                match res {
                    Ok(Ok(updated)) => {
                        let new_revision = updated.revision.clone();
                        let entry_for_view = updated.clone();
                        if let Some(existing) = this
                            .memories
                            .iter_mut()
                            .find(|entry| entry.path == updated.path)
                        {
                            *existing = updated;
                        } else {
                            this.memories.insert(0, updated);
                        }
                        this.memories_version = this.memories_version.wrapping_add(1);
                        let doc = IncrementalMarkdownDoc::from_complete(&saved_form.body);
                        this.memory_workspace.category_draft = saved_form.category.clone();
                        this.memory_workspace.conflict_notice = None;
                        this.memory_workspace.doc = MemoryDocState::Viewing {
                            entry: entry_for_view,
                            revision: new_revision,
                            form: saved_form,
                            doc,
                        };
                        this.memory_workspace
                            .preview_scroll
                            .set_offset(gpui::point(px(0.), px(0.)));
                        clear_memory_inputs(&this.settings_inputs, window, cx);
                        this.memory_workspace
                            .recompute_edit_metrics(&this.settings_inputs, cx);
                        this.load_memories(Intent::Reload, false, cx);
                        this.set_banner(
                            if creating {
                                "记忆已添加"
                            } else {
                                "记忆已保存"
                            },
                            false,
                            cx,
                        );
                    }
                    Ok(Err(err)) => {
                        let msg = err.to_string();
                        this.load_memories(Intent::Reload, false, cx);
                        if msg.contains("revision") || msg.contains("409") || msg.contains("conflict")
                        {
                            this.memory_workspace.conflict_notice = Some(
                                "这条记忆已被其他端更新，点击右侧可加载最新版本。"
                                    .into(),
                            );
                        }
                        this.set_banner(format!("保存记忆失败：{msg}"), true, cx);
                    }
                    Err(err) => this.set_banner(format!("保存记忆失败：{err}"), true, cx),
                }
            });
        })
        .detach();
    }

    fn reload_memory_after_conflict(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.memory_workspace.saving {
            return;
        }
        let Some(path) = self.memory_workspace.active_path().map(str::to_string) else {
            return;
        };
        clear_memory_inputs(&self.settings_inputs, window, cx);
        self.fetch_memory_file(path, true, cx);
    }

    fn delete_current_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.memory_workspace.saving {
            return;
        }
        let target = match &self.memory_workspace.doc {
            MemoryDocState::Viewing {
                entry, revision, ..
            } => Some((entry.path.clone(), revision.clone())),
            MemoryDocState::Editing {
                target:
                    MemoryEditTarget::Existing {
                        entry, revision, ..
                    },
                ..
            } => Some((entry.path.clone(), revision.clone())),
            _ => None,
        };
        if let Some((path, revision)) = target {
            self.confirm_delete(DeleteTarget::Memory { path, revision }, window, cx);
        }
    }

    fn render_settings_workspace(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let all_tabs = SettingsTab::preference_tabs();
        let tab_count = all_tabs.len();
        let standalone_workspace = self.settings_tab.is_standalone_workspace();
        let is_dark = self.is_dark;
        let card_border = crate::ui::theme::subtle_card_border(is_dark);
        let active_bg = cx.theme().popover;
        let primary_fg = cx.theme().foreground;
        let fg = cx.theme().muted_foreground;
        let hover_bg = cx.theme().secondary;
        let transparent_bg = cx.theme().transparent;
        let ring_color = cx.theme().ring;

        let mut tab_nav = h_flex()
            .id("settings-tab-list")
            .accessibility_id("tuka.settings.tabs")
            .role(Role::TabList)
            .aria_orientation(Orientation::Horizontal)
            .aria_label("设置分类")
            .flex_1()
            .min_w_0()
            .gap_1()
            .flex_wrap();
        for (idx, tab) in all_tabs.iter().enumerate() {
            let t = *tab;
            let active = self.settings_tab == t;
            let mut tab_el = h_flex()
                .id(named_id(SharedString::from(format!("stab:{t:?}"))))
                .accessibility_id(format!("tuka.settings.tab.{}", t.key()))
                .role(Role::Tab)
                .aria_label(t.label())
                .aria_selected(active)
                .aria_position_in_set(idx)
                .aria_size_of_set(tab_count)
                .track_focus(&self.settings_tab_focus[idx])
                .tab_stop(true)
                .cursor_pointer()
                .items_center()
                .gap_1p5()
                .px_3()
                .py_1p5()
                .rounded(px(8.))
                .border_1()
                .border_color(if active { card_border } else { transparent_bg })
                .focus_visible(move |s| s.border_color(ring_color))
                .text_size(typography::SETTINGS_TAB)
                .font_weight(if active {
                    gpui::FontWeight::SEMIBOLD
                } else {
                    gpui::FontWeight::MEDIUM
                })
                .bg(if active { active_bg } else { transparent_bg })
                .text_color(if active { primary_fg } else { fg })
                .hover(move |s| {
                    if active {
                        s.bg(active_bg)
                    } else {
                        s.bg(hover_bg)
                    }
                })
                .child(Icon::new(t.icon()).xsmall())
                .child(t.label())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_settings_tab(t, cx);
                }))
                .on_key_down(cx.listener(move |this, event, window, cx| {
                    if is_activation_key(event) {
                        cx.stop_propagation();
                        this.open_settings_tab(t, cx);
                    } else if !event.keystroke.modifiers.modified()
                        && matches!(event.keystroke.key.as_str(), "left" | "right")
                    {
                        cx.stop_propagation();
                        let next_idx = if event.keystroke.key.as_str() == "right" {
                            (idx + 1) % tab_count
                        } else {
                            (idx + tab_count - 1) % tab_count
                        };
                        this.open_settings_tab(all_tabs[next_idx], cx);
                        if this.settings_tab == all_tabs[next_idx] {
                            this.settings_tab_focus[next_idx].focus(window, cx);
                        }
                    }
                }));
            if active {
                tab_el = tab_el.shadow_xs();
            }
            tab_nav = tab_nav.child(tab_el);
        }

        let is_remote = self.api.remote.is_some();
        let can_share_lan = self.api.remote.as_ref().is_none_or(|r| {
            r.relay.is_none()
                && matches!(r.profile.transport, crate::targets::Transport::Direct(_))
        });
        let caps = self.api.caps();
        let can_edit_settings = !is_remote || caps.can("editSettings");
        let can_manage_remote_access = !is_remote || caps.can("manageRemoteAccess");
        let body = match self.settings_tab {
            SettingsTab::RemoteAccess if !can_manage_remote_access => v_flex()
                .w_full()
                .gap_2()
                .p_5()
                .rounded_xl()
                .border_1()
                .border_color(card_border)
                .bg(cx.theme().popover)
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(IconName::Globe)
                                .small()
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_semibold()
                                .text_color(cx.theme().foreground)
                                .child("此实例未启用远程监听管理"),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .line_height(gpui::relative(1.5))
                        .text_color(cx.theme().muted_foreground)
                        .child("当前连接的远端实例未开放远程监听与配对管理权限（例如无头云端或受限代理）。如需调整，请在目标机器本机配置。"),
                )
                .into_any_element(),
            SettingsTab::Models | SettingsTab::Channels | SettingsTab::Workspace
                if !can_edit_settings =>
            {
                v_flex()
                    .w_full()
                    .gap_2()
                    .p_5()
                    .rounded_xl()
                    .border_1()
                    .border_color(card_border)
                    .bg(cx.theme().popover)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Icon::new(IconName::Shield)
                                    .small()
                                    .text_color(cx.theme().warning),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .text_color(cx.theme().foreground)
                                    .child("当前连接不支持修改实例设置"),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .line_height(gpui::relative(1.5))
                            .text_color(cx.theme().muted_foreground)
                            .child("此连接可用于正常对话，但管理通路不可用。请升级目标引擎版本或检查代理鉴权策略。"),
                    )
                    .into_any_element()
            }
            SettingsTab::Models | SettingsTab::Channels
                if self.settings_saving && !self.settings_saving_inline =>
            {
                h_flex()
                    .gap_2()
                    .child(Spinner::new().small())
                    .child("正在保存设置…")
                    .into_any_element()
            }
            SettingsTab::Models => render_models_panel(
                is_remote,
                !is_remote || caps.can("manageOAuth"),
                &self.settings,
                &self.settings_inputs,
                self.default_model_draft
                    .as_ref()
                    .unwrap_or(&self.default_model),
                self.default_model_draft.is_some()
                    || match self.default_model.as_str() {
                        "openai" => self.openai_oauth_mode_draft.is_some(),
                        "gemini" => self.gemini_mode_draft.is_some(),
                        _ => false,
                    },
                &self.chat_models.defaults,
                &self.chat_models.catalogs,
                self.gemini_mode_draft
                    .unwrap_or_else(|| self.default_use_google_ai_studio()),
                self.openai_oauth_mode_draft
                    .unwrap_or_else(|| self.default_use_openai_oauth()),
                self.openai_oauth_busy,
                self.openai_oauth_authorize_url.as_deref(),
                self.settings.context.idle_compaction_enabled,
                &self.keys_to_clear,
                cx,
                |this, provider, cx| this.fetch_provider_models(provider, false, cx),
                |this, provider, level, cx| {
                    this.settings_inputs
                        .select_level(provider, level, &this.settings, cx);
                    cx.notify();
                },
                |this, dm, window, cx| this.save_default_model_fast(dm, window, cx),
                |this, event, window, cx| this.connection_event(event,window,cx),
                |this, cx| this.refresh_opencode_usage(UsageRefresh::Manual, cx),
                |this, cx| this.refresh_codex_usage(UsageRefresh::Manual, cx),
                |this, use_google_ai_studio, _, cx| {
                    if !this.settings_saving {
                        let default_mode = this.default_use_google_ai_studio();
                        this.settings_inputs.studio_key_required = false;
                        this.gemini_mode_draft =
                            (use_google_ai_studio != default_mode).then_some(use_google_ai_studio);
                        this.prefill_provider_models(cx);
                        cx.notify();
                    }
                },
                |this, use_openai_oauth, _, cx| {
                    if !this.settings_saving {
                        let default_mode = this.default_use_openai_oauth();
                        this.openai_oauth_mode_draft =
                            (use_openai_oauth != default_mode).then_some(use_openai_oauth);
                        this.prefill_provider_models(cx);
                        if use_openai_oauth {
                            this.refresh_codex_usage(UsageRefresh::PageOpen, cx);
                        }
                        cx.notify();
                    }
                },
                |this, add_account, account_id, window, cx| {
                    this.start_openai_oauth(add_account, account_id, window, cx);
                },
                |this, account_id, window, cx| {
                    this.switch_openai_oauth_account(account_id, window, cx);
                },
                |this, window, cx| {
                    this.cancel_openai_oauth(window, cx);
                },
                |this, account_id, window, cx| {
                    this.logout_openai_oauth(account_id, window, cx);
                },
                |this, enabled, window, cx| {
                    this.save_idle_compaction_settings(Some(enabled), window, cx);
                },
                |this, window, cx| {
                    this.save_idle_compaction_settings(None, window, cx);
                },
                |this, provider, window, cx| {
                    if !this.keys_to_clear.remove(provider) {
                        this.keys_to_clear.insert(provider.to_owned());
                        if let Some(input) = this.settings_inputs.provider_key_input(provider) {
                            input.update(cx, |state, cx| state.set_value("", window, cx));
                        }
                    }
                    cx.notify();
                },
                |this, window, cx| {
                    if this.api.remote.is_some() {
                        this.set_banner("请填写目标机器上的凭据文件路径", false, cx);
                        return;
                    }
                    let rt = this.rt.clone();
                    cx.spawn_in(window, async move |this, cx| {
                        let path = rt
                            .spawn_blocking(|| {
                                rfd::FileDialog::new()
                                    .add_filter("JSON", &["json"])
                                    .set_title("选择 Gemini 服务账号凭证")
                                    .pick_file()
                            })
                            .await
                            .ok()
                            .flatten();
                        if let Some(path) = path {
                            let _ = this.update_in(cx, |this, window, cx| {
                                this.settings_inputs
                                    .gemini_credentials_file
                                    .update(cx, |s, cx| {
                                        s.set_value(path.to_string_lossy().into_owned(), window, cx)
                                    });
                            });
                        }
                    })
                    .detach();
                },
            ),
            SettingsTab::Mcp => self.render_mcp(cx),
            SettingsTab::Browser => {
                let data_dir = self.api.endpoint().data_dir;
                render_browser_panel(
                    &data_dir,
                    BrowserPanelState {
                        bridge_connected: self.browser_bridge_connected,
                        bridge_status_unavailable: self.browser_bridge_status_unavailable,
                        guide_expanded: self.browser_guide_expanded,
                    },
                    cx,
                    |this, dir, _, _| this.open_in_finder(dir),
                    |this, text, label, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        this.set_banner(label, false, cx);
                    },
                    |this, _, cx| {
                        this.browser_guide_expanded = !this.browser_guide_expanded;
                        cx.notify();
                    },
                )
            }
            SettingsTab::RemoteAccess => render_remote_panel(
                &self.settings,
                &self.remote_status,
                &self.settings_inputs,
                RemotePanelState {
                    is_remote,
                    can_share_lan,
                    can_rotate_token: self.api.can_rotate_remote_token(),
                    enabled_draft: self.remote_enabled_draft,
                    terminal_enabled_draft: self.remote_terminal_draft,
                    tunnel_enabled_draft: self.remote_tunnel_enabled_draft,
                    revealed: self.remote_revealed.as_ref(),
                    relay_pairing_open: self.remote_relay_pairing_open,
                    lan_pairing_open: self.remote_lan_pairing_open,
                    token_open: self.remote_token_open,
                    clear_access_token: self.remote_clear_access_token,
                    cli_pair_command: crate::ui::settings_view::installed_tukad_pair_command(
                        &caps.platform,
                        is_remote,
                    ),
                    relay_qr_image: self.remote_relay_qr_image.clone(),
                    lan_qr_image: self.remote_lan_qr_image.clone(),
                    saving: self.settings_saving,
                },
                cx,
                |this, checked, _, cx| {
                    this.remote_enabled_draft = checked;
                    cx.notify();
                },
                |this, checked, _, cx| {
                    this.remote_terminal_draft = checked;
                    cx.notify();
                },
                |this, checked, _, cx| {
                    this.remote_tunnel_enabled_draft = checked;
                    cx.notify();
                },
                |this, show, window, cx| this.toggle_remote_relay_pairing(show, window, cx),
                |this, show, window, cx| this.toggle_remote_lan_pairing(show, window, cx),
                |this, show, window, cx| this.toggle_remote_token_reveal(show, window, cx),
                |this, _, cx| this.confirm_rotate_remote_token(cx),
                |this, action, window, cx| this.handle_relay_v2_action(action, window, cx),
                |this, text, label, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    this.set_banner(label, false, cx);
                },
            ),
            SettingsTab::Channels => render_channels_panel(
                is_remote,
                !is_remote || caps.can("manageWeixin"),
                &self.settings,
                &self.feishu_status,
                &self.feishu_bind,
                &self.weixin_status,
                self.weixin_login.as_ref(),
                self.weixin_qr_image.clone(),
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
                |_, window, cx| {
                    let entity = cx.entity().downgrade();
                    window.open_alert_dialog(cx, move |alert, _, _| {
                        let entity = entity.clone();
                        alert
                            .title("解除飞书绑定？")
                            .description("当前账号会失去已绑定用户权限，可通过配对重新绑定。")
                            .confirm()
                            .ok_text("解除绑定")
                            .ok_variant(ButtonVariant::Danger)
                            .cancel_text("取消")
                            .on_ok(move |_, window, cx| {
                                let _ = entity.update(cx, |this, cx| {
                                    let api = this.api.clone();
                                    let rt = this.rt.clone();
                                    cx.spawn_in(window, async move |this, cx| {
                                        let result = rt
                                            .spawn(async move { api.unbind_feishu().await })
                                            .await;
                                        let _ =
                                            this.update_in(cx, |this, window, cx| match result {
                                                Ok(Ok(())) => {
                                                    this.refresh_settings_and_feishu(window, cx);
                                                    this.set_banner("已解除飞书绑定", false, cx);
                                                }
                                                Ok(Err(err)) => this.set_banner(
                                                    format!("解除绑定失败：{err}"),
                                                    true,
                                                    cx,
                                                ),
                                                Err(err) => this.set_banner(
                                                    format!("解除绑定失败：{err}"),
                                                    true,
                                                    cx,
                                                ),
                                            });
                                    })
                                    .detach();
                                });
                                true
                            })
                    });
                },
                |this, window, cx| this.start_weixin_login(window, cx),
                |this, code, window, cx| this.submit_weixin_verify_code(code, window, cx),
                |this, window, cx| this.reconnect_weixin(window, cx),
                |this, window, cx| {
                    let target = this.api.label();
                    let entity = cx.entity().downgrade();
                    window.open_alert_dialog(cx, move |alert, _, _| {
                        let entity = entity.clone();
                        alert
                            .title(format!("退出「{target}」个人微信连接？"))
                            .description(
                                "退出后将清除该实例保存的微信登录凭据，可通过重新扫码恢复连接。",
                            )
                            .confirm()
                            .ok_text("退出连接")
                            .ok_variant(ButtonVariant::Danger)
                            .cancel_text("取消")
                            .on_ok(move |_, window, cx| {
                                let _ = entity.update(cx, |this, cx| {
                                    this.logout_weixin(window, cx);
                                });
                                true
                            })
                    });
                },
                |this, text, label, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    this.set_banner(label, false, cx);
                },
            ),
            SettingsTab::Schedules => render_schedules_panel(
                &self.schedules,
                &self.settings_inputs,
                &self.schedule_draft_kind,
                self.schedule_weekday,
                self.schedule_validation,
                cx,
                |this, kind, _, cx| {
                    this.schedule_draft_kind = kind;
                    cx.notify();
                },
                |this, day, _, cx| {
                    this.schedule_weekday = day;
                    cx.notify();
                },
                |this, window, cx| {
                    let kind = this.schedule_draft_kind.clone();
                    let weekday = (kind == "weekly").then_some(this.schedule_weekday);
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
                    let errors = ScheduleErrors::validate(
                        &draft.name, &draft.time_of_day, &draft.prompt,
                    );
                    if errors != ScheduleErrors::default() {
                        this.schedule_validation = true;
                        let focus = if errors.name.is_some() {
                            this.settings_inputs.sched_name.focus_handle(cx)
                        } else if errors.time.is_some() {
                            this.settings_inputs.sched_time.focus_handle(cx)
                        } else {
                            this.settings_inputs.sched_prompt.focus_handle(cx)
                        };
                        focus.focus(window, cx);
                        cx.notify();
                        return;
                    }
                    this.schedule_validation = false;
                    cx.notify();
                    let api = this.api.clone();
                    let rt = this.rt.clone();
                    cx.spawn_in(window, async move |this, cx| {
                        let res = rt
                            .spawn(async move { api.create_schedule(&draft).await })
                            .await;
                        match res {
                            Ok(Ok(_)) => {
                                let _ = this.update_in(cx, |this, window, cx| {
                                    this.reset_schedule_form(window, cx);
                                    this.load_management_tabs(Intent::Reload, cx);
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
                                this.load_management_tabs(Intent::Reload, cx);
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
            SettingsTab::Memory => {
                let memory_dir = self.memory_storage_dir();
                let search_query = self
                    .settings_inputs
                    .memory_search
                    .read(cx)
                    .value()
                    .trim()
                    .to_string();
                self.memory_workspace.ensure_list_cache(
                    &self.memories,
                    self.memories_version,
                    &search_query,
                );
                let visible_entries: Vec<&MemoryEntryView> = self
                    .memory_workspace
                    .visible_indices
                    .iter()
                    .filter_map(|&idx| self.memories.get(idx))
                    .collect();
                let source_session_titles = self.resolve_memory_source_titles();
                let preview_entity = cx.entity().clone();
                let prewarm_entity = cx.entity().clone();
                let on_preview_image = OnPreviewImage::new(
                    move |_key, fallback, cx| {
                        preview_entity.update(cx, |this, cx| {
                            this.open_image_viewer(
                                vec![fallback],
                                0,
                                ImageGallerySource::Session,
                                cx,
                            );
                        });
                    },
                    move |source, cx| {
                        prewarm_entity.update(cx, |this, cx| {
                            this.prewarm_preview_image(source, ImageGallerySource::Session, cx);
                        });
                    },
                );
                render_memory_panel(
                    MemoryPanelProps {
                        enabled: self.settings.memory.enabled,
                        settings_saving: self.settings_saving,
                        entries: &self.memories,
                        visible_entries: &visible_entries,
                        search_query: &search_query,
                        source_session_titles: &source_session_titles,
                        workspace: &self.memory_workspace,
                        inputs: &self.settings_inputs,
                        api: &self.api,
                        workspace_root: &self.settings.workspace_dir,
                        memory_dir: memory_dir.as_deref(),
                        open_dir_label: open_in_file_manager_label(),
                        image_cache: self.session_image_cache.clone(),
                        on_preview_image: Some(on_preview_image),
                        format_relative_time,
                    },
                    MemoryPanelCallbacks {
                        on_toggle_enabled: Rc::new(|this: &mut Self, enabled, window, cx| {
                            this.apply_settings_update(
                                json!({ "memory": { "enabled": enabled } }),
                                window,
                                cx,
                            );
                        }),
                        on_refresh: Rc::new(|this: &mut Self, _, cx| {
                            this.refresh_memories(cx);
                        }),
                        on_open_memory_dir: Rc::new(|this: &mut Self, dir, _, _| {
                            this.open_in_finder(dir);
                        }),
                        on_select_entry: Rc::new(|this: &mut Self, path, window, cx| {
                            this.select_memory(path, window, cx);
                        }),
                        on_step_selection: Rc::new(|this: &mut Self, delta, window, cx| {
                            this.step_memory_selection(delta, window, cx);
                        }),
                        on_retry_load: Rc::new(|this: &mut Self, path, _, cx| {
                            this.fetch_memory_file(path, true, cx);
                        }),
                        on_filter_category: Rc::new(|this: &mut Self, category, _, cx| {
                            this.memory_workspace.category_filter = category;
                            this.memory_workspace
                                .list_scroll
                                .set_offset(gpui::point(px(0.), px(0.)));
                            this.sync_active_memory_with_visible(cx);
                            cx.notify();
                        }),
                        on_reset_filters: Rc::new(|this: &mut Self, window, cx| {
                            this.reset_memory_filters(window, cx);
                        }),
                        on_create: Rc::new(|this: &mut Self, window, cx| {
                            this.start_create_memory(window, cx);
                        }),
                        on_start_edit: Rc::new(|this: &mut Self, window, cx| {
                            this.start_edit_memory(window, cx);
                        }),
                        on_cancel_edit: Rc::new(|this: &mut Self, window, cx| {
                            this.cancel_memory_edit(window, cx);
                        }),
                        on_toggle_edit_preview: Rc::new(|this: &mut Self, previewing, window, cx| {
                            this.toggle_memory_edit_preview(previewing, window, cx);
                        }),
                        on_set_category: Rc::new(|this: &mut Self, category, window, cx| {
                            let scope_val = this
                                .settings_inputs
                                .memory_scope
                                .read(cx)
                                .value()
                                .trim()
                                .to_string();
                            if category == "project" && scope_val == "global" {
                                this.settings_inputs.memory_scope.update(cx, |input, cx| {
                                    input.set_value(String::new(), window, cx);
                                });
                            } else if category != "project" && scope_val.is_empty() {
                                this.settings_inputs.memory_scope.update(cx, |input, cx| {
                                    input.set_value("global".to_string(), window, cx);
                                });
                            }
                            this.memory_workspace.category_draft = category;
                            this.memory_workspace
                                .recompute_edit_metrics(&this.settings_inputs, cx);
                            cx.notify();
                        }),
                        on_save: Rc::new(|this: &mut Self, window, cx| {
                            this.save_memory(window, cx);
                        }),
                        on_reload_conflict: Rc::new(|this: &mut Self, window, cx| {
                            this.reload_memory_after_conflict(window, cx);
                        }),
                        on_delete: Rc::new(|this: &mut Self, window, cx| {
                            this.delete_current_memory(window, cx);
                        }),
                        on_copy_current_body: Rc::new(|this: &mut Self, _, cx| {
                            this.copy_current_memory_body(cx);
                        }),
                        on_copy_current_path: Rc::new(|this: &mut Self, _, cx| {
                            this.copy_current_memory_path(cx);
                        }),
                        on_open_source_session: Rc::new(|this: &mut Self, sid, _, cx| {
                            this.load_session(sid, cx);
                        }),
                    },
                    cx,
                )
            }
            SettingsTab::Workspace => render_workspace_panel(
                is_remote,
                self.api
                    .is_managed_local()
                    .then_some((self.database_encrypted, self.database_progress)),
                |this, action, window, cx| this.confirm_database_action(action, window, cx),
                &self.settings,
                &self.autostart_status,
                cx,
                |this, enabled, _, cx| this.toggle_autostart(enabled, cx),
                |this, window, cx| {
                    if this.api.remote.is_some() {
                        return this.pick_remote(directory_picker::Purpose::Workspace, cx);
                    }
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

        let body = if self.settings_tab == SettingsTab::Workspace {
            let update_card = render_update_card(
                &self.update_snapshot,
                self.auto_check_updates,
                self.auto_download_updates,
                self.update_download_source,
                self.update_channel(),
                self.skipped_update_version.as_deref(),
                self.update_quarantine_tip_expanded,
                cx,
                |this, _, cx| this.trigger_manual_update_check(cx),
                |this, release, window, cx| this.request_install_update(release, None, window, cx),
                |this, release, path, window, cx| {
                    this.request_install_update(release, Some(path), window, cx)
                },
                |this, enabled, _, cx| this.set_auto_check_updates(enabled, cx),
                |this, enabled, _, cx| this.set_auto_download_updates(enabled, cx),
                |this, source, _, cx| this.set_update_download_source(source, cx),
                |this, channel, window, cx| this.set_update_channel(channel, window, cx),
                |this, ver, _, cx| this.set_skipped_update_version(ver, cx),
                |this, _, cx| {
                    this.updater.clear_previous_install_error();
                    this.update_snapshot = this.updater.snapshot();
                    cx.notify();
                },
                |this, cmd, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(cmd));
                    this.set_banner(
                        "已复制 macOS 隔离属性修复命令，请在终端中粘贴执行",
                        false,
                        cx,
                    );
                },
                |this, _, cx| {
                    this.update_quarantine_tip_expanded = !this.update_quarantine_tip_expanded;
                    cx.notify();
                },
            );
            let workspace_cards = v_flex()
                .gap_4()
                .when(is_remote, |col| {
                    col.child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(cx.theme().muted_foreground)
                            .child("本机桌面端设置（全局生效，不影响远端实例）"),
                    )
                })
                .child(update_card);
            #[cfg(target_os = "macos")]
            let workspace_cards = workspace_cards.child(render_notification_card(
                cx,
                |this, _, cx| {
                    notification_permission::test_notification(cx);
                    this.set_banner(
                        "已发送测试通知；若未弹出，请检查系统通知样式或专注模式",
                        false,
                        cx,
                    );
                },
            ));
            #[cfg(windows)]
            let workspace_cards = workspace_cards.child(render_windows_notification_card(
                self.preferences.notifications,
                cx,
                |this, prefs, window, cx| {
                    this.preferences.notifications = prefs;
                    this.save_window_preferences(window, false, cx);
                    cx.notify();
                },
            ));
            workspace_cards
                .when(self.macos_permissions.supported, |body| {
                    body.child(
                        render_section_card(
                            "workspace.macos-permissions",
                            "macOS 权限",
                            "",
                            cx,
                        )
                        .gap_2p5()
                        .child(self.render_macos_permissions(Some(self.developer_tool_status), cx)),
                    )
                })
                .child(
                    render_section_card(
                        "settings-appearance",
                        "外观",
                        if cfg!(target_os = "macos") {
                            "主题、执行过程展示、界面字体与缩放实时生效并保存在本机。"
                        } else {
                            "主题、执行过程展示、文字平滑与界面缩放实时生效并保存在本机。"
                        },
                        cx,
                    )
                    .child(
                        v_flex()
                            .gap_3()
                            .child({
                                let theme = cx.theme();
                                let is_dark = self.is_dark;
                                let pill_border = crate::ui::theme::subtle_card_border(is_dark);
                                let ring = theme.ring;
                                let hover_fg = theme.foreground;
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .items_center()
                                    .justify_between()
                                    .gap_4()
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap_0p5()
                                            .child(
                                                div()
                                                    .text_size(typography::SETTINGS_LABEL)
                                                    .font_medium()
                                                    .text_color(theme.foreground)
                                                    .child("执行过程展示"),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.muted_foreground)
                                                    .child(format!(
                                                        "简约模式默认收起任务清单和执行过程，展开最新一组时先显示最近 {RECENT_ACTIVITY_LIMIT} 次模型调用；详细模式默认展开清单和全部运行步骤。"
                                                    )),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .id("settings-conversation-steps-mode")
                                            .accessibility_id("tuka.settings.conversation-steps-mode")
                                            .role(Role::TabList)
                                            .aria_label("执行过程展示")
                                            .flex_shrink_0()
                                            .items_center()
                                            .gap_0p5()
                                            .p_0p5()
                                            .rounded_full()
                                            .bg(theme.muted)
                                            .border_1()
                                            .border_color(pill_border.opacity(0.85))
                                            .children(ConversationStepsMode::ALL.iter().copied().map(
                                                |mode| {
                                                    let selected =
                                                        self.conversation_steps_mode == mode;
                                                    let key = mode.key();
                                                    let label = mode.label();
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "settings-steps-mode-{key}"
                                                        )))
                                                        .accessibility_id(format!(
                                                            "tuka.settings.steps-mode.{key}"
                                                        ))
                                                        .role(Role::Tab)
                                                        .aria_label(label)
                                                        .aria_selected(selected)
                                                        .focusable()
                                                        .tab_stop(true)
                                                        .px_3()
                                                        .py_1()
                                                        .rounded_full()
                                                        .border_1()
                                                        .border_color(if selected {
                                                            pill_border
                                                        } else {
                                                            theme.transparent
                                                        })
                                                        .bg(if selected {
                                                            theme.background
                                                        } else {
                                                            theme.transparent
                                                        })
                                                        .text_xs()
                                                        .font_medium()
                                                        .text_color(if selected {
                                                            theme.foreground
                                                        } else {
                                                            theme.muted_foreground
                                                        })
                                                        .hover(move |s| {
                                                            if selected {
                                                                s
                                                            } else {
                                                                s.text_color(hover_fg)
                                                            }
                                                        })
                                                        .focus_visible(move |s| s.border_color(ring))
                                                        .cursor_pointer()
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                this.set_conversation_steps_mode(
                                                                    mode, window, cx,
                                                                )
                                                            },
                                                        ))
                                                        .on_key_down(cx.listener(
                                                            move |this, event, window, cx| {
                                                                if is_activation_key(event) {
                                                                    cx.stop_propagation();
                                                                    this.set_conversation_steps_mode(
                                                                        mode, window, cx,
                                                                    );
                                                                }
                                                            },
                                                        ))
                                                        .child(label)
                                                },
                                            )),
                                    )
                            })
                            .child(
                                v_flex()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .text_size(typography::SETTINGS_LABEL)
                                            .font_medium()
                                            .text_color(cx.theme().foreground)
                                            .child("主题"),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .child({
                                                let btn = Button::new("settings-light")
                                                    .small()
                                                    .label("浅色")
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.set_theme(false, window, cx)
                                                    }));
                                                if !self.is_dark {
                                                    btn.primary()
                                                } else {
                                                    btn.secondary()
                                                }
                                            })
                                            .child({
                                                let btn = Button::new("settings-dark")
                                                    .small()
                                                    .label("深色")
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.set_theme(true, window, cx)
                                                    }));
                                                if self.is_dark {
                                                    btn.primary()
                                                } else {
                                                    btn.secondary()
                                                }
                                            }),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .text_size(typography::SETTINGS_LABEL)
                                            .font_medium()
                                            .text_color(cx.theme().foreground)
                                            .child("界面缩放"),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .flex_wrap()
                                            .children(UI_SCALE_PRESETS.iter().copied().map(|pct| {
                                                let btn = Button::new((
                                                    "settings-ui-scale",
                                                    pct as usize,
                                                ))
                                                .small()
                                                .label(format!("{pct}%"))
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.set_ui_scale(pct, window, cx)
                                                    },
                                                ));
                                                if self.ui_scale_pct == pct {
                                                    btn.primary()
                                                } else {
                                                    btn.secondary()
                                                }
                                            })),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child("等比调整全局字号、行高与间距。"),
                                    ),
                            )
                            .when(cfg!(target_os = "macos"), |col| {
                                let choices = [
                                    (UiFontPreset::System, "settings-font-system", "系统默认"),
                                    (UiFontPreset::Honor, "settings-font-honor", "荣耀黑体"),
                                ];
                                col.child(
                                    v_flex().gap_1p5()
                                        .child(div().text_size(typography::SETTINGS_LABEL)
                                            .font_medium().child("界面字体"))
                                        .child(h_flex().gap_2().flex_wrap().children(
                                            choices.into_iter().map(|(preset, id, label)| {
                                                let btn = Button::new(id).small().label(label)
                                                    .on_click(cx.listener(move |this, _, window, cx| {
                                                        if this.ui_font_preset != preset {
                                                            this.ui_font_preset = preset;
                                                            this.apply_appearance(window, cx);
                                                            cx.notify();
                                                        }
                                                    }));
                                                if self.ui_font_preset == preset {
                                                    btn.primary()
                                                } else {
                                                    btn.secondary()
                                                }
                                            }),
                                        ))
                                        .child(div().text_xs().text_color(cx.theme().muted_foreground)
                                            .child("「荣耀黑体」使用 HONOR Sans CN，西文和数字用 Inter，代码用 JetBrains Mono。")),
                                )
                            })
                            .child(self.render_terminal_settings(cx))
                            .when(!cfg!(target_os = "macos"), |col| {
                                col.child(
                                    v_flex()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .text_size(typography::SETTINGS_LABEL)
                                                .font_medium()
                                                .text_color(cx.theme().foreground)
                                                .child("文字平滑"),
                                        )
                                        .child(
                                            h_flex().gap_2().flex_wrap().children(
                                                UiTextSmoothing::ALL.iter().copied().map(
                                                    |smoothing| {
                                                        let btn = Button::new(SharedString::from(
                                                            format!(
                                                                "settings-ui-smoothing-{}",
                                                                smoothing.key()
                                                            ),
                                                        ))
                                                        .small()
                                                        .label(smoothing.label())
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                this.set_ui_text_smoothing(
                                                                    smoothing, window, cx,
                                                                )
                                                            },
                                                        ));
                                                        if self.ui_text_smoothing == smoothing {
                                                            btn.primary()
                                                        } else {
                                                            btn.secondary()
                                                        }
                                                    },
                                                ),
                                            ),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child("4K 200% 等高分屏可尝试「灰度平滑」（接近 macOS 观感）；低分屏建议保持「ClearType」。"),
                                        ),
                                )
                            }),
                    ),
                )
                .child(body)
                .into_any_element()
        } else {
            body
        };

        let header_bg = cx.theme().background;
        let canvas_bg = crate::ui::theme::warm_canvas_bg(self.is_dark);
        let border = cx.theme().border;
        let tab_label = self.settings_tab.label();
        let tab_key = self.settings_tab.key();
        let is_memory_tab = self.settings_tab == SettingsTab::Memory;
        let show_models_sticky_bar =
            self.settings_tab == SettingsTab::Models && can_edit_settings;
        let show_remote_sticky_bar =
            self.settings_tab == SettingsTab::RemoteAccess && can_manage_remote_access;
        let saving_settings = self.settings_saving;
        let panel_host = if is_memory_tab {
            v_flex()
                .id("settings-scroll")
                .accessibility_id(format!("tuka.settings.panel.{tab_key}"))
                .role(Role::TabPanel)
                .aria_label(tab_label)
                .flex_1()
                .min_h_0()
                .min_w_0()
                .w_full()
                .child(body)
                .into_any_element()
        } else {
            div()
                .id("settings-scroll")
                .accessibility_id(format!("tuka.settings.panel.{tab_key}"))
                .role(Role::TabPanel)
                .aria_label(tab_label)
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .child(
                    v_flex()
                        .w_full()
                        .max_w(px(820.))
                        .mx_auto()
                        .px_6()
                        .py_6()
                        .gap_4()
                        .child(
                            a11y_heading("settings-page-title", 1, tab_label)
                                .accessibility_id("tuka.settings.title")
                                .text_size(typography::PAGE_TITLE)
                                .font_semibold(),
                        )
                        .child(body),
                )
                .into_any_element()
        };
        let mut settings_root = v_flex()
            .id("settings-workspace")
            .accessibility_id("tuka.settings.main")
            .role(Role::Main)
            .aria_label(if standalone_workspace { tab_label } else { "设置" })
            .flex_1()
            .min_h_0()
            .min_w_0()
            .bg(canvas_bg);
        if is_remote {
            let short_name = self.instance_short_name();
            let env_overrides = self.settings.environment_overrides.clone();
            settings_root = settings_root.child(
                v_flex()
                    .w_full()
                    .flex_shrink_0()
                    .px_5()
                    .py_2()
                    .gap_1()
                    .bg(cx.theme().primary.opacity(0.06))
                    .border_b_1()
                    .border_color(cx.theme().primary.opacity(0.2))
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Icon::new(self.instance_icon())
                                            .xsmall()
                                            .text_color(cx.theme().primary),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_medium()
                                            .text_color(cx.theme().foreground)
                                            .truncate()
                                            .child(format!("正在管理远端实例「{short_name}」")),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .truncate()
                                            .child("· 外观、缩放与客户端更新仅影响本机桌面端"),
                                    ),
                            )
                            .child(
                                Button::new("manage-instances")
                                    .accessibility_id("tuka.settings.manage-instances")
                                    .accessibility_label("打开实例管理")
                                    .xsmall()
                                    .secondary()
                                    .label("实例管理")
                                    .on_click(
                                        cx.listener(|a, _, _, cx| a.show_instances(None, cx)),
                                    ),
                            ),
                    )
                    .when(!env_overrides.is_empty(), |banner| {
                        banner.child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .text_xs()
                                .text_color(cx.theme().warning)
                                .child(Icon::new(IconName::TriangleAlert).xsmall())
                                .child(format!(
                                    "目标环境变量优先，保存配置不会覆盖：{}",
                                    env_overrides.join("、")
                                )),
                        )
                    }),
            );
        }
        if !standalone_workspace {
            settings_root = settings_root.child(
                h_flex()
                    .h(px(46.))
                    .flex_shrink_0()
                    .justify_between()
                    .items_center()
                    .px_5()
                    .bg(header_bg)
                    .border_b_1()
                    .border_color(border.opacity(0.75))
                    .child(tab_nav)
                    .when(self.is_dirty(cx), |header| {
                        header.child(
                            div()
                                .flex_shrink_0()
                                .px_2()
                                .text_xs()
                                .text_color(cx.theme().warning)
                                .child("有未保存修改"),
                        )
                    })
                    .child(
                        Button::new("back-to-chat-btn")
                            .accessibility_id("tuka.settings.back-to-chat")
                            .tooltip("返回对话 (Esc)")
                            .ghost()
                            .small()
                            .icon(Icon::new(IconName::ArrowLeft).small())
                            .label("返回对话")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.return_to_chat(window, cx)),
                            ),
                    ),
            );
        }
        settings_root = settings_root.child(panel_host);

        if show_models_sticky_bar {
            let models_dirty = self.model_settings_dirty(cx);
            let save_hint: gpui::AnyElement = if models_dirty {
                h_flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        Icon::new(IconName::TriangleAlert)
                            .xsmall()
                            .flex_shrink_0()
                            .text_color(cx.theme().warning),
                    )
                    .child(
                        a11y_label(
                            "models-save-hint",
                            "有未保存修改，请点击右侧「保存并生效」",
                        )
                        .text_xs()
                        .font_medium()
                        .text_color(cx.theme().warning),
                    )
                    .into_any_element()
            } else {
                a11y_label(
                    "models-save-hint",
                    if self.api.remote.is_some() {
                        "密钥保存在目标实例；需重启时将另行提示"
                    } else {
                        "保存后自动重载模型配置，密钥仅保存在本机"
                    },
                )
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .into_any_element()
            };
            settings_root = settings_root.child(
                h_flex()
                    .id("settings-models-sticky-footer")
                    .w_full()
                    .flex_shrink_0()
                    .bg(header_bg)
                    .border_t_1()
                    .border_color(if models_dirty {
                        cx.theme().warning.opacity(0.45)
                    } else {
                        border.opacity(0.75)
                    })
                    .px_6()
                    .py_3()
                    .child(
                        h_flex()
                            .w_full()
                            .max_w(px(820.))
                            .mx_auto()
                            .justify_between()
                            .items_center()
                            .gap_3()
                            .child(save_hint)
                            .child(
                                Button::new("save-models-btn")
                                    .accessibility_id("tuka.settings.models.save")
                                    .accessibility_label("保存模型配置并生效")
                                    .primary()
                                    .disabled(saving_settings)
                                    .label(if saving_settings {
                                        "保存中…"
                                    } else {
                                        "保存并生效"
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save_models_settings(window, cx);
                                    })),
                            ),
                    ),
            );
        }

        if show_remote_sticky_bar {
            settings_root = settings_root.child(
                h_flex()
                    .id("settings-remote-sticky-footer")
                    .w_full()
                    .flex_shrink_0()
                    .bg(header_bg)
                    .border_t_1()
                    .border_color(border.opacity(0.75))
                    .px_6()
                    .py_3()
                    .child(
                        h_flex()
                            .w_full()
                            .max_w(px(820.))
                            .mx_auto()
                            .justify_between()
                            .items_center()
                            .gap_3()
                            .child(
                                a11y_label("remote-save-hint", "保存即时生效")
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground),
                            )
                            .child(
                                Button::new("remote-save-btn")
                                    .accessibility_id("tuka.settings.remote.save")
                                    .accessibility_label("保存远程访问配置并生效")
                                    .primary()
                                    .disabled(saving_settings)
                                    .label(if saving_settings {
                                        "正在应用…"
                                    } else {
                                        "保存并生效"
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save_remote_settings(window, cx);
                                    })),
                            ),
                    ),
            );
        }

        settings_root
    }
}

#[derive(Default)]
struct CopyFeedback {
    targets: Vec<gpui::WeakEntity<TukaApp>>,
    copied_key: Option<String>,
    seq: u64,
}

impl gpui::Global for CopyFeedback {}

impl CopyFeedback {
    fn register(target: gpui::WeakEntity<TukaApp>, cx: &mut App) {
        if !cx.has_global::<Self>() {
            cx.set_global(Self::default());
        }
        let feedback = cx.global_mut::<Self>();
        feedback.targets.retain(|existing| {
            existing.upgrade().is_some() && existing.entity_id() != target.entity_id()
        });
        feedback.targets.push(target);
    }

    fn notify_targets(skip: Option<gpui::EntityId>, cx: &mut App) {
        let live: Vec<Entity<TukaApp>> = cx
            .try_global::<Self>()
            .map(|feedback| {
                feedback
                    .targets
                    .iter()
                    .filter(|weak| Some(weak.entity_id()) != skip)
                    .filter_map(gpui::WeakEntity::upgrade)
                    .collect()
            })
            .unwrap_or_default();
        if cx.has_global::<Self>() {
            cx.global_mut::<Self>()
                .targets
                .retain(|weak| weak.upgrade().is_some());
        }
        for target in live {
            target.update(cx, |_, cx| cx.notify());
        }
    }

    fn copy(key: String, text: String, window: Option<&mut Window>, cx: &mut App) {
        Self::copy_inner(key, text, None, window, cx);
    }

    fn copy_from_entity(key: String, text: String, owner: gpui::EntityId, cx: &mut App) {
        Self::copy_inner(key, text, Some(owner), None, cx);
    }

    fn copy_inner(
        key: String,
        text: String,
        skip: Option<gpui::EntityId>,
        window: Option<&mut Window>,
        cx: &mut App,
    ) {
        #[cfg(feature = "timeline-bench")]
        if super::chat_view::bench::COPY_SINK.with_borrow_mut(|sink| {
            sink.as_mut().map(|items| items.push(text.clone())).is_some()
        }) {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        if !cx.has_global::<Self>() {
            cx.set_global(Self::default());
        }
        let seq = {
            let feedback = cx.global_mut::<Self>();
            feedback.seq = feedback.seq.wrapping_add(1);
            feedback.copied_key = Some(key);
            feedback.seq
        };
        Self::notify_targets(skip, cx);
        if let Some(window) = window {
            window.refresh();
        }
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1800))
                .await;
            let _ = cx.update(|cx| {
                let should_clear = cx
                    .try_global::<Self>()
                    .is_some_and(|feedback| feedback.seq == seq);
                if should_clear {
                    cx.global_mut::<Self>().copied_key = None;
                    Self::notify_targets(None, cx);
                }
            });
        })
        .detach();
    }
}

const CHATGPT_USAGE_OVERVIEW_URL: &str = "https://chatgpt.com/settings/usage?tab=overview";

#[derive(Debug, Clone, PartialEq, Eq)]
struct SessionChatGptAccountBadge {
    name: String,
    email: String,
    plan_label: String,
    needs_reauth: bool,
}

impl SessionChatGptAccountBadge {
    fn compact_label(&self) -> String {
        let email = self.email.trim();
        let prefix = email
            .split_once('@')
            .map_or(email, |(local, _)| local)
            .trim();
        let label = if prefix.is_empty() {
            self.name.trim()
        } else {
            prefix
        };
        if label.is_empty() {
            return "ChatGPT".to_string();
        }
        if label.chars().count() > 18 {
            return format!("{}…", label.chars().take(17).collect::<String>());
        }
        label.to_string()
    }

    fn identity_label(&self) -> String {
        let name = self.name.trim();
        let email = self.email.trim();
        if !name.is_empty() && !email.is_empty() && !name.eq_ignore_ascii_case(email) {
            format!("{name} · {email}")
        } else if !email.is_empty() {
            email.to_string()
        } else if !name.is_empty() {
            name.to_string()
        } else {
            "ChatGPT 账号".to_string()
        }
    }

    fn tooltip_text(&self) -> String {
        let mut text = format!("ChatGPT 账号：{}", self.identity_label());
        if !self.plan_label.is_empty() {
            text.push_str(&format!(" · {}", self.plan_label));
        }
        if self.needs_reauth {
            text.push_str(" · 授权已失效");
        }
        text.push_str(" · 点击在浏览器中查看用量详情");
        text
    }
}

fn resolve_session_chatgpt_account_badge(
    in_session: bool,
    session_model: &str,
    settings: &PublicSettings,
) -> Option<SessionChatGptAccountBadge> {
    if !in_session
        || !settings
            .openai
            .auth_mode
            .trim()
            .eq_ignore_ascii_case("chatgpt_oauth")
    {
        return None;
    }
    resolve_chatgpt_account_badge(session_model, settings.open_ai_oauth.as_ref()?)
}

fn resolve_chatgpt_account_badge(
    model: &str,
    oauth: &OpenAiOAuthStatus,
) -> Option<SessionChatGptAccountBadge> {
    if ModelProvider::parse(model) != Some(ModelProvider::OpenAI) {
        return None;
    }
    let active_acct = oauth
        .accounts
        .iter()
        .find(|acct| acct.active)
        .or_else(|| {
            let active_id = oauth.active_account_id.trim();
            (!active_id.is_empty())
                .then(|| oauth.accounts.iter().find(|acct| acct.id == active_id))
                .flatten()
        })
        .or_else(|| oauth.connected.then(|| oauth.accounts.first()).flatten());

    if !oauth.connected && active_acct.is_none() {
        return None;
    }

    let name = active_acct
        .map(|acct| acct.name.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| oauth.name.trim())
        .to_string();
    let email = active_acct
        .map(|acct| acct.email.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| oauth.email.trim())
        .to_string();
    let plan_raw = active_acct
        .map(|acct| acct.plan_type.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| oauth.plan_type.trim());
    let plan_label = crate::ui::settings_view::format_openai_plan_label(plan_raw);
    let needs_reauth = active_acct
        .map(|acct| acct.needs_reauth)
        .unwrap_or(oauth.needs_reauth);

    Some(SessionChatGptAccountBadge {
        name,
        email,
        plan_label,
        needs_reauth,
    })
}

fn render_session_chatgpt_account_pill(
    badge: &SessionChatGptAccountBadge,
    is_dark: bool,
    cx: &App,
) -> gpui::AnyElement {
    let theme = cx.theme();
    let ring = theme.ring;
    let card_border = crate::ui::theme::subtle_card_border(is_dark);
    let hover_border = crate::ui::theme::focused_card_border(is_dark);
    let quiet = crate::ui::theme::quiet_text(is_dark);
    let tooltip_text = badge.tooltip_text();
    let aria_label = format!(
        "ChatGPT 账号：{}，点击在浏览器中打开用量详情",
        badge.identity_label()
    );

    let mut pill = h_flex()
        .id("session-chatgpt-account")
        .accessibility_id("tuka.chat.chatgpt-account")
        .role(Role::Link)
        .aria_label(aria_label)
        .focusable()
        .tab_stop(true)
        .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
        .h(px(26.))
        .px_2()
        .gap_1p5()
        .flex_shrink_0()
        .items_center()
        .rounded_full()
        .bg(theme.popover.opacity(0.65))
        .border_1()
        .border_color(card_border.opacity(0.8))
        .focus_visible(move |s| s.border_color(ring))
        .hover(move |s| s.bg(theme.popover).border_color(hover_border))
        .cursor_pointer()
        .on_click(|_, _, cx| {
            cx.open_url(CHATGPT_USAGE_OVERVIEW_URL);
        })
        .on_key_down(|event: &gpui::KeyDownEvent, _, cx| {
            if is_activation_key(event) {
                cx.stop_propagation();
                cx.open_url(CHATGPT_USAGE_OVERVIEW_URL);
            }
        })
        .child(model_logo_icon("openai", cx).size(px(12.)).flex_shrink_0());

    if badge.needs_reauth {
        pill = pill.child(
            div()
                .size(px(6.))
                .flex_shrink_0()
                .rounded_full()
                .bg(theme.warning),
        );
    }

    pill.child(
        div()
            .max_w(px(150.))
            .truncate()
            .text_size(typography::META)
            .font_medium()
            .text_color(theme.foreground.opacity(0.88))
            .child(badge.compact_label()),
    )
    .child(
        Icon::new(IconName::ExternalLink)
            .size(px(11.))
            .flex_shrink_0()
            .text_color(quiet),
    )
    .into_any_element()
}

fn default_use_openai_oauth(settings: &PublicSettings) -> bool {
    let mode = settings.openai.auth_mode.trim();
    if mode.eq_ignore_ascii_case("chatgpt_oauth") {
        return true;
    }
    if mode.eq_ignore_ascii_case("api_key") {
        return false;
    }
    !settings.openai.has_api_key && settings.openai.base_url.trim().is_empty()
}

fn default_use_google_ai_studio(settings: &PublicSettings) -> bool {
    if settings.use_google_ai_studio {
        return true;
    }
    let vertex_configured = settings.gemini.has_api_key
        || !settings.gemini.project.trim().is_empty()
        || !settings.gemini.credentials_file.trim().is_empty()
        || !settings.gemini.base_url.trim().is_empty();
    !vertex_configured
}

fn is_coalesceable_stream_msg(msg: &RunStreamMessage) -> bool {
    matches!(msg, RunStreamMessage::Event(ev) if ev.partial)
        || matches!(msg, RunStreamMessage::Continuation(_))
}

pub(crate) fn copy_button(
    key: impl Into<SharedString>,
    text: impl Into<SharedString>,
    description: &str,
    label: Option<&str>,
    cx: &App,
) -> Button {
    let text = text.into();
    copy_button_lazy(key, move || text.to_string(), description, label, cx)
}

pub(crate) fn copy_button_lazy(
    key: impl Into<SharedString>,
    build_text: impl Fn() -> String + 'static,
    description: &str,
    label: Option<&str>,
    cx: &App,
) -> Button {
    let key = key.into();
    let feedback = cx.try_global::<CopyFeedback>();
    let copied =
        feedback.is_some_and(|feedback| feedback.copied_key.as_deref() == Some(key.as_ref()));
    let hint = if copied { "已复制" } else { description };
    let icon = Icon::new(if copied {
        IconName::CircleCheck
    } else {
        IconName::Copy
    })
    .xsmall();
    let icon = if copied {
        icon.text_color(cx.theme().success)
    } else {
        icon
    };
    let button = Button::new(named_id(key.clone()))
        .ghost()
        .xsmall()
        .icon(icon)
        .tooltip(hint.to_owned())
        .accessibility_label(hint.to_owned())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            let text = build_text();
            CopyFeedback::copy(key.to_string(), text, Some(window), cx);
        });
    if let Some(label) = label {
        button.label(if copied {
            "已复制".to_string()
        } else {
            label.to_owned()
        })
    } else {
        button
    }
}

#[derive(Clone)]
struct TimelineScrollbar {
    list: Option<gpui::ListState>,
    handle: ScrollHandle,
    used: Rc<std::cell::Cell<bool>>,
}

// GPUI targets scrollbar animation frames at the current view. Keep that
// view separate from the model owner and its timeline invalidation observer.
impl Render for TimelineScrollbar {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().absolute().inset_0().vertical_scrollbar(self)
    }
}

impl gpui_component::scroll::ScrollbarHandle for TimelineScrollbar {
    fn viewport_bounds(&self) -> gpui::Bounds<gpui::Pixels> {
        self.list
            .as_ref()
            .map_or_else(|| self.handle.bounds(), gpui::ListState::viewport_bounds)
    }
    fn offset(&self) -> gpui::Point<gpui::Pixels> {
        self.list.as_ref().map_or_else(
            || self.handle.offset(),
            gpui::ListState::scroll_px_offset_for_scrollbar,
        )
    }
    fn content_size(&self) -> gpui::Size<gpui::Pixels> {
        if let Some(list) = &self.list {
            return gpui_component::scroll::ScrollbarHandle::content_size(list);
        }
        gpui_component::scroll::ScrollbarHandle::content_size(&self.handle)
    }
    fn set_offset(&self, offset: gpui::Point<gpui::Pixels>) {
        self.used.set(true);
        if let Some(list) = &self.list {
            list.set_offset_from_scrollbar(offset)
        } else {
            self.handle.set_offset(offset)
        }
    }
    fn start_drag(&self) {
        if let Some(list) = &self.list {
            list.scrollbar_drag_started();
        }
    }
    fn end_drag(&self) {
        if let Some(list) = &self.list {
            list.scrollbar_drag_ended();
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum EscapeAction {
    Overlay,
    Page,
    Selection,
    Inspector,
    Question,
    Stop,
    None,
}

fn escape_action(
    overlay: bool,
    page: bool,
    selection: bool,
    inspector: bool,
    question: bool,
    running: bool,
) -> EscapeAction {
    [
        (overlay, EscapeAction::Overlay),
        (page, EscapeAction::Page),
        (selection, EscapeAction::Selection),
        (inspector, EscapeAction::Inspector),
        (question, EscapeAction::Question),
        (running, EscapeAction::Stop),
    ]
    .into_iter()
    .find_map(|(active, action)| active.then_some(action))
    .unwrap_or(EscapeAction::None)
}

/// Keep sibling redraws local. use_keyed_state would notify the parent on child updates.
#[derive(Clone, Copy)]
enum ChatPane {
    Header,
    Navigation,
    Sidebar,
    #[allow(dead_code)]
    Inspector,
    Composer,
}

impl ChatPane {
    fn render(self, app: &mut TukaApp, window: &mut Window, cx: &mut Context<TukaApp>) -> gpui::AnyElement {
        match self {
            Self::Header => app.chat_header(cx),
            Self::Composer => app.render_composer(window, cx),
            Self::Navigation => app.render_top_chrome(window, cx).into_any_element(),
            Self::Sidebar => app.render_sidebar(window, cx).into_any_element(),
            Self::Inspector => app.render_workspace_inspector(cx).into_any_element(),
        }
    }
}

struct ChatPaneView {
    owner: gpui::WeakEntity<TukaApp>,
    pane: ChatPane,
    measured: Option<(gpui::Size<gpui::Pixels>, gpui::Pixels, gpui::Pixels)>,
    _watch: Subscription,
    _input: Option<Subscription>,
}

impl ChatPaneView {
    fn invalidate(&mut self, cx: &mut Context<Self>) {
        self.measured = None;
        cx.notify();
    }
}

impl Render for ChatPaneView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(owner) = self.owner.upgrade() else {
            return div().into_any_element();
        };
        owner.update(cx, |app, cx| self.pane.render(app, window, cx))
    }
}

impl TukaApp {
    fn chat_pane(
        &mut self,
        pane: ChatPane,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        if !virtual_enabled() || self.active_page != ActivePage::Chat {
            return pane.render(self, window, cx);
        }
        let (sidebar, inspector, _) = self.pane_widths();
        let style = gpui::StyleRefinement::default().flex_shrink_0();
        let (key, style) = match pane {
            ChatPane::Header => ("chat-header-view", style.w_full().h(px(46.))),
            ChatPane::Composer => ("composer-view", style.w_full()),
            ChatPane::Navigation => ("chat-chrome", style.w_full().h(TOP_CHROME_HEIGHT)),
            ChatPane::Sidebar => ("chat-sidebar", style.w(px(sidebar)).h_full()),
            ChatPane::Inspector => ("chat-inspector", style.w(px(inspector)).h_full()),
        };
        let owner = cx.entity();
        window.with_global_id(key.into(), |id, window| {
            window.with_element_state(id, |prior: Option<Entity<ChatPaneView>>, window| {
                let composer = matches!(pane, ChatPane::Composer);
                let view = prior.unwrap_or_else(|| {
                    cx.new(|cx: &mut Context<ChatPaneView>| ChatPaneView {
                        owner: owner.downgrade(),
                        pane,
                        measured: None,
                        _watch: cx.observe(&owner, |pane, _, cx| pane.invalidate(cx)),
                        _input: composer.then(|| {
                            cx.observe(&self.composer_input, |pane, _, cx| pane.invalidate(cx))
                        }),
                    })
                });
                // Cache policy is independent of AX. Only the auto-height composer
                // needs an initial layout after edits, font or viewport changes.
                let element = if !composer {
                    view.clone().cached(style).into_any_element()
                } else {
                    let viewport = window.viewport_size();
                    let rem = window.rem_size();
                    let child = if let Some((size, font, h)) = view.read(cx).measured
                        && viewport == size && rem == font
                    {
                        view.clone().cached(style.h(h)).into_any_element()
                    } else {
                        view.clone().into_any_element()
                    };
                    let handle = view.downgrade();
                    div().w_full().child(child).on_children_prepainted(move |bounds, _, cx| {
                        if let Some(bounds) = bounds.first() {
                            let _ = handle.update(cx, |pane, _| {
                                pane.measured = Some((viewport, rem, bounds.size.height));
                            });
                        }
                    }).into_any_element()
                };
                (element, view)
            })
        })
    }
}

impl Focusable for TukaApp {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TukaApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(feature = "timeline-bench")]
        super::chat_view::bench::WORKSPACE_RENDERS.with(|n| n.set(n.get() + 1));
        #[cfg(feature = "code-highlighting")]
        super::code_highlight::scope(&self.current_vm.session_id, window, cx);
        #[cfg(all(debug_assertions, feature = "ui-driver"))]
        if self.driver.is_some() {
            return self.render_driver(window, cx);
        }
        if let Some(r) = &self.api.remote {
            let mut scope = r.workspace.write().unwrap();
            if scope.0 != self.current_vm.session_id || scope.1 != self.selected_project {
                *scope = (
                    self.current_vm.session_id.clone(),
                    self.selected_project.clone(),
                )
            }
        }
        if self.window_visible && std::mem::take(&mut self.instances.refresh) {
            if std::mem::take(&mut self.instances.reload) {
                self.bootstrap_data(window, cx);
                if !self.current_vm.session_id.is_empty() && !self.session_loading {
                    self.reload_session(self.current_vm.session_id.clone(), None, cx)
                }
            } else {
                self.load_models(Intent::Reload, None, cx);
                self.refresh_settings_and_feishu(window, cx)
            }
        }
        begin_render_frame();
        if self.timeline_scrollbar_used.replace(false) {
            self.follow_output = self.timeline_plan_cache.rows.state.as_ref().map_or_else(
                || self.near_timeline_end(),
                gpui::ListState::is_following_tail,
            );
        } else if !self.follow_output
            && self
                .timeline_plan_cache
                .rows
                .state
                .as_ref()
                .is_some_and(gpui::ListState::is_following_tail)
        {
            self.follow_output = true;
        }
        self.last_viewport_width = window.viewport_size().width.into();
        self.sync_workbench_context(cx);
        self.sync_coding_tabs(false, cx);
        // Protect narrow/half-screen windows from crushing the central chat pane
        // when both left sidebar and right inspector/subagent drawer are open.
        if self.is_compact_viewport()
            && self.active_page == ActivePage::Chat
            && self.sidebar_visible
            && self.inspector_visible
        {
            self.sidebar_visible = false;
        }
        if let Some(name) = self.pending_project_name.take() {
            self.project_name
                .update(cx, |s, cx| s.set_value(name, window, cx));
        }
        self.sync_image_caches(window, cx);
        self.sync_question_draft(window, cx);
        self.sync_work_overlays(window, cx);
        if self.image_viewer_focus_pending && self.image_viewer.is_some() {
            self.image_viewer_focus_pending = false;
            self.image_viewer_return_focus = window.focused(cx);
            self.image_viewer_focus.focus(window, cx);
        }
        if self.active_page == ActivePage::Chat
            && window.is_window_active()
            && !self.session_loading
            && !self.diff_fullscreen
            && let Some(at) = self.pending_read.take()
        {
            self.update_navigation(
                self.current_vm.session_id.clone(),
                json!({"readThrough":at}),
                cx,
            );
        }
        if self.reset_composer {
            self.reset_composer = false;
            self.pending_attachments.clear();
            self.composer_input
                .update(cx, |s, cx| s.set_value("", window, cx));
        }
        let composer_key = self.current_composer_key();
        if self.composer_session != composer_key {
            self.drafts.insert(
                self.composer_session.clone(),
                (
                    self.composer_input.read(cx).value().to_string(),
                    std::mem::take(&mut self.pending_attachments),
                ),
            );
            self.composer_session = composer_key.clone();
            let (text, attachments) = self
                .drafts
                .remove(&self.composer_session)
                .unwrap_or_default();
            self.pending_attachments = attachments;
            self.composer_input
                .update(cx, |s, cx| s.set_value(text, window, cx));
        }
        if let Some(restore) = self
            .pending_rollback_restore
            .remove(&self.current_vm.session_id)
        {
            self.apply_rollback_restore(restore, window, cx);
        }
        if let Some(request) = self
            .chat_models
            .rejected
            .remove(&self.current_vm.session_id)
        {
            self.restore_request(request, window, cx);
        }
        if let Some(insert_text) = self.pending_composer_insert.take() {
            let current = self.composer_input.read(cx).value().to_string();
            let next = if current.trim().is_empty() {
                insert_text
            } else {
                format!("{current}\n{insert_text}")
            };
            self.composer_input
                .update(cx, |s, cx| s.set_value(next, window, cx));
            self.composer_input.focus_handle(cx).focus(window, cx);
        }

        if let Some(target) = self.attachment_focus.take() {
            match target {
                AttachmentTarget::Main(key) => {
                    if key == composer_key
                        && self.active_page == ActivePage::Chat
                        && !self.session_loading
                        && !self.diff_fullscreen
                        && self.image_viewer.is_none()
                        && !self
                            .pending_questions
                            .contains_key(&self.current_vm.session_id)
                    {
                        self.composer_input.focus_handle(cx).focus(window, cx);
                    }
                }
                AttachmentTarget::SideChat(id) => {
                    if self.active_page == ActivePage::Chat
                        && self.right_wb.workbench_open
                        && let Some(key) = self.right_wb.active_side_chat_key()
                        && !self.diff_fullscreen
                        && self.image_viewer.is_none()
                        && !self.pending_questions.contains_key(&key)
                        && let Some(st) = self.right_wb.side_chat_tabs.get(&key)
                        && st.composer.entity_id() == id
                    {
                        st.composer.focus_handle(cx).focus(window, cx);
                    }
                }
            }
        }

        let preferences = self.current_preferences(window);
        if self.preferences != preferences {
            self.sync_global_preferences(&preferences, cx);
            self.preferences = preferences;
            if self.preferences_path.is_some() {
                self.preferences_save = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(350))
                        .await;
                    let _ = this.update(cx, |this, _| this.persist_preferences());
                }));
            }
        }

        let mut content = v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_hidden()
            .rounded(px(14.))
            .border_1()
            .border_color(crate::ui::theme::subtle_card_border(self.is_dark))
            .bg(cx.theme().background)
            .shadow_xs();

        if let Some(translocation_banner) = self.render_macos_translocation_banner(cx) {
            content = content.child(translocation_banner);
        }

        if let Some(update_banner) = self.render_update_banner(cx) {
            content = content.child(update_banner);
        }

        let loading_chat = self
            .loading_session_id
            .as_deref()
            .filter(|_| self.active_page == ActivePage::Chat && self.session_loading);
        if let Some((message, action)) =
            visible_action_banner(&self.action_banners, loading_chat).cloned()
        {
            let dismiss_action = action.clone();
            let label = match action {
                BannerAction::ApproveFeishu(_) => "去批准",
                BannerAction::Reply(_) => "去回复",
                BannerAction::Unarchive(_) => "撤销",
            };
            content = content.child(
                h_flex()
                    .id("action-banner")
                    .role(Role::Status)
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py_2()
                    .bg(cx.theme().info.opacity(0.12))
                    .child(div().flex_1().min_w_0().text_sm().child(message))
                    .child(
                        Button::new("action-banner-open")
                            .secondary()
                            .xsmall()
                            .label(label)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let next = action.clone();
                                let stays_on_channels =
                                    matches!(action, BannerAction::ApproveFeishu(_))
                                        && this.active_page == ActivePage::Settings
                                        && this.settings_tab == SettingsTab::Channels;
                                if matches!(action, BannerAction::Unarchive(_))
                                    || stays_on_channels
                                    || !this.confirm_discard(
                                        move |this, window, cx| {
                                            this.open_banner_action(next.clone(), window, cx)
                                        },
                                        cx,
                                    )
                                {
                                    this.open_banner_action(action.clone(), window, cx);
                                }
                            })),
                    )
                    .child(
                        Button::new("action-banner-dismiss")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::X).xsmall())
                            .tooltip("关闭通知")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.action_banners
                                    .retain(|(_, pending)| pending != &dismiss_action);
                                cx.notify();
                            })),
                    ),
            );
        }

        if let Some(ref msg) = self.banner_message {
            content = content.child(
                h_flex()
                    .id("app-banner")
                    .accessibility_id("tuka.banner")
                    .role(Role::Alert)
                    .aria_label("错误通知")
                    .justify_between()
                    .items_center()
                    .px_4()
                    .py_2()
                    .bg(cx.theme().danger.opacity(0.12))
                    .border_b_1()
                    .border_color(cx.theme().danger)
                    .child(
                        a11y_label("app-banner-message", msg.clone())
                            .accessibility_id("tuka.banner.message")
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(cx.theme().danger),
                    )
                    .child(
                        Button::new("dismiss-banner")
                            .accessibility_id("tuka.banner.dismiss")
                            .accessibility_label("关闭通知")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::X).xsmall())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.banner_message = None;
                                cx.notify();
                            })),
                    ),
            );
        }

        if let Some(toast) = &self.toast {
            content = content.child(
                div()
                    .id("transient-toast")
                    .role(Role::Status)
                    .px_4()
                    .py_1p5()
                    .bg(cx.theme().success.opacity(0.12))
                    .text_xs()
                    .child(toast.clone()),
            );
        }
        if self.active_page != ActivePage::Chat {
            self.terminal.detach(cx);
        }
        content = content.child(match self.active_page {
            ActivePage::Chat => self.render_chat_workspace(window, cx).into_any_element(),
            ActivePage::Settings => self.render_settings_workspace(cx).into_any_element(),
            ActivePage::Projects => self.render_project_editor(cx).into_any_element(),
        });

        if !virtual_enabled()
            && self.active_page == ActivePage::Chat
            && !self.diff_fullscreen
            && self.follow_output
        {
            // ScrollHandle applies this request in prepaint against the new content bounds.
            self.timeline_scroll.scroll_to_bottom();
        }

        let mut main_area = h_flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .pr_2()
            .pb_2();
        if self.sidebar_visible && !(self.right_wb.workbench_open && self.right_wb.workbench_expanded) {
            main_area = main_area.child(self.chat_pane(ChatPane::Sidebar, window, cx));
        } else {
            main_area = main_area.pl_2();
        }
        main_area = main_area.child(content);

        let mut shell = v_flex()
            .id("tuka-app")
            .key_context("Tuka")
            .on_key_down(cx.listener(Self::terminal_shortcut))
            .accessibility_id("tuka.app")
            .role(Role::Group)
            .aria_label("Tuka Coding Agent 工作台")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(|this, _: &NewTask, window, cx| {
                this.new_task_from_sidebar(window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusTaskSearch, window, cx| {
                if this.search_visible {
                    this.close_search_overlay(window, cx);
                } else {
                    this.open_search_overlay(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                this.toggle_sidebar_responsive();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleInspector, window, cx| {
                this.toggle_workbench(window, cx);
            }))
            .on_action(cx.listener(|this, _: &NewWorkbenchTab, window, cx| {
                this.open_new_workbench_tab(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleOverview, window, cx| {
                this.toggle_overview(window, cx);
            }))
            .on_action({
                let side_owner = cx.weak_entity();
                move |_: &NewSideChat, window, cx| {
                    // Read selection BEFORE acquiring &mut TukaApp update lease so virtual-list
                    // gap copy callbacks never re-enter TukaApp.
                    let (can_quote, has_session) = side_owner
                        .upgrade()
                        .map(|e| {
                            let app = e.read(cx);
                            (
                                app.can_quote_any_selection(cx),
                                !app.current_vm.session_id.is_empty(),
                            )
                        })
                        .unwrap_or((false, false));
                    let selected = if can_quote {
                        let text = TextSelection::selected_text(window, cx);
                        if !text.trim().is_empty() {
                            if has_session {
                                TextSelection::clear(window, cx);
                            }
                            Some(text)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if let Some(entity) = side_owner.upgrade() {
                        entity.update(cx, |this, cx| {
                            this.open_new_side_chat(selected, window, cx);
                        });
                    }
                }
            })
            .on_action(cx.listener(|this, _: &CloseInspector, window, cx| {
                if this.close_right_panes(cx) {
                    this.restore_focus_after_inspector_hide(window, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, _, cx| {
                this.open_settings_tab(SettingsTab::Models, cx);
            }))
            .on_action(cx.listener(|this, _: &NavigateBack, _, cx| {
                this.navigate_back(cx);
            }))
            .on_action(cx.listener(|this, _: &NavigateForward, _, cx| {
                this.navigate_forward(cx);
            }))
            .on_action(cx.listener(|this, _: &SaveDocument, window, cx| {
                if this.active_page == ActivePage::Settings
                    && this.settings_tab == SettingsTab::Memory
                    && this.memory_workspace.is_editing()
                    && !window.has_active_dialog(cx)
                {
                    this.save_memory(window, cx);
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &CancelRun, window, cx| {
                this.handle_escape(window, cx);
            }))
            .on_action(cx.listener(|this, _: &InputEscape, window, cx| {
                if this.terminal_focused(window, cx) {
                    cx.stop_propagation();
                    return;
                }
                this.handle_escape(window, cx);
            }))
            .on_key_down(quote::shortcut(cx.weak_entity()))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if virtual_enabled()
                    && this.active_page == ActivePage::Chat
                    && this.focus_handle.is_focused(window)
                    && !window.has_active_dialog(cx)
                    && !this.diff_fullscreen
                    && this.image_viewer.is_none()
                    && event.keystroke.key == "a"
                    && event.keystroke.modifiers.secondary(cx)
                {
                    this.select_timeline(window, cx);
                    cx.stop_propagation();
                    return;
                }
                if this.active_page == ActivePage::Chat
                    && this.image_viewer.is_none()
                    && !this.diff_fullscreen
                    && !window.has_active_dialog(cx)
                    && !this
                        .pending_questions
                        .contains_key(&this.current_vm.session_id)
                    && (this.composer_input.focus_handle(cx).is_focused(window)
                        || this.focus_handle.is_focused(window))
                    && is_paste_keystroke(event)
                {
                    let clipboard = cx.read_from_clipboard();
                    if this.handle_clipboard_paste(clipboard.as_ref(), cx) {
                        cx.stop_propagation();
                        this.composer_input.focus_handle(cx).focus(window, cx);
                    }
                }
            }))
            .child(self.chat_pane(ChatPane::Navigation, window, cx))
            .when(self.global_reconnecting, |shell| {
                shell.child(
                    h_flex()
                        .id("daemon-events-reconnecting")
                        .role(Role::Status)
                        .gap_2()
                        .px_4()
                        .pb_1()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(Spinner::new().xsmall())
                        .child(format!("正在重连「{}」引擎…", self.api.label())),
                )
            })
            .child(main_area);
        if let Some(fallbacks) = crate::ui::theme::ui_font_fallbacks(cx) {
            shell.style().text.font_fallbacks = Some(fallbacks);
        }

        if self.active_page == ActivePage::Chat
            && let Some(reader) = self.work_reader(window, cx)
        {
            shell = shell.child(reader);
        }
        if let Some(viewer) = &self.image_viewer {
            shell = shell.child(self.viewer_overlay(viewer, window, cx));
        }

        if self.search_visible {
            shell = shell.child(self.render_quick_search_overlay(window, cx));
        }

        if self.permission_guide_open && self.macos_permissions.supported {
            shell = shell.child(self.render_permission_guide(window, cx));
        }

        if self.picker.is_some() {
            shell = shell.child(self.render_picker(window, cx))
        }
        if self.instances.visible {
            shell = shell.child(self.render_instances(window, cx));
        }
        if let Some(slash_menu) = self.render_slash_command_menu(window, cx) {
            shell = shell.child(slash_menu);
        }
        shell
    }
}

fn seed_event_image_dimensions(event: &crate::api::types::EventView, api: &ApiClient) {
    for part in &event.parts {
        if part.part_type == "image" && part.width > 0 && part.height > 0 && !part.url.is_empty() {
            let full_url = api.authenticated_media_url(&part.url);
            record_image_dimensions(
                &gpui::Resource::Uri(full_url.into()),
                (part.width, part.height),
            );
        }
    }
}

fn seed_session_image_dimensions(
    detail: &crate::api::types::SessionDetailResponse,
    vm: &SessionViewModel,
    workspace_root: &str,
    api: &ApiClient,
) {
    for ev in &detail.events {
        seed_event_image_dimensions(ev, api);
    }
    for (url, dimensions) in &detail.image_dimensions {
        let key = if api.remote.is_some() {
            api.authenticated_image_proxy_url(url)
        } else {
            url.clone()
        };
        record_image_dimensions(
            &gpui::Resource::Uri(key.into()),
            (dimensions.width, dimensions.height),
        );
    }

    if api.remote.is_some() {
        return;
    }
    let items = collect_conversation_images(vm, workspace_root, api, &HashSet::new());
    for item in items {
        if lookup_image_dimensions(&item.source).is_some() {
            continue;
        }
        let gpui::ImageSource::Resource(res) = item.source else {
            continue;
        };
        let probed = match &res {
            gpui::Resource::Path(path) => probe_local_image_dimensions(path.as_ref()),
            gpui::Resource::Uri(_) => item
                .open_target
                .as_deref()
                .filter(|t| !t.starts_with("http://") && !t.starts_with("https://"))
                .and_then(|local| probe_local_image_dimensions(std::path::Path::new(local))),
            _ => None,
        };
        if let Some(dims) = probed {
            record_image_dimensions(&res, dims);
        }
    }

    for turn in &vm.turns {
        for tc in &turn.tool_calls {
            let Some(result) = &tc.result else {
                continue;
            };
            if let Some(shots) = result.get("screenshots").and_then(|v| v.as_array()) {
                for raw in shots.iter().filter_map(|v| v.as_str()) {
                    let path = PathBuf::from(raw);
                    let src: gpui::ImageSource = path.clone().into();
                    if lookup_image_dimensions(&src).is_none()
                        && let Some(dims) = probe_local_image_dimensions(&path)
                    {
                        record_image_dimensions(&gpui::Resource::Path(path.into()), dims);
                    }
                }
            }
            if let Some(steps) = result.get("steps").and_then(|v| v.as_array()) {
                for step in steps {
                    let Some(raw) = step
                        .get("screenshotPath")
                        .or_else(|| step.get("screenshot_path"))
                        .and_then(|v| v.as_str())
                    else {
                        continue;
                    };
                    let path = PathBuf::from(raw);
                    let src: gpui::ImageSource = path.clone().into();
                    if lookup_image_dimensions(&src).is_none()
                        && let Some(dims) = probe_local_image_dimensions(&path)
                    {
                        record_image_dimensions(&gpui::Resource::Path(path.into()), dims);
                    }
                }
            }
        }
    }
}

fn format_relative_time(ts: &str) -> String {
    let Some((secs, month, day)) = parse_rfc3339_unix_secs(ts) else {
        return String::new();
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(secs);
    let diff = now - secs;
    if diff < 60 {
        "刚刚".to_string()
    } else if diff < 3600 {
        format!("{}m", diff / 60)
    } else if diff < 86400 {
        format!("{}h", diff / 3600)
    } else if diff < 86400 * 30 {
        format!("{}d", diff / 86400)
    } else {
        format!("{month:02}/{day:02}")
    }
}

fn open_in_file_manager_label() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "在访达中显示"
    }
    #[cfg(target_os = "windows")]
    {
        "在资源管理器中打开"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "打开所在目录"
    }
}

fn populate_session_popup_menu(
    menu: PopupMenu,
    app: gpui::WeakEntity<TukaApp>,
    item: SessionListItem,
) -> PopupMenu {
    let pinned = item.pinned;
    let unread = item.unread;
    let archived = item.archived;
    let pin_app = app.clone();
    let pin_id = item.id.clone();
    let unread_app = app.clone();
    let unread_id = item.id.clone();
    let rename_app = app.clone();
    let rename_id = item.id.clone();
    let rename_title = item.title.clone();
    let archive_app = app.clone();
    let archive_id = item.id.clone();
    let archive_title = item.title.clone();
    let copy_app = app.clone();
    let copy_id = item.id.clone();
    let export_app = app.clone();
    let export_id = item.id.clone();
    let delete_app = app;
    let delete_id = item.id.clone();
    menu.item(
        PopupMenuItem::new(if pinned { "取消置顶" } else { "置顶" })
            .icon(IconName::Pin)
            .on_click(move |_, _, cx| {
                let _ = pin_app.update(cx, |this, cx| {
                    this.update_navigation(pin_id.clone(), json!({"pinned": !pinned}), cx);
                });
            }),
    )
    .item(
        PopupMenuItem::new(if unread {
            "标为已读"
        } else {
            "标为未读"
        })
        .icon(if unread {
            IconName::CircleCheck
        } else {
            IconName::CircleAlert
        })
        .on_click(move |_, _, cx| {
            let _ = unread_app.update(cx, |this, cx| {
                this.set_session_unread(unread_id.clone(), !unread, cx);
            });
        }),
    )
    .item(
        PopupMenuItem::new("重命名…")
            .icon(IconName::Pencil)
            .on_click(move |_, window, cx| {
                let _ = rename_app.update(cx, |this, cx| {
                    this.rename_session(rename_id.clone(), rename_title.clone(), window, cx);
                });
            }),
    )
    .item(
        PopupMenuItem::new(if archived { "移出归档" } else { "归档" })
            .icon(IconName::Archive)
            .on_click(move |_, window, cx| {
                let _ = archive_app.update(cx, |this, cx| {
                    this.request_toggle_archive(
                        archive_id.clone(),
                        archive_title.clone(),
                        archived,
                        window,
                        cx,
                    );
                });
            }),
    )
    .separator()
    .item(
        PopupMenuItem::new("复制会话 ID")
            .icon(IconName::Copy)
            .on_click(move |_, _, cx| {
                let _ = copy_app.update(cx, |this, cx| {
                    this.copy_session_id(copy_id.clone(), cx);
                });
            }),
    )
    .item(
        PopupMenuItem::new("导出为 Markdown")
            .icon(IconName::Download)
            .on_click(move |_, _, cx| {
                let _ = export_app.update(cx, |this, cx| {
                    this.export_session(export_id.clone(), cx);
                });
            }),
    )
    .separator()
    .item(
        PopupMenuItem::new("删除任务…")
            .icon(IconName::Trash)
            .on_click(move |_, window, cx| {
                let _ = delete_app.update(cx, |this, cx| {
                    this.confirm_delete(DeleteTarget::Session(delete_id.clone()), window, cx);
                });
            }),
    )
}

fn populate_sidebar_view_menu(
    mut menu: PopupMenu,
    app: gpui::WeakEntity<TukaApp>,
    group_by: SidebarGroupBy,
    filter: TaskFilter,
) -> PopupMenu {
    menu = menu.label("视图");
    for (label, group) in [
        ("按项目", SidebarGroupBy::Project),
        ("全部对话", SidebarGroupBy::Flat),
    ] {
        let target = app.clone();
        menu = menu.item(
            PopupMenuItem::new(label)
                .checked(group_by == group)
                .on_click(move |_, window, cx| {
                    let _ = target.update(cx, |this, cx| {
                        if this.sidebar_group_by != group {
                            this.sidebar_group_by = group;
                            this.save_window_preferences(window, false, cx);
                            this.reset_task_lists();
                            this.refresh_sessions(cx);
                            if group == SidebarGroupBy::Project
                                && this.api.remote.is_some()
                                && (this.projects_error.is_some()
                                    || (this.projects_loaded && this.projects.is_empty()))
                            {
                                this.refresh_projects(cx);
                            }
                        }
                    });
                }),
        );
    }
    menu = menu.separator().label("筛选");
    for (label, task_filter) in [
        ("全部", TaskFilter::Active),
        ("未读", TaskFilter::Unread),
        ("已归档", TaskFilter::Archived),
    ] {
        let target = app.clone();
        menu = menu.item(
            PopupMenuItem::new(label)
                .checked(filter == task_filter)
                .on_click(move |_, _, cx| {
                    let _ = target.update(cx, |this, cx| {
                        this.set_task_filter(task_filter, cx);
                    });
                }),
        );
    }
    menu
}

fn populate_project_popup_menu(
    mut menu: PopupMenu,
    app: gpui::WeakEntity<TukaApp>,
    project: Project,
    pinned: bool,
) -> PopupMenu {
    let new_chat_app = app.clone();
    let new_chat_id = project.id.clone();
    menu = menu.item(
        PopupMenuItem::new("新建对话")
            .icon(IconName::Plus)
            .on_click(move |_, window, cx| {
                let _ = new_chat_app.update(cx, |this, cx| {
                    this.selected_project = new_chat_id.clone();
                    this.collapsed_projects.remove(&new_chat_id);
                    this.start_new_chat(cx);
                    this.composer_input.focus_handle(cx).focus(window, cx);
                });
            }),
    );

    let pin_app = app.clone();
    let pin_project_id = project.id.clone();
    menu = menu.item(
        PopupMenuItem::new(if pinned {
            "取消置顶项目"
        } else {
            "置顶项目"
        })
        .icon(IconName::Pin)
        .on_click(move |_, _, cx| {
            let _ = pin_app.update(cx, |this, cx| {
                if !this.pinned_projects.remove(&pin_project_id) {
                    this.pinned_projects.insert(pin_project_id.clone());
                }
                cx.notify();
            });
        }),
    );

    let add_folder_app = app.clone();
    let add_folder_proj = project.clone();
    menu = menu.item(
        PopupMenuItem::new("添加文件夹…")
            .icon(IconName::FolderPlus)
            .on_click(move |_, _, cx| {
                let _ = add_folder_app.update(cx, |this, cx| {
                    this.append_folders_to_project(add_folder_proj.clone(), cx);
                });
            }),
    );

    if let Some(primary_root) = project.roots.first().cloned()
        && !primary_root.trim().is_empty()
    {
        let open_app = app.clone();
        menu = menu.item(
            PopupMenuItem::new(open_in_file_manager_label())
                .icon(IconName::ExternalLink)
                .on_click(move |_, _, cx| {
                    let _ = open_app.update(cx, |this, _| {
                        this.open_in_finder(primary_root.clone());
                    });
                }),
        );
    }

    let edit_app = app.clone();
    let edit_proj = project.clone();
    menu = menu.item(
        PopupMenuItem::new("编辑项目…")
            .icon(IconName::Pencil)
            .on_click(move |_, window, cx| {
                let _ = edit_app.update(cx, |this, cx| {
                    this.edit_project(Some(edit_proj.clone()), window, cx);
                });
            }),
    );

    let delete_id = project.id;
    menu.separator().item(
        PopupMenuItem::new("删除项目…")
            .icon(IconName::Trash)
            .on_click(move |_, window, cx| {
                let _ = app.update(cx, |this, cx| {
                    this.confirm_delete(DeleteTarget::Project(delete_id.clone()), window, cx);
                });
            }),
    )
}

fn canonical_root_key(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let resolved = std::fs::canonicalize(trimmed)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| trimmed.to_string());
    #[cfg(target_os = "windows")]
    {
        resolved.to_lowercase()
    }
    #[cfg(not(target_os = "windows"))]
    {
        resolved
    }
}

fn normalized_root_keys(roots: &[String]) -> Vec<String> {
    let mut keys = Vec::new();
    for root in roots {
        let key = canonical_root_key(root);
        if !key.is_empty() && !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

fn find_existing_project_by_roots<'a>(
    projects: &'a [Project],
    roots: &[String],
) -> Option<&'a Project> {
    let target = normalized_root_keys(roots);
    if target.is_empty() {
        return None;
    }
    projects
        .iter()
        .find(|project| normalized_root_keys(&project.roots) == target)
}

fn truncate_project_name(name: &str) -> String {
    name.trim().chars().take(100).collect()
}

fn derive_project_name_from_root(root: &str) -> String {
    let trimmed = root.trim();
    if trimmed.is_empty() {
        return "workspace".to_string();
    }
    let candidate = trimmed
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(trimmed);
    let truncated = truncate_project_name(candidate);
    if truncated.is_empty() {
        "workspace".to_string()
    } else {
        truncated
    }
}

fn suggest_unique_project_name(roots: &[String], existing: &[Project], ignore_id: &str) -> String {
    let Some(primary) = roots.first() else {
        return "workspace".to_string();
    };
    let base = derive_project_name_from_root(primary);
    let name_taken = |candidate: &str| {
        existing
            .iter()
            .any(|p| p.id != ignore_id && p.name.eq_ignore_ascii_case(candidate))
    };
    if !name_taken(&base) {
        return base;
    }
    if let Some(parent_name) = primary
        .trim()
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .nth(1)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let disambiguated = truncate_project_name(&format!("{parent_name}/{base}"));
        if !name_taken(&disambiguated) {
            return disambiguated;
        }
    }
    for n in 2..=999 {
        let suffix = format!(" ({n})");
        let max_prefix = 100usize.saturating_sub(suffix.chars().count());
        let prefix: String = base.chars().take(max_prefix).collect();
        let candidate = format!("{prefix}{suffix}");
        if !name_taken(&candidate) {
            return candidate;
        }
    }
    base
}

fn push_nav_entry(history: &mut Vec<NavEntry>, index: &mut usize, entry: NavEntry) {
    if history.get(*index) == Some(&entry) {
        return;
    }
    history.truncate(*index + 1);
    history.push(entry);
    if history.len() > 64 {
        history.remove(0);
    }
    *index = history.len().saturating_sub(1);
}

fn clear_task_list_error(
    lists: &mut HashMap<TaskListScope, TaskList>,
    scope: &TaskListScope,
    banner: &mut Option<String>,
) {
    if let Some(previous) = lists.get_mut(scope).and_then(|list| list.error.take())
        && banner.as_ref() == Some(&previous)
    {
        *banner = lists.values().find_map(|list| list.error.clone());
    }
}

fn prune_session_from_task_lists(
    task_lists: &mut HashMap<TaskListScope, TaskList>,
    session_id: &str,
) -> bool {
    let mut removed = false;
    for list in task_lists.values_mut() {
        let before = list.page.sessions.len();
        list.page.sessions.retain(|item| item.id != session_id);
        if list.page.sessions.len() != before {
            removed = true;
        }
    }
    removed
}

fn prune_nav_history_for_session(
    history: &mut Vec<NavEntry>,
    index: &mut usize,
    session_id: &str,
    fallback_project: &str,
) {
    let mut next: Vec<NavEntry> = Vec::with_capacity(history.len());
    let mut next_index = 0usize;
    let current = (*index).min(history.len().saturating_sub(1));

    for (pos, entry) in history.drain(..).enumerate() {
        let is_deleted = matches!(&entry, NavEntry::Session(id) if id == session_id);
        if !is_deleted && next.last() != Some(&entry) {
            next.push(entry);
        }
        if pos <= current {
            next_index = next.len().saturating_sub(1);
        }
    }

    if next.is_empty() {
        next.push(NavEntry::Home {
            project_id: fallback_project.to_owned(),
        });
        next_index = 0;
    }

    *history = next;
    *index = next_index.min(history.len().saturating_sub(1));
}

fn run_finished_error(payload: &serde_json::Value) -> (bool, Option<ErrorView>) {
    let status = payload.get("status").and_then(|v| v.as_str());
    let error = payload
        .get("error")
        .and_then(|v| serde_json::from_value::<ErrorView>(v.clone()).ok());
    let failed = status == Some("error") || error.as_ref().is_some_and(|e| e.code != "cancelled");
    (failed, error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_switch_invalidates_branch_before_the_next_git_reply() {
        let mut preview = WorkspacePreview::default();
        let branch = |name: &str| Some(WorkspaceGitStatus {
            is_repo: true,
            branch: name.into(),
            ..Default::default()
        });
        let first = preview.begin_git("a", "", (0, 0));
        assert!(preview.finish_git(first, branch("feature/a")));
        preview.context.roots.push("/a".into());
        let slow_a = preview.begin_git("a", "", (0, 0));
        assert_eq!(preview.git.branch, "feature/a"); // same-target refresh doesn't flicker

        let b = preview.begin_git("b", "", (0, 0));
        assert!(!preview.git.is_repo);
        assert!(preview.context.roots.is_empty()); // no stale directory fallback either
        assert!(preview.finish_git(b, branch("main")));
        assert!(!preview.finish_git(slow_a, branch("feature/a")));
        assert_eq!(preview.git.branch, "main");

        let back_to_a = preview.begin_git("a", "", (0, 0));
        assert!(!preview.finish_git(slow_a, branch("feature/obsolete")));
        assert!(preview.finish_git(back_to_a, None)); // failed request, not the old branch
        assert!(preview.git.branch.is_empty());
        let old_endpoint = preview.begin_git("a", "", (0, 0));
        let replaced = preview.begin_git("a", "", (0, 1));
        assert!(!preview.finish_git(old_endpoint, branch("obsolete")));
        assert!(preview.finish_git(replaced, branch("new")));
        let default_workspace = preview.begin_git("", "", (0, 1));
        assert!(preview.finish_git(default_workspace, Some(WorkspaceGitStatus::default())));
        assert!(!preview.git.is_repo);
    }

    #[test]
    fn recovered_lists_clear_only_their_own_error() {
        let mut lists = HashMap::new();
        let mut banner = Some("中继超时".to_string());
        for scope in [TaskListScope::Pinned, TaskListScope::Unread] {
            lists.insert(scope, TaskList { error: banner.clone(), ..Default::default() });
        }
        clear_task_list_error(&mut lists, &TaskListScope::Pinned, &mut banner);
        assert_eq!(banner.as_deref(), Some("中继超时"));
        clear_task_list_error(&mut lists, &TaskListScope::Unread, &mut banner);
        assert!(banner.is_none());
        lists.get_mut(&TaskListScope::Unread).unwrap().error = Some("读取失败".into());
        banner = Some("保存设置失败".into());
        clear_task_list_error(&mut lists, &TaskListScope::Unread, &mut banner);
        assert_eq!(banner.as_deref(), Some("保存设置失败"));
    }

    #[test]
    fn run_finished_distinguishes_errors_from_normal_and_legacy_events() {
        for payload in [
            serde_json::json!({}),
            serde_json::json!({"status": "completed"}),
            serde_json::json!({"status": "cancelled", "error": {"code": "cancelled", "message": "stopped"}}),
        ] {
            assert!(!run_finished_error(&payload).0);
        }
        assert!(run_finished_error(&serde_json::json!({"status": "error"})).0);
        let (failed, error) = run_finished_error(&serde_json::json!({
            "error": {"code": "timeout", "message": "stream stalled", "retryable": true}
        }));
        assert!(failed);
        assert_eq!(error.unwrap().message, "stream stalled");
    }


    #[test]
    fn inspector_arrow_navigation_wraps_three_tabs() {
        use InspectorTab::*;
        for (tab, left, right) in [
            (Changes, Touched, Context),
            (Context, Changes, Touched),
            (Touched, Context, Changes),
        ] {
            assert_eq!(tab.adjacent(false), left);
            assert_eq!(tab.adjacent(true), right);
        }
    }

    #[test]
    fn parses_idle_compaction_parameters_at_both_limits() {
        assert_eq!(
            parse_idle_compaction_parameters(" 1 ", " 5000 "),
            Ok((1, 5_000))
        );
        assert_eq!(
            parse_idle_compaction_parameters("1440", "500000"),
            Ok((1440, 500_000))
        );
    }

    #[test]
    fn rejects_invalid_idle_compaction_parameters() {
        for minutes in ["0", "1441", "-1", "", "1.5"] {
            assert_eq!(
                parse_idle_compaction_parameters(minutes, "5000"),
                Err("空闲时长须为 1–1440 之间的整数（分钟）")
            );
        }
        for min_tokens in ["4999", "500001", "-1", "", "50k"] {
            assert_eq!(
                parse_idle_compaction_parameters("20", min_tokens),
                Err("最小上下文阈值须为 5000–500000 之间的整数（Token）")
            );
        }
    }

    #[test]
    fn escape_dismisses_one_layer_before_considering_stop() {
        use EscapeAction::*;
        let stack = [Overlay, Page, Selection, Inspector, Question, Stop, None];
        for (i, expected) in stack.into_iter().enumerate() {
            assert_eq!(
                escape_action(i == 0, i <= 1, i <= 2, i <= 3, i <= 4, i <= 5),
                expected
            );
        }
    }

    #[test]
    fn parses_rfc3339_with_tz_and_fraction() {
        let (z_secs, zm, zd) = parse_rfc3339_unix_secs("2026-12-04T00:00:00Z").unwrap();
        let (cst_secs, cm, cd) =
            parse_rfc3339_unix_secs("2026-12-04T08:00:00.123456+08:00").unwrap();
        assert_eq!(z_secs, cst_secs);
        assert_eq!((zm, zd), (12, 4));
        assert_eq!((cm, cd), (12, 4));
    }

    #[test]
    fn nav_history_records_dedups_and_truncates_forward_branch() {
        let mut history = vec![NavEntry::Home {
            project_id: String::new(),
        }];
        let mut idx = 0;

        push_nav_entry(&mut history, &mut idx, NavEntry::Session("s1".into()));
        push_nav_entry(&mut history, &mut idx, NavEntry::Session("s1".into()));
        assert_eq!(history.len(), 2);
        assert_eq!(idx, 1);

        push_nav_entry(
            &mut history,
            &mut idx,
            NavEntry::Settings(SettingsTab::Schedules),
        );
        assert_eq!(history.len(), 3);
        assert_eq!(idx, 2);

        // Simulate navigating back once, then branching to a new session
        idx = 1;
        push_nav_entry(&mut history, &mut idx, NavEntry::Session("s2".into()));
        assert_eq!(history.len(), 3);
        assert_eq!(idx, 2);
        assert_eq!(history[2], NavEntry::Session("s2".into()));
    }

    #[test]
    fn prune_session_from_task_lists_removes_across_all_scopes() {
        let make_item = |id: &str| SessionListItem {
            project_id: String::new(),
            id: id.into(),
            title: id.into(),
            source: String::new(),
            model: String::new(),
            updated_at: String::new(),
            unread: false,
            pinned: false,
            archived: false,
        };
        let mut lists = HashMap::new();
        lists.insert(
            TaskListScope::Global,
            TaskList {
                page: SessionListResponse {
                    sessions: vec![make_item("s1"), make_item("s2")],
                    next_cursor: String::new(),
                },
                ..TaskList::default()
            },
        );
        lists.insert(
            TaskListScope::Project(String::new()),
            TaskList {
                page: SessionListResponse {
                    sessions: vec![make_item("s1")],
                    next_cursor: String::new(),
                },
                ..TaskList::default()
            },
        );

        assert!(prune_session_from_task_lists(&mut lists, "s1"));
        assert!(!prune_session_from_task_lists(&mut lists, "s1"));
        assert_eq!(
            lists[&TaskListScope::Global]
                .page
                .sessions
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            vec!["s2"]
        );
        assert!(
            lists[&TaskListScope::Project(String::new())]
                .page
                .sessions
                .is_empty()
        );
    }

    #[test]
    fn prune_nav_history_removes_deleted_session_and_preserves_index() {
        let mut history = vec![
            NavEntry::Home {
                project_id: String::new(),
            },
            NavEntry::Session("s1".into()),
            NavEntry::Session("s2".into()),
            NavEntry::Session("s1".into()),
        ];
        let mut idx = 2; // currently on s2
        prune_nav_history_for_session(&mut history, &mut idx, "s1", "proj-a");
        assert_eq!(
            history,
            vec![
                NavEntry::Home {
                    project_id: String::new()
                },
                NavEntry::Session("s2".into()),
            ]
        );
        assert_eq!(idx, 1);

        // Deleting the only remaining session falls back cleanly without duplicates.
        let mut only = vec![NavEntry::Session("s2".into())];
        let mut only_idx = 0;
        prune_nav_history_for_session(&mut only, &mut only_idx, "s2", "proj-a");
        assert_eq!(
            only,
            vec![NavEntry::Home {
                project_id: "proj-a".into()
            }]
        );
        assert_eq!(only_idx, 0);
    }

    #[test]
    fn project_and_settings_pages_stay_in_history_when_returning_to_chat() {
        let chat = NavEntry::Session("existing-chat".into());
        let mut history = vec![chat.clone()];
        let mut index = 0;
        push_nav_entry(
            &mut history,
            &mut index,
            NavEntry::Settings(SettingsTab::Memory),
        );
        push_nav_entry(&mut history, &mut index, NavEntry::Projects("repo".into()));
        push_nav_entry(&mut history, &mut index, chat.clone());
        assert_eq!(history[index], chat);
        assert!(matches!(history[index - 1], NavEntry::Projects(_)));
        assert_eq!(history[index - 2], NavEntry::Settings(SettingsTab::Memory));
    }

    #[test]
    fn derives_and_disambiguates_project_names_from_roots() {
        assert_eq!(
            derive_project_name_from_root("/Users/dev/work/tuka"),
            "tuka"
        );
        assert_eq!(
            derive_project_name_from_root("/Users/dev/work/tuka/"),
            "tuka"
        );
        assert_eq!(derive_project_name_from_root("/"), "/");

        let existing = vec![Project {
            id: "p1".into(),
            name: "app".into(),
            roots: vec!["/work/frontend/app".into()],
            updated_at: String::new(),
        }];
        assert_eq!(
            suggest_unique_project_name(&["/work/backend/app".into()], &existing, ""),
            "backend/app"
        );
        // Editing the same project keeps its own base name without disambiguating against itself.
        assert_eq!(
            suggest_unique_project_name(&["/work/frontend/app".into()], &existing, "p1"),
            "app"
        );

        let existing_with_parent = vec![
            existing[0].clone(),
            Project {
                id: "p2".into(),
                name: "backend/app".into(),
                roots: vec!["/work/backend/app".into()],
                updated_at: String::new(),
            },
        ];
        assert_eq!(
            suggest_unique_project_name(&["/other/backend/app".into()], &existing_with_parent, ""),
            "app (2)"
        );
    }

    #[test]
    fn finds_existing_project_by_matching_roots() {
        let existing = vec![
            Project {
                id: "p1".into(),
                name: "tuka".into(),
                roots: vec!["/nonexistent/a".into(), "/nonexistent/b".into()],
                updated_at: String::new(),
            },
            Project {
                id: "p2".into(),
                name: "solo".into(),
                roots: vec!["/nonexistent/c".into()],
                updated_at: String::new(),
            },
        ];
        let matched = find_existing_project_by_roots(
            &existing,
            &[
                "/nonexistent/a".into(),
                "/nonexistent/b".into(),
                "/nonexistent/a".into(),
            ],
        );
        assert_eq!(matched.map(|p| p.id.as_str()), Some("p1"));
        assert!(find_existing_project_by_roots(&existing, &["/nonexistent/a".into()]).is_none());
    }

    #[test]
    fn right_sidebar_toggle_and_close_transitions_behave_consistently() {
        let mut state = RightSidebarState {
            on_chat_page: true,
            compact_viewport: false,
            sidebar_visible: true,
            inspector_visible: false,
            has_selected_agent: false,
            diff_fullscreen: false,
            has_selected_diff: false,
        };

        // Toggling on chat page expands, then collapses while preserving subagent context.
        assert!(state.toggle());
        assert!(state.inspector_visible);
        assert!(state.sidebar_visible);

        state.has_selected_agent = true;
        state.has_selected_diff = true;
        assert!(state.toggle());
        assert!(!state.inspector_visible);
        assert!(state.has_selected_agent);

        // Re-opening on compact viewport collapses left sidebar to protect chat width.
        state.compact_viewport = true;
        assert!(state.toggle());
        assert!(state.inspector_visible);
        assert!(!state.sidebar_visible);

        // Explicit close resets inspector visibility, selected subagent, and diff state.
        state.diff_fullscreen = true;
        assert!(state.close());
        assert!(!state.inspector_visible);
        assert!(!state.has_selected_agent);
        assert!(!state.diff_fullscreen);
        assert!(!state.has_selected_diff);
        // Closing when already closed is a no-op.
        assert!(!state.close());

        // Off the chat page, toggle will not silently open an invisible right sidebar.
        state.on_chat_page = false;
        assert!(!state.toggle());
        assert!(!state.inspector_visible);
        // But if it was somehow visible, toggle still allows hiding it.
        state.inspector_visible = true;
        assert!(state.toggle());
        assert!(!state.inspector_visible);
    }

    #[test]
    fn screenshot_step_detection_matches_screenshot_and_capture() {
        assert!(is_screenshot_step("screenshot"));
        assert!(is_screenshot_step(" Screenshot "));
        assert!(is_screenshot_step("capture"));
        assert!(!is_screenshot_step("snapshot"));
        assert!(!is_screenshot_step("click"));
    }

    #[test]
    fn agent_progress_attaches_step_screenshot_and_preserves_on_crop() {
        let mut steps = BTreeMap::new();
        record_agent_progress_step(&mut steps, 1, "open", None);
        record_agent_progress_step(&mut steps, 2, "screenshot", None);
        record_agent_progress_step(
            &mut steps,
            2,
            "screenshot",
            Some(PathBuf::from("/tmp/shot-2.png")),
        );
        // A follow-up crop_screenshot sharing step 2 must not overwrite screenshot metadata.
        record_agent_progress_step(
            &mut steps,
            2,
            "crop_screenshot",
            Some(PathBuf::from("/tmp/crop-2.png")),
        );

        assert_eq!(steps[&1].action, "open");
        assert_eq!(steps[&1].screenshot_path, None);
        assert_eq!(steps[&2].action, "screenshot");
        assert_eq!(
            steps[&2].screenshot_path,
            Some(PathBuf::from("/tmp/shot-2.png"))
        );
    }

    #[test]
    fn pre_step_progress_stays_out_of_the_step_timeline() {
        let mut steps = AgentSteps::new();
        let mut statuses = AgentStatus::new();
        let key: AgentProgressKey = ("session".into(), "invocation".into(), "call".into());
        let call = (key.1.clone(), key.2.clone());
        let queued = "排队中 · 等待上一个浏览器任务完成";

        for action in [queued, "   ", "正在准备"] {
            apply_agent_progress(&mut steps, &mut statuses, key.clone(), 0, action, None);
            assert!(steps.is_empty());
            let expected = if action.trim().is_empty() {
                queued
            } else {
                action
            };
            assert_eq!(statuses[&key], expected);
            assert_eq!(
                latest_agent_steps(&steps, &statuses, "session")[&call],
                expected
            );
        }
        assert!(latest_agent_steps(&steps, &statuses, "other").is_empty());

        apply_agent_progress(&mut steps, &mut statuses, key.clone(), 1, "open", None);
        assert!(!statuses.contains_key(&key));
        assert_eq!(steps[&key].len(), 1);
        assert_eq!(
            latest_agent_steps(&steps, &statuses, "session")[&call],
            "第 1 步 · open"
        );

        apply_agent_progress(&mut steps, &mut statuses, key.clone(), 0, queued, None);
        assert!(!statuses.contains_key(&key));
        assert_eq!(steps[&key].len(), 1);
        assert_eq!(
            latest_agent_steps(&steps, &statuses, "session")[&call],
            "第 1 步 · open"
        );
    }

    #[test]
    fn resolve_subagent_steps_reconstructs_persisted_screenshot_steps_and_merges_live() {
        let result = serde_json::json!({
            "step_records": [
                { "step": 1, "action": "snapshot" },
                { "step": 2, "action": "screenshot", "screenshot_path": "/runs/shot-2.png" },
                { "step": 3, "action": "screenshot" }
            ],
            "screenshot_details": [
                { "step": 3, "kind": "viewport", "path": "/runs/shot-3.png" },
                { "step": 3, "kind": "crop", "path": "/runs/crop-3.png" },
                { "step": 4, "kind": "window", "path": "/runs/shot-4.png" }
            ]
        });

        let mut live = BTreeMap::new();
        record_agent_progress_step(&mut live, 5, "click", None);

        let resolved = resolve_subagent_steps(Some(&live), Some(&result));
        assert_eq!(resolved.len(), 5);
        assert_eq!(resolved[&1].action, "snapshot");
        assert_eq!(resolved[&1].screenshot_path, None);
        assert_eq!(resolved[&2].action, "screenshot");
        assert_eq!(
            resolved[&2].screenshot_path,
            Some(PathBuf::from("/runs/shot-2.png"))
        );
        assert_eq!(resolved[&3].action, "screenshot");
        assert_eq!(
            resolved[&3].screenshot_path,
            Some(PathBuf::from("/runs/shot-3.png"))
        );
        assert_eq!(resolved[&4].action, "screenshot");
        assert_eq!(
            resolved[&4].screenshot_path,
            Some(PathBuf::from("/runs/shot-4.png"))
        );
        assert_eq!(resolved[&5].action, "click");
    }

    #[test]
    fn chat_status_banner_hides_for_completed_same_session_reload() {
        let running = HashSet::new();
        assert_eq!(
            resolve_chat_status_banner(true, Some("s1"), "s1", false, &running, "思考中…"),
            None
        );
    }

    #[test]
    fn chat_status_banner_only_shows_the_first_line_of_a_script() {
        for newline in ["\n", "\r\n", "\r", "\u{2028}", "\u{2029}"] {
            let label = format!("正在执行命令: python - <<'PY'{newline}print(42){newline}PY");
            let banner = resolve_chat_status_banner(
                false, None, "s-run", true, &HashSet::new(), &label,
            )
            .unwrap();
            assert_eq!(banner.status_text, "正在执行命令: python - <<'PY'");
        }
    }

    #[test]
    fn chat_status_banner_distinguishes_idle_and_running_session_loads() {
        let mut running = HashSet::new();
        running.insert("s-run".to_string());

        assert_eq!(
            resolve_chat_status_banner(true, Some("s-idle"), "s-old", true, &running, "执行中…"),
            Some(ChatStatusBanner {
                status_text: "正在加载会话…".to_string(),
                show_running_controls: false,
            })
        );

        assert_eq!(
            resolve_chat_status_banner(true, Some("s-run"), "s-old", false, &running, "思考中…"),
            Some(ChatStatusBanner {
                status_text: "正在恢复运行中的任务…".to_string(),
                show_running_controls: false,
            })
        );

        assert_eq!(
            resolve_chat_status_banner(false, None, "s-run", true, &running, "执行命令…"),
            Some(ChatStatusBanner {
                status_text: "执行命令…".to_string(),
                show_running_controls: true,
            })
        );
    }

    #[test]
    fn redundant_session_load_is_skipped_only_for_same_inflight_target() {
        assert!(should_skip_redundant_session_load(true, Some("s1"), "s1"));
        assert!(!should_skip_redundant_session_load(true, Some("s1"), "s2"));
        assert!(!should_skip_redundant_session_load(false, Some("s1"), "s1"));
        assert!(!should_skip_redundant_session_load(true, None, "s1"));
    }

    #[test]
    fn only_partial_stream_events_are_coalesced() {
        let partial = RunStreamMessage::Event(Box::new(EventView {
            partial: true,
            ..Default::default()
        }));
        let canonical = RunStreamMessage::Event(Box::new(EventView {
            partial: false,
            ..Default::default()
        }));
        let session = RunStreamMessage::Session(SessionSSEEvent {
            session_id: "s1".into(),
            title: String::new(),
            model: String::new(),
            is_new: false,
        });
        let done = RunStreamMessage::Done;
        let err = RunStreamMessage::Error(ErrorView {
            previous_model: String::new(),
            previous_thinking_level: String::new(),
            code: "err".into(),
            message: "boom".into(),
            retryable: false,
        });
        let continuation = RunStreamMessage::Continuation(Box::new(RunEventsResponse {
            event_id: String::new(),
            events: Vec::new(),
            next_cursor: 1,
            running: true,
            has_more: false,
            reset_required: false,
            run_id: String::new(),
            boot_id: String::new(),
            revision: 0,
            pending_question: None,
            early_tool_results: Vec::new(),
            pending_steers: Vec::new(),
            error: None,
        }));
        assert!(is_coalesceable_stream_msg(&partial));
        assert!(is_coalesceable_stream_msg(&continuation));
        assert!(!is_coalesceable_stream_msg(&canonical));
        assert!(!is_coalesceable_stream_msg(&session));
        assert!(!is_coalesceable_stream_msg(&done));
        assert!(!is_coalesceable_stream_msg(&err));
    }

    #[test]
    fn visibility_gate_pauses_polling_while_hidden_and_wakes_on_restore() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let visible = Arc::new(AtomicBool::new(false));
            let wake = Arc::new(tokio::sync::Notify::new());
            let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));

            let v = visible.clone();
            let w = wake.clone();
            let p = polls.clone();
            let handle = tokio::spawn(async move {
                loop {
                    if !v.load(Ordering::Relaxed) {
                        let notified = w.notified();
                        if !v.load(Ordering::Relaxed) {
                            notified.await;
                        }
                        continue;
                    }
                    p.fetch_add(1, Ordering::Relaxed);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            });

            tokio::time::sleep(Duration::from_millis(80)).await;
            assert_eq!(polls.load(Ordering::Relaxed), 0);

            visible.store(true, Ordering::Relaxed);
            wake.notify_waiters();
            tokio::time::sleep(Duration::from_millis(70)).await;
            let after_visible = polls.load(Ordering::Relaxed);
            assert!(after_visible >= 1, "expected polling to resume on visible");

            visible.store(false, Ordering::Relaxed);
            tokio::time::sleep(Duration::from_millis(35)).await;
            let frozen = polls.load(Ordering::Relaxed);
            tokio::time::sleep(Duration::from_millis(80)).await;
            assert_eq!(polls.load(Ordering::Relaxed), frozen);

            handle.abort();
        });
    }

    #[test]
    fn session_chatgpt_account_badge_requires_session_openai_provider_and_chatgpt_oauth() {
        let mut settings = PublicSettings::default();
        settings.openai.auth_mode = "chatgpt_oauth".to_string();
        settings.open_ai_oauth = Some(OpenAiOAuthStatus {
            connected: true,
            plan_usage_granted: true,
            active_account_id: "acct-2".to_string(),
            email: "fallback@example.com".to_string(),
            name: "Fallback".to_string(),
            plan_type: "plus".to_string(),
            accounts: vec![
                OpenAiOAuthAccount {
                    id: "acct-1".to_string(),
                    active: false,
                    plan_usage_granted: true,
                    email: "first@example.com".to_string(),
                    name: "First User".to_string(),
                    plan_type: "plus".to_string(),
                    ..Default::default()
                },
                OpenAiOAuthAccount {
                    id: "acct-2".to_string(),
                    active: true,
                    plan_usage_granted: true,
                    email: "alice@example.com".to_string(),
                    name: "Alice".to_string(),
                    plan_type: "pro".to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        });

        let badge = resolve_session_chatgpt_account_badge(true, "openai", &settings)
            .expect("OpenAI session with ChatGPT OAuth should show badge");
        assert_eq!(badge.name, "Alice");
        assert_eq!(badge.email, "alice@example.com");
        assert_eq!(badge.compact_label(), "alice");
        assert_eq!(badge.identity_label(), "Alice · alice@example.com");
        assert!(badge.tooltip_text().contains("Alice · alice@example.com"));
        assert!(badge.tooltip_text().contains("Pro"));
        assert_eq!(
            CHATGPT_USAGE_OVERVIEW_URL,
            "https://chatgpt.com/settings/usage?tab=overview"
        );

        // OpenAI model IDs (e.g. gpt-*) are also recognized as OpenAI provider.
        assert!(resolve_session_chatgpt_account_badge(true, "gpt-6.2-sol", &settings).is_some());

        // Hidden outside a session or on non-OpenAI providers.
        assert!(resolve_session_chatgpt_account_badge(false, "openai", &settings).is_none());
        assert!(resolve_session_chatgpt_account_badge(true, "deepseek", &settings).is_none());
        assert!(resolve_session_chatgpt_account_badge(true, "gemini", &settings).is_none());
        assert!(resolve_session_chatgpt_account_badge(true, "grok", &settings).is_none());
        assert!(resolve_session_chatgpt_account_badge(true, "", &settings).is_none());

        // Hidden when OpenAI uses API Key mode (or unset auth mode).
        settings.openai.auth_mode = "api_key".to_string();
        assert!(resolve_session_chatgpt_account_badge(true, "openai", &settings).is_none());
        settings.openai.auth_mode.clear();
        assert!(resolve_session_chatgpt_account_badge(true, "openai", &settings).is_none());

        // Hidden when OAuth has no connected/stored account.
        settings.openai.auth_mode = "chatgpt_oauth".to_string();
        settings.open_ai_oauth = Some(OpenAiOAuthStatus::default());
        assert!(resolve_session_chatgpt_account_badge(true, "openai", &settings).is_none());
    }

    #[test]
    fn chatgpt_account_badge_accepts_single_account_and_legacy_status() {
        let mut oauth = OpenAiOAuthStatus {
            connected: true,
            accounts: vec![OpenAiOAuthAccount {
                active: true,
                name: "Alice".into(),
                email: "work@example.com".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        for model in ["openai", "gpt-6.2-sol"] {
            let badge = resolve_chatgpt_account_badge(model, &oauth).unwrap();
            assert_eq!(badge.compact_label(), "work");
            assert_eq!(badge.identity_label(), "Alice · work@example.com");
        }
        assert!(resolve_chatgpt_account_badge("gemini", &oauth).is_none());

        oauth.accounts.clear();
        oauth.email = "超过十八个字符的账号前缀不能撑开整个标题栏@example.com".into();
        let badge = resolve_chatgpt_account_badge("openai", &oauth).unwrap();
        assert_eq!(badge.compact_label(), "超过十八个字符的账号前缀不能撑开整…");
        assert_eq!(badge.identity_label(), oauth.email);
        oauth.connected = false;
        assert!(resolve_chatgpt_account_badge("openai", &oauth).is_none());
    }

    #[test]
    fn chatgpt_account_badge_handles_partial_and_duplicate_fields() {
        let same = SessionChatGptAccountBadge {
            name: "alice@example.com".to_string(),
            email: "Alice@Example.com".to_string(),
            plan_label: String::new(),
            needs_reauth: false,
        };
        assert_eq!(same.identity_label(), "Alice@Example.com");
        assert_eq!(same.compact_label(), "Alice");

        let email_only = SessionChatGptAccountBadge {
            name: String::new(),
            email: "alice@example.com".to_string(),
            plan_label: String::new(),
            needs_reauth: false,
        };
        assert_eq!(email_only.identity_label(), "alice@example.com");
        assert_eq!(email_only.compact_label(), "alice");

        let name_only = SessionChatGptAccountBadge {
            name: "Alice".to_string(),
            email: String::new(),
            plan_label: String::new(),
            needs_reauth: false,
        };
        assert_eq!(name_only.identity_label(), "Alice");
        assert_eq!(name_only.compact_label(), "Alice");

        let empty = SessionChatGptAccountBadge {
            name: String::new(),
            email: String::new(),
            plan_label: String::new(),
            needs_reauth: true,
        };
        assert_eq!(empty.identity_label(), "ChatGPT 账号");
        assert_eq!(empty.compact_label(), "ChatGPT");
        assert!(empty.tooltip_text().contains("授权已失效"));
    }

    fn test_pending_question(session_id: &str, request_id: &str) -> PendingQuestion {
        PendingQuestion {
            request_id: request_id.to_string(),
            session_id: session_id.to_string(),
            user_id: String::new(),
            invocation_id: String::new(),
            call_id: String::new(),
            questions: Vec::new(),
            created_at: String::new(),
        }
    }

    #[test]
    fn reply_banner_survives_failed_and_superseded_navigation() {
        let reply = ("waiting".into(), BannerAction::Reply("b".into()));
        let other = ("archived".into(), BannerAction::Unarchive("a".into()));
        let mut banners = vec![reply.clone(), other.clone()];

        // During navigation the next actionable banner stays accessible.
        assert_eq!(visible_action_banner(&banners, Some("b")), Some(&other));
        banners.retain(|(_, action)| action != &other.1);
        assert_eq!(visible_action_banner(&banners, Some("b")), None);
        // Failure (no load) or navigating to C must bring B back.
        assert_eq!(visible_action_banner(&banners, None), Some(&reply));
        assert_eq!(visible_action_banner(&banners, Some("c")), Some(&reply));
        assert!(!clear_reply_banner(&mut banners, "c"));
        assert_eq!(visible_action_banner(&banners, None), Some(&reply));
        assert!(clear_reply_banner(&mut banners, "b"));
        assert!(banners.is_empty());
    }

    #[test]
    fn resolve_pending_question_clears_reply_banner_even_after_optimistic_removal() {
        let mut pending = HashMap::new();
        let mut drafts: HashMap<String, ()> = HashMap::new();
        let mut banners = vec![
            (
                "任务「账单排查」正在等待你的回复".to_string(),
                BannerAction::Reply("s1".to_string()),
            ),
            (
                "任务「其他任务」正在等待你的回复".to_string(),
                BannerAction::Reply("s2".to_string()),
            ),
            ("已归档".to_string(), BannerAction::Unarchive("s1".to_string())),
        ];

        // Even if `pending_questions` no longer has "s1" (already removed optimistically
        // or by polling), `user_question_resolved` must still clear the stale Reply banner.
        let (changed, cleared) =
            resolve_pending_question_state(&mut pending, &mut drafts, &mut banners, "s1", "q1");
        assert!(changed);
        assert!(cleared);
        assert_eq!(
            banners,
            vec![
                (
                    "任务「其他任务」正在等待你的回复".to_string(),
                    BannerAction::Reply("s2".to_string()),
                ),
                ("已归档".to_string(), BannerAction::Unarchive("s1".to_string())),
            ]
        );
    }

    #[test]
    fn resolve_pending_question_keeps_newer_question_and_banner() {
        let mut pending = HashMap::from([(
            "s1".to_string(),
            test_pending_question("s1", "q2"),
        )]);
        let mut drafts = HashMap::from([("q1".to_string(), ()), ("q2".to_string(), ())]);
        let mut banners = vec![(
            "任务「账单排查」正在等待你的回复".to_string(),
            BannerAction::Reply("s1".to_string()),
        )];

        // Late resolution for an older request must not remove the newer question or its banner.
        let (changed, cleared) =
            resolve_pending_question_state(&mut pending, &mut drafts, &mut banners, "s1", "q1");
        assert!(changed); // removed stale q1 draft
        assert!(!cleared);
        assert_eq!(pending["s1"].request_id, "q2");
        assert!(drafts.contains_key("q2"));
        assert!(!drafts.contains_key("q1"));
        assert_eq!(banners.len(), 1);

        // Resolving the active request clears question, draft, and Reply banner together.
        let (changed, cleared) =
            resolve_pending_question_state(&mut pending, &mut drafts, &mut banners, "s1", "q2");
        assert!(changed);
        assert!(cleared);
        assert!(pending.is_empty());
        assert!(drafts.is_empty());
        assert!(banners.is_empty());
    }

    #[test]
    fn prune_stale_reply_banners_removes_only_resolved_reply_banners() {
        let pending = HashMap::from([(
            "s2".to_string(),
            test_pending_question("s2", "q2"),
        )]);
        let mut banners = vec![
            ("stale".to_string(), BannerAction::Reply("s1".to_string())),
            ("active".to_string(), BannerAction::Reply("s2".to_string())),
            ("feishu".to_string(), BannerAction::ApproveFeishu("code".to_string())),
            ("unarchive".to_string(), BannerAction::Unarchive("s1".to_string())),
        ];

        assert!(prune_stale_reply_banners(&mut banners, &pending));
        assert_eq!(
            banners,
            vec![
                ("active".to_string(), BannerAction::Reply("s2".to_string())),
                ("feishu".to_string(), BannerAction::ApproveFeishu("code".to_string())),
                ("unarchive".to_string(), BannerAction::Unarchive("s1".to_string())),
            ]
        );
        assert!(!prune_stale_reply_banners(&mut banners, &pending));
    }

    #[test]
    fn rollback_draft_restores_text_images_files_and_plan_mode() {
        let vm = SessionViewModel::from_replay(
            "s1".into(),
            "test".into(),
            "gemini".into(),
            "desktop".into(),
            false,
            &[EventView {
                id: "ev-user-1".into(),
                author: "user".into(),
                mode: Some("plan".into()),
                parts: vec![
                    EventPart {
                        part_type: "text".into(),
                        text: "帮我分析这两个附件".into(),
                        ..Default::default()
                    },
                    EventPart {
                        part_type: "image".into(),
                        name: "chart.png".into(),
                        mime_type: "image/png".into(),
                        url: "/api/chat/media/abc123".into(),
                        ..Default::default()
                    },
                    EventPart {
                        part_type: "file".into(),
                        name: "report.pdf".into(),
                        mime_type: "application/pdf".into(),
                        url: "/api/chat/media/def456".into(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
        );
        let turn = vm
            .turns
            .iter()
            .find(|t| t.is_user() && t.event_id == "ev-user-1")
            .expect("user turn present");

        let draft = rollback_draft_from_turn(turn);
        assert_eq!(draft.text, "帮我分析这两个附件");
        assert!(draft.plan_mode);
        assert_eq!(draft.attachments.len(), 2);

        assert!(draft.attachments[0].is_image);
        assert_eq!(draft.attachments[0].media.name, "chart.png");
        assert_eq!(draft.attachments[0].media.mime_type, "image/png");
        assert_eq!(draft.attachments[0].media.url, "/api/chat/media/abc123");
        assert_eq!(draft.attachments[0].media.uri, "/api/chat/media/abc123");

        assert!(!draft.attachments[1].is_image);
        assert_eq!(draft.attachments[1].media.name, "report.pdf");
        assert_eq!(draft.attachments[1].media.mime_type, "application/pdf");
        assert_eq!(draft.attachments[1].media.url, "/api/chat/media/def456");
        assert_eq!(draft.attachments[1].media.uri, "/api/chat/media/def456");
    }

    #[test]
    fn rollback_draft_handles_attachment_only_and_fallbacks_and_skips_empty_url() {
        let vm = SessionViewModel::from_replay(
            "s2".into(),
            "test".into(),
            "gemini".into(),
            "desktop".into(),
            false,
            &[
                EventView {
                    id: "ev-user-att".into(),
                    author: "user".into(),
                    parts: vec![
                        EventPart {
                            part_type: "image".into(),
                            name: "".into(),
                            mime_type: "".into(),
                            url: "   ".into(),
                            ..Default::default()
                        },
                        EventPart {
                            part_type: "image".into(),
                            name: "".into(),
                            mime_type: "".into(),
                            url: " /api/chat/media/img1 ".into(),
                            ..Default::default()
                        },
                        EventPart {
                            part_type: "file".into(),
                            name: "".into(),
                            mime_type: "".into(),
                            url: "/api/chat/media/doc1".into(),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                EventView {
                    id: "ev-user-cmd".into(),
                    author: "user".into(),
                    parts: vec![EventPart {
                        part_type: "text".into(),
                        text: "/plan 重构路由".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ],
        );

        let att_draft = rollback_draft_from_turn(&vm.turns[0]);
        assert_eq!(att_draft.text, "");
        assert!(!att_draft.plan_mode);
        assert_eq!(att_draft.attachments.len(), 2);
        assert!(att_draft.attachments[0].is_image);
        assert_eq!(att_draft.attachments[0].media.name, "图片");
        assert_eq!(att_draft.attachments[0].media.mime_type, "image/png");
        assert_eq!(att_draft.attachments[0].media.url, "/api/chat/media/img1");
        assert!(!att_draft.attachments[1].is_image);
        assert_eq!(att_draft.attachments[1].media.name, "附件");
        assert_eq!(
            att_draft.attachments[1].media.mime_type,
            "application/octet-stream"
        );
        assert_eq!(att_draft.attachments[1].media.url, "/api/chat/media/doc1");

        let cmd_draft = rollback_draft_from_turn(&vm.turns[1]);
        assert_eq!(cmd_draft.text, "/plan 重构路由");
        assert!(cmd_draft.plan_mode);
        assert!(cmd_draft.attachments.is_empty());
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AgentStepEntry {
    action: String,
    screenshot_path: Option<PathBuf>,
}

fn is_screenshot_step(action: &str) -> bool {
    let trimmed = action.trim();
    trimmed.eq_ignore_ascii_case("screenshot") || trimmed.eq_ignore_ascii_case("capture")
}

type AgentProgressKey = (String, String, String);
type AgentSteps = HashMap<AgentProgressKey, BTreeMap<u64, AgentStepEntry>>;
type AgentStatus = HashMap<AgentProgressKey, String>;

fn apply_agent_progress(
    steps: &mut AgentSteps,
    statuses: &mut AgentStatus,
    key: AgentProgressKey,
    step: u64,
    action: &str,
    screenshot_path: Option<PathBuf>,
) {
    if step == 0 {
        if !steps.contains_key(&key) {
            let action = action.trim();
            if !action.is_empty() {
                statuses.insert(key, action.to_owned());
            }
        }
        return;
    }

    statuses.remove(&key);
    record_agent_progress_step(steps.entry(key).or_default(), step, action, screenshot_path);
}

fn latest_agent_steps(
    steps: &AgentSteps,
    statuses: &AgentStatus,
    session_id: &str,
) -> HashMap<(String, String), String> {
    let mut latest: HashMap<_, _> = statuses
        .iter()
        .filter(|((sid, _, _), _)| sid == session_id)
        .map(|((_, inv, call), status)| ((inv.clone(), call.clone()), status.clone()))
        .collect();
    for ((sid, inv, call), entries) in steps {
        if sid == session_id
            && let Some((n, entry)) = entries.last_key_value()
        {
            latest.insert(
                (inv.clone(), call.clone()),
                format!("第 {n} 步 · {}", entry.action),
            );
        }
    }
    latest
}

fn record_agent_progress_step(
    steps: &mut BTreeMap<u64, AgentStepEntry>,
    step: u64,
    action: &str,
    screenshot_path: Option<PathBuf>,
) {
    let action = action.trim();
    if let Some(existing) = steps.get_mut(&step) {
        // crop_screenshot reuses the current step number; never overwrite a
        // snapshot/screenshot step's label or image with a follow-up crop event.
        if action.eq_ignore_ascii_case("crop_screenshot")
            && !existing.action.is_empty()
            && !existing.action.eq_ignore_ascii_case("crop_screenshot")
        {
            return;
        }
        if !action.is_empty() {
            existing.action = action.to_owned();
        }
        if let Some(path) = screenshot_path {
            existing.screenshot_path = Some(path);
        }
    } else {
        steps.insert(
            step,
            AgentStepEntry {
                action: action.to_owned(),
                screenshot_path,
            },
        );
    }
}

fn resolve_subagent_steps(
    live: Option<&BTreeMap<u64, AgentStepEntry>>,
    result: Option<&serde_json::Value>,
) -> BTreeMap<u64, AgentStepEntry> {
    let mut merged: BTreeMap<u64, AgentStepEntry> = BTreeMap::new();

    if let Some(res) = result {
        if let Some(records) = res.get("step_records").and_then(|v| v.as_array()) {
            for rec in records {
                let Some(step) = rec.get("step").and_then(|v| v.as_u64()).filter(|n| *n > 0) else {
                    continue;
                };
                let action = rec
                    .get("action")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                if action.is_empty() {
                    continue;
                }
                let screenshot_path = rec
                    .get("screenshot_path")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from);
                merged.insert(
                    step,
                    AgentStepEntry {
                        action: action.to_owned(),
                        screenshot_path,
                    },
                );
            }
        }

        if let Some(details) = res.get("screenshot_details").and_then(|v| v.as_array()) {
            for item in details {
                let kind = item
                    .get("kind")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                if kind.eq_ignore_ascii_case("crop") {
                    continue;
                }
                let Some(step) = item.get("step").and_then(|v| v.as_u64()).filter(|n| *n > 0)
                else {
                    continue;
                };
                let Some(path) = item
                    .get("path")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                else {
                    continue;
                };
                merged
                    .entry(step)
                    .and_modify(|entry| {
                        if entry.screenshot_path.is_none() {
                            entry.screenshot_path = Some(path.clone());
                        }
                    })
                    .or_insert_with(|| AgentStepEntry {
                        action: "screenshot".to_owned(),
                        screenshot_path: Some(path),
                    });
            }
        }
    }

    if let Some(live_steps) = live {
        for (step, entry) in live_steps {
            merged
                .entry(*step)
                .and_modify(|existing| {
                    if existing.action.is_empty() && !entry.action.is_empty() {
                        existing.action = entry.action.clone();
                    }
                    if existing.screenshot_path.is_none() {
                        existing.screenshot_path = entry.screenshot_path.clone();
                    }
                })
                .or_insert_with(|| entry.clone());
        }
    }

    merged
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RightSidebarState {
    on_chat_page: bool,
    compact_viewport: bool,
    sidebar_visible: bool,
    inspector_visible: bool,
    has_selected_agent: bool,
    diff_fullscreen: bool,
    has_selected_diff: bool,
}

impl RightSidebarState {
    #[allow(dead_code)]
    fn toggle(&mut self) -> bool {
        if self.inspector_visible {
            self.inspector_visible = false;
            true
        } else if self.on_chat_page {
            self.inspector_visible = true;
            if self.compact_viewport {
                self.sidebar_visible = false;
            }
            true
        } else {
            false
        }
    }

    fn close(&mut self) -> bool {
        if !self.inspector_visible
            && !self.has_selected_agent
            && !self.diff_fullscreen
            && !self.has_selected_diff
        {
            return false;
        }
        self.inspector_visible = false;
        self.has_selected_agent = false;
        self.diff_fullscreen = false;
        self.has_selected_diff = false;
        true
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ChatStatusBanner {
    status_text: String,
    show_running_controls: bool,
}

fn should_skip_redundant_session_load(
    session_loading: bool,
    loading_session_id: Option<&str>,
    target_session_id: &str,
) -> bool {
    session_loading && loading_session_id == Some(target_session_id)
}

fn status_first_line(text: &str) -> &str {
    text.split(['\r', '\n', '\u{2028}', '\u{2029}'])
        .next()
        .unwrap_or_default()
        .trim_end()
}

fn resolve_chat_status_banner(
    session_loading: bool,
    loading_session_id: Option<&str>,
    current_session_id: &str,
    current_running: bool,
    running_sessions: &HashSet<String>,
    active_status_label: &str,
) -> Option<ChatStatusBanner> {
    if session_loading {
        let same_session_reload =
            !current_session_id.is_empty() && loading_session_id == Some(current_session_id);
        let target_running = loading_session_id.is_some_and(|sid| running_sessions.contains(sid));
        if same_session_reload && !current_running && !target_running {
            return None;
        }
        let status_text = if target_running || (same_session_reload && current_running) {
            "正在恢复运行中的任务…".to_string()
        } else {
            "正在加载会话…".to_string()
        };
        return Some(ChatStatusBanner {
            status_text,
            show_running_controls: false,
        });
    }
    if current_running {
        return Some(ChatStatusBanner {
            status_text: status_first_line(active_status_label).to_string(),
            show_running_controls: true,
        });
    }
    None
}

fn visible_action_banner<'a>(
    banners: &'a [(String, BannerAction)],
    loading_chat: Option<&str>,
) -> Option<&'a (String, BannerAction)> {
    banners.iter().find(|(_, action)| {
        !matches!(action, BannerAction::Reply(sid) if Some(sid.as_str()) == loading_chat)
    })
}

fn clear_reply_banner(action_banners: &mut Vec<(String, BannerAction)>, session_id: &str) -> bool {
    let before = action_banners.len();
    action_banners
        .retain(|(_, action)| !matches!(action, BannerAction::Reply(session) if session == session_id));
    action_banners.len() != before
}

fn prune_stale_reply_banners(
    action_banners: &mut Vec<(String, BannerAction)>,
    pending_questions: &HashMap<String, PendingQuestion>,
) -> bool {
    let before = action_banners.len();
    action_banners.retain(|(_, action)| match action {
        BannerAction::Reply(session_id) => pending_questions.contains_key(session_id),
        _ => true,
    });
    action_banners.len() != before
}

fn resolve_pending_question_state<D>(
    pending_questions: &mut HashMap<String, PendingQuestion>,
    question_drafts: &mut HashMap<String, D>,
    action_banners: &mut Vec<(String, BannerAction)>,
    sid: &str,
    req_id: &str,
) -> (bool, bool) {
    if !sid.is_empty() {
        let matches_active = pending_questions
            .get(sid)
            .map(|q| req_id.is_empty() || q.request_id == req_id);
        if matches_active == Some(false) {
            let removed_draft = !req_id.is_empty() && question_drafts.remove(req_id).is_some();
            return (removed_draft, false);
        }
        let mut changed = clear_reply_banner(action_banners, sid);
        if let Some(old) = pending_questions.remove(sid) {
            question_drafts.remove(&old.request_id);
            changed = true;
        }
        if !req_id.is_empty() && question_drafts.remove(req_id).is_some() {
            changed = true;
        }
        (changed, true)
    } else if !req_id.is_empty() {
        let matched_sid = pending_questions
            .iter()
            .find(|(_, q)| q.request_id == req_id)
            .map(|(s, _)| s.clone());
        let mut changed = question_drafts.remove(req_id).is_some();
        if let Some(matched_sid) = matched_sid {
            pending_questions.remove(&matched_sid);
            clear_reply_banner(action_banners, &matched_sid);
            changed = true;
        }
        (changed, false)
    } else {
        (false, false)
    }
}
