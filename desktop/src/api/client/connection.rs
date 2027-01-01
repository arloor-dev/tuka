use super::*;
use crate::targets::{Capabilities, DirectoryPage, Remote, TargetHealth, TargetHealthStatus};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, Weak, atomic::Ordering::SeqCst},
    time::{Duration, Instant},
};

pub(super) fn certificate_error(e: &reqwest::Error) -> bool {
    let mut source = std::error::Error::source(e);
    while let Some(cause) = source {
        let message = cause.to_string();
        if message.to_ascii_lowercase().contains("certificate") || message.contains("证书") || message.contains("公钥不匹配") {
            return true;
        }
        source = cause.source();
    }
    false
}

pub(crate) fn format_probe_transport_error(
    e: &reqwest::Error,
    is_relay: bool,
    is_ssh: bool,
) -> String {
    if e.is_timeout() {
        "实例响应超时".into()
    } else if certificate_error(e) {
        "TLS 证书校验失败，请检查证书和域名".into()
    } else if is_relay && !e.is_connect() {
        "中继连接中断，请稍后刷新".into()
    } else if is_relay {
        "目标实例离线或中继隧道未连接".into()
    } else if is_ssh {
        "SSH 已连接，但无法访问远端 tukad，请检查监听端口".into()
    } else {
        "无法连接实例，请检查服务端口、代理和 TLS 证书".into()
    }
}

pub(crate) async fn parse_probe_response(
    target_key: String,
    resp: reqwest::Response,
    started: Instant,
    is_relay: bool,
    expected_instance_id: &str,
) -> TargetHealth {
    let status_code = resp.status().as_u16();
    let latency_ms = started.elapsed().as_millis().max(1) as u64;
    match status_code {
        401 => TargetHealth {
            target_key,
            status: TargetHealthStatus::AuthError,
            latency_ms: Some(latency_ms),
            error: Some(if is_relay {
                "401：设备授权已撤销或配对码已过期，请编辑实例并重新配对".into()
            } else {
                "401：Token 无效或已过期，请编辑实例重新填写".into()
            }),
        },
        403 => TargetHealth {
            target_key,
            status: TargetHealthStatus::AuthError,
            latency_ms: Some(latency_ms),
            error: Some("403：实例拒绝访问".into()),
        },
        200 => match ApiClient::check_json::<Capabilities>(resp).await {
            Ok(caps) if caps.mode.is_empty() => TargetHealth {
                target_key,
                status: TargetHealthStatus::Offline,
                latency_ms: Some(latency_ms),
                error: Some("服务不兼容".into()),
            },
            Ok(caps)
                if !expected_instance_id.is_empty() && caps.instance_id != expected_instance_id =>
            {
                TargetHealth {
                    target_key,
                    status: TargetHealthStatus::Offline,
                    latency_ms: Some(latency_ms),
                    error: Some("实例身份已变化，请添加为新实例".into()),
                }
            }
            Ok(_) => TargetHealth {
                target_key,
                status: TargetHealthStatus::Online,
                latency_ms: Some(latency_ms),
                error: None,
            },
            Err(err) => TargetHealth {
                target_key,
                status: TargetHealthStatus::Offline,
                latency_ms: Some(latency_ms),
                error: Some(err.to_string()),
            },
        },
        s => TargetHealth {
            target_key,
            status: TargetHealthStatus::Offline,
            latency_ms: Some(latency_ms),
            error: Some(format!("能力探测失败 HTTP {s}")),
        },
    }
}

