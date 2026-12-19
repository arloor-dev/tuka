//! Windows Toasts for the lifetime of the desktop process. gpui-component owns
//! GPUI's single response handler, so subscribe directly to each native toast.
use super::{DesktopNotification, NotificationKind};
use crate::ui::preferences::NotificationPreferences as Preferences;
use ::windows::{
    Data::Xml::Dom::XmlDocument,
    Foundation::{DateTime, IReference, PropertyValue, TypedEventHandler},
    UI::Notifications::{
        NotificationSetting, ToastDismissalReason, ToastDismissedEventArgs, ToastFailedEventArgs,
        ToastNotification, ToastNotificationManager, ToastNotifier,
    },
    Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
    core::{IInspectable, Interface, Result, h},
};
use async_channel::{Receiver, Sender};
use gpui::{App, Global};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

const APP_ID: &str = "Arloor.Tuka";
const MAX_ACTIVE: usize = 128;
const TTL: Duration = Duration::from_secs(24 * 3600);

pub fn app_id() -> &'static str {
    if cfg!(test) {
        "Arloor.Tuka.Test"
    } else if cfg!(debug_assertions) {
        "Arloor.Tuka.Dev"
    } else {
        APP_ID
    }
}

fn short_key(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))[..16].to_owned()
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Status {
    #[default]
    Unknown,
    Enabled,
    Disabled,
    Policy,
    Failed,
    Submitted,
}
impl Global for Status {}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "尚未确认系统通知状态",
            Self::Enabled => "系统允许通知，横幅和声音受勿扰模式等系统设置影响",
            Self::Disabled => "系统通知已关闭，请检查 Windows 通知设置",
            Self::Policy => "系统策略不允许发送通知",
            Self::Failed => "无法查询或发送通知，请检查系统设置后重试",
            Self::Submitted => "测试通知已提交至系统；未看到横幅时请检查通知设置或勿扰模式",
        }
    }
}

// No network handles or routing data cross the native boundary. The sequence
// number, not the short Windows tag, identifies the target of a callback.
#[derive(Clone)]
struct Content {
    tag: String,
    group: String,
    title: String,
    body: String,
    sound: bool,
    test: bool,
    expires: Instant,
}

struct Entry {
    source: String,
    route: String,
    kind: Option<NotificationKind>,
    content: Arc<Content>,
}

#[derive(Default)]
struct Pending {
    serial: u64,
    entries: BTreeMap<u64, Entry>,
}

impl Pending {
    fn replace(&mut self, entry: Entry) {
        self.entries.retain(|_, old| {
            old.route != entry.route || old.kind.is_none() != entry.kind.is_none()
        });
        self.serial += 1;
        self.entries.insert(self.serial, entry);
        if self.entries.len() > MAX_ACTIVE {
            let id = *self
                .entries
                .iter()
                .find(|(_, e)| matches!(e.kind, Some(NotificationKind::RunFinished { .. })))
                .or_else(|| self.entries.first_key_value())
                .unwrap()
                .0;
            self.entries.remove(&id);
            tracing::warn!(limit = MAX_ACTIVE, "notification limit reached");
        }
    }

    fn remove(&mut self, id: u64) -> Option<Entry> {
        self.entries
            .remove(&id)
            .filter(|e| e.content.expires > Instant::now())
    }
}

struct Snapshot {
    items: BTreeMap<u64, Arc<Content>>,
    refresh: u64,
}

enum Event {
    Click(u64),
    Remove(u64),
    Failed(u64),
    Submitted(u64),
    Status(Status),
}

/// One bounded, coalescing mailbox for all instances. A newer snapshot includes
/// all outstanding removals, even if the native worker is blocked in COM.
pub struct Bridge {
    pending: Pending,
    group: String,
    refresh: u64,
    worker: Option<Sender<Snapshot>>,
    feedback: Sender<Event>,
    done: Option<Receiver<()>>,
    rt: tokio::runtime::Handle,
}
impl Global for Bridge {}

