//! One process-wide admission queue. A browser group may run alongside
//! another group, but must not pass an earlier conflicting waiter.
use super::*;
use chrono::{SecondsFormat, Utc};
use std::sync::Mutex;
use tokio::sync::watch;
use tuka_runtime::CancellationToken;
use uuid::Uuid;

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true)
}
struct Entry {
    id: Uuid,
    owner: String,
    device: Device,
    browser: bool,
    group: String,
    row: Value,
    cancel: CancellationToken,
    live: bool,
    handed_over: bool,
}
impl Entry {
    fn conflicts(&self, other: &Self) -> bool {
        if self.device != Device::Browser && other.device != Device::Browser {
            return true;
        }
        self.browser
            && other.browser
            && (self.group.is_empty() || other.group.is_empty() || self.group == other.group)
    }
}
pub struct Runs {
    entries: Mutex<Vec<Entry>>,
    changed: watch::Sender<()>,
    stop: CancellationToken,
}
impl Default for Runs {
    fn default() -> Self {
        Self {
            entries: Mutex::new(vec![]),
            changed: watch::channel(()).0,
            stop: CancellationToken::new(),
        }
    }
}
pub struct Lease {
    runs: Arc<Runs>,
    id: Uuid,
    cancel: CancellationToken,
}
impl Runs {
    pub async fn begin(
        self: &Arc<Self>,
        scope: &Scope,
        device: Device,
        target: String,
        group: String,
        cancel: &CancellationToken,
    ) -> Result<Arc<Lease>> {
        let lease = Arc::new(Lease {
            runs: self.clone(),
            id: Uuid::new_v4(),
            cancel: cancel.child_token(),
        });
        let mut changed = self.changed.subscribe();
        {
            let mut entries = self.entries.lock().map_err(|_| Error::Storage)?;
            if self.stop.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let stamp = now();
            let browser = device == Device::Browser
                || target
                    .to_ascii_lowercase()
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .any(|s| matches!(s, "msedge" | "edge" | "chrome" | "chromium"));
            entries.push(Entry {
                id: lease.id,
                owner: scope.user.clone(),
                device,
                browser,
                group,
                live: true,
                handed_over: false,
                cancel: lease.cancel.clone(),
                row: json!({"id":lease.id.to_string(),"kind":device.parent(),"sessionId":scope.session,
                "status":"queued","target":target,"startedAt":stamp,"updatedAt":stamp,"step":0}),
            });
        }
        loop {
            if lease.cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            {
                let mut entries = self.entries.lock().map_err(|_| Error::Storage)?;
                let i = entries
                    .iter()
                    .position(|e| e.id == lease.id)
                    .ok_or(Error::Storage)?;
                if !entries[..i]
                    .iter()
                    .any(|e| e.live && entries[i].conflicts(e))
                {
                    entries[i].row["status"] = json!("preparing");
                    entries[i].row["updatedAt"] = json!(now());
                    return Ok(lease);
                }
            }
            tokio::select! {
                _=lease.cancel.cancelled()=>return Err(Error::Cancelled),
                _=changed.changed()=>()
            }
        }
    }
    pub fn snapshot(&self, user: &str) -> Value {
        let entries = self.entries.lock().unwrap();
        json!({"capturedAt":now(),"runs":entries.iter().filter(|e|e.owner==user).map(|e|&e.row).collect::<Vec<_>>()})
    }
    pub fn busy(&self) -> bool {
        self.entries.lock().unwrap().iter().any(|e| e.live)
    }
    pub fn close(&self) {
        self.stop.cancel();
        for e in self.entries.lock().unwrap().iter() {
            if e.live {
                e.cancel.cancel()
            }
        }
    }
}
impl Lease {
    pub fn token(&self) -> CancellationToken {
        self.cancel.clone()
    }
    pub fn running(&self) {
        let mut entries = self.runs.entries.lock().unwrap();
        if let Some(e) = entries.iter_mut().find(|e| e.id == self.id && e.live) {
            e.row["status"] = json!("running");
            e.row["updatedAt"] = json!(now());
        }
    }
    pub fn progress(&self, action: &str, target: &str) -> u64 {
        let mut entries = self.runs.entries.lock().unwrap();
        if let Some(e) = entries.iter_mut().find(|e| e.id == self.id && e.live) {
            let n = e.row["step"].as_u64().unwrap_or(0) + 1;
            e.row["step"] = json!(n);
            e.row["action"] = json!(action);
            if !target.is_empty() {
                e.row["target"] = json!(target)
            }
            e.row["updatedAt"] = json!(now());
            n
        } else {
            0
        }
    }
    pub fn handover(&self) {
        let mut entries = self.runs.entries.lock().unwrap();
        if let Some(e) = entries
            .iter_mut()
            .find(|e| e.id == self.id && e.live && e.device == Device::Browser)
        {
            e.handed_over = true;
            e.cancel.cancel();
        }
    }
    pub fn handed_over(&self) -> bool {
        self.runs
            .entries
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.id == self.id && e.handed_over)
    }
    pub fn finish(&self, reason: &str) {
        let mut entries = self.runs.entries.lock().unwrap();
        let Some(e) = entries.iter_mut().find(|e| e.id == self.id && e.live) else {
            return;
        };
        e.live = false;
        let status = match reason {
            _ if e.handed_over => "handed_over",
            "completed" | "partial" | "cancelled" | "timeout" => reason,
            _ if self.cancel.is_cancelled() => "cancelled",
            _ => "failed",
        };
        e.row["status"] = json!(status);
        if status == "failed" {
            e.row["error"] = json!(reason)
        }
        e.row["updatedAt"] = json!(now());
        self.cancel.cancel();
        if entries.iter().filter(|e| !e.live).count() > 100
            && let Some(i) = entries.iter().position(|e| !e.live)
        {
            entries.remove(i);
        }
        self.runs.changed.send_replace(());
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        self.finish("interrupted")
    }
}