// Logical resources never carry credentials or SSH ports. Only the image cache
// accepts this scheme; ordinary GPUI HTTP requests cannot inherit instance auth.
struct ImageRoute {
    remote: Weak<Remote>,
    endpoint: Weak<RwLock<DaemonEndpoint>>,
    rt: tokio::runtime::Handle,
}
static ROUTES: LazyLock<Mutex<HashMap<String, ImageRoute>>> = LazyLock::new(Default::default);
pub(crate) async fn image_bytes(source: &str, max_edge: Option<u32>) -> Result<PreviewImage> {
    let url = reqwest::Url::parse(source)?;
    let (api, rt) = {
        let routes = ROUTES.lock().unwrap();
        let route = routes
            .get(url.host_str().unwrap_or_default())
            .context("实例已关闭")?;
        (
            ApiClient {
                remote: Some(route.remote.upgrade().context("实例已关闭")?),
                endpoint: route.endpoint.upgrade().context("实例已关闭")?,
                maintenance: Default::default(),
                endpoint_epoch: Default::default(),
                local_async: Default::default(),
            },
            route.rt.clone(),
        )
    };
    let source = source.to_owned();
    // Dropping a bare JoinHandle detaches the download after the cache has
    // released its fetch permit (session switch, cancelled prewarm, etc.).
    let download = rt.spawn(async move { api.preview_bytes(&source, max_edge).await });
    crate::http::AbortOnDrop(download).await?
}
impl ApiClient {
    pub fn identity(&self) -> String {
        let id = self.caps().instance_id;
        if !id.is_empty() {
            return id;
        }
        self.remote
            .as_ref()
            .map(|r| {
                format!(
                    "legacy:{}",
                    serde_json::to_string(&r.profile.transport).unwrap_or_default()
                )
            })
            .unwrap_or_default()
    }
    pub fn generation(&self) -> u64 {
        self.remote
            .as_ref()
            .map_or(0, |r| r.generation.load(SeqCst))
    }
    pub fn remote_id(&self) -> &str {
        self.remote
            .as_ref()
            .map_or("local", |r| r.profile.id.as_str())
    }
    pub fn label(&self) -> String {
        self.remote
            .as_ref()
            .map_or_else(|| "本机".to_string(), |r| r.profile.label())
    }
    pub fn caps(&self) -> Capabilities {
        self.remote
            .as_ref()
            .map(|r| r.caps.read().unwrap().clone())
            .unwrap_or_default()
    }
    pub fn online(&self) -> bool {
        self.remote.as_ref().is_none_or(|r| r.online.load(SeqCst))
    }
    pub fn media(&self, path: &str) -> String {
        format!("tuka-image://{}{path}", self.remote_id())
    }
    async fn build_request(
        &self,
        method: Method,
        path: &str,
        admin: bool,
        probe: bool,
    ) -> Result<ApiRequest> {
        anyhow::ensure!(
            path.starts_with("/api/chat/")
                && !path
                    .split('?')
                    .next()
                    .unwrap_or_default()
                    .split('/')
                    .any(|s| matches!(s, "." | "..")),
            "无效的实例 API 路径"
        );
        let lease = if self.remote.is_none() {
            Some(self.maintenance.clone().read_owned().await)
        } else {
            None
        };
        let generation = self.generation();
        let ep = self.endpoint();
        let url = format!("{}{path}", ep.base_url);
        let builder = || {
            Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(10))
                .read_timeout(Duration::from_secs(65))
        };
        let Some(remote) = &self.remote else {
            static HTTP: LazyLock<Client> = LazyLock::new(|| {
                Client::builder()
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .unwrap()
            });
            let mut req = HTTP.request(method, url);
            if !ep.token.is_empty() {
                req = req.bearer_auth(ep.token)
            }
            let inner = if ep.managed {
                req
            } else {
                req.header("X-Tuka-User-ID", "local")
            };
            return Ok(ApiRequest { inner, lease });
        };
        anyhow::ensure!(!remote.closed.load(SeqCst), "实例已关闭");
        // Global SSE may be reconnecting while the HTTP transport still works.
        // Permit only teardown, preserving the generation and instance guards.
        let cleanup = method == Method::DELETE && path.starts_with("/api/chat/terminals/");
        anyhow::ensure!(
            probe || cleanup || remote.online.load(SeqCst),
            "实例离线，请重连后再试"
        );
        if let Some(t) = remote.tunnel.lock().await.as_mut() {
            anyhow::ensure!(t.alive(), "SSH 转发已断开")
        }
        let (http, url) = if let Some(relay) = &remote.relay {
            (relay.http.clone(), format!("{}{path}", relay.origin))
        } else {
            anyhow::ensure!(
                !crate::relay_transport::is_credential(&ep.token),
                "加密中继连接已关闭"
            );
            (remote.pool.get(&url, builder).await?, url)
        };
        anyhow::ensure!(
            probe || (generation == self.generation() && (cleanup || self.online())),
            "连接已变更，请刷新"
        );
        let mut req = http.request(method, url);
        if remote.relay.is_some() {
            req = req.header("X-Tuka-Client", "Desktop");
        }
        let route = path.split('?').next().unwrap_or_default();
        let terminal_stream = route
            .strip_prefix("/api/chat/terminals/")
            .and_then(|tail| tail.strip_suffix("/stream"))
            .is_some_and(|id| !id.is_empty() && !id.contains('/'));
        if !terminal_stream && !matches!(route, "/api/chat/run_sse" | "/api/chat/events") {
            req = req.timeout(if probe {
                Duration::from_secs(12)
            } else {
                Duration::from_secs(45)
            });
        }
        let caps = self.caps();
        if !probe && !caps.instance_id.is_empty() {
            req = req.header("Tuka-Expected-Instance", caps.instance_id);
        }
        let direct_admin = admin && remote.relay.is_none();
        if direct_admin {
            let mut value =
                reqwest::header::HeaderValue::from_str(&format!("Tuka-Instance {}", ep.token))?;
            value.set_sensitive(true);
            req = req.header(reqwest::header::AUTHORIZATION, value)
        } else {
            req = req.bearer_auth(ep.token)
        }
        Ok(ApiRequest { inner: req, lease })
    }
    pub(super) async fn request(&self, method: Method, path: &str) -> Result<ApiRequest> {
        let route = path.split('?').next().unwrap_or_default();
        let permission = match path
            .strip_prefix("/api/chat/")
            .and_then(|s| s.split(['/', '?']).next())
        {
            Some("settings" | "feishu") => "editSettings",
            Some("auth") => "manageOAuth",
            Some("remote") => "manageRemoteAccess",
            Some("weixin") => "manageWeixin",
            Some("instance") => "restartEngine",
            Some("terminals") => "useTerminal",
            Some("workspace")
                if matches!(
                    route,
                    "/api/chat/workspace/directories" | "/api/chat/workspace/file"
                ) =>
            {
                "browseDirectories"
            }
            _ => "",
        };
        let admin = !permission.is_empty() && self.caps().can(permission);
        self.build_request(method, path, admin, false).await
    }
    pub async fn capabilities(&self, admin: bool) -> Result<Capabilities> {
        let is_relay = self.remote.as_ref().is_some_and(|r| r.relay.is_some());
        let is_ssh = self
            .remote
            .as_ref()
            .is_some_and(|r| matches!(r.profile.transport, crate::targets::Transport::Ssh { .. }));
        let resp = self
            .build_request(Method::GET, "/api/chat/capabilities", admin, true)
            .await?
            .send()
            .await
            .map_err(|e| anyhow!(format_probe_transport_error(&e, is_relay, is_ssh)))?;
        match resp.status().as_u16() {
            401 => {
                if is_relay {
                    anyhow::bail!("401：设备授权已撤销或配对码已过期，请编辑实例并重新配对")
                }
                anyhow::bail!("401：请编辑实例并重新输入 Token")
            }
            403 => anyhow::bail!("403：实例拒绝访问"),
            200 => {}
            s => anyhow::bail!("能力探测失败 HTTP {s}"),
        }
        let caps: Capabilities = Self::check_json(resp).await?;
        anyhow::ensure!(!caps.mode.is_empty(), "服务不兼容");
        Ok(caps)
    }

    pub async fn probe_health(&self, target_key: String, timeout: Duration) -> TargetHealth {
        let is_relay = self.remote.as_ref().is_some_and(|r| r.relay.is_some());
        let is_ssh = self
            .remote
            .as_ref()
            .is_some_and(|r| matches!(r.profile.transport, crate::targets::Transport::Ssh { .. }));
        let expected = self
            .remote
            .as_ref()
            .map(|r| r.profile.expected.clone())
            .unwrap_or_default();
        let req = match self
            .build_request(Method::GET, "/api/chat/capabilities", false, true)
            .await
        {
            Ok(req) => req.timeout(timeout),
            Err(err) => {
                return TargetHealth {
                    target_key,
                    status: TargetHealthStatus::Offline,
                    latency_ms: None,
                    error: Some(err.to_string()),
                };
            }
        };
        let started = Instant::now();
        match tokio::time::timeout(timeout, req.send()).await {
            Ok(Ok(resp)) => {
                parse_probe_response(target_key, resp, started, is_relay, &expected).await
            }
            Ok(Err(err)) => TargetHealth {
                target_key,
                status: TargetHealthStatus::Offline,
                latency_ms: None,
                error: Some(format_probe_transport_error(&err, is_relay, is_ssh)),
            },
            Err(_) => TargetHealth {
                target_key,
                status: TargetHealthStatus::Offline,
                latency_ms: None,
                error: Some("实例响应超时".into()),
            },
        }
    }
    pub fn close_remote(&self) {
        self.cancel_callback();
        if let Some(r) = &self.remote {
            r.closed.store(true, SeqCst);
            r.online.store(false, SeqCst);
            r.close.notify_waiters();
            if let Ok(mut guard) = r.tunnel.try_lock() {
                guard.take();
            }
        }
    }

    pub(crate) fn requires_explicit_retry(message: &str) -> bool {
        ["401", "403", "身份已变化", "主机密钥", "证书校验", "不兼容"]
            .iter()
            .any(|reason| message.contains(reason))
    }

    pub async fn watch_remote_events(
        &self,
        remote: &Remote,
        tx: async_channel::Sender<GlobalEvent>,
    ) {
        let stream = async {
            loop {
                let _ = self
                    .subscribe_global_events(tx.clone(), cfg!(any(target_os = "macos", windows)))
                    .await;
                remote.online.store(false, SeqCst);
                let _ = tx
                    .send(GlobalEvent {
                        event_type: "global_disconnected".into(),
                        payload: Value::Null,
                        timestamp: String::new(),
                        received_at: std::time::Instant::now(),
                    })
                    .await;
                let mut delay = 1;
                let mut blocked = false;
                loop {
                    if blocked {
                        remote.retry.notified().await;
                    } else {
                        let jitter = rand::random::<u64>() % 500;
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_millis(delay * 1000 + jitter)) => {},
                            _ = remote.retry.notified() => {},
                        }
                    }
                    let Err(error) = self.validate_target().await else {
                        break;
                    };
                    let msg = error.to_string();
                    blocked = Self::requires_explicit_retry(&msg);
                    let _ = tx
                        .send(GlobalEvent {
                            event_type: "connection_error".into(),
                            payload: json!(msg),
                            timestamp: String::new(),
                            received_at: std::time::Instant::now(),
                        })
                        .await;
                    delay = (delay * 2).min(30);
                }
            }
        };
        let closed = remote.close.notified();
        if remote.closed.load(SeqCst) {
            return;
        }
        tokio::select! {
            _ = closed => {},
            _ = stream => {},
        }
    }

    pub async fn validate_target(&self) -> Result<()> {
        let r = self.remote.as_ref().context("非远程实例")?;
        let _guard = r.dial_lock.lock().await;
        anyhow::ensure!(!r.closed.load(SeqCst), "实例已关闭");
        {
            let mut tunnel = r.tunnel.lock().await;
            if tunnel.as_mut().is_some_and(|t| !t.alive()) {
                r.online.store(false, SeqCst);
                let (url, t) = r.profile.dial().await?;
                *tunnel = t;
                self.endpoint.write().unwrap().base_url = url;
            }
        }
        let mut c = self.capabilities(false).await?;
        let old = self.caps();
        for expected in [&r.profile.expected, &old.instance_id] {
            anyhow::ensure!(
                expected.is_empty() || expected == &c.instance_id,
                "实例身份已变化，请添加为新实例"
            )
        }
        if r.relay.is_none() {
            c.permissions.clear();
            if c.features.get("instanceManagementV1") == Some(&true)
                && let Ok(managed) = self.capabilities(true).await
            {
                anyhow::ensure!(
                    managed.instance_id == c.instance_id && managed.boot_id == c.boot_id,
                    "实例身份已变化"
                );
                c = managed;
            }
        }
        let resp = self
            .build_request(Method::GET, "/api/chat/models", false, true)
            .await?
            .send()
            .await
            .context("读取模型失败")?;
        let _: ModelsResponse = Self::check_json(resp).await?;
        anyhow::ensure!(!r.closed.load(SeqCst), "实例已关闭");
        if old.boot_id != c.boot_id || !self.online() {
            r.generation.fetch_add(1, SeqCst);
        }
        *r.caps.write().unwrap() = c;
        r.online.store(true, SeqCst);
        let mut routes = ROUTES.lock().unwrap();
        routes.retain(|_, v| v.remote.strong_count() > 0);
        routes.insert(
            r.profile.id.clone(),
            ImageRoute {
                remote: Arc::downgrade(r),
                endpoint: Arc::downgrade(&self.endpoint),
                rt: tokio::runtime::Handle::current(),
            },
        );
        Ok(())
    }
    pub async fn directories(&self, path: &str, cursor: &str) -> Result<DirectoryPage> {
        let route = format!("/api/chat/workspace/directories?path={}&cursor={}", url_encode(path), url_encode(cursor));
        self.read_json(&route, None).await
    }
    pub async fn restart_engine(&self) -> Result<()> {
        let c = self.caps();
        anyhow::ensure!(
            c.can("restartEngine") && !c.boot_id.is_empty() && !c.instance_id.is_empty(),
            "请在目标机器的服务管理器中重启引擎"
        );
        let response = self
            .request(Method::POST, "/api/chat/instance/restart")
            .await?
            .json(&json!({"requestId":crate::targets::id(),"expectedBootId":c.boot_id}))
            .send()
            .await;
        if let Ok(res) = response
            && res.status() != 202
        {
            if res.status() == 409 {
                anyhow::bail!("引擎忙或已重启，请刷新后重试")
            }
            anyhow::bail!("重启被拒绝：{}", res.status())
        }
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                if self.validate_target().await.is_ok() {
                    let new = self.caps();
                    if new.instance_id == c.instance_id
                        && !new.boot_id.is_empty()
                        && c.boot_id != new.boot_id
                        && new.can("editSettings")
                        && self.get_settings().await.is_ok()
                    {
                        return;
                    }
                }
            }
        })
        .await
        .context("重启结果未确认，请重新连接或在目标机器检查服务")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        sidecar::SidecarManager,
        targets::{Profile, Transport, id},
    };
    #[tokio::test]
    async fn remote_projects_retry_transient_error_only() -> Result<()> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let profile = Profile {
            id: id(),
            name: "test".into(),
            transport: Transport::Direct(format!("http://{}", listener.local_addr()?)),
            background: Default::default(),
            expected: "test-instance".into(),
        };
        let server = tokio::spawn(async move {
            for (path, status, body) in [
                (
                    "capabilities",
                    "200 OK",
                    r#"{"mode":"desktop","instanceId":"test-instance"}"#,
                ),
                ("models", "200 OK", "{}"),
                ("projects", "503 Unavailable", "{}"),
                (
                    "projects",
                    "200 OK",
                    r#"{"projects":[{"id":"a","name":"A","roots":["/a"],"updatedAt":""},{"id":"b","name":"B","roots":["/b"],"updatedAt":""}]}"#,
                ),
                ("projects", "403 Forbidden", "{}"),
                ("projects", "200 OK", r#"{"projects":[]}"#),
            ] {
                let (socket, _) = listener.accept().await?;
                let mut conn = BufReader::new(socket);
                let mut line = String::new();
                conn.read_line(&mut line).await?;
                assert_eq!(line, format!("GET /api/chat/{path} HTTP/1.1\r\n"));
                loop {
                    line.clear();
                    if conn.read_line(&mut line).await? == 0 || line == "\r\n" {
                        break;
                    }
                }
                let response = format!(
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                conn.get_mut().write_all(response.as_bytes()).await?;
            }
            Ok::<_, std::io::Error>(())
        });
        let api = profile.connect(id()).await?;
        let projects = api.list_projects().await?;
        assert_eq!(
            projects.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert!(
            api.list_projects()
                .await
                .unwrap_err()
                .to_string()
                .contains("403")
        );
        assert!(api.list_projects().await?.is_empty());
        server.await??;
        Ok(())
    }

    #[tokio::test]
    async fn probe_health_reports_online_latency_auth_mismatch_and_offline() -> Result<()> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base_url = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move {
            for (delay_ms, status, body) in [
                (
                    15u64,
                    "200 OK",
                    r#"{"mode":"desktop","instanceId":"inst-1"}"#,
                ),
                (0, "401 Unauthorized", r#"{"error":"unauthorized"}"#),
                (0, "403 Forbidden", r#"{"error":"forbidden"}"#),
                (
                    0,
                    "200 OK",
                    r#"{"mode":"desktop","instanceId":"inst-wrong"}"#,
                ),
                (0, "503 Service Unavailable", r#"{}"#),
                (
                    5,
                    "200 OK",
                    r#"{"mode":"desktop","instanceId":"inst-1"}"#,
                ),
            ] {
                let (socket, _) = listener.accept().await?;
                let mut conn = BufReader::new(socket);
                let mut line = String::new();
                conn.read_line(&mut line).await?;
                assert_eq!(line, "GET /api/chat/capabilities HTTP/1.1\r\n");
                loop {
                    line.clear();
                    if conn.read_line(&mut line).await? == 0 || line == "\r\n" {
                        break;
                    }
                }
                if delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
                let response = format!(
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                conn.get_mut().write_all(response.as_bytes()).await?;
            }
            Ok::<_, std::io::Error>(())
        });

        let profile = Profile {
            id: id(),
            name: "lab".into(),
            transport: Transport::Direct(base_url.clone()),
            background: Default::default(),
            expected: "inst-1".into(),
        };
        let token = id();

        // 1. Disconnected direct probe -> Online with measured latency >= 10ms
        let online = profile
            .probe_health_with_token(token.clone(), Duration::from_secs(4), false)
            .await;
        assert_eq!(online.status, TargetHealthStatus::Online);
        assert!(online.latency_ms.is_some_and(|ms| ms >= 10));
        assert!(online.error.is_none());

        // 2. 401 -> AuthError
        let auth401 = profile
            .probe_health_with_token(token.clone(), Duration::from_secs(4), false)
            .await;
        assert_eq!(auth401.status, TargetHealthStatus::AuthError);
        assert!(auth401.error.as_deref().is_some_and(|e| e.contains("401")));

        // 3. 403 -> AuthError
        let auth403 = profile
            .probe_health_with_token(token.clone(), Duration::from_secs(4), false)
            .await;
        assert_eq!(auth403.status, TargetHealthStatus::AuthError);
        assert!(auth403.error.as_deref().is_some_and(|e| e.contains("403")));

        // 4. Instance ID mismatch -> Offline with identity warning
        let mismatch = profile
            .probe_health_with_token(token.clone(), Duration::from_secs(4), false)
            .await;
        assert_eq!(mismatch.status, TargetHealthStatus::Offline);
        assert!(
            mismatch
                .error
                .as_deref()
                .is_some_and(|e| e.contains("实例身份已变化"))
        );

        // 5. 503 -> Offline with HTTP status
        let http503 = profile
            .probe_health_with_token(token.clone(), Duration::from_secs(4), false)
            .await;
        assert_eq!(http503.status, TargetHealthStatus::Offline);
        assert!(http503.error.as_deref().is_some_and(|e| e.contains("503")));

        // 6. Local ApiClient::probe_health -> Online with latency
        let local_api = ApiClient::new(DaemonEndpoint {
            base_url: base_url.clone(),
            token: token.clone(),
            data_dir: String::new(),
            managed: true,
        });
        let local_res = local_api
            .probe_health(
                crate::targets::local_health_key(&base_url),
                Duration::from_secs(4),
            )
            .await;
        assert_eq!(local_res.status, TargetHealthStatus::Online);
        assert!(local_res.latency_ms.is_some_and(|ms| ms >= 1));

        // 7. Disconnected SSH without allow_ssh_dial -> Disconnected immediately
        let ssh_profile = Profile {
            id: id(),
            name: "ssh-box".into(),
            transport: Transport::Ssh {
                host: "example.invalid".into(),
                port: None,
                service: 18789,
            },
            background: Default::default(),
            expected: String::new(),
        };
        let ssh_res = ssh_profile
            .probe_health_with_token(token, Duration::from_secs(4), false)
            .await;
        assert_eq!(ssh_res.status, TargetHealthStatus::Disconnected);
        assert!(ssh_res.latency_ms.is_none());

        // 8. Empty token -> NeedsAuth
        let empty_tok = profile
            .probe_health_with_token(String::new(), Duration::from_secs(4), false)
            .await;
        assert_eq!(empty_tok.status, TargetHealthStatus::NeedsAuth);

        server.await??;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn real_remote_terminal_round_trip() -> Result<()> {
        if crate::sidecar::resolve_daemon_binary().is_err() {
            eprintln!("requires a built tukad");
            return Ok(());
        }
        remote_pty(None).await
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires isolated HOME and an explicit local TUKA_DAEMON_BIN"]
    async fn real_remote_terminal_latency() -> Result<()> {
        anyhow::ensure!(std::env::var_os("TUKA_DAEMON_BIN").is_some());
        for rtt in [0, 80, 150] {
            remote_pty(Some(rtt)).await?;
        }
        Ok(())
    }

    // Small, isolated HTTP writes: delay both directions, including the
    // independent output stream. Never inspect/log the forwarded data.
    async fn relay_delayed(
        mut from: tokio::net::tcp::OwnedReadHalf,
        mut to: tokio::net::tcp::OwnedWriteHalf,
        delay: Duration,
    ) -> std::io::Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut buf = [0; 16384];
        loop {
            let n = from.read(&mut buf).await?;
            if n == 0 {
                return to.shutdown().await;
            }
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            to.write_all(&buf[..n]).await?;
        }
    }

    async fn remote_pty(rtt: Option<u64>) -> Result<()> {
        use crate::terminal::{Group, LaunchTarget, Manager, Status, emulator::TEST_SIZE};
        use tokio::time::{sleep, timeout};

        let root = std::env::temp_dir().join(format!("remote-pty-{}", id()));
        let data = root.join("data");
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&data)?;
        std::fs::create_dir_all(&workspace)?;
        let addr = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
        let key = id() + &id();
        std::fs::write(
            data.join("config.json"),
            serde_json::to_vec(&json!({
                "workspaceDir":workspace,
                "remoteAccess":{"enabled":true, "addr":addr.to_string(), "token":key, "allowRemoteTerminal":true}
            }))?,
        )?;
        let daemon = SidecarManager::start_managed_for_test(&data).context("start test sidecar")?;
        let result = timeout(Duration::from_secs(30), async {
            let mut proxy = tokio::task::JoinSet::new();
            let addr = if let Some(ms) = rtt {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
                let endpoint = listener.local_addr()?;
                let delay = Duration::from_millis(ms / 2);
                proxy.spawn(async move {
                    let mut streams = tokio::task::JoinSet::new();
                    while let Ok((client, _)) = listener.accept().await {
                        let (read, write) = client.into_split();
                        let (up, down) = tokio::net::TcpStream::connect(addr).await.unwrap().into_split();
                        streams.spawn(relay_delayed(read, down, delay));
                        streams.spawn(relay_delayed(up, write, delay));
                    }
                });
                endpoint
            } else {
                addr
            };
            let profile = Profile {
                id: id(),
                name: "PTY".into(),
                transport: Transport::Direct(format!("http://{addr}")),
                background: Default::default(),
                expected: String::new(),
            };
            let api = profile.connect(key.clone()).await?;
            let caps = api.caps();
            assert!(caps.can("useTerminal") && caps.features["remoteTerminalV2"]);
            for (path, stream) in [
                ("terminals", false),
                ("terminals/id/stream?afterSeq=32", true),
                ("terminals/id/stream", true),
                ("terminals/id/input", false),
                ("terminals/id/resize?x=1", false),
                ("terminals/id/stream/extra", false),
            ] {
                let req = api
                    .request(Method::GET, &format!("/api/chat/{path}"))
                    .await?
                    .build()?;
                assert_eq!(
                    req.timeout().copied(),
                    (!stream).then_some(Duration::from_secs(45))
                );
                assert_eq!(req.headers()["Tuka-Expected-Instance"], caps.instance_id);
                assert!(req.headers()["authorization"] == format!("Tuka-Instance {key}"));
            }
            let list = api.list_terminals().await?;
            assert_eq!(
                (list.limits.max_live, list.limits.max_per_workspace),
                (16, 16)
            );
            assert!(list.terminals.is_empty());
            let cwd = workspace.to_string_lossy().into_owned();
            let mut manager = Manager::default();
            let session = manager
                .open_target(
                    Group(profile.id.clone(), cwd.clone()),
                    LaunchTarget::Remote {
                        api: api.clone(),
                        rt: tokio::runtime::Handle::current(),
                        instance_id: profile.id,
                        instance_label: profile.name,
                        platform: caps.platform,
                        cwd,
                        project_id: String::new(),
                        session_id: String::new(),
                    },
                )
                .map_err(anyhow::Error::msg)?;
            let changes = session.subscribe();
            session.resize(TEST_SIZE);
            while session.status() != Status::Running {
                anyhow::ensure!(
                    session.status().live(),
                    "create failed: {:?}",
                    session.notice()
                );
                changes.recv().await?;
            }
            let info = api.list_terminals().await?.terminals.remove(0);
            assert_eq!(info.cols, TEST_SIZE.cols);
            let screen = || {
                session
                    .grid
                    .lock()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .term
                    .snapshot()
                    .cells()
                    .map(|c| c.c)
                    .collect::<String>()
            };
            session.input(b"echo TUKA-$((6*7))\r".to_vec());
            while !screen().contains("TUKA-42") {
                changes.recv().await?;
            }
            let size = crate::terminal::Size {
                cols: 102,
                rows: 29,
                ..TEST_SIZE
            };
            session.resize(size);
            while session.grid.lock().unwrap().as_ref().unwrap().size != size {
                changes.recv().await?;
            }
            let resized = api.list_terminals().await?.terminals.remove(0);
            assert_eq!((resized.cols, resized.rows), (102, 29));

            // A second attachment displaces the original reader on real tukad.
            let displaced = api.stream_terminal(&info.id, 0).await?;
            while session.status() != Status::Reconnecting {
                changes.recv().await?;
            }
            drop(displaced);
            session.trigger_reconnect();
            while session.status() != Status::Running {
                changes.recv().await?;
            }
            session.input(b"echo TUKA-$((7*8))\r".to_vec());
            while !screen().contains("TUKA-56") {
                changes.recv().await?;
            }
            assert_eq!(screen().matches("TUKA-42").count(), 1);

            if let Some(ms) = rtt {
                // Keep mode stable while eight independent submit boundaries
                // accumulate behind an outstanding POST. Never echo the marker.
                session.input(b"printf 'BENCH-%s\\n' READY; for i in 1 2 3 4 5 6 7 8; do read -r x; printf 'R-%s-%s\\n' \"$i\" \"$x\"; done\r".to_vec());
                while !screen().contains("BENCH-READY") {
                    changes.recv().await?;
                }
                let epoch = session.mode().map_err(anyhow::Error::msg)?.1;
                let mut pending = Vec::new();
                let mut peak = 0;
                for i in 1..=8 {
                    let start = Instant::now();
                    let ack = session.submit(format!("{i}\r").into_bytes(), epoch)
                        .map_err(anyhow::Error::msg)?;
                    peak = peak.max(session.queued_inputs());
                    pending.push((start, ack));
                }
                // A slow echo must not delay observing the next HTTP acknowledgement.
                let starts: Vec<_> = pending.iter().map(|(start, _)| *start).collect();
                let (acks, echoes) = tokio::join!(
                    futures_util::future::join_all(pending.into_iter().map(|(start, ack)| async move {
                        ack.recv().await.unwrap().unwrap();
                        start.elapsed().as_micros()
                    })),
                    async {
                        let mut echoes = Vec::new();
                        for (index, start) in starts.iter().enumerate() {
                            let i = index + 1;
                            let marker = format!("R-{i}-{i}");
                            while !screen().contains(&marker) {
                                changes.recv().await.unwrap();
                            }
                            echoes.push(start.elapsed().as_micros());
                        }
                        echoes
                    }
                );
                let text = screen();
                for i in 1..=8 {
                    assert_eq!(text.matches(&format!("R-{i}-{i}")).count(), 1);
                }
                println!("terminal-remote: rtt_ms={ms} queued_peak={peak} ack_us={acks:?} grid_us={echoes:?}");
            }

            // Exercise the full shell → PTY → HTTP → Ghostty → GPUI image path.
            // Send printable command text so an echoed command cannot draw the image.
            use base64::{Engine as _, engine::general_purpose::STANDARD};
            use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
            let mut png = Vec::new();
            PngEncoder::new(&mut png).write_image(
                &[11, 22, 33, 255], 1, 1, ExtendedColorType::Rgba8,
            )?;
            let packet = format!("_Ga=T,t=d,f=100,i=91,c=2,r=1,C=1,q=2;{}", STANDARD.encode(png));
            let command = if cfg!(windows) {
                format!("[Console]::Write([string][char]27+'{packet}'+[char]27+'\\')\r")
            } else {
                format!("printf '\\033{packet}\\033\\\\'\r")
            };
            session.input(command.into_bytes());
            loop {
                let picture = session.grid.lock().unwrap().as_ref().unwrap().picture();
                if let Some(p) = picture {
                    assert_eq!(p.placement.id, 91);
                    assert_eq!(p.image.as_bytes(0).unwrap(), &[33, 22, 11, 255]);
                    break;
                }
                changes.recv().await?;
            }
            manager.close_for_instance(api.remote_id());
            while !session.finished_closing() || !api.list_terminals().await?.terminals.is_empty() {
                sleep(Duration::from_millis(20)).await;
            }
            let err = api.stream_terminal(&info.id, 0).await.unwrap_err();
            assert_eq!(
                err.downcast_ref::<reqwest::Error>()
                    .unwrap()
                    .status()
                    .unwrap(),
                404
            );
            let local = ApiClient::new(daemon.endpoint());
            let mut settings = local.get_settings().await?;
            assert!(settings.remote_access.allow_remote_terminal);
            for enabled in [false, true] {
                let patch = json!({"remoteAccess":{"allowRemoteTerminal": enabled}});
                (settings, _) = local.update_settings(patch, &settings.revision).await?;
                assert_eq!(settings.remote_access.allow_remote_terminal, enabled);
                api.validate_target().await?;
                assert_eq!(api.caps().can("useTerminal"), enabled);
                assert_eq!(api.caps().features["remoteTerminal"], enabled);
            }
            api.close_remote();
            Ok::<_, anyhow::Error>(())
        })
        .await;
        daemon.shutdown();
        std::fs::remove_dir_all(root)?;
        result?
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn managed_instance_round_trip() -> Result<()> {
        if crate::sidecar::resolve_daemon_binary().is_err() {
            eprintln!("requires a built tukad");
            return Ok(());
        }
        let root = std::env::temp_dir().join(format!("remote-test-{}", id()));
        let data = root.join("data");
        let workspace = root.join("项目 A");
        std::fs::create_dir_all(&data)?;
        std::fs::create_dir_all(&workspace)?;
        let addr = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
        let key = id() + &id();
        std::fs::write(
            data.join("config.json"),
            serde_json::to_vec(
                &json!({"workspaceDir":workspace,"remoteAccess":{"enabled":true,"addr":addr.to_string(),"token":key}}),
            )?,
        )?;
        let manager =
            SidecarManager::start_managed_for_test(&data).context("start test sidecar")?;
        let local = ApiClient::new(manager.endpoint());
        let watchdog = crate::spawn_sidecar_watchdog(
            &tokio::runtime::Handle::current(),
            manager.clone(),
            local.clone(),
            Duration::from_millis(100),
            Duration::from_millis(250),
        )
        .unwrap();
        let p = Profile {
            id: id(),
            name: "测试".into(),
            transport: Transport::Direct(format!("http://{addr}")),
            background: Default::default(),
            expected: String::new(),
        };
        let api = p.connect(key.clone()).await?;
        let c = api.caps();
        assert!(c.can("restartEngine") && c.can("editSettings") && !c.instance_id.is_empty());
        assert!(api.can_share_lan() && api.can_rotate_remote_token());
        assert_eq!(local.capabilities(false).await?.instance_id, c.instance_id);
        api.update_endpoint(local.endpoint());
        assert!(api.endpoint().base_url == format!("http://{addr}"));
        assert!(p.connect(id()).await.is_err());
        let mut wrong = p.clone();
        wrong.expected = id();
        assert!(wrong.connect(key.clone()).await.is_err());
        let page = api.directories(root.to_str().unwrap(), "").await?;
        assert_eq!(page.breadcrumbs.last().unwrap().path, page.current);
        assert!(page.entries.iter().any(|e| e.name == "项目 A"));
        assert!(!page.entries.iter().any(|e| e.name == "data"));
        let project = api
            .save_project("", "测试", &[workspace.to_string_lossy().into_owned()])
            .await?;
        assert_eq!(project.name, "测试");
        let second = root.join("项目 B");
        std::fs::create_dir_all(&second)?;
        let other = local
            .save_project("", "本机创建", &[second.to_string_lossy().into_owned()])
            .await?;
        let projects = api.list_projects().await?;
        assert_eq!(projects.len(), 2);
        assert!(projects.iter().any(|p| p.id == project.id));
        assert!(
            projects
                .iter()
                .any(|p| p.id == other.id && p.roots == other.roots)
        );
        let attachment = workspace.join("small.png");
        let mut blob = std::io::Cursor::new(vec![]);
        image::RgbaImage::new(2, 2).write_to(&mut blob, image::ImageFormat::Png)?;
        std::fs::write(&attachment, blob.into_inner())?;
        let media = api.import_local_media(&attachment).await?;
        let uri = api.authenticated_media_url(&media.url);
        assert!(uri.starts_with("tuka-image://") && !uri.contains(&key));
        let image = image_bytes(&uri, None).await?;
        assert!(!image.bytes.is_empty());
        if c.features.get("imageThumbnailsV2") == Some(&true) {
            let small = image_bytes(&uri, Some(320)).await?;
            assert!(small.original && small.bytes == image.bytes);
            let mut portrait = std::io::Cursor::new(vec![]);
            image::RgbaImage::new(256, 1280).write_to(&mut portrait, image::ImageFormat::Png)?;
            let media = api
                .upload_media_bytes(portrait.get_ref().clone(), "portrait.png", "image/png")
                .await?;
            let source = api.authenticated_media_url(&media.url);
            let thumb = image_bytes(&source, Some(480)).await?;
            assert!(!thumb.original);
            assert_eq!(thumb.source_dims, Some((256, 1280)));
            let decoded = image::load_from_memory(&thumb.bytes)?;
            assert_eq!((decoded.width(), decoded.height()), (128, 640));
            assert_eq!(
                api.download_preview_image(&source).await?.bytes,
                portrait.into_inner()
            );
        }
        assert!(
            api.download_preview_image("https://example.org/api/chat/media/abc")
                .await
                .is_err()
        );
        let initial = api.get_settings().await?;
        let (updated, needed) = api
            .update_settings(
                json!({"memory":{"enabled":!initial.memory.enabled}}),
                &initial.revision,
            )
            .await?;
        // Product settings publish the new profile immediately, before any restart.
        assert!(!needed);
        assert_eq!(updated.memory.enabled, !initial.memory.enabled);
        assert_eq!(
            local.get_settings().await?.memory.enabled,
            updated.memory.enabled
        );
        assert_ne!(initial.revision, updated.revision);
        assert!(
            api.update_settings(
                json!({"memory":{"enabled":initial.memory.enabled}}),
                &initial.revision
            )
            .await
            .is_err()
        );
        let (tx, rx) = async_channel::bounded(4);
        let sse = tokio::spawn({
            let api = api.clone();
            async move { api.subscribe_global_events(tx, false).await }
        });
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(3), rx.recv())
                .await??
                .event_type,
            "global_connected"
        );
        api.restart_engine().await?;
        assert_ne!(api.caps().boot_id, c.boot_id);
        assert_eq!(api.caps().instance_id, c.instance_id);
        assert_eq!(api.list_projects().await?.len(), 2);
        assert_eq!(
            api.get_settings().await?.memory.enabled,
            updated.memory.enabled
        );
        sse.abort();
        let rotated = api.rotate_remote_token().await?;
        assert!(rotated.token != key && !rotated.token.is_empty());
        assert!(p.connect(key).await.is_err());
        assert!(api.get_settings().await.is_ok());
        assert_eq!(
            crate::targets::pairing(&rotated.connect_url)?.1,
            api.endpoint().base_url
        );
        watchdog.abort();
        manager.shutdown();
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}

#[cfg(test)]
mod isolation {
    use super::*;
    use crate::targets::{Profile, Transport, id};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    async fn mock(name: &'static str) -> Result<(ApiClient, tokio::task::JoinHandle<()>)> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}/workspaces/{name}", listener.local_addr()?);
        let key = id();
        let expected = format!("authorization: Bearer {key}");
        let server = tokio::spawn(async move {
            for route in [
                "capabilities",
                "models",
                "run_sse",
                "sessions/shared/questions/q/answer",
                "sessions/shared/cancel",
                "run_sse",
            ] {
                let (mut conn, _) = listener.accept().await.unwrap();
                let mut data = Vec::new();
                let mut buf = [0; 1024];
                loop {
                    let n = conn.read(&mut buf).await.unwrap();
                    assert!(n > 0);
                    data.extend_from_slice(&buf[..n]);
                    if data.windows(4).any(|v| v == b"\r\n\r\n") {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&data);
                assert!(request.contains(&format!(" /workspaces/{name}/api/chat/{route} HTTP")));
                assert!(
                    request.contains(&expected)
                        && !request.to_lowercase().contains("x-tuka-user-id")
                );
                let body = match route {
                    "capabilities" => json!({"mode":"desktop"}).to_string(),
                    "run_sse" => format!(
                        "event: session\ndata: {{\"sessionId\":\"shared\",\"title\":\"{name}\"}}\n\nevent: done\ndata: {{}}\n\n"
                    ),
                    _ => "{}".into(),
                };
                conn.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            }
        });
        let profile = Profile {
            id: id(),
            name: name.into(),
            transport: Transport::Direct(base),
            background: Default::default(),
            expected: String::new(),
        };
        Ok((profile.connect(key).await?, server))
    }
    async fn run(api: &ApiClient, name: &str) -> Result<()> {
        let (tx, rx) = async_channel::bounded(4);
        let req = RunSSERequest {
            project_id: None,
            session_id: Some("shared".into()),
            message: name.into(),
            mode: None,
            model: None,
            chat_model: None,
            images: vec![],
            files: vec![],
        };
        api.run_sse(req, tx).await?;
        assert!(
            matches!(rx.recv().await?,RunStreamMessage::Session(ev) if ev.title==name&&ev.session_id=="shared")
        );
        assert!(matches!(rx.recv().await?, RunStreamMessage::Done));
        Ok(())
    }
    #[tokio::test]
    async fn same_session_two_targets() -> Result<()> {
        let (a, sa) = mock("alpha").await?;
        let (b, sb) = mock("beta").await?;
        assert_ne!(a.identity(), b.identity());
        assert_ne!(a.media("/api/chat/media/x"), b.media("/api/chat/media/x"));
        a.update_endpoint(b.endpoint());
        assert!(!a.caps().can("editSettings"));
        tokio::try_join!(run(&a, "alpha"), run(&b, "beta"))?;
        for api in [&a, &b] {
            api.answer_question(
                "shared",
                "q",
                AnswerQuestionRequest {
                    status: "answered".into(),
                    answers: vec![],
                    reason: String::new(),
                },
            )
            .await?;
            api.cancel_run("shared").await?;
        }
        run(&a, "alpha").await?;
        a.close_remote();
        assert!(a.list_models().await.is_err());
        run(&b, "beta").await?;
        sa.await?;
        sb.await?;
        Ok(())
    }
    #[tokio::test]
    async fn headless_instance() -> Result<()> {
        let Ok(binary) = crate::sidecar::resolve_daemon_binary() else {
            return Ok(());
        };
        let root = std::env::temp_dir().join(id());
        std::fs::create_dir_all(root.join("project"))?;
        use std::process::Stdio;
        use tokio::io::AsyncBufReadExt;
        let mut child = tokio::process::Command::new(&binary)
            .kill_on_drop(true)
            .args([
                "--headless",
                "--addr",
                "127.0.0.1:0",
                "--token-stdin",
                "--watch-stdin",
                "--data-dir",
            ])
            .arg(root.join("data"))
            .arg("--workspace-dir")
            .arg(root.join("project"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let token = id() + &id();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(format!("{token}\n").as_bytes()).await?;
        let mut lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
        let handshake: Value = serde_json::from_str(
            &tokio::time::timeout(Duration::from_secs(12), lines.next_line())
                .await??
                .context("headless startup failed")?,
        )?;
        let addr = handshake["addr"].as_str().context("headless address")?;
        let mut p = Profile {
            id: id(),
            name: "headless".into(),
            transport: Transport::Direct(format!("http://{addr}")),
            background: Default::default(),
            expected: String::new(),
        };
        let api = p.connect(token.clone()).await?;
        let c = api.caps();
        assert_eq!(c.mode, "headless");
        assert!(
            c.can("editSettings")
                && c.can("manageOAuth")
                && c.can("manageWeixin")
                && c.can("manageRemoteAccess")
                && c.can("browseDirectories")
                && !c.can("manageMcp")
                && !c.can("restartEngine")
        );
        assert!(!api.can_share_lan() && !api.can_rotate_remote_token());
        assert!(api.reveal_remote_token().await.is_err());
        assert!(api.rotate_remote_token().await.is_err());
        assert!(api.restart_engine().await.is_err());
        let initial = api.get_settings().await?;
        assert_eq!(initial.remote_access.tunnel.instance_id.len(), 64);
        assert!(initial.remote_access.tunnel.devices.is_empty());
        let (status, _, _) = tokio::try_join!(
            api.get_remote_status(),
            api.get_weixin_status(),
            api.get_feishu_status()
        )?;
        assert!(!status.enabled && status.tunnel.state == "disabled");
        // LAN has its own credentials; rotating them must not invalidate the primary.
        api.update_settings(
            json!({"remoteAccess": {
                "enabled": true, "addr": "127.0.0.1:0",
                "tunnel": {"enabled": false, "relayUrl": ""}
            }}),
            &initial.revision,
        )
        .await?;
        let lan_link = tokio::process::Command::new(&binary)
            .args(["lan", "pair", "--data-dir"])
            .arg(root.join("data"))
            .output()
            .await?;
        anyhow::ensure!(lan_link.status.success(), "lan pair failed");
        let (_, url, key) = crate::targets::pairing(std::str::from_utf8(&lan_link.stdout)?)?;
        let lan = Profile {
            id: id(),
            transport: Transport::Direct(url),
            expected: c.instance_id.clone(),
            ..p.clone()
        };
        let second = lan.connect(key.clone()).await?;
        assert!(second.can_share_lan() && second.can_rotate_remote_token());
        second.rotate_remote_token().await?;
        assert!(lan.connect(key).await.is_err());
        assert!(api.endpoint().token == token);
        let settings = api.get_settings().await?;
        assert_eq!(settings.revision, second.get_settings().await?.revision);
        assert_ne!(settings.revision, initial.revision);
        if std::env::var_os("TUKA_TEST_SSH_CONFIG").is_some() {
            p.id = id();
            p.expected = c.instance_id;
            p.transport = Transport::Ssh {
                host: "test-remote".into(),
                port: None,
                service: addr.parse::<std::net::SocketAddr>()?.port(),
            };
            let ssh = p.connect(token).await?;
            assert_eq!(api.identity(), ssh.identity());
            assert_eq!(settings.revision, ssh.get_settings().await?.revision);
            let old = ssh.endpoint().base_url;
            let generation = ssh.generation();
            {
                let r = ssh.remote.as_ref().unwrap();
                let mut guard = r.tunnel.lock().await;
                guard.as_mut().unwrap().kill_for_test().await;
            }
            assert!(ssh.list_models().await.is_err());
            ssh.validate_target().await?;
            assert!(ssh.generation() > generation);
            assert_eq!(api.identity(), ssh.identity());
            let _ = ssh.directories(root.to_str().unwrap(), "").await?;
            let new = ssh.endpoint().base_url;
            ssh.close_remote();
            tokio::time::sleep(Duration::from_millis(200)).await;
            for base in [old, new] {
                assert!(
                    tokio::net::TcpStream::connect(base.trim_start_matches("http://"))
                        .await
                        .is_err()
                );
            }
        }
        drop(stdin);
        assert!(
            tokio::time::timeout(Duration::from_secs(10), child.wait())
                .await??
                .success()
        );
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
