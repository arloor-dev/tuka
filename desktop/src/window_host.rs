use super::*;
use crate::targets::Profile;
use std::collections::{HashMap, HashSet};
#[derive(Default)]
pub(super) struct Windows {
    pub prefs: ui::preferences::DesktopPreferences,
    pub slots: Vec<Slot>,
    // macOS keeps these connections while their windows are parked in the menu bar.
    pub connected: HashMap<String, ApiClient>,
    pub pending: HashSet<String>,
    pub dialing: HashSet<String>,
    pub parked: HashMap<String, WindowReopenState>,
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
        if api.remote.is_none() || self.windows.connected.contains_key(api.remote_id()) {
            return;
        }
        self.windows
            .connected
            .insert(api.remote_id().to_owned(), api.clone());
        self.rt.spawn(watch_remote_events(
            api.clone(),
            #[cfg(target_os = "macos")]
            self.notifications.clone(),
        ));
    }
}

async fn watch_remote_events(
    api: ApiClient,
    #[cfg(target_os = "macos")] notifications: notifications::NotificationSender,
) {
    let Some(remote) = &api.remote else { return };
    let (tx, rx) = async_channel::bounded::<crate::api::types::GlobalEvent>(64);
    #[cfg(target_os = "macos")]
    let (notification_tx, notification_rx) = async_channel::bounded(64);
    let forward = async {
        while let Ok(event) = rx.recv().await {
            #[cfg(target_os = "macos")]
            if matches!(
                event.event_type.as_str(),
                "global_connected"
                    | "run_started"
                    | "run_finished"
                    | "session_deleted"
                    | "user_question_requested"
                    | "user_question_resolved"
            ) {
                let _ = notification_tx.send(event.clone()).await;
            }
            let _ = remote.events.send(event);
        }
    };
    let stream = api.watch_remote_events(remote, tx);
    #[cfg(target_os = "macos")]
    tokio::select! {
        _ = stream => {},
        _ = forward => {},
        _ = notifications::forward_events(api.clone(), notification_rx, notifications) => {},
    }
    #[cfg(not(target_os = "macos"))]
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
    cx.try_global::<MainWindowHost>().is_some_and(|h| {
        h.windows.slots.iter().any(|s| s.key == key)
            || h.windows.pending.contains(key)
            || h.windows.dialing.contains(key)
    })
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
    cx.update_global::<MainWindowHost, _>(|h, _| {
        if let Some(api) = h.windows.connected.remove(key) {
            api.close_remote();
        }
        #[cfg(target_os = "macos")]
        h.pending_notification_sessions.remove(key);
    });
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
        .cloned()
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
                    #[cfg(target_os = "macos")]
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

#[cfg(all(test, target_os = "macos"))]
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
                loop {
                    line.clear();
                    assert_ne!(conn.read_line(&mut line).await?, 0);
                    if line == "\r\n" {
                        break;
                    }
                    authenticated |= line.trim_end() == "authorization: Bearer test-token";
                }
                assert!(authenticated);
                if path == "events" {
                    conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n").await?;
                    finished.await?;
                    conn.write_all(concat!(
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
        finish.send(()).unwrap();

        let (source, command) = tokio::time::timeout(Duration::from_secs(3), rx.recv()).await??;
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
