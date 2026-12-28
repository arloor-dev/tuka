use super::*;
use std::fs;
use std::io::Write;

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Identity {
    pub sub: String,
    #[serde(rename = "chatgptAccountId")]
    pub chatgpt_account_id: String,
    pub email: String,
    pub name: String,
    pub plan_type: String,
}
#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Account {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub client_id: String,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: String,
    pub earliest_refresh_at: String,
    pub granted_scopes: Vec<String>,
    pub account: Identity,
    pub needs_reauth: bool,
    pub last_error: String,
    pub updated_at: String,
}
pub(super) fn timestamp(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.timestamp())
        .filter(|t| *t > 0)
}
pub(super) fn iso(t: i64) -> String {
    chrono::DateTime::from_timestamp(t, 0)
        .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_default()
}
impl Account {
    pub(super) fn connected(&self) -> bool {
        !self.access_token.is_empty()
            || !self.refresh_token.is_empty()
            || !self.account.sub.is_empty()
    }
    pub(super) fn granted(&self) -> bool {
        self.granted_scopes.iter().any(|v| v.trim() == PLAN)
    }
    pub(super) fn usable(&self) -> bool {
        !self.needs_reauth
            && self.granted()
            && (!self.access_token.is_empty() || !self.refresh_token.is_empty())
    }
    fn fallback(&self, index: usize) -> String {
        let key = format!(
            "{}|{}|{}|{}",
            self.account.sub.trim(),
            self.account.chatgpt_account_id.trim(),
            self.account.email.trim().to_lowercase(),
            self.client_id.trim()
        );
        if key.trim_matches('|').is_empty() {
            format!("acct-{}", index + 1)
        } else {
            format!("acct_{:.16}", format!("{:x}", Sha256::digest(key)))
        }
    }
    pub(super) fn summary(&self, active: bool) -> Value {
        let a = &self.account;
        json!({"id":self.id,"active":active,"planUsageGranted":self.connected()&&self.granted(),
            "sub":a.sub,"chatgptAccountId":a.chatgpt_account_id,"email":a.email,"name":a.name,"planType":a.plan_type,
            "needsReauth":self.needs_reauth,"lastError":self.last_error,
            "expiresAt":timestamp(&self.expires_at).map(iso).unwrap_or_default(),
            "updatedAt":timestamp(&self.updated_at).map(iso).unwrap_or_default()})
    }
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Record {
    pub host_id: String,
    pub active_account_id: String,
    pub accounts: Vec<Account>,
    #[serde(flatten)]
    pub legacy: Account,
}
impl Record {
    pub(super) fn read(path: &Path) -> Result<Self> {
        let m = match fs::symlink_metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Ok(m) => m,
            _ => return Err(Error::Storage),
        };
        if !m.is_file() || m.len() > 4 << 20 {
            return Err(Error::Storage);
        }
        let data = zeroize::Zeroizing::new(fs::read(path).map_err(|_| Error::Storage)?);
        let mut r: Self = serde_json::from_slice(&data).map_err(|_| Error::Storage)?;
        if r.accounts.is_empty() && r.legacy.connected() {
            r.accounts.push(r.legacy.clone())
        }
        let mut ids = std::collections::HashSet::new();
        for (i, acct) in r.accounts.iter_mut().enumerate() {
            if acct.id.is_empty() {
                acct.id = acct.fallback(i)
            }
            if !ids.insert(acct.id.clone()) {
                return Err(Error::Storage);
            }
        }
        r.normalize();
        Ok(r)
    }
    pub(super) fn find(&self, id: &str) -> Option<&Account> {
        self.accounts.iter().find(|a| a.id == id)
    }
    pub(super) fn active(&self) -> Option<&Account> {
        self.find(&self.active_account_id)
    }
    pub(super) fn normalize(&mut self) {
        if self.active().is_none() {
            self.active_account_id = self
                .accounts
                .iter()
                .find(|a| a.usable())
                .or_else(|| self.accounts.first())
                .map(|a| a.id.clone())
                .unwrap_or_default();
        }
        if let Some(a) = self.active() {
            self.legacy = a.clone();
            self.legacy.id.clear();
        }
    }
    pub(super) fn store(&mut self, path: &Path) -> Result<()> {
        self.normalize();
        let mut raw = serde_json::to_value(&*self).map_err(|_| Error::Storage)?;
        // Go time.Time cannot decode the empty string. Missing is the zero
        // time on both backends, including legacy top-level mirrors.
        fn omit(v: &mut Value) {
            for k in ["expiresAt", "earliestRefreshAt", "updatedAt"] {
                if v[k] == "" {
                    v.as_object_mut().unwrap().remove(k);
                }
            }
        }
        omit(&mut raw);
        if let Some(v) = raw["accounts"].as_array_mut() {
            for item in v {
                omit(item)
            }
        }
        let dir = path.parent().ok_or(Error::Storage)?;
        let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|_| Error::Storage)?;
        serde_json::to_writer_pretty(&mut file, &raw).map_err(|_| Error::Storage)?;
        file.write_all(b"\n")
            .and_then(|_| file.as_file().sync_all())
            .map_err(|_| Error::Storage)?;
        if file.as_file().metadata().map_err(|_| Error::Storage)?.len() > 4 << 20 {
            return Err(Error::Storage);
        }
        file.persist(path).map_err(|_| Error::Storage)?;
        Ok(())
    }

    pub(super) fn matching(&self, incoming: &Identity, client: &str) -> Option<usize> {
        let same_org = |a: &Identity| {
            incoming.chatgpt_account_id.is_empty()
                || a.chatgpt_account_id.is_empty()
                || incoming.chatgpt_account_id == a.chatgpt_account_id
        };
        let org = self.accounts.iter().position(|a| {
            !incoming.chatgpt_account_id.is_empty()
                && incoming.chatgpt_account_id == a.account.chatgpt_account_id
                && (a.account.sub.is_empty()
                    || incoming.sub.is_empty()
                    || a.account.sub == incoming.sub)
        });
        org.or_else(|| {
            self.accounts.iter().position(|a| {
                !incoming.sub.is_empty() && a.account.sub == incoming.sub && same_org(&a.account)
            })
        })
        .or_else(|| {
            self.accounts.iter().position(|a| {
                incoming.sub.is_empty()
                    && !incoming.email.is_empty()
                    && a.account.email.eq_ignore_ascii_case(&incoming.email)
                    && same_org(&a.account)
            })
        })
        .or_else(|| {
            self.accounts.iter().position(|a| {
                incoming.sub.is_empty()
                    && incoming.email.is_empty()
                    && !client.is_empty()
                    && a.client_id == client
            })
        })
    }
}
