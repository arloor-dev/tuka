use super::*;
impl Account {
    pub(super) fn update(&mut self, t: &Value) -> Result<()> {
        let at = now();
        if let Some(s) = t["scope"].as_str().filter(|v| !v.trim().is_empty()) {
            self.granted_scopes = s.split_whitespace().map(String::from).collect()
        }
        let value = text(t, "access_token");
        if self.granted() && value.is_empty() {
            return Err(Error::Auth);
        }
        self.access_token = value.into();
        if !text(t, "refresh_token").is_empty() {
            self.refresh_token = text(t, "refresh_token").into()
        }
        if let Some(n) = t["expires_in"].as_i64().filter(|n| *n > 0) {
            self.expires_at = iso(at.checked_add(n).ok_or(Error::Auth)?);
            if self.expires_at.is_empty() {
                return Err(Error::Auth);
            }
        }
        if let Some(n) = t["earliest_refresh_at"]
            .as_f64()
            .map(|n| n as i64)
            .filter(|n| *n > 0)
            .or_else(|| timestamp(text(t, "earliest_refresh_at")))
        {
            self.earliest_refresh_at = iso(n)
        }
        self.needs_reauth = false;
        self.last_error.clear();
        self.updated_at = iso(at);
        Ok(())
    }
    fn valid(&self, at: i64) -> bool {
        !self.access_token.is_empty() && timestamp(&self.expires_at).is_none_or(|t| t > at + 15)
    }
    fn cached(&self, at: i64) -> bool {
        self.valid(at)
            && (timestamp(&self.expires_at).is_none_or(|t| t > at + 300)
                || timestamp(&self.earliest_refresh_at).is_some_and(|t| t > at))
    }
    fn due(&self, at: i64) -> bool {
        self.usable()
            && !self.refresh_token.is_empty()
            && !self.client_id.is_empty()
            && !(timestamp(&self.earliest_refresh_at).is_some_and(|t| t > at)
                && timestamp(&self.expires_at).is_none_or(|t| t > at + 15))
            && (!self.cached(at)
                || timestamp(&self.updated_at).is_some_and(|t| at - t >= 3 * 86400))
    }
}
impl Accounts {
    pub async fn sweep(self: &Arc<Self>) -> Result<()> {
        let ids = self
            .lock()?
            .record
            .accounts
            .iter()
            .filter(|a| a.due(now()))
            .map(|a| a.id.clone())
            .collect::<Vec<_>>();
        for id in ids {
            let _ = self.access(id, None, true).await;
        }
        Ok(())
    }
    async fn access(
        self: &Arc<Self>,
        id: String,
        rejected: Option<String>,
        background: bool,
    ) -> Result<String> {
        let gate = {
            let mut s = self.lock()?;
            let a = s
                .record
                .find(&id)
                .filter(|a| a.usable())
                .ok_or(Error::Auth)?;
            if !background && rejected.is_none() && a.cached(now()) {
                return Ok(a.access_token.clone());
            }
            s.gate(&id)
        };
        let guard = gate.lock_owned().await;
        let target = {
            let state = self.lock()?;
            let a = state
                .record
                .find(&id)
                .filter(|a| a.usable())
                .ok_or(Error::Auth)?;
            if if background {
                !a.due(now())
            } else if let Some(token) = &rejected {
                a.access_token != *token && a.valid(now())
            } else {
                a.cached(now())
            } {
                return Ok(a.access_token.clone());
            }
            if a.refresh_token.is_empty() || a.client_id.is_empty() {
                return Err(Error::Auth);
            }
            a.clone()
        };
        // A cancelled SSE stream must not discard the one replacement
        // refresh token returned by an already started exchange.
        let owner = self.clone();
        tokio::spawn(async move {
            let _guard = guard;
            owner.rotate(target).await
        })
        .await
        .map_err(|_| Error::Storage)?
    }
    async fn rotate(&self, old: Account) -> Result<String> {
        let value = self
            .wire
            .exchange(&[
                ("grant_type", "refresh_token"),
                ("client_id", &old.client_id),
                ("refresh_token", &old.refresh_token),
                ("resource", RESOURCE),
            ])
            .await;
        let mut next = old.clone();
        match value {
            Ok(t) => {
                if text(&t, "access_token").is_empty() {
                    return Err(Error::Transport);
                }
                next.update(&t)?;
                if let Some(id) = t["id_token"].as_str().filter(|s| !s.is_empty())
                    && let Ok(mut a) = self.wire.identity(id, &old.client_id, "").await
                {
                    if !old.account.sub.is_empty() && a.sub != old.account.sub {
                        return Err(Error::Auth);
                    }
                    if a.chatgpt_account_id.is_empty() {
                        a.chatgpt_account_id = old.account.chatgpt_account_id.clone()
                    }
                    next.account = a;
                }
            }
            Err(Error::Auth) => {
                next.needs_reauth = true;
                next.last_error =
                    "当前 ChatGPT 订阅授权已失效，请在桌面端设置中重新登录或切换其他账号".into();
                next.updated_at = iso(now());
            }
            Err(e) => return Err(e),
        }
        let mut state = self.lock()?;
        let mut r = state.record.clone();
        let target = r
            .accounts
            .iter_mut()
            .find(|a| a.id == old.id)
            .ok_or(Error::Cancelled)?;
        if target.refresh_token != old.refresh_token
            || target.client_id != old.client_id
            || target.access_token != old.access_token
            || target.updated_at != old.updated_at
        {
            return Err(Error::Conflict);
        }
        let result = if next.usable() {
            Ok(next.access_token.clone())
        } else {
            Err(Error::Auth)
        };
        *target = next;
        self.commit(&mut state, r)?;
        if result.is_err() {
            self.changed.notify_one()
        }
        result
    }
}
#[async_trait]
impl Credentials for Slot {
    fn binding(&self) -> Option<&str> {
        Some(&self.id)
    }
    async fn token(&self) -> Result<String> {
        self.owner.access(self.id.clone(), None, false).await
    }
    async fn refresh(&self, rejected: &str) -> Result<Option<String>> {
        self.owner
            .access(self.id.clone(), Some(rejected.to_owned()), false)
            .await
            .map(Some)
    }
}
