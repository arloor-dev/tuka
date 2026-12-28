//! OpenAI Sign in with ChatGPT. The account slot is fixed before a request
//! enters the model runtime. Switching accounts cannot redirect an in-flight
//! request or its 401 retry to another subscription.
mod login;
mod refresh;
mod store;
mod usage;
mod wire;
use super::Credentials;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
pub use login::Parameters;
use login::Pending;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};
use store::{Account, Identity, Record, iso, timestamp};
use tuka_runtime::{CancellationToken, Error, Result, async_trait};
use uuid::Uuid;
use wire::Wire;

pub const DEFAULT_MODEL: &str = "gpt-6.2-sol";
pub const RESOURCE: &str = "https://api.openai.com/v1";
const ISSUER: &str = "https://auth.openai.com";
const PLAN: &str = "chatgpt.tokens.use.direct";
fn now() -> i64 {
    chrono::Utc::now().timestamp()
}
fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default().trim()
}

struct State {
    record: Record,
    pending: Option<Pending>,
    error: String,
    locks: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
}
impl State {
    fn stop(&mut self) -> bool {
        if let Some(old) = self.pending.take() {
            old.done.cancel();
            return true;
        }
        false
    }
    fn gate(&mut self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.locks.entry(id.into()).or_default().clone()
    }
}
pub struct Accounts {
    state: Mutex<State>,
    path: PathBuf,
    wire: Wire,
    changed: tokio::sync::Notify,
}
impl Accounts {
    pub fn open(dir: &Path) -> Result<Arc<Self>> {
        Self::with_wire(dir, Wire::new(ISSUER)?)
    }
    fn with_wire(dir: &Path, wire: Wire) -> Result<Arc<Self>> {
        let path = dir.join("openai-oauth.json");
        let record = Record::read(&path)?;
        Ok(Arc::new(Self {
            state: Mutex::new(State {
                record,
                pending: None,
                error: String::new(),
                locks: HashMap::new(),
            }),
            path,
            wire,
            changed: Default::default(),
        }))
    }
    fn lock(&self) -> Result<MutexGuard<'_, State>> {
        self.state.lock().map_err(|_| Error::Storage)
    }
    fn commit(&self, state: &mut State, mut next: Record) -> Result<()> {
        next.store(&self.path)?;
        state.record = next;
        Ok(())
    }
    pub fn status(&self) -> Result<Value> {
        let state = self.lock()?;
        let r = &state.record;
        let mut active = if let Some(a) = r.active() {
            a.summary(true)
        } else {
            r.legacy.summary(false)
        };
        let mut v = json!({"connected":r.active().is_some_and(Account::connected),
            "activeAccountId":r.active_account_id,"pending":state.pending.is_some(),
            "accounts":r.accounts.iter().map(|a|a.summary(a.id==r.active_account_id)).collect::<Vec<_>>()});
        for k in [
            "email",
            "name",
            "planType",
            "expiresAt",
            "needsReauth",
            "planUsageGranted",
            "lastError",
        ] {
            v[k] = active[k].take()
        }
        if !state.error.is_empty() {
            v["lastError"] = json!(state.error)
        }
        if let Some(f) = &state.pending {
            v["pendingMode"] = json!(if f.target.is_empty() { "add" } else { "reauth" });
            v["pendingAccountId"] = json!(f.target);
            v["flowId"] = json!(f.id);
            v["flowExpiresAt"] = json!(iso(f.until));
        }
        Ok(v)
    }
    pub fn credentials(self: &Arc<Self>) -> Result<Option<Arc<dyn Credentials>>> {
        Ok(self
            .lock()?
            .record
            .active()
            .filter(|a| a.usable())
            .map(|a| {
                Arc::new(Slot {
                    owner: self.clone(),
                    id: a.id.clone(),
                }) as Arc<dyn Credentials>
            }))
    }
    pub fn switch(&self, id: &str) -> Result<()> {
        let mut state = self.lock()?;
        if id.is_empty() || state.record.find(id).is_none() {
            return Err(Error::Input);
        }
        let mut r = state.record.clone();
        r.active_account_id = id.into();
        self.commit(&mut state, r)?;
        state.error.clear();
        Ok(())
    }
    pub fn cancel(&self) -> Result<bool> {
        let mut state = self.lock()?;
        state.error.clear();
        Ok(state.stop())
    }
    pub async fn logout(&self, id: &str, reset: bool) -> Result<()> {
        let (target, gate) = {
            let mut state = self.lock()?;
            let chosen = if id.is_empty() {
                state.record.active_account_id.clone()
            } else {
                id.into()
            };
            if !chosen.is_empty() && state.record.find(&chosen).is_none() {
                return Err(Error::Input);
            }
            let gate = state.gate(&chosen);
            (chosen, gate)
        };
        let _guard = gate.lock().await;
        let removed = {
            let mut state = self.lock()?;
            if id.is_empty() && state.record.active_account_id != target {
                return Err(Error::Conflict);
            }
            let mut r = state.record.clone();
            let old = r.find(&target).cloned();
            r.accounts.retain(|a| a.id != target);
            if r.accounts.is_empty() {
                r.legacy = Account {
                    client_id: if reset {
                        String::new()
                    } else {
                        r.legacy.client_id
                    },
                    ..Default::default()
                };
            }
            self.commit(&mut state, r)?;
            if state.record.accounts.is_empty()
                || state.pending.as_ref().is_some_and(|p| p.target == target)
            {
                state.stop();
            }
            state.error.clear();
            state.locks.remove(&target);
            old
        };
        if let Some(a) = removed {
            self.wire.revoke(&a).await
        }
        Ok(())
    }
    pub async fn changed(&self) {
        self.changed.notified().await
    }
}
struct Slot {
    owner: Arc<Accounts>,
    id: String,
}
#[cfg(test)]
mod tests;
