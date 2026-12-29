use super::*;
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use std::collections::BTreeMap;
use subtle::ConstantTimeEq;
const DYNAMIC: &str = "dynamic_agent_client";

#[derive(Clone)]
pub(super) struct Pending {
    pub id: String,
    pub target: String,
    pub until: i64,
    pub done: CancellationToken,
    remote: bool,
    redirect: String,
    verifier: String,
    nonce: String,
    state: String,
    client: String,
    exchanging: bool,
}
fn random(n: usize) -> Result<String> {
    let mut buf = vec![0; n];
    SystemRandom::new()
        .fill(&mut buf)
        .map_err(|_| Error::Config)?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}
fn valid_client(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 200
        && id != DYNAMIC
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}
pub type Parameters = BTreeMap<String, Vec<String>>;
fn single<'a>(q: &'a Parameters, name: &str) -> Result<&'a str> {
    match q.get(name).map(Vec::as_slice) {
        None => Ok(""),
        Some([s]) => Ok(s.trim()),
        _ => Err(Error::Input),
    }
}
impl Accounts {
    pub async fn start(
        &self,
        port: u16,
        remote: bool,
        add: bool,
        target: &str,
    ) -> Result<(Value, CancellationToken)> {
        if port == 0 || remote && port < 1024 {
            return Err(Error::Input);
        }
        let ep = self.wire.endpoints().await;
        let mut state = self.lock()?;
        let mut r = state.record.clone();
        if r.host_id.is_empty() {
            r.host_id = format!("urn:uuid:{}", Uuid::new_v4())
        }
        let prev = if add {
            None
        } else if !target.is_empty() {
            Some(r.find(target).ok_or(Error::Input)?)
        } else {
            r.active()
        };
        let client = prev.map(|a| a.client_id.clone()).unwrap_or_else(|| {
            if !add && r.accounts.is_empty() {
                r.legacy.client_id.clone()
            } else {
                String::new()
            }
        });
        if !client.is_empty() && !valid_client(&client) {
            return Err(Error::Config);
        }
        let f = Pending {
            id: Uuid::new_v4().to_string(),
            target: prev.map(|a| a.id.clone()).unwrap_or_default(),
            until: now() + 300,
            remote,
            redirect: format!("http://127.0.0.1:{port}/auth/callback"),
            verifier: random(32)?,
            nonce: random(24)?,
            state: random(24)?,
            client,
            done: CancellationToken::new(),
            exchanging: false,
        };
        let mut url = reqwest::Url::parse(&ep.authorize).map_err(|_| Error::Config)?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("response_type", "code")
                .append_pair("redirect_uri", &f.redirect)
                .append_pair(
                    "scope",
                    &format!("openid profile email offline_access resource.invoke {PLAN}"),
                )
                .append_pair("resource", RESOURCE)
                .append_pair(
                    "code_challenge",
                    &URL_SAFE_NO_PAD.encode(Sha256::digest(&f.verifier)),
                )
                .append_pair("code_challenge_method", "S256")
                .append_pair("state", &f.state)
                .append_pair("nonce", &f.nonce)
                .append_pair("ext_agent_host_id", &r.host_id);
            if f.client.is_empty() {
                q.append_pair("client_id", DYNAMIC)
                    .append_pair("agent_name_hint", "Tuka");
                if add && !r.accounts.is_empty() {
                    q.append_pair("prompt", "login");
                }
            } else {
                q.append_pair("client_id", &f.client);
                if let Some(a) = prev {
                    if !a.account.email.is_empty() {
                        q.append_pair("login_hint", &a.account.email);
                    }
                    if !a.granted() || a.needs_reauth {
                        q.append_pair("prompt", "consent");
                    }
                }
            }
        }
        if state.record.host_id.is_empty() {
            self.commit(&mut state, r)?
        }
        state.stop();
        let payload = json!({"flowId":f.id,"authorizeUrl":url.as_str(),"expiresAt":iso(f.until)});
        let done = f.done.clone();
        state.pending = Some(f);
        state.error.clear();
        Ok((payload, done))
    }
    pub fn expire(&self, id: &str) -> Result<()> {
        let mut state = self.lock()?;
        if state.pending.as_ref().is_some_and(|p| p.id == id) {
            state.stop();
            state.error = "登录请求已过期，请重试".into();
        }
        Ok(())
    }
    pub async fn complete(&self, id: &str, remote: bool, q: Parameters) -> Result<()> {
        let f = {
            let mut state = self.lock()?;
            let f = state
                .pending
                .as_mut()
                .filter(|p| p.id == id && p.remote == remote && p.until >= now() && !p.exchanging)
                .ok_or(Error::Conflict)?;
            let got = single(&q, "state")?;
            if !bool::from(f.state.as_bytes().ct_eq(got.as_bytes())) {
                return Err(Error::Denied);
            }
            f.exchanging = true;
            f.clone()
        };
        let result = self.finish_login(&f, &q).await;
        let mut state = self.lock()?;
        if state.pending.as_ref().is_some_and(|p| p.id == id) {
            state.stop();
            if result.is_err() {
                state.error = "登录未完成，请重新授权".into()
            }
        }
        result
    }
    async fn finish_login(&self, f: &Pending, q: &Parameters) -> Result<()> {
        if !single(q, "error")?.is_empty() {
            return Err(Error::Auth);
        }
        let code = single(q, "code")?;
        let mut client = single(q, "client_id")?;
        if client.is_empty() {
            client = &f.client
        }
        if code.is_empty() || !valid_client(client) || !f.client.is_empty() && client != f.client {
            return Err(Error::Input);
        }
        let gate = {
            let mut state = self.lock()?;
            if !state.pending.as_ref().is_some_and(|p| p.id == f.id) {
                return Err(Error::Cancelled);
            }
            if state.record.accounts.is_empty() && state.record.legacy.client_id != client {
                let mut next = state.record.clone();
                next.legacy.client_id = client.into();
                self.commit(&mut state, next)?;
            }
            state.gate(&f.target)
        };
        let _guard = gate.lock().await;
        let token = self
            .wire
            .exchange(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", &f.redirect),
                ("client_id", client),
                ("code_verifier", &f.verifier),
                ("resource", RESOURCE),
            ])
            .await?;
        let mut incoming = Account {
            client_id: client.into(),
            ..Default::default()
        };
        if !text(&token, "id_token").is_empty() {
            incoming.account = self
                .wire
                .identity(text(&token, "id_token"), client, &f.nonce)
                .await?;
        }
        incoming.update(&token)?;
        if !incoming.granted() {
            incoming.last_error = format!("已完成登录，但未授予 ChatGPT 订阅额度使用权限（{PLAN}）")
        }
        let mut state = self.lock()?;
        if !state
            .pending
            .as_ref()
            .is_some_and(|p| p.id == f.id && p.until >= now())
        {
            return Err(Error::Cancelled);
        }
        let mut r = state.record.clone();
        let idx = r
            .matching(&incoming.account, client)
            .or_else(|| r.accounts.iter().position(|a| a.id == f.target));
        if let Some(i) = idx {
            let old = &r.accounts[i];
            incoming.id = old.id.clone();
            if incoming.account.chatgpt_account_id.is_empty() {
                incoming.account.chatgpt_account_id = old.account.chatgpt_account_id.clone()
            }
            r.active_account_id = incoming.id.clone();
            r.accounts[i] = incoming;
        } else {
            incoming.id = Uuid::new_v4().to_string();
            r.active_account_id = incoming.id.clone();
            r.accounts.push(incoming);
        }
        self.commit(&mut state, r)?;
        state.stop();
        state.error.clear();
        Ok(())
    }
}
