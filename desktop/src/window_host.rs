use super::*;
use crate::targets::{BackgroundPolicy, Profile};
mod background;
use background::Connection;
use std::collections::{HashMap, HashSet};
#[derive(Default)]
pub(super) struct Windows {
    pub prefs: ui::preferences::DesktopPreferences,
    pub slots: Vec<Slot>,
    // Remote UI and notifications share one stream, including while parked.
    pub connected: HashMap<String, Connection>,
    pub pending: HashSet<String>,
    pub dialing: HashSet<String>,
    pub removing: HashSet<String>,
    pub parked: HashMap<String, WindowReopenState>,
    #[cfg(target_os = "macos")]
    pub manage_on_local_open: bool,
    pub last: String,
    pub error: Option<String>,
    pub local_id: String,
}
pub(super) struct Slot {
    pub key: String,
    pub window: gpui::WindowHandle<Root>,
    pub view: Entity<TukaApp>,
    pub instance: String,
}
impl MainWindowHost {
    pub fn recent(&mut self) {
        self.main_window = self.windows.slots.last().map(|s| s.window);
        self.app_entity = self.windows.slots.last().map(|s| s.view.clone());
    }

    pub fn watch_remote(&mut self, api: &ApiClient) {
        let Some(remote) = &api.remote else { return };
        if let Some(connection) = self.windows.connected.get_mut(api.remote_id()) {
            connection.cancel_monitor();
            return;
        }
        self.windows.connected.insert(
            api.remote_id().to_owned(),
            Connection {
                api: api.clone(),
                policy: remote.profile.background,
                monitor: None,
            },
        );
        self.rt.spawn(watch_remote_events(
            api.clone(),
            #[cfg(any(target_os = "macos", windows))]
            self.notifications.clone(),
        ));
    }

    #[cfg(windows)]
    pub fn sync_local_notifications(&mut self) {
        if self.quitting {
            return;
        }
        if self.windows.prefs.notifications.enabled() {
            self.notification_watcher.get_or_insert_with(|| {
                notifications::spawn_event_watcher(
                    self.rt.clone(),
                    self.api.clone(),
                    self.notifications.clone(),
                )
            });
        } else if let Some(watcher) = self.notification_watcher.take() {
            watcher.abort();
        }
    }