pub fn install(cx: &mut App, rt: tokio::runtime::Handle, open: fn(String, &mut App)) {
    let (feedback, events) = async_channel::unbounded();
    cx.set_global(Status::Unknown);
    cx.set_global(Bridge {
        pending: Pending::default(),
        group: short_key(&crate::instance::resolve_data_dir().to_string_lossy()),
        refresh: 0,
        worker: None,
        feedback,
        done: None,
        rt,
    });
    cx.spawn(async move |cx| {
        while let Ok(event) = events.recv().await {
            cx.update(|cx| {
                let status = match event {
                    Event::Status(value) => value,
                    Event::Submitted(id) => {
                        if !cx.global::<Bridge>().pending.entries.contains_key(&id) {
                            return;
                        }
                        Status::Submitted
                    }
                    Event::Click(id) | Event::Failed(id) | Event::Remove(id) => {
                        let bridge = cx.global_mut::<Bridge>();
                        let Some(entry) = bridge.pending.remove(id) else {
                            return;
                        };
                        bridge.publish();
                        match event {
                            Event::Click(_) if entry.kind.is_some() => {
                                return open(entry.route, cx);
                            }
                            Event::Failed(_) => Status::Failed,
                            _ => return,
                        }
                    }
                };
                if *cx.global::<Status>() != status {
                    cx.set_global(status);
                }
            });
        }
    })
    .detach();
    cx.on_app_quit(|cx| {
        let bridge = cx.global_mut::<Bridge>();
        bridge.worker.take();
        bridge.pending.entries.clear();
        let done = bridge.done.take();
        let timeout = cx.background_executor().timer(Duration::from_millis(500));
        async move {
            if let Some(done) = done {
                let _ = futures_util::future::select(Box::pin(done.recv()), timeout).await;
            }
        }
    })
    .detach();
}

pub fn refresh(cx: &mut App) {
    if cx.has_global::<Bridge>() {
        let bridge = cx.global_mut::<Bridge>();
        bridge.refresh += 1;
        bridge.publish();
    }
}

pub fn test_notification(sound: bool, cx: &mut App) {
    if cx.has_global::<Bridge>() {
        let bridge = cx.global_mut::<Bridge>();
        bridge.show(
            "",
            String::new(),
            None,
            "Tuka 测试通知".into(),
            "这是 Windows 系统通知。".into(),
            sound,
        );
    }
}

fn allowed(kind: NotificationKind, prefs: Preferences, reading: bool) -> bool {
    match kind {
        NotificationKind::Question => prefs.question,
        NotificationKind::RunFinished { failed } => {
            prefs.run_finished && (failed || !reading || !prefs.suppress_visible_completion)
        }
    }
}

#[derive(Default)]
pub struct Policy {
    completion_since: Option<Instant>,
    question_since: Option<Instant>,
}

impl Policy {
    pub fn changed(&mut self, before: Preferences, after: Preferences) {
        let now = Some(Instant::now());
        // Never replay disabled events or reveal previously private content.
        // Changing sound or foreground suppression does not discard other work.
        if before.run_finished != after.run_finished || before.preview != after.preview {
            self.completion_since = now;
        }
        if before.question != after.question || before.preview != after.preview {
            self.question_since = now;
        }
    }

    pub fn stale(&self, kind: NotificationKind, received: Instant) -> bool {
        match kind {
            NotificationKind::Question => self.question_since,
            NotificationKind::RunFinished { .. } => self.completion_since,
        }
        .is_some_and(|since| received < since)
    }
}

fn presentation(n: DesktopNotification, label: Option<String>, preview: bool) -> (String, String) {
    if !preview {
        let title = match n.kind {
            NotificationKind::RunFinished { failed: true } => "对话失败",
            NotificationKind::RunFinished { failed: false } => "对话已完成",
            NotificationKind::Question => "需要你的回复",
        };
        return (title.into(), "点击打开 Tuka".into());
    }
    let mut title = n.title;
    if let Some(label) = label {
        title.push_str(" · ");
        title.push_str(&super::truncate_text(&super::normalize_text(&label), 48));
    }
    (title, n.body)
}

impl Bridge {
    pub fn deliver(
        &mut self,
        api: &super::ApiClient,
        command: super::NotificationCommand,
        prefs: Preferences,
        reading: bool,
    ) {
        let tag = |session: &str| super::NotificationTarget::tag(api, session);
        match command {
            super::NotificationCommand::ConnectionChanged => {}
            super::NotificationCommand::ClearSource => self.clear_source(api.remote_id()),
            super::NotificationCommand::Dismiss(session) => self.dismiss(&tag(&session)),
            super::NotificationCommand::Show(n) => {
                let route = tag(&n.session_id);
                let kind = n.kind;
                if !allowed(kind, prefs, reading) {
                    // A filtered completion still supersedes an outstanding question.
                    self.dismiss(&route);
                    return;
                }
                let (title, body) =
                    presentation(n, api.remote.as_ref().map(|_| api.label()), prefs.preview);
                self.show(api.remote_id(), route, Some(kind), title, body, prefs.sound);
            }
        }
    }

