pub(crate) mod appearance;
pub(crate) mod emulator;
pub(crate) mod ghostty;
pub(crate) mod graphics;
mod pty;
mod session;
use tuka_pty::shell;
pub use emulator::{Error, Size, paste};
pub use session::{Session, Status};
pub use shell::directory;
use std::{collections::HashMap, path::PathBuf, sync::Arc};

pub const MAX_LIVE_TABS: usize = 16;
pub const MAX_TOTAL_TABS: usize = 32;

pub enum LaunchTarget {
    Local {
        dir: PathBuf,
    },
    Remote {
        api: crate::api::client::ApiClient,
        rt: tokio::runtime::Handle,
        instance_id: String,
        instance_label: String,
        cwd: String,
        platform: String,
        project_id: String,
        session_id: String,
    },
}

pub fn remote_root_key(root: &str, platform: &str) -> String {
    if platform == "windows" {
        root.replace('/', "\\").to_lowercase()
    } else {
        root.to_owned()
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Group(pub String, pub String);
#[derive(Default)]
pub struct Layout {
    pub active: Option<u64>,
    pub expanded: bool,
    pub maximized: bool,
}
#[derive(Default)]
pub struct Manager {
    pub tabs: Vec<Arc<Session>>,
    pub layouts: HashMap<Group, Layout>,
    next: u64,
    closing: bool,
    pub installing: bool,
}
impl Manager {
    pub fn get(&self, id: u64) -> Option<Arc<Session>> {
        self.tabs.iter().find(|s| s.id == id).cloned()
    }
    pub fn active(&self, g: &Group) -> Option<Arc<Session>> {
        self.get(self.layouts.get(g)?.active?)
            .filter(|s| &s.group == g)
    }
    pub fn live_counts(&self) -> (usize, usize) {
        let mut counts = (0, 0);
        for t in self
            .tabs
            .iter()
            .filter(|t| !t.closed() && t.status().live())
        {
            if t.is_remote() {
                counts.1 += 1
            } else {
                counts.0 += 1
            }
        }
        counts
    }
    #[cfg(any(test, feature = "timeline-bench"))]
    pub fn live_count(&self) -> usize {
        let (local, remote) = self.live_counts();
        local + remote
    }
    pub fn has_live_for_instance(&self, instance_id: &str) -> bool {
        self.tabs
            .iter()
            .any(|t| t.instance_id() == instance_id && !t.closed() && t.status().live())
    }
    pub fn close_for_instance(&mut self, instance_id: &str) -> Vec<Arc<Session>> {
        let mut closing = Vec::new();
        self.tabs.retain(|t| {
            if t.instance_id() != instance_id {
                return true;
            }
            t.close();
            closing.push(t.clone());
            false
        });
        self.layouts.retain(|g, _| g.0 != instance_id);
        closing
    }
    #[cfg(any(test, feature = "timeline-bench"))]
    pub fn open(&mut self, group: Group, dir: PathBuf) -> Result<Arc<Session>, Error> {
        self.open_local(group, dir)
    }
    pub fn open_local(&mut self, group: Group, dir: PathBuf) -> Result<Arc<Session>, Error> {
        self.open_target(group, LaunchTarget::Local { dir })
    }
    pub fn open_target(
        &mut self,
        group: Group,
        target: LaunchTarget,
    ) -> Result<Arc<Session>, Error> {
        if let LaunchTarget::Remote {
            instance_id, api, ..
        } = &target
            && (instance_id != &group.0 || api.remote.is_none() || api.remote_id() != instance_id)
        {
            return Err("远程终端实例不匹配");
        }
        self.reap();
        if self.closing || self.installing {
            return Err("应用正在退出");
        }
        let in_instance = |t: &&Arc<Session>| t.group.0 == group.0 && !t.closed();
        if self
            .tabs
            .iter()
            .filter(in_instance)
            .filter(|t| t.status().live())
            .count()
            >= MAX_LIVE_TABS
        {
            return Err("当前实例最多 16 个运行中终端，请在全部终端中关闭标签");
        }
        while self.tabs.iter().filter(in_instance).count() >= MAX_TOTAL_TABS {
            let Some(evict_id) = self
                .tabs
                .iter()
                .filter(in_instance)
                .find(|t| !t.status().live())
                .map(|t| t.id)
            else {
                break;
            };
            self.close(evict_id);
        }
        self.next += 1;
        let session = Session::new(self.next, group.clone(), target);
        let layout = self.layouts.entry(group).or_default();
        layout.active = Some(session.id);
        layout.expanded = true;
        self.tabs.push(session.clone());
        Ok(session)
    }
    pub fn close(&mut self, id: u64) {
        if let Some(s) = self.get(id) {
            s.close();
            self.remove_from_layout(&s);
        }
        self.reap()
    }
    pub fn close_idle(&mut self, visible: &[u64]) -> bool {
        let now = std::time::Instant::now();
        let closed: Vec<_> = self
            .tabs
            .iter()
            .filter(|s| s.close_if_idle(now, visible.contains(&s.id)))
            .cloned()
            .collect();
        for s in &closed {
            self.remove_from_layout(s);
        }
        self.reap();
        !closed.is_empty()
    }
    fn remove_from_layout(&mut self, s: &Session) {
        let id = s.id;
        let layout = self.layouts.entry(s.group.clone()).or_default();
        if layout.active == Some(id) {
            layout.active = self
                .tabs
                .iter()
                .rev()
                .find(|t| t.group == s.group && !t.closed())
                .map(|t| t.id);
            if layout.active.is_none() {
                *layout = Layout::default()
            }
        }
    }
    pub fn reap(&mut self) {
        self.tabs.retain(|t| !t.finished_closing())
    }
    pub fn live(&self) -> bool {
        self.tabs.iter().any(|t| t.status().live())
    }
    pub fn shutdown(&mut self) -> Vec<Arc<Session>> {
        self.closing = true;
        for s in &self.tabs {
            s.close()
        }
        self.tabs.clone()
    }
}
impl Drop for Manager {
    fn drop(&mut self) {
        self.shutdown();
    }
}
#[test]
fn isolation() {
    let mut m = Manager::default();
    let a = Group("a".into(), "/".into());
    let b = Group("a".into(), "/b".into());
    for _ in 0..MAX_LIVE_TABS {
        m.open(a.clone(), "/".into()).unwrap();
    }
    assert!(m.active(&b).is_none());
    assert!(m.open(a.clone(), "/".into()).is_err());
    assert_eq!(m.live_count(), MAX_LIVE_TABS);
    assert!(m.open(b.clone(), "/".into()).is_err());
    let other = Group("other".into(), "/".into());
    let tab = m.open(other.clone(), "/".into()).unwrap();
    assert!(m.has_live_for_instance("other"));
    assert_eq!(m.close_for_instance("other").len(), 1);
    assert!(tab.closed() && !m.layouts.contains_key(&other));
    assert!(!m.has_live_for_instance("other"));
    assert_eq!(m.live_counts(), (16, 0));
    m.close(16);
    m.close(16);
    assert_eq!(m.active(&a).unwrap().id, 15);
    assert_eq!(m.open(b, "/".into()).unwrap().id, 18);
    m.shutdown();
    assert!(!m.live());
    assert!(m.open(a, "/".into()).is_err())
}
#[test]
fn exited_tabs_do_not_block_and_auto_evict() {
    let mut m = Manager::default();
    let a = Group("a".into(), "/".into());
    for _ in 0..MAX_TOTAL_TABS {
        m.open(a.clone(), "/".into())
            .unwrap()
            .mark_exited_for_test(0);
    }
    assert_eq!(m.live_count(), 0);
    assert_eq!(m.tabs.len(), MAX_TOTAL_TABS);
    let fresh = m.open(a, "/".into()).unwrap();
    assert_eq!(fresh.id, (MAX_TOTAL_TABS + 1) as u64);
    assert!(m.get(1).is_none());
    assert_eq!(m.tabs.len(), MAX_TOTAL_TABS);
    m.shutdown();
}

// A native dialog is also available after the last GPUI window has been parked.
pub async fn confirm(title: &str, detail: &str) -> bool {
    #[cfg(all(target_os = "macos", feature = "timeline-bench"))]
    if crate::terminal_lab::active() {
        return crate::terminal_lab::confirm();
    }
    #[cfg(not(windows))]
    {
        use rfd::{AsyncMessageDialog, MessageButtons, MessageDialogResult};
        let action = "结束并退出".to_owned();
        AsyncMessageDialog::new()
            .set_title(title)
            .set_description(detail)
            .set_buttons(MessageButtons::OkCancelCustom(
                "取消".into(),
                action.clone(),
            ))
            .show()
            .await
            == MessageDialogResult::Custom(action)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        let title: Vec<_> = title.encode_utf16().chain([0]).collect();
        let detail: Vec<_> = detail.encode_utf16().chain([0]).collect();
        let (tx, rx) = async_channel::bounded(1);
        let _ = std::thread::Builder::new().spawn(move || {
            // Ownerless for the tray-only case. Default to No, never exit on Enter.
            let result = unsafe {
                MessageBoxW(
                    std::ptr::null_mut(),
                    detail.as_ptr(),
                    title.as_ptr(),
                    MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING | MB_SETFOREGROUND,
                )
            };
            let _ = tx.try_send(result == IDYES);
        });
        rx.recv().await.unwrap_or(false)
    }
}

#[test]
fn remote_workspace_keys_follow_the_host() {
    let path = r"C:\Users\Dev\Repo";
    assert_eq!(
        remote_root_key(path, "windows"),
        remote_root_key("c:/users/dev/repo", "windows")
    );
    assert_eq!(remote_root_key(path, "darwin"), path);
    assert_ne!(
        remote_root_key("/Repo", "linux"),
        remote_root_key("/repo", "linux")
    );
}

#[test]
fn total_tab_eviction_stays_on_the_same_instance() {
    let mut m = Manager::default();
    for instance in ["a", "b"] {
        for i in 0..MAX_TOTAL_TABS {
            m.open(Group(instance.into(), i.to_string()), "/".into())
                .unwrap()
                .mark_exited_for_test(0);
        }
    }
    m.open(Group("b".into(), "new".into()), "/".into()).unwrap();
    assert_eq!(m.tabs.len(), MAX_TOTAL_TABS * 2);
    assert!(m.get(1).is_some());
    assert!(m.get(MAX_TOTAL_TABS as u64 + 1).is_none());
}
