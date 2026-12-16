use super::*;
use crate::targets::Profile;
use std::collections::{HashMap, HashSet};
#[derive(Default)]
pub(super) struct Windows {
    pub prefs: ui::preferences::DesktopPreferences,
    pub slots: Vec<Slot>,
    pub pending: HashSet<String>,
    pub dialing: HashSet<String>,
    pub parked: HashMap<String, WindowReopenState>,
    pub last: String,
    pub error: Option<String>,
    pub local_id: String,
}
pub(super) struct Slot {
    pub api: ApiClient,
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
pub fn open(api: ApiClient, cx: &mut gpui::App) {
    let id = api.identity();
    let h = cx.global::<MainWindowHost>();
    if !id.is_empty() && id == h.windows.local_id {
        return local(cx);
    }
    let key = h
        .windows
        .slots
        .iter()
        .find(|s| !id.is_empty() && s.instance == id)
        .map(|s| s.key.clone())
        .unwrap_or_else(|| api.remote_id().to_string());
    if !focus(&key, cx) {
        open_target_window(false, true, Some(api), cx)
    }
}
pub fn forget(key: &str, cx: &mut gpui::App) {
    cx.update_global::<MainWindowHost, _>(|h, _| {
        h.windows.parked.remove(key);
        if h.windows.last == key {
            h.windows.last.clear()
        }
    })
}
pub fn connect(profile: Profile, cx: &mut gpui::App) {
    if focus(&profile.id, cx) || is_open(&profile.id, cx) {
        return;
    }
    let key = profile.id.clone();
    let name = profile.name.clone();
    let task = cx.update_global::<MainWindowHost, _>(|h, _| {
        h.windows.dialing.insert(key.clone());
        h.rt.spawn(async move { profile.connect(String::new()).await })
    });
    if let Some(v) = cx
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
                Ok(Ok(api)) => {
                    if let Some(v) = cx
                        .try_global::<MainWindowHost>()
                        .and_then(|h| h.app_entity.clone())
                    {
                        v.update(cx, |a, cx| a.close_instances_after_connect(cx));
                    }
                    open(api, cx)
                }
                err => {
                    let msg = match err {
                        Ok(Err(e)) => e.to_string(),
                        _ => "连接失败".to_string(),
                    };
                    let view = cx.global::<MainWindowHost>().app_entity.clone();
                    if let Some(v) = view {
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
