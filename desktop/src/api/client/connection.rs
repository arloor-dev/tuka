use super::*;
use crate::targets::{Capabilities, DirectoryPage, Remote};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, Weak, atomic::Ordering::SeqCst},
    time::Duration,
};

// Logical resources never carry credentials or SSH ports. Only the image cache
// accepts this scheme; ordinary GPUI HTTP requests cannot inherit instance auth.
struct ImageRoute {
    remote: Weak<Remote>,
    endpoint: Weak<RwLock<DaemonEndpoint>>,
    rt: tokio::runtime::Handle,
}
static ROUTES: LazyLock<Mutex<HashMap<String, ImageRoute>>> = LazyLock::new(Default::default);
pub async fn image_bytes(source: &str) -> Result<Vec<u8>> {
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
            },
            route.rt.clone(),
        )
    };
    let source = source.to_owned();
    rt.spawn(async move {
        let (_, data) = api.preview_bytes(&source).await?;
        Ok(data)
    })
    .await?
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
    ) -> Result<RequestBuilder> {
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
            return Ok(if ep.managed {
                req
            } else {
                req.header("X-Tuke-User-ID", "local")
            });
        };
        anyhow::ensure!(!remote.closed.load(SeqCst), "实例已关闭");
        anyhow::ensure!(
            probe || remote.online.load(SeqCst),
            "实例离线，请重连后再试"
        );
        if let Some(t) = remote.tunnel.lock().await.as_mut() {
            anyhow::ensure!(t.alive(), "SSH 转发已断开")
        }
        let (http, url) = if let Some(relay) = &remote.relay {
            (relay.http.clone(), format!("{}{path}", relay.origin))
        } else {
            anyhow::ensure!(!ep.token.starts_with("t2."), "加密中继连接已关闭");
            (remote.pool.get(&url, builder).await?, url)
        };
        anyhow::ensure!(
            probe || (generation == self.generation() && self.online()),
            "连接已变更，请刷新"
        );
        let mut req = http.request(method, url);
        if remote.relay.is_some() {
            req = req.header("X-Tuka-Client", "Desktop");
        }
        if !matches!(path, "/api/chat/run_sse" | "/api/chat/events") {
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
        Ok(req)
    }
    pub(super) async fn request(&self, method: Method, path: &str) -> Result<RequestBuilder> {
        let permission = match path
            .strip_prefix("/api/chat/")
            .and_then(|s| s.split('/').next())
        {
            Some("settings" | "feishu") => "editSettings",
            Some("auth") => "manageOAuth",
            Some("remote") => "manageRemoteAccess",
            Some("weixin") => "manageWeixin",
            Some("instance") => "restartEngine",
            Some("workspace") if path == "/api/chat/workspace/directories" => "browseDirectories",
            _ => "",
        };
        let admin = !permission.is_empty() && self.caps().can(permission);
        self.build_request(method, path, admin, false).await
    }
    pub async fn capabilities(&self, admin: bool) -> Result<Capabilities> {
        let resp = self
            .build_request(Method::GET, "/api/chat/capabilities", admin, true)
            .await?
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    anyhow!("实例响应超时")
                } else if format!("{e:?}").to_lowercase().contains("certificate") {
                    anyhow!("TLS 证书校验失败，请检查证书和域名")
                } else if self.remote.as_ref().is_some_and(|r| r.relay.is_some()) {
                    anyhow!("目标实例离线或中继隧道未连接")
                } else if self.remote.as_ref().is_some_and(|r| {
                    matches!(r.profile.transport, crate::targets::Transport::Ssh { .. })
                }) {
                    anyhow!("SSH 已连接，但无法访问远端 tukad，请检查监听端口")
                } else {
                    anyhow!("无法连接实例，请检查服务端口、代理和 TLS 证书")
                }
            })?;
        match resp.status().as_u16() {
            401 => {
                if self.remote.as_ref().is_some_and(|r| r.relay.is_some()) {
                    anyhow::bail!("401：设备授权已撤销或配对码已过期，请编辑实例并重新配对")
                }
                anyhow::bail!("401：请编辑实例并重新输入 Token")
            }
            403 => anyhow::bail!("403：实例拒绝访问"),
            200 => {}
            s => anyhow::bail!("能力探测失败 HTTP {s}"),
        }
        let caps: Capabilities = Self::check_json(resp, None).await?;
        anyhow::ensure!(!caps.mode.is_empty(), "服务不兼容");
        Ok(caps)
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
        let _: ModelsResponse = Self::check_json(resp, None).await?;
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
        Self::check_json(
            self.request(Method::GET, "/api/chat/workspace/directories")
                .await?
                .query(&[("path", path), ("cursor", cursor)])
                .send()
                .await?,
            None,
        )
        .await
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
            expected: String::new(),
        };
        let api = p.connect(key.clone()).await?;
        let c = api.caps();
        assert!(c.can("restartEngine") && c.can("editSettings") && !c.instance_id.is_empty());
        assert_eq!(local.capabilities(false).await?.instance_id, c.instance_id);
        api.update_endpoint(local.endpoint());
        assert!(api.endpoint().base_url == format!("http://{addr}"));
        assert!(p.connect(id()).await.is_err());
        let mut wrong = p.clone();
        wrong.expected = id();
        assert!(wrong.connect(key.clone()).await.is_err());
        let page = api.directories(root.to_str().unwrap(), "").await?;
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
        let bytes = image_bytes(&uri).await?;
        assert!(!bytes.is_empty());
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
        assert!(needed);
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
                        && !request.to_lowercase().contains("x-tuke-user-id")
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
        let mut child = tokio::process::Command::new(binary)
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
            expected: String::new(),
        };
        let api = p.connect(token.clone()).await?;
        let c = api.caps();
        assert_eq!(c.mode, "headless");
        assert!(
            c.can("editSettings")
                && !c.can("manageOAuth")
                && !c.can("manageWeixin")
                && !c.can("manageRemoteAccess")
        );
        assert!(api.restart_engine().await.is_err());
        let settings = api.get_settings().await?;
        assert!(!settings.revision.is_empty());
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