    pub fn clear_source(&mut self, source: &str) {
        self.retain(|e| e.source != source);
    }

    pub fn apply_preferences(&mut self, before: Preferences, after: Preferences) {
        let count = self.pending.entries.len();
        self.pending.entries.retain(|_, e| {
            e.kind.is_none_or(|kind| {
                allowed(kind, after, false) && (!before.preview || after.preview)
            })
        });
        if before.sound != after.sound {
            for entry in self.pending.entries.values_mut() {
                Arc::make_mut(&mut entry.content).sound = after.sound;
            }
        }
        if count != 0 && (count != self.pending.entries.len() || before.sound != after.sound) {
            self.publish();
        }
    }

    fn dismiss(&mut self, tag: &str) {
        self.retain(|e| e.kind.is_none() || e.route != tag);
    }

    fn retain(&mut self, keep: impl Fn(&Entry) -> bool) {
        let count = self.pending.entries.len();
        self.pending.entries.retain(|_, e| keep(e));
        if count != self.pending.entries.len() {
            self.publish();
        }
    }

    fn show(
        &mut self,
        source: &str,
        route: String,
        kind: Option<NotificationKind>,
        title: String,
        body: String,
        sound: bool,
    ) {
        let content = Arc::new(Content {
            tag: if kind.is_none() {
                "test".into()
            } else {
                short_key(&route)
            },
            group: self.group.clone(),
            title,
            body,
            sound,
            test: kind.is_none(),
            expires: Instant::now() + TTL,
        });
        self.pending.replace(Entry {
            source: source.into(),
            route,
            kind,
            content,
        });
        self.publish();
    }

    fn publish(&mut self) {
        if self.worker.as_ref().is_none_or(Sender::is_closed) {
            let (tx, rx) = async_channel::bounded(1);
            let (done_tx, done_rx) = async_channel::bounded(1);
            let events = self.feedback.clone();
            let rt = self.rt.clone();
            if std::thread::Builder::new()
                .name("tuka-toast".into())
                .spawn(move || {
                    run_worker(rx, &events, rt);
                    let _ = done_tx.try_send(());
                })
                .is_err()
            {
                let _ = self.feedback.try_send(Event::Status(Status::Failed));
                self.pending.entries.clear();
                return;
            }
            self.worker = Some(tx);
            self.done = Some(done_rx);
        }
        let items = self
            .pending
            .entries
            .iter()
            .map(|(id, e)| (*id, e.content.clone()))
            .collect();
        let _ = self.worker.as_ref().unwrap().force_send(Snapshot {
            items,
            refresh: self.refresh,
        });
    }
}