    fn disconnect_remote(&mut self, key: &str, _cx: &mut gpui::App) {
        if let Some(mut connection) = self.windows.connected.remove(key) {
            connection.cancel_monitor();
            let sessions = self.terminals.borrow_mut().close_for_instance(key);
            if sessions.iter().all(|s| s.finished_closing()) {
                connection.api.close_remote();
            } else {
                // Closing the transport first would invalidate every DELETE,
                // including the SSH forward and encrypted relay channel.
                self.rt.spawn(async move {
                    let _ = tokio::time::timeout(Duration::from_millis(1500), async {
                        while sessions.iter().any(|s| !s.finished_closing()) {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                    })
                    .await;
                    connection.api.close_remote();
                });
            }
        }
        #[cfg(any(target_os = "macos", windows))]
        self.pending_notification_sessions.remove(key);
        #[cfg(windows)]
        _cx.global_mut::<notifications::windows::Bridge>()
            .clear_source(key);
    }
}

impl Windows {
    fn in_use(&self, key: &str) -> bool {
        self.slots.iter().any(|s| s.key == key)
            || self.pending.contains(key)
            || self.dialing.contains(key)
            || self.removing.contains(key)
    }
}

async fn watch_remote_events(
    api: ApiClient,
    #[cfg(any(target_os = "macos", windows))] notifications: notifications::NotificationSender,
) {
    let Some(remote) = &api.remote else { return };
    let (tx, rx) = async_channel::bounded::<crate::api::types::GlobalEvent>(64);
    #[cfg(any(target_os = "macos", windows))]
    let (notification_tx, notification_rx) = async_channel::bounded(64);
    let forward = async {
        while let Ok(event) = rx.recv().await {
            #[cfg(any(target_os = "macos", windows))]
            if matches!(
                event.event_type.as_str(),
                "global_connected"
                    | "global_disconnected"
                    | "run_started"
                    | "run_finished"
                    | "session_deleted"
                    | "user_question_requested"
                    | "user_question_resolved"
            ) || (cfg!(windows)
                && event.event_type == "connection_error"
                && event
                    .payload
                    .as_str()
                    .is_some_and(ApiClient::requires_explicit_retry))
            {
                let _ = notification_tx.send(event.clone()).await;
            }
            let _ = remote.events.send(event);
        }
    };
    let stream = api.watch_remote_events(remote, tx);
    #[cfg(any(target_os = "macos", windows))]
    tokio::select! {
        _ = stream => {},
        _ = forward => {},
        _ = notifications::forward_events(api.clone(), notification_rx, notifications) => {},
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    tokio::select! {
        _ = stream => {},
        _ = forward => {},
    }
}

pub fn activated(key: &str, cx: &mut gpui::App) {
    if cx.has_global::<MainWindowHost>() {
        cx.update_global::<MainWindowHost, _>(|h, _| {
            if let Some(i) = h.windows.slots.iter().position(|s| s.key == key) {
                let slot = h.windows.slots.remove(i);
                h.windows.slots.push(slot);
                h.recent()
            }
        })
    }
}
pub fn is_open(key: &str, cx: &gpui::App) -> bool {
    cx.try_global::<MainWindowHost>()
        .is_some_and(|h| h.windows.in_use(key))
}
pub fn is_window_open(key: &str, cx: &gpui::App) -> bool {
    cx.try_global::<MainWindowHost>()
        .is_some_and(|h| h.windows.slots.iter().any(|s| s.key == key))
}
pub fn is_dialing(key: &str, cx: &gpui::App) -> bool {
    cx.try_global::<MainWindowHost>()
        .is_some_and(|h| h.windows.dialing.contains(key) || h.windows.pending.contains(key))
}
pub fn refresh_tray(cx: &gpui::App) {
    let Some(tray) = cx.try_global::<crate::tray::TrayHandle>() else {
        return;
    };
    let open: HashSet<String> = cx
        .try_global::<MainWindowHost>()
        .map(|h| h.windows.slots.iter().map(|s| s.key.clone()).collect())
        .unwrap_or_default();
    tray.refresh_instances_with_open(&open);
}
pub fn notify_all_views(cx: &mut gpui::App) {
    let views: Vec<Entity<TukaApp>> = cx
        .try_global::<MainWindowHost>()
        .map(|h| h.windows.slots.iter().map(|s| s.view.clone()).collect())
        .unwrap_or_default();
    for view in views {
        view.update(cx, |_, cx| cx.notify());
    }
    refresh_tray(cx);
}
pub fn focus(key: &str, cx: &mut gpui::App) -> bool {
    let Some(win) = cx
        .global::<MainWindowHost>()
        .windows
        .slots
        .iter()
        .find(|s| s.key == key)
        .map(|s| s.window)
    else {
        return false;
    };
    #[cfg(target_os = "macos")]
    mac_icon::unhide_app();
    cx.defer(move |cx| {
        let _ = win.update(cx, |_, window, _| {
            #[cfg(windows)]
            win_window::show(window);
            window.activate_window()
        });
        cx.activate(true);
    });
    true
}
#[cfg(target_os = "macos")]
pub fn manage_instances(cx: &mut gpui::App) {
    let host = cx.global::<MainWindowHost>();
    if let Some(slot) = host.windows.slots.last() {
        let (key, view) = (slot.key.clone(), slot.view.clone());
        focus(&key, cx);
        view.update(cx, |app, cx| app.show_instances(None, cx));
    } else {
        // The manager lives in a workbench. Don't require a remote to be reachable.
        cx.global_mut::<MainWindowHost>().windows.manage_on_local_open = true;
        local(cx);
    }
}

pub fn local(cx: &mut gpui::App) {
    if !focus("local", cx) {
        open_main_window(false, true, cx)
    }
}
// Only the originating picker owns the result. The active window can change
// while dialing, and tray/notification opens have no picker at all.
pub(super) fn finish_picker(
    picker: Option<gpui::WeakEntity<TukaApp>>,
    error: Option<String>,
    cx: &mut gpui::App,
) {
    if let Some(picker) = picker {
        let _ = picker.update(cx, |app, cx| app.finish_instance_connection(error, cx));
    }
}

pub fn open(api: ApiClient, picker: Option<gpui::WeakEntity<TukaApp>>, cx: &mut gpui::App) {
    let id = api.identity();
    let h = cx.global::<MainWindowHost>();
    if !id.is_empty() && id == h.windows.local_id {
        if focus("local", cx) {
            finish_picker(picker, None, cx);
        } else {
            open_target_window(false, true, None, picker, cx);
        }
        return;
    }
    if let Some(key) = h
        .windows
        .slots
        .iter()
        .find(|s| !id.is_empty() && s.instance == id)
        .map(|s| s.key.clone())
        && focus(&key, cx)
    {
        finish_picker(picker, None, cx);
        return;
    }
    let api = cx
        .global::<MainWindowHost>()
        .windows
        .connected
        .values()
        .map(|c| &c.api)
        .find(|connected| !id.is_empty() && connected.identity() == id)
        .cloned()
        .unwrap_or(api);
    if focus(api.remote_id(), cx) {
        finish_picker(picker, None, cx);
    } else {
        open_target_window(false, true, Some(api), picker, cx)
    }
}
pub fn disconnect(key: &str, cx: &mut gpui::App) {
    cx.update_global::<MainWindowHost, _>(|h, cx| h.disconnect_remote(key, cx));
}
pub fn forget(key: &str, cx: &mut gpui::App) {
    disconnect(key, cx);
    cx.update_global::<MainWindowHost, _>(|h, _| {
        h.windows.parked.remove(key);
        if h.windows.last == key {
            h.windows.last.clear()
        }
    })
}
pub fn connect(profile: Profile, picker: Option<gpui::WeakEntity<TukaApp>>, cx: &mut gpui::App) {
    if focus(&profile.id, cx) {
        finish_picker(picker, None, cx);
        return;
    }
    if is_open(&profile.id, cx) {
        return;
    }
    if let Some(api) = cx
        .global::<MainWindowHost>()
        .windows
        .connected
        .get(&profile.id)
        .map(|c| c.api.clone())
    {
        if !api.online()
            && let Some(remote) = &api.remote
        {
            remote.retry.notify_one();
        }
        open(api, picker, cx);
        return;
    }
    let key = profile.id.clone();
    let name = profile.name.clone();
    let task = cx.update_global::<MainWindowHost, _>(|h, _| {
        h.windows.dialing.insert(key.clone());
        h.rt.spawn(async move { profile.connect(String::new()).await })
    });
    if picker.is_none()
        && let Some(v) = cx
            .try_global::<MainWindowHost>()
            .and_then(|h| h.app_entity.clone())
    {
        v.update(cx, |a, cx| {
            a.set_banner(format!("正在连接「{name}」…"), false, cx);
        });
    }
    notify_all_views(cx);
    cx.spawn(async move |cx| {
        let result = task.await;
        cx.update(|cx| {
            cx.update_global::<MainWindowHost, _>(|h, _| {
                h.windows.dialing.remove(&key);
            });
            notify_all_views(cx);
            match result {
                Ok(Ok(api)) => open(api, picker, cx),
                err => {
                    #[cfg(any(target_os = "macos", windows))]
                    cx.update_global::<MainWindowHost, _>(|host, _| {
                        host.pending_notification_sessions.remove(&key);
                    });
                    let msg = match err {
                        Ok(Err(e)) => e.to_string(),
                        _ => "连接失败".to_string(),
                    };
                    if picker.is_some() {
                        finish_picker(picker, Some(msg), cx);
                    } else if let Some(v) = cx.global::<MainWindowHost>().app_entity.clone() {
                        v.update(cx, |a, cx| a.show_instances(Some(msg), cx))
                    } else {
                        cx.update_global::<MainWindowHost, _>(|h, _| h.windows.error = Some(msg));
                        local(cx)
                    }
                }
            }
        });
    })
    .detach()
}

#[cfg(all(test, any(target_os = "macos", windows)))]
mod tests {
    use super::*;
    use crate::notifications::{NotificationCommand, NotificationTarget};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    #[tokio::test]
    async fn remote_completion_reaches_notifications_after_window_listener_drops()
    -> anyhow::Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let profile = Profile {
            id: "remote-profile".into(),
            name: "Lab".into(),
            transport: targets::Transport::Direct(format!("http://{}", listener.local_addr()?)),
            background: Default::default(),
            expected: "daemon-lab".into(),
        };
        let (finish, finished) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            for (path, body) in [
                (
                    "capabilities",
                    r#"{"mode":"desktop","instanceId":"daemon-lab"}"#,
                ),
                ("models", "{}"),
                ("events", ""),
            ] {
                let (conn, _) = listener.accept().await?;
                let mut conn = BufReader::new(conn);
                let mut line = String::new();
                conn.read_line(&mut line).await?;
                assert_eq!(line, format!("GET /api/chat/{path} HTTP/1.1\r\n"));
                let mut authenticated = false;
                let mut titles = false;
                loop {
                    line.clear();
                    assert_ne!(conn.read_line(&mut line).await?, 0);
                    if line == "\r\n" {
                        break;
                    }
                    authenticated |= line.trim_end() == "authorization: Bearer test-token";
                    titles |= line
                        .trim_end()
                        .eq_ignore_ascii_case("x-tuka-notification-titles: 1");
                }
                assert!(authenticated);
                if path == "events" {
                    assert!(titles);
                    conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n").await?;
                    finished.await?;
                    conn.write_all(concat!(
                        "data: ",
                        r#"{"type":"user_question_requested","payload":{"question":{"requestId":"q","sessionId":"shared","questions":[]}}}"#,
                        "\n\ndata: ",
                        r#"{"type":"user_question_resolved","payload":{"sessionId":"shared","requestId":"q"}}"#,
                        "\n\n",
                        "data: ",
                        r#"{"type":"run_finished","payload":{"sessionId":"shared","status":"completed"}}"#,
                        "\n\n"
                    ).as_bytes()).await?;
                    assert_eq!(conn.read(&mut [0]).await?, 0);
                    break;
                }
                conn.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len(),
                    )
                    .as_bytes(),
                )
                .await?;
            }
            Ok::<_, anyhow::Error>(())
        });

        let api = profile.connect("test-token".into()).await?;
        let mut window_events = api.remote.as_ref().unwrap().events.subscribe();
        let (tx, rx) = async_channel::bounded(4);
        let watch = tokio::spawn(watch_remote_events(api.clone(), tx));
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(3), window_events.recv())
                .await??
                .event_type,
            "global_connected"
        );
        drop(window_events);
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(3), rx.recv())
                .await??
                .1,
            NotificationCommand::ConnectionChanged
        );
        for _ in 0..20 {
            let remote = api.remote.as_ref().unwrap();
            let window = remote.events.subscribe();
            assert_eq!(remote.events.receiver_count(), 1);
            drop(window);
            assert_eq!(remote.events.receiver_count(), 0);
        }
        finish.send(()).unwrap();

        let (_, question, _) = tokio::time::timeout(Duration::from_secs(3), rx.recv()).await??;
        assert!(matches!(question, NotificationCommand::Show(n)
            if n.kind == notifications::NotificationKind::Question && n.session_id == "shared"));
        let (_, resolved, _) = tokio::time::timeout(Duration::from_secs(3), rx.recv()).await??;
        assert_eq!(resolved, NotificationCommand::Dismiss("shared".into()));
        let (source, command, _) =
            tokio::time::timeout(Duration::from_secs(3), rx.recv()).await??;
        let NotificationCommand::Show(notification) = command else {
            panic!("expected a completion notification");
        };
        assert_eq!(notification.title, "Tuka 对话已完成");
        let tag = NotificationTarget::tag(&source, &notification.session_id);
        assert_ne!(tag, notification.session_id);
        assert_eq!(
            NotificationTarget::from_tag(&tag),
            Some(NotificationTarget {
                key: profile.id,
                instance: Some(profile.expected),
                session: "shared".into(),
            })
        );
        api.close_remote();
        tokio::time::timeout(Duration::from_secs(3), watch).await??;
        tokio::time::timeout(Duration::from_secs(3), server).await???;
        Ok(())
    }
}
