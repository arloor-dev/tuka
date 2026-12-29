use super::*;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::{Duration, timeout},
};
impl ApiClient {
    pub fn cancel_callback(&self) {
        if let Some(r) = &self.remote
            && let Some(task) = r.callback.lock().unwrap().take()
        {
            task.abort()
        }
    }
    pub(super) async fn bind_callback(&self) -> Result<Option<TcpListener>> {
        if self.remote.is_none() {
            return Ok(None);
        }
        let base = self.endpoint().base_url;
        anyhow::ensure!(
            self.caps().can("manageOAuth")
                && (base.starts_with("https://") || crate::http::is_loopback_uri(&base)),
            "远程授权需要支持 OAuth 的 HTTPS 或 SSH 实例"
        );
        self.cancel_callback();
        Ok(Some(TcpListener::bind("127.0.0.1:0").await?))
    }
    pub(super) fn start_callback(
        &self,
        listener: TcpListener,
        flow: &StartOpenAiOAuthResponse,
    ) -> Result<()> {
        let auth = reqwest::Url::parse(&flow.authorize_url)?;
        let addr = listener.local_addr()?.to_string();
        let expected = format!("http://{addr}/auth/callback");
        let mut state = String::new();
        let mut redirects = 0;
        for (k, v) in auth.query_pairs() {
            if k == "redirect_uri" {
                anyhow::ensure!(v == expected, "授权回调不匹配");
                redirects += 1
            }
            if k == "state" {
                anyhow::ensure!(state.is_empty() && !v.is_empty(), "授权状态不匹配");
                state = v.into_owned()
            }
        }
        anyhow::ensure!(
            redirects == 1
                && !state.is_empty()
                && auth.scheme() == "https"
                && auth.host_str() == Some("auth.openai.com")
                && auth.username().is_empty()
                && auth.password().is_none()
                && auth.port().is_none()
                && auth.fragment().is_none()
                && auth.path() == "/api/accounts/authorize",
            "授权地址不受信任"
        );
        let r = self.remote.as_ref().unwrap();
        let remote = Arc::downgrade(r);
        let endpoint = self.endpoint.clone();
        let id = flow.flow_id.clone();
        let task = tokio::spawn(async move {
            let listen = async move {
                while let Ok((mut socket, _)) = listener.accept().await {
                    let read = async {
                        let mut data = Vec::new();
                        let mut buf = [0u8; 1024];
                        while data.len() < 16384 {
                            let n = socket.read(&mut buf).await.ok()?;
                            if n == 0 {
                                break;
                            }
                            data.extend_from_slice(&buf[..n]);
                            if data.ends_with(b"\r\n\r\n") {
                                return callback_params(&data, &addr, &state);
                            }
                        }
                        None
                    };
                    let Ok(Some(params)) = timeout(Duration::from_secs(3), read).await else {
                        continue;
                    };
                    let Some(remote) = remote.upgrade() else {
                        break;
                    };
                    let api = ApiClient {
                        remote: Some(remote.clone()),
                        endpoint,
                        maintenance: Default::default(),
                        endpoint_epoch: Default::default(),
                        local_async: Default::default(),
                    };
                    let outcome = async {
                        api.request(Method::POST, "/api/chat/auth/openai/complete")
                            .await?
                            .json(&json!({"flowId":id,"params":params}))
                            .send()
                            .await?
                            .error_for_status()?;
                        Ok::<_, anyhow::Error>(())
                    }
                    .await;
                    remote.wake.notify_one();
                    let status = if outcome.is_ok() {
                        "Callback received. Return to Tuka to verify sign-in."
                    } else {
                        "Could not deliver callback. Return to Tuka."
                    };
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Type: text/plain\r\n\r\n{status}"
                    );
                    let _ = socket.write_all(reply.as_bytes()).await;
                    break;
                }
            };
            let _ = timeout(Duration::from_secs(600), listen).await;
        });
        *r.callback.lock().unwrap() = Some(task.abort_handle());
        Ok(())
    }
}

fn callback_params(
    data: &[u8],
    addr: &str,
    state: &str,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    let mut lines = std::str::from_utf8(data).ok()?.lines();
    let path = lines
        .next()?
        .strip_prefix("GET ")?
        .strip_suffix(" HTTP/1.1")?;
    if !path.starts_with("/auth/callback?") || path.contains('#') {
        return None;
    }
    let mut hosts = lines
        .filter_map(|l| l.split_once(':'))
        .filter(|(k, _)| k.trim().eq_ignore_ascii_case("host"));
    if hosts.next()?.1.trim() != addr || hosts.next().is_some() {
        return None;
    }
    let url = reqwest::Url::parse(&format!("http://{addr}{path}")).ok()?;
    let mut params = serde_json::Map::new();
    for (k, v) in url.query_pairs() {
        if matches!(k.as_ref(), "code" | "state" | "client_id" | "error" | "iss")
            && params.insert(k.into_owned(), json!([v])).is_some()
        {
            return None;
        }
    }
    if params.get("state") != Some(&json!([state]))
        || params.contains_key("code") == params.contains_key("error")
    {
        return None;
    }
    Some(params)
}

#[cfg(test)]
#[test]
fn validate_callback_headers_and_query() {
    let addr = "127.0.0.1:1234";
    let callback = |path: &str, host: &str| {
        callback_params(
            format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes(),
            addr,
            "abc",
        )
    };
    let good = "/auth/callback?state=abc&code=sample";
    assert!(callback(good, addr).is_some());
    assert!(callback(good, "other").is_none());
    assert!(callback(good, &format!("{addr}\r\nHost: {addr}")).is_none());
    for bad in [
        "/other?state=abc&code=x",
        "/auth/callback?state=abc&state=abc&code=x",
        "/auth/callback?state=abc&code=x&code=y",
        "/auth/callback?state=wrong&code=x",
        "/auth/callback?state=abc&code=x&error=e",
    ] {
        assert!(callback(bad, addr).is_none())
    }
}