fn xml_text(text: &str) -> String {
    text.chars().filter(|&c| matches!(c, '\t' | '\n' | '\r' | ' '..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}')).collect()
}

fn document(content: &Content) -> Result<XmlDocument> {
    let doc = XmlDocument::new()?;
    let toast = doc.CreateElement(h!("toast"))?;
    doc.AppendChild(&toast)?;
    let visual = doc.CreateElement(h!("visual"))?;
    toast.AppendChild(&visual)?;
    let binding = doc.CreateElement(h!("binding"))?;
    binding.SetAttribute(h!("template"), h!("ToastGeneric"))?;
    visual.AppendChild(&binding)?;
    for text in [&content.title, &content.body] {
        let element = doc.CreateElement(h!("text"))?;
        element.SetInnerText(&xml_text(text).into())?;
        binding.AppendChild(&element)?;
    }
    if !content.sound {
        let audio = doc.CreateElement(h!("audio"))?;
        audio.SetAttribute(h!("silent"), h!("true"))?;
        toast.AppendChild(&audio)?;
    }
    Ok(doc)
}

struct Active {
    notifier: ToastNotifier,
    toast: ToastNotification,
    content: Arc<Content>,
    activated: Option<i64>,
    dismissed: Option<i64>,
    failed: Option<i64>,
}

impl Active {
    fn show(
        notifier: &ToastNotifier,
        id: u64,
        content: Arc<Content>,
        events: &Sender<Event>,
    ) -> Result<Self> {
        tracing::debug!("creating toast");
        let toast = ToastNotification::CreateToastNotification(&document(&content)?)?;
        toast.SetTag(&content.tag.as_str().into())?;
        toast.SetGroup(&content.group.as_str().into())?;
        // Windows DateTime counts 100ns intervals from 1601 rather than 1970.
        let until = SystemTime::now() + content.expires.saturating_duration_since(Instant::now());
        let ticks = until
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
            / 100;
        let date = DateTime {
            UniversalTime: ticks as i64 + 116_444_736_000_000_000,
        };
        tracing::debug!("setting toast expiration");
        toast.SetExpirationTime(
            &PropertyValue::CreateDateTime(date)?.cast::<IReference<DateTime>>()?,
        )?;
        tracing::debug!("binding toast handlers");
        let mut item = Self {
            notifier: notifier.clone(),
            toast,
            content,
            activated: None,
            dismissed: None,
            failed: None,
        };
        let tx = events.clone();
        item.activated = Some(item.toast.Activated(&TypedEventHandler::<
            ToastNotification,
            IInspectable,
        >::new(move |_, _| {
            let _ = tx.try_send(Event::Click(id));
            Ok(())
        }))?);
        let tx = events.clone();
        item.dismissed = Some(item.toast.Dismissed(&TypedEventHandler::<
            ToastNotification,
            ToastDismissedEventArgs,
        >::new(move |_, args| {
            // TimedOut only describes the banner, not removal from history.
            if let Some(args) = args.as_ref()
                && args.Reason()? != ToastDismissalReason::TimedOut
            {
                let _ = tx.try_send(Event::Remove(id));
            }
            Ok(())
        }))?);
        let tx = events.clone();
        item.failed = Some(item.toast.Failed(&TypedEventHandler::<ToastNotification, ToastFailedEventArgs>::new(move |_, args| {
            tracing::warn!(code = ?args.as_ref().and_then(|a| a.ErrorCode().ok()).map(|e| e.0), "toast delivery failed");
            let _ = tx.try_send(Event::Failed(id));
            Ok(())
        }))?);
        tracing::debug!("submitting toast");
        notifier.Show(&item.toast)?;
        Ok(item)
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        if let Some(t) = self.activated {
            let _ = self.toast.RemoveActivated(t);
        }
        if let Some(t) = self.dismissed {
            let _ = self.toast.RemoveDismissed(t);
        }
        if let Some(t) = self.failed {
            let _ = self.toast.RemoveFailed(t);
        }
        let _ = self.notifier.Hide(&self.toast);
        let c = &self.content;
        if let Err(error) = ToastNotificationManager::History().and_then(|history| {
            history.RemoveGroupedTagWithId(
                &c.tag.as_str().into(),
                &c.group.as_str().into(),
                &app_id().into(),
            )
        }) {
            tracing::debug!(code = error.code().0, "toast history removal unavailable");
        }
    }
}

fn notifier() -> Result<ToastNotifier> {
    // Inno owns the installed identity. A portable build may lack a shortcut;
    // only fill missing registration, never overwrite another installation.
    let path = format!(r"Software\Classes\AppUserModelId\{}", app_id());
    if windows_registry::CURRENT_USER.open(&path).is_err() {
        if let Ok(key) = windows_registry::CURRENT_USER.create(&path) {
            let _ = key.set_string("DisplayName", "Tuka");
            if let Ok(exe) = std::env::current_exe() {
                let icon = exe.with_file_name("notification.png");
                if icon.is_file() {
                    let _ = key.set_string("IconUri", icon.to_string_lossy());
                }
            }
        }
    }
    ToastNotificationManager::CreateToastNotifierWithId(&app_id().into())
}

struct Apartment;
impl Apartment {
    fn init() -> Result<Self> {
        // SAFETY: this worker owns its apartment until all WinRT objects drop.
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED)?;
        }
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: paired with one successful RoInitialize on the same thread.
        unsafe { RoUninitialize() };
    }
}

fn run_worker(rx: Receiver<Snapshot>, events: &Sender<Event>, rt: tokio::runtime::Handle) {
    let mut apartment = None;
    let mut active = BTreeMap::<u64, Active>::new();
    let mut refresh = 0;
    let mut handled = 0;
    loop {
        let deadline = active.values().map(|a| a.content.expires).min();
        let next = rt.block_on(async {
            if let Some(d) = deadline {
                tokio::time::timeout_at(d.into(), rx.recv()).await.ok()
            } else {
                Some(rx.recv().await)
            }
        });
        let Some(next) = next else {
            active.retain(|&id, a| {
                if a.content.expires > Instant::now() {
                    return true;
                }
                let _ = events.try_send(Event::Remove(id));
                false
            });
            continue;
        };
        let Ok(snapshot) = next else { break };
        if rx.is_closed() {
            break;
        }
        active.retain(|id, _| snapshot.items.contains_key(id));
        if snapshot.refresh == refresh && snapshot.items.keys().all(|&id| id <= handled) {
            continue;
        }
        refresh = snapshot.refresh;
        if apartment.is_none() {
            match Apartment::init() {
                Ok(guard) => apartment = Some(guard),
                Err(err) => {
                    tracing::warn!(code = err.code().0, "toast worker initialization failed");
                    let _ = events.try_send(Event::Status(Status::Failed));
                    for &id in snapshot.items.keys() {
                        if id > handled {
                            handled = id;
                            let _ = events.try_send(Event::Remove(id));
                        }
                    }
                    continue;
                }
            }
        }
        // A fresh per-user AUMID can return ERROR_NOT_FOUND from Setting
        // until Show creates the first notification. Windows still enforces
        // policy on Show. Never treat an unavailable setting as consent.
        let available = notifier().map(|n| {
            let setting = n
                .Setting()
                .inspect_err(|e| {
                    tracing::debug!(code = e.code().0, "toast setting unavailable");
                })
                .ok();
            (setting, n)
        });
        let status = match &available {
            Ok((Some(NotificationSetting::Enabled), _)) => Status::Enabled,
            Ok((Some(NotificationSetting::DisabledByGroupPolicy), _)) => Status::Policy,
            Ok((
                Some(
                    NotificationSetting::DisabledForApplication
                    | NotificationSetting::DisabledForUser
                    | NotificationSetting::DisabledByManifest,
                ),
                _,
            )) => Status::Disabled,
            Ok(_) => Status::Unknown,
            Err(err) => {
                tracing::warn!(code = err.code().0, "toast notifier unavailable");
                Status::Failed
            }
        };
        let _ = events.try_send(Event::Status(status));
        for (id, content) in snapshot.items {
            if id <= handled {
                continue;
            }
            if !rx.is_empty() || rx.is_closed() {
                break;
            }
            handled = id;
            if !matches!(status, Status::Enabled | Status::Unknown)
                || content.expires <= Instant::now()
            {
                let _ = events.try_send(Event::Remove(id));
                continue;
            }
            if let Ok((_, n)) = &available {
                let started = Instant::now();
                let test = content.test;
                match Active::show(n, id, content, events) {
                    Ok(item) => {
                        if item.content.test {
                            let _ = events.try_send(Event::Submitted(id));
                        }
                        active.insert(id, item);
                    }
                    Err(err) => {
                        tracing::warn!(
                            code = err.code().0,
                            test,
                            active = active.len(),
                            elapsed_ms = started.elapsed().as_millis(),
                            "toast submission failed"
                        );
                        let _ = events.try_send(Event::Failed(id));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(route: &str, kind: NotificationKind) -> Entry {
        Entry {
            source: "lab".into(),
            route: route.into(),
            kind: Some(kind),
            content: Arc::new(Content {
                tag: short_key(route),
                group: short_key("lab"),
                title: "问题 <&>\0".into(),
                body: "🙂".into(),
                sound: true,
                test: false,
                expires: Instant::now() + TTL,
            }),
        }
    }

    #[test]
    fn route_is_private_and_only_visible_success_is_suppressed() {
        let prefs = Preferences::default();
        let done = NotificationKind::RunFinished { failed: false };
        assert!(!allowed(done, prefs, true));
        assert!(allowed(done, prefs, false));
        assert!(allowed(
            NotificationKind::RunFinished { failed: true },
            prefs,
            true
        ));
        assert!(allowed(NotificationKind::Question, prefs, true));
        assert!(!allowed(
            NotificationKind::Question,
            Preferences {
                question: false,
                ..prefs
            },
            false
        ));
        let n = DesktopNotification {
            kind: done,
            session_id: "private-id".into(),
            title: "private-title".into(),
            body: "private-text".into(),
        };
        let (title, body) = presentation(n, Some("private-server".into()), false);
        assert!(!format!("{title}{body}").contains("private"));
        let key = short_key("remote:private");
        assert_eq!(key.len(), 16);
        assert_ne!(key, short_key("private"));
    }

    #[test]
    fn policy_changes_only_retire_affected_queued_events() {
        let mut policy = Policy::default();
        let prefs = Preferences::default();
        let old = Instant::now() - Duration::from_secs(1);
        let done = NotificationKind::RunFinished { failed: false };
        let muted = Preferences {
            sound: false,
            ..prefs
        };
        policy.changed(prefs, muted);
        assert!(!policy.stale(done, old));
        let off = Preferences {
            question: false,
            ..muted
        };
        policy.changed(muted, off);
        policy.changed(off, muted);
        assert!(policy.stale(NotificationKind::Question, old));
        assert!(!policy.stale(done, old));
        policy.changed(
            muted,
            Preferences {
                preview: false,
                ..muted
            },
        );
        assert!(policy.stale(done, old));
        assert!(!policy.stale(done, Instant::now()));
    }

    #[tokio::test]
    async fn mailbox_coalesces_withdrawals_without_replaying_or_crossing_sources() {
        use crate::{
            api::client::ApiClient, notifications::NotificationCommand, sidecar::DaemonEndpoint,
        };
        let api = ApiClient::new(DaemonEndpoint {
            base_url: "http://127.0.0.1:1".into(),
            data_dir: String::new(),
            token: String::new(),
            managed: false,
        });
        let (tx, rx) = async_channel::bounded(1);
        let mut bridge = Bridge {
            pending: Pending::default(),
            group: short_key("lab"),
            refresh: 0,
            worker: Some(tx),
            feedback: async_channel::unbounded().0,
            done: None,
            rt: tokio::runtime::Handle::current(),
        };
        let prefs = Preferences::default();
        let show = |kind| {
            NotificationCommand::Show(DesktopNotification {
                kind,
                session_id: "shared".into(),
                title: "title".into(),
                body: "body".into(),
            })
        };
        for reading in [true, false] {
            bridge.deliver(&api, show(NotificationKind::Question), prefs, false);
            let old = bridge.pending.serial;
            bridge.deliver(
                &api,
                show(NotificationKind::RunFinished { failed: false }),
                Preferences {
                    run_finished: reading,
                    ..prefs
                },
                reading,
            );
            assert!(bridge.pending.remove(old).is_none());
            assert!(rx.try_recv().unwrap().items.is_empty());
        }
        bridge.deliver(&api, show(NotificationKind::Question), prefs, false);
        bridge.show(
            "remote",
            "remote:other".into(),
            Some(NotificationKind::Question),
            "title".into(),
            "body".into(),
            true,
        );
        bridge.show("", String::new(), None, "test".into(), String::new(), true);
        bridge.clear_source("remote");
        let muted = Preferences {
            sound: false,
            ..prefs
        };
        bridge.apply_preferences(prefs, muted);
        let latest = rx.try_recv().unwrap();
        assert_eq!(latest.items.len(), 2);
        assert!(latest.items.values().all(|e| !e.sound));
        bridge.apply_preferences(
            muted,
            Preferences {
                preview: false,
                ..muted
            },
        );
        let latest = rx.try_recv().unwrap();
        assert_eq!(latest.items.len(), 1);
        assert!(latest.items.values().next().unwrap().test);
    }

    #[tokio::test]
    async fn closed_worker_does_not_start_winrt_or_submit_queued_toasts() {
        let (tx, rx) = async_channel::bounded(1);
        let (feedback, events) = async_channel::unbounded();
        let item = entry("s", NotificationKind::Question);
        tx.try_send(Snapshot {
            items: BTreeMap::from([(1, item.content)]),
            refresh: 0,
        })
        .unwrap();
        drop(tx);
        tokio::task::spawn_blocking(move || {
            run_worker(rx, &feedback, tokio::runtime::Handle::current())
        })
        .await
        .unwrap();
        assert!(events.is_empty());
    }

    #[test]
    fn replacement_expiration_and_overflow_do_not_cross_routes() {
        let mut state = Pending::default();
        state.replace(entry("s", NotificationKind::Question));
        state.replace(entry("s", NotificationKind::Question));
        assert!(state.remove(1).is_none());
        for i in 0..MAX_ACTIVE {
            state.replace(entry(
                &i.to_string(),
                NotificationKind::RunFinished { failed: false },
            ));
        }
        assert_eq!(state.entries.len(), MAX_ACTIVE);
        assert_eq!(state.remove(2).unwrap().route, "s");
        assert!(state.remove(2).is_none());
        let mut expired = entry("expired", NotificationKind::Question);
        Arc::get_mut(&mut expired.content).unwrap().expires = Instant::now();
        state.replace(expired);
        assert!(state.remove(state.serial).is_none());
    }

    #[test]
    fn toast_xml_uses_text_nodes_and_respects_sound() -> Result<()> {
        let _apartment = Apartment::init()?;
        let mut item = entry("private-route", NotificationKind::Question);
        let doc = document(&item.content)?;
        let xml = doc.GetXml()?.to_string();
        assert!(xml.contains("&lt;&amp;") && xml.contains("🙂"));
        assert!(!xml.contains("private") && !xml.contains("audio"));
        Arc::get_mut(&mut item.content).unwrap().sound = false;
        assert!(
            document(&item.content)?
                .GetXml()?
                .to_string()
                .contains("silent=\"true\"")
        );
        Ok(())
    }

    // Only run on an isolated interactive desktop with the test AUMID installed.
    // History is a diagnostic, not a delivery guarantee for unpackaged apps.
    #[test]
    #[ignore]
    fn interactive_toast_history() {
        assert_eq!(app_id(), "Arloor.Tuka.Test");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let handle = rt.handle().clone();
        gpui_platform::application().run(move |cx| {
            cx.set_app_identity(app_id(), "Tuka Test");
            cx.set_quit_mode(gpui::QuitMode::Explicit);
            gpui_component::init(cx);
            install(cx, handle.clone(), |_, _| {
                panic!("test notification navigated")
            });
            test_notification(false, cx);
            let group = cx.global::<Bridge>().group.clone();
            cx.spawn(async move |cx| {
                for delay in [1, 12, 1] {
                    cx.background_executor()
                        .timer(Duration::from_secs(delay))
                        .await;
                    let group = group.clone();
                    let result = handle
                        .spawn_blocking(move || -> Result<bool> {
                            let _apartment = Apartment::init()?;
                            let history = ToastNotificationManager::History()?
                                .GetHistoryWithId(&app_id().into())?;
                            for i in 0..history.Size()? {
                                let toast = history.GetAt(i)?;
                                if toast.Tag()?.to_string() == "test"
                                    && toast.Group()?.to_string() == group
                                {
                                    return Ok(true);
                                }
                            }
                            Ok(false)
                        })
                        .await
                        .unwrap()
                        .map_err(|e| e.code().0);
                    cx.update(|cx| {
                        eprintln!("status={:?} history={result:?}", cx.global::<Status>());
                        if delay == 12 {
                            cx.global_mut::<Bridge>()
                                .retain(|entry| entry.kind.is_some());
                        }
                    });
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    }

    #[test]
    #[ignore]
    fn interactive_zero_window_toast_click() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let _ = tracing_subscriber::fmt()
            .with_env_filter("tuka::notifications=debug")
            .with_ansi(false)
            .try_init();
        static CLICKED: AtomicBool = AtomicBool::new(false);
        let rt = tokio::runtime::Runtime::new().unwrap();
        let handle = rt.handle().clone();
        gpui_platform::application().run(move |cx| {
            cx.set_app_identity(app_id(), "Tuka Test");
            cx.set_quit_mode(gpui::QuitMode::Explicit);
            gpui_component::init(cx);
            install(cx, handle, |route, cx| {
                CLICKED.store(route == "fixture", Ordering::Release);
                cx.quit();
            });
            cx.global_mut::<Bridge>().show(
                "local",
                "fixture".into(),
                Some(NotificationKind::Question),
                "Tuka 通知验证".into(),
                "零窗口点击测试".into(),
                false,
            );
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_secs(18))
                    .await;
                cx.update(|cx| {
                    eprintln!("native status: {:?}", cx.global::<Status>());
                    cx.quit();
                });
            })
            .detach();
        });
        assert!(CLICKED.load(Ordering::Acquire));
    }
}
