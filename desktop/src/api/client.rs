pub(crate) mod session_runs;
mod mcp;
mod callback;
pub mod connection;
use crate::api::types::*;
use crate::sidecar::DaemonEndpoint;
use anyhow::{Context, Result, anyhow};
use futures_util::StreamExt;
use reqwest::{Client, Method, RequestBuilder};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::Instant;

// Keep preview transfers within the same object limit as the daemon media store.
pub(crate) const MAX_MEDIA_BYTES: usize = 50 << 20;
const SESSION_RPC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

#[derive(Clone, Copy, Default)]
pub struct AsyncOutputQuery {
    pub cursor: Option<u64>,
    pub before: Option<u64>,
    pub limit: Option<usize>,
    pub align_line: bool,
}

impl AsyncOutputQuery {
    fn append(self, path: &mut String) -> Result<()> {
        anyhow::ensure!(
            self.cursor.is_none() || self.before.is_none(),
            "cursor and before are mutually exclusive"
        );
        if let Some(cursor) = self.cursor {
            path.push_str(&format!("&cursor={cursor}"));
        }
        if let Some(before) = self.before {
            path.push_str(&format!("&before={before}"));
        }
        if let Some(limit) = self.limit {
            path.push_str(&format!("&limit={limit}"));
        }
        if self.align_line {
            path.push_str("&alignLine=1");
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
pub struct RawAsyncOutput {
    pub text: String,
    pub total_bytes: u64,
    pub from_bytes: u64,
    pub log_truncated: bool,
    pub logs_expired: bool,
}

pub(crate) struct PreviewImage {
    format: gpui::ImageFormat,
    pub bytes: Vec<u8>,
    pub original: bool,
    pub source_dims: Option<(u32, u32)>,
}

#[derive(Default)]
pub(crate) struct SessionHttpTiming {
    pub started_at: Option<Instant>,
    pub finished_at: Option<Instant>,
    pub status: Option<u16>,
    pub response_bytes: Option<usize>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SessionListQuery<'a> {
    pub query: &'a str,
    pub project: Option<&'a str>,
    pub unread: bool,
    pub archived: bool,
    pub pinned: Option<bool>,
    pub expanded: bool,
    pub limit_override: Option<usize>,
    pub cursor: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OpenCodeUsageSnapshot {
    pub percentages: [u8; 3],
    pub resets_at: [Option<i64>; 3],
}

// A local request is bound to its endpoint until the server has accepted it.
// Long-lived SSE bodies do not hold a lease. Never replay a mutation against
// a restarted process after an ambiguous transport failure.
struct ApiRequest {
    inner: RequestBuilder,
    lease: Option<tokio::sync::OwnedRwLockReadGuard<()>>,
}

impl ApiRequest {
    fn timeout(mut self, timeout: std::time::Duration) -> Self {
        self.inner = self.inner.timeout(timeout);
        self
    }
    fn query<T: serde::Serialize + ?Sized>(mut self, query: &T) -> Self {
        self.inner = self.inner.query(query);
        self
    }
    fn json<T: serde::Serialize + ?Sized>(mut self, value: &T) -> Self {
        self.inner = self.inner.json(value);
        self
    }
    fn header(mut self, name: impl AsRef<str>, value: impl ToString) -> Self {
        self.inner = self.inner.header(name.as_ref(), value.to_string());
        self
    }
    fn multipart(mut self, form: reqwest::multipart::Form) -> Self {
        self.inner = self.inner.multipart(form);
        self
    }
    fn body(mut self, value: impl Into<reqwest::Body>) -> Self {
        self.inner = self.inner.body(value);
        self
    }
    async fn send(self) -> reqwest::Result<reqwest::Response> {
        let result = self.inner.send().await;
        drop(self.lease);
        result
    }
    #[cfg(test)]
    fn build(self) -> reqwest::Result<reqwest::Request> {
        self.inner.build()
    }
}

#[derive(Clone)]
pub struct ApiClient {
    pub remote: Option<Arc<crate::targets::Remote>>,
    endpoint: Arc<RwLock<DaemonEndpoint>>,
    // Serialize planned sidecar replacements with local HTTP dispatch.
    maintenance: Arc<tokio::sync::RwLock<()>>,
    local_async: Arc<RwLock<Option<(String, String, bool, bool, String, String)>>>,
}

impl ApiClient {
    pub fn new(endpoint: DaemonEndpoint) -> Self {
        Self {
            remote: None,
            endpoint: Arc::new(RwLock::new(endpoint)),
            maintenance: Default::default(),
            local_async: Arc::new(RwLock::new(None)),
        }
    }

    /// Held on the database worker until the new endpoint is published.
    pub(crate) fn begin_conversion(&self) -> tokio::sync::RwLockWriteGuard<'_, ()> {
        self.maintenance.blocking_write()
    }

    pub fn update_endpoint(&self, endpoint: DaemonEndpoint) {
        if self.remote.is_some() {
            return;
        }
        let changed = {
            let mut current = self.endpoint.write().unwrap();
            let changed = current.base_url != endpoint.base_url || current.token != endpoint.token;
            *current = endpoint;
            changed
        };
        if changed {
            *self.local_async.write().unwrap() = None;
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                let api = self.clone();
                rt.spawn(async move { api.async_enabled().await });
            }
        }
    }

    pub fn is_managed_local(&self) -> bool {
        self.remote.is_none() && self.endpoint.read().unwrap().managed
    }

    pub fn endpoint(&self) -> DaemonEndpoint {
        self.endpoint.read().unwrap().clone()
    }

    /// Resolves a relative `/api/chat/media/...` or `tuka-media://<sha256>` URI
    /// to a logical remote resource or a local-only authenticated loopback URL.
    pub fn authenticated_media_url(&self, raw_url: &str) -> String {
        let ep = self.endpoint();
        let trimmed = raw_url.trim();
        if self.remote.is_some() {
            if let Some(id) = trimmed.strip_prefix("tuka-media://") {
                return self.media(&format!(
                    "/api/chat/media/{}",
                    url_encode(id.trim_matches('/'))
                ));
            }
            if let Some(id) = trimmed
                .strip_prefix("/api/chat/media/")
                .and_then(|s| s.split(['?', '#']).next())
                && id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
            {
                return self.media(&format!("/api/chat/media/{id}"));
            }
            return String::new();
        }
        if let Some(id) = trimmed.strip_prefix("tuka-media://") {
            let id = id.trim_matches('/');
            if !id.is_empty() {
                return format!(
                    "{}/api/chat/media/{}?token={}",
                    ep.base_url,
                    url_encode(id),
                    url_encode(&ep.token)
                );
            }
        }
        if trimmed.starts_with('/') {
            let sep = if trimmed.contains('?') { '&' } else { '?' };
            format!(
                "{}{trimmed}{sep}token={}",
                ep.base_url,
                url_encode(&ep.token)
            )
        } else {
            trimmed.to_string()
        }
    }

    /// Resolves an external `http(s)://` image URL through `tukad`'s image proxy
    /// so clients inherit SSRF checks, MIME sniffing, and local caching.
    pub fn authenticated_image_proxy_url(&self, target_url: &str) -> String {
        if self.remote.is_some() {
            return self.media(&format!(
                "/api/chat/image_proxy?url={}",
                url_encode(target_url.trim())
            ));
        }
        let ep = self.endpoint();
        format!(
            "{}/api/chat/image_proxy?url={}&token={}",
            ep.base_url,
            url_encode(target_url.trim()),
            url_encode(&ep.token)
        )
    }

    /// Resolves a workspace or subagent screenshot path through `tukad`'s
    /// `/api/chat/workspace/file` endpoint with daemon-enforced path policy.
    pub fn authenticated_workspace_file_url(&self, raw_path: &str) -> String {
        if let Some(r) = &self.remote {
            let scope = r.workspace.read().unwrap();
            let query = if scope.0.is_empty() {
                format!("projectId={}", url_encode(&scope.1))
            } else {
                format!("sessionId={}", url_encode(&scope.0))
            };
            return self.media(&format!(
                "/api/chat/workspace/file?path={}&{query}",
                url_encode(raw_path.trim())
            ));
        }
        let ep = self.endpoint();
        format!(
            "{}/api/chat/workspace/file?path={}&token={}",
            ep.base_url,
            url_encode(raw_path.trim()),
            url_encode(&ep.token)
        )
    }

    pub fn screenshot(&self, path: &Path) -> gpui::ImageSource {
        let raw = path.to_string_lossy();
        if self.remote.is_some() || raw.starts_with("/__tuka_async__/") {
            self.authenticated_workspace_file_url(&raw).into()
        } else {
            path.to_owned().into()
        }
    }
    pub async fn download_preview_image(
        &self,
        source: &str,
    ) -> Result<std::sync::Arc<gpui::Image>> {
        let image = self.preview_bytes(source, None).await?;
        Ok(Arc::new(gpui::Image::from_bytes(image.format, image.bytes)))
    }
    async fn preview_bytes(&self, source: &str, max_edge: Option<u32>) -> Result<PreviewImage> {
        let endpoint = self.endpoint();
        let origin = reqwest::Url::parse(&endpoint.base_url)?;
        let mut url = reqwest::Url::parse(source).map_err(|_| anyhow::anyhow!("图片地址无效"))?;
        anyhow::ensure!(
            (if self.remote.is_some() {
                url.scheme() == "tuka-image" && url.host_str() == Some(self.remote_id())
            } else {
                url.origin() == origin.origin()
            }) && (url.path().starts_with("/api/chat/media/")
                || url.path() == "/api/chat/image_proxy"
                || url.path() == "/api/chat/workspace/file"),
            "图片未通过当前实例的媒体服务加载"
        );
        // Only vary the transport URL. The logical resource (including a
        // nested signed proxy URL) remains the identity used by the viewer.
        let thumbnail = max_edge.filter(|_| {
            let Some(remote) = &self.remote else {
                return false;
            };
            let caps = remote.caps.read().unwrap();
            let has = |key: &str| caps.features.get(key) == Some(&true);
            if has("imageThumbnailsV2") {
                return true;
            }
            // Legacy media thumbnails can be unrotated or unbounded in height.
            match url.path() {
                "/api/chat/workspace/file" => has("workspaceFiles") && has("mediaThumbnails"),
                "/api/chat/image_proxy" => has("mediaThumbnails"),
                _ => false,
            }
        });
        let query = url
            .query_pairs()
            .filter(|(key, _)| !matches!(key.as_ref(), "token" | "w" | "thumbVersion"))
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect::<Vec<_>>();
        url.set_query(None);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        if let Some(edge) = thumbnail {
            let width = match edge {
                ..=320 => "320",
                ..=640 => "640",
                _ => "1024",
            };
            url.query_pairs_mut()
                .append_pair("w", width)
                .append_pair("thumbVersion", "2");
        }
        let response = self
            .request(
                Method::GET,
                &format!(
                    "{}{}",
                    url.path(),
                    url.query().map(|q| format!("?{q}")).unwrap_or_default()
                ),
            )
            .await?
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("无法连接当前实例的媒体服务"))?;
        anyhow::ensure!(
            response.status().is_success(),
            "媒体服务返回 {}",
            response.status()
        );
        let format = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| {
                gpui::ImageFormat::from_mime_type(value.split(';').next().unwrap_or("").trim())
            })
            .ok_or_else(|| anyhow::anyhow!("不支持此图片格式"))?;
        let headers = response.headers();
        let original = thumbnail.is_none()
            || headers
                .get("x-image-variant")
                .is_some_and(|v| v == "original");
        let dimension = |key: &str| {
            headers
                .get(key)?
                .to_str()
                .ok()?
                .parse::<u32>()
                .ok()
                .filter(|n| *n > 0)
        };
        let source_dims = dimension("x-image-width").zip(dimension("x-image-height"));
        let mut stream = response.bytes_stream();
        let mut bytes = Vec::new();
        use futures_util::StreamExt as _;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| anyhow::anyhow!("下载图片中断"))?;
            anyhow::ensure!(
                bytes.len() + chunk.len() <= MAX_MEDIA_BYTES,
                "图片超过 50 MiB"
            );
            bytes.extend_from_slice(&chunk);
        }
        Ok(PreviewImage {
            format,
            bytes,
            original,
            source_dims,
        })
    }

    async fn check_json<T: serde::de::DeserializeOwned>(
        resp: reqwest::Response,
        timing: Option<&mut SessionHttpTiming>,
    ) -> Result<T> {
        let status = resp.status();
        let text = resp.text().await.context("read HTTP response body");
        if let Some(timing) = timing {
            timing.finished_at = Some(Instant::now());
            timing.status = Some(status.as_u16());
            timing.response_bytes = text.as_ref().ok().map(String::len);
        }
        let text = text?;
        if !status.is_success() {
            if let Ok(err) = serde_json::from_str::<ErrorView>(&text)
                && !err.message.is_empty()
            {
                return Err(anyhow!("{}", err.message));
            }
            return Err(anyhow!("HTTP {status}"));
        }
        serde_json::from_str(&text).context("响应格式错误")
    }

    pub async fn create_terminal(
        &self,
        req: &RemoteTerminalCreateRequest,
    ) -> Result<RemoteTerminalInfo> {
        let response = self
            .request(Method::POST, "/api/chat/terminals")
            .await?
            .header("X-Terminal-Protocol", "2")
            .json(req)
            .send()
            .await?
            .error_for_status()?;
        anyhow::ensure!(
            response
                .headers()
                .get("X-Terminal-Protocol")
                .is_some_and(|v| v == "2"),
            "终端协议不匹配"
        );
        Self::check_json(response, None).await
    }

    #[allow(dead_code)] // Also used by integration tests and diagnostics.
    pub async fn list_terminals(&self) -> Result<RemoteTerminalListResponse> {
        let response = self
            .request(Method::GET, "/api/chat/terminals")
            .await?
            .send()
            .await?
            .error_for_status()?;
        Self::check_json(response, None).await
    }

    pub async fn stream_terminal(&self, id: &str, after_seq: u64) -> Result<reqwest::Response> {
        let path = format!(
            "/api/chat/terminals/{}/stream?afterSeq={after_seq}",
            url_encode(id)
        );
        // Preserve reqwest::Error::status for the reconnect policy.
        Ok(self
            .request(Method::GET, &path)
            .await?
            .header("X-Terminal-Protocol", "2")
            .send()
            .await?
            .error_for_status()?)
    }

    // A redirect or a proxy's HTML login page must never acknowledge a write.
    // Keep the status typed so the terminal can stop instead of replaying it.
    fn terminal_ack(response: reqwest::Response, expected: reqwest::StatusCode) -> Result<()> {
        let status = response.error_for_status()?.status();
        anyhow::ensure!(status == expected, status);
        Ok(())
    }

    pub async fn write_terminal_input(
        &self,
        id: &str,
        bytes: &[u8],
        seq: u64,
        generation: u64,
    ) -> Result<()> {
        let path = format!("/api/chat/terminals/{}/input", url_encode(id));
        let response = self
            .request(Method::POST, &path)
            .await?
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .header("X-Terminal-Protocol", "2")
            .header("X-Terminal-Seq", seq)
            .header("X-Terminal-Generation", generation)
            .body(bytes.to_vec())
            .send()
            .await?;
        Self::terminal_ack(response, reqwest::StatusCode::NO_CONTENT)
    }

    pub async fn resize_terminal(&self, id: &str, size: crate::terminal::Size) -> Result<()> {
        let path = format!("/api/chat/terminals/{}/resize", url_encode(id));
        let response = self
            .request(Method::POST, &path)
            .await?
            .header("X-Terminal-Protocol", "2")
            .json(&RemoteTerminalResizeRequest::from(size))
            .send()
            .await?;
        Self::terminal_ack(response, reqwest::StatusCode::NO_CONTENT)
    }

    pub async fn close_terminal(&self, id: &str, force: bool) -> Result<()> {
        let path = format!(
            "/api/chat/terminals/{}?force={}",
            url_encode(id),
            u8::from(force)
        );
        let response = self
            .request(Method::DELETE, &path)
            .await?
            .header("X-Terminal-Protocol", "2")
            .send()
            .await?;
        Self::terminal_ack(response, reqwest::StatusCode::ACCEPTED)
    }

    pub async fn list_projects(&self) -> Result<Vec<Project>> {
        #[derive(Deserialize)]
        struct Wrap {
            projects: Vec<Project>,
        }
        // A single failed bootstrap GET otherwise leaves only the synthetic default workspace.
        let generation = self.generation();
        let mut retry = self.remote.is_some();
        loop {
            let response = self
                .request(Method::GET, "/api/chat/projects")
                .await?
                .timeout(SESSION_RPC_TIMEOUT)
                .send()
                .await;
            let server_error = response
                .as_ref()
                .is_ok_and(|r| r.status().is_server_error());
            let result = match response {
                Ok(resp) => Self::check_json::<Wrap>(resp, None).await,
                Err(err) => Err(err.into()),
            };
            let err = match result {
                Ok(body) => return Ok(body.projects),
                Err(err) => err,
            };
            if !retry
                || !(server_error || err.is::<reqwest::Error>())
                || !self.online()
                || generation != self.generation()
            {
                return Err(err);
            }
            retry = false;
            tokio::time::sleep(std::time::Duration::from_millis(350)).await;
            anyhow::ensure!(generation == self.generation(), "连接已变更，请刷新");
        }
    }

    pub async fn save_project(&self, id: &str, name: &str, roots: &[String]) -> Result<Project> {
        #[derive(Deserialize)]
        struct Wrap {
            project: Project,
        }
        let (method, path) = if id.is_empty() {
            (Method::POST, "/api/chat/projects".to_string())
        } else {
            (
                Method::PUT,
                format!("/api/chat/projects/{}", url_encode(id)),
            )
        };
        let resp = self
            .request(method, &path)
            .await?
            .json(&json!({"name":name,"roots":roots}))
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp, None).await?.project)
    }

    pub async fn delete_project(&self, id: &str) -> Result<()> {
        let resp = self
            .request(
                Method::DELETE,
                &format!("/api/chat/projects/{}", url_encode(id)),
            )
            .await?
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!("delete project failed: {}", resp.status()));
        }
        Ok(())
    }

    pub async fn workspace_context(
        &self,
        project: &str,
        session: &str,
    ) -> Result<WorkspaceContext> {
        let path = format!(
            "/api/chat/workspace?projectId={}&sessionId={}",
            url_encode(project),
            url_encode(session)
        );
        Self::check_json(self.request(Method::GET, &path).await?.send().await?, None).await
    }

    pub async fn workspace_git_status(
        &self,
        project: &str,
        session: &str,
    ) -> Result<WorkspaceGitStatus> {
        let path = format!(
            "/api/chat/workspace/git?projectId={}&sessionId={}",
            url_encode(project),
            url_encode(session)
        );
        Self::check_json(self.request(Method::GET, &path).await?.send().await?, None).await
    }

    pub async fn workspace_git_diff_for_repo(
        &self,
        project: &str,
        session: &str,
        repo_root: &str,
        file_path: &str,
    ) -> Result<WorkspaceGitDiff> {
        let mut path = format!(
            "/api/chat/workspace/diff?projectId={}&sessionId={}&path={}",
            url_encode(project),
            url_encode(session),
            url_encode(file_path)
        );
        if !repo_root.trim().is_empty() {
            path.push_str(&format!("&repo={}", url_encode(repo_root.trim())));
        }
        Self::check_json(self.request(Method::GET, &path).await?.send().await?, None).await
    }

    pub async fn workspace_files(
        &self,
        project: &str,
        session: &str,
        query: &str,
        markdown_only: bool,
        limit: usize,
    ) -> Result<Vec<WorkspaceFileEntry>> {
        let path = format!(
            "/api/chat/workspace/files?projectId={}&sessionId={}&q={}&markdownOnly={}&limit={}",
            url_encode(project),
            url_encode(session),
            url_encode(query.trim()),
            if markdown_only { "1" } else { "0" },
            limit.clamp(1, 200)
        );
        let resp: WorkspaceFilesResponse =
            Self::check_json(self.request(Method::GET, &path).await?.send().await?, None).await?;
        Ok(resp.files)
    }

    pub async fn read_workspace_file_text(
        &self,
        project: &str,
        session: &str,
        file_path: &str,
    ) -> Result<String> {
        let path = format!(
            "/api/chat/workspace/file?projectId={}&sessionId={}&path={}",
            url_encode(project),
            url_encode(session),
            url_encode(file_path)
        );
        let resp = self
            .request(Method::GET, &path)
            .await?
            .timeout(SESSION_RPC_TIMEOUT)
            .send()
            .await?;
        let status = resp.status();
        let bytes = resp.bytes().await?;
        if !status.is_success() {
            let msg = serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .and_then(|v| v.get("message").and_then(|m| m.as_str()).map(str::to_owned))
                .unwrap_or_else(|| format!("读取文件失败 (HTTP {})", status.as_u16()));
            anyhow::bail!("{msg}");
        }
        String::from_utf8(bytes.to_vec()).map_err(|_| anyhow::anyhow!("文件不是有效的 UTF-8 文本"))
    }

    pub async fn list_side_chats(&self, parent_session_id: &str) -> Result<Vec<SideChatListItem>> {
        let path = format!(
            "/api/chat/sessions/{}/side-chats",
            url_encode(parent_session_id)
        );
        let resp = self
            .request(Method::GET, &path)
            .await?
            .timeout(SESSION_RPC_TIMEOUT)
            .send()
            .await?;
        let parsed: SideChatListResponse = Self::check_json(resp, None).await?;
        Ok(parsed.side_chats)
    }

    pub async fn create_side_chat(
        &self,
        parent_session_id: &str,
        title: Option<&str>,
    ) -> Result<SideChatListItem> {
        let path = format!(
            "/api/chat/sessions/{}/side-chats",
            url_encode(parent_session_id)
        );
        let body = match title.map(str::trim).filter(|s| !s.is_empty()) {
            Some(t) => serde_json::json!({ "title": t }),
            None => serde_json::json!({}),
        };
        let body = self.fork_body(parent_session_id, body).await?;
        let resp = self
            .request(Method::POST, &path)
            .await?
            .timeout(SESSION_RPC_TIMEOUT)
            .json(&body)
            .send()
            .await?;
        let parsed: CreateSideChatResponse = Self::check_json(resp, None).await?;
        Ok(parsed.side_chat)
    }

    pub async fn list_models(&self) -> Result<ModelsResponse> {
        let resp = self
            .request(Method::GET, "/api/chat/models")
            .await?
            .send()
            .await?;
        Self::check_json(resp, None).await
    }

    pub async fn list_sessions(&self, query: SessionListQuery<'_>) -> Result<SessionListResponse> {
        let target_limit = if query.expanded {
            None
        } else if let Some(limit) = query.limit_override {
            Some(limit.max(1))
        } else if query.project.is_some() {
            Some(PROJECT_TASK_PREVIEW_LIMIT)
        } else {
            Some(TASK_PREVIEW_LIMIT)
        };
        let first_limit = target_limit.map(|limit| limit.min(100)).unwrap_or(100);
        let mut base_path = format!(
            "/api/chat/sessions?unread={}&archived={}",
            query.unread, query.archived
        );
        if let Some(id) = query.project {
            base_path.push_str(&format!("&projectId={}", url_encode(id)));
        }
        if let Some(pinned) = query.pinned {
            base_path.push_str(&format!("&pinned={pinned}"));
        }
        if !query.query.trim().is_empty() {
            base_path.push_str(&format!("&q={}", url_encode(query.query.trim())));
        }
        let mut first_path = format!("{base_path}&limit={first_limit}");
        if let Some(cursor) = query.cursor.filter(|cursor| !cursor.is_empty()) {
            first_path.push_str(&format!("&cursor={}", url_encode(cursor)));
        }
        let resp = self
            .request(Method::GET, &first_path)
            .await?
            .timeout(SESSION_RPC_TIMEOUT)
            .send()
            .await?;
        let mut result: SessionListResponse = Self::check_json(resp, None).await?;
        let mut seen: std::collections::HashSet<_> =
            result.sessions.iter().map(|i| i.id.clone()).collect();
        while !result.next_cursor.is_empty() {
            let next_limit = if query.expanded {
                100
            } else if let Some(target) = target_limit {
                if result.sessions.len() >= target {
                    break;
                }
                (target - result.sessions.len()).min(100)
            } else {
                break;
            };
            let resp = self
                .request(
                    Method::GET,
                    &format!(
                        "{base_path}&limit={next_limit}&cursor={}",
                        url_encode(&result.next_cursor)
                    ),
                )
                .await?
                .timeout(SESSION_RPC_TIMEOUT)
                .send()
                .await?;
            let page: SessionListResponse = Self::check_json(resp, None).await?;
            if page.next_cursor == result.next_cursor {
                return Err(anyhow!("任务分页游标未推进"));
            }
            result.sessions.extend(
                page.sessions
                    .into_iter()
                    .filter(|i| seen.insert(i.id.clone())),
            );
            result.next_cursor = page.next_cursor;
        }
        Ok(result)
    }

    pub(crate) async fn get_session(
        &self,
        session_id: &str,
        trace: Option<(&str, &mut SessionHttpTiming)>,
    ) -> Result<SessionDetailResponse> {
        let mut request = self
            .request(
                Method::GET,
                &format!("/api/chat/sessions/{}", url_encode(session_id)),
            )
            .await?
            .timeout(SESSION_RPC_TIMEOUT);
        let mut timing = None;
        if let Some((request_id, http_timing)) = trace {
            request = request.header("X-Tuka-Session-Load-ID", request_id);
            http_timing.started_at = Some(Instant::now());
            timing = Some(http_timing);
        }
        match request.send().await {
            Ok(resp) => Self::check_json(resp, timing).await,
            Err(err) => {
                if let Some(timing) = timing {
                    timing.finished_at = Some(Instant::now());
                }
                Err(err.into())
            }
        }
    }

    pub async fn get_run_events(&self, session_id: &str, cursor: u64) -> Result<RunEventsResponse> {
        let resp = self
            .request(
                Method::GET,
                &format!(
                    "/api/chat/sessions/{}/run_events?cursor={cursor}",
                    url_encode(session_id)
                ),
            )
            .await?
            .timeout(SESSION_RPC_TIMEOUT)
            .send()
            .await?;
        Self::check_json(resp, None).await
    }

    pub(crate) async fn remote_activity(
        &self,
        known: &std::collections::HashSet<String>,
    ) -> Result<(std::collections::HashSet<String>, Vec<PendingQuestion>)> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Snapshot {
            running_session_ids: Option<std::collections::HashSet<String>>,
            questions: Vec<PendingQuestion>,
        }
        let response = self
            .request(Method::GET, "/api/chat/questions?includeRunning=1")
            .await?
            .send()
            .await?;
        let snapshot: Snapshot = Self::check_json(response, None).await?;
        if let Some(ids) = snapshot.running_session_ids {
            return Ok((ids, snapshot.questions));
        }

        // Older daemons expose running flags only on session summaries. Don't
        // download histories or paginate the entire archive on window close.
        #[derive(Deserialize)]
        struct Page {
            sessions: Vec<Item>,
        }
        #[derive(Deserialize)]
        struct Item {
            id: String,
            running: bool,
        }
        let response = self
            .request(Method::GET, "/api/chat/sessions?limit=100")
            .await?
            .send()
            .await?;
        let mut page: Page = Self::check_json(response, None).await?;
        if known.iter().any(|id| !page.sessions.iter().any(|s| &s.id == id)) {
            // A known long-running session may be older than the first page.
            // Only in this case use the legacy all-session summary endpoint.
            let response = self.request(Method::GET, "/api/chat/sessions").await?.send().await?;
            page = Self::check_json(response, None).await?;
        }
        let ids = page.sessions.into_iter().filter(|s| s.running).map(|s| s.id).collect();
        Ok((ids, snapshot.questions))
    }

    pub async fn list_pending_questions(&self) -> Result<Vec<PendingQuestion>> {
        #[derive(Deserialize)]
        struct Wrap {
            #[serde(default)]
            questions: Vec<PendingQuestion>,
        }
        let resp = self
            .request(Method::GET, "/api/chat/questions")
            .await?
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp, None).await?.questions)
    }

    pub async fn answer_question(
        &self,
        session_id: &str,
        request_id: &str,
        req: AnswerQuestionRequest,
    ) -> Result<()> {
        let path = format!(
            "/api/chat/sessions/{}/questions/{}/answer",
            url_encode(session_id),
            url_encode(request_id)
        );
        let resp = self
            .request(Method::POST, &path)
            .await?
            .json(&req)
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            if let Ok(err) = serde_json::from_str::<ErrorView>(&text)
                && !err.message.is_empty()
            {
                return Err(anyhow!("{}", err.message));
            }
            return Err(anyhow!("answer question failed ({status})"));
        }
        Ok(())
    }

    pub async fn rename_session(&self, id: &str, title: &str) -> Result<()> {
        let response = self
            .request(
                Method::PATCH,
                &format!("/api/chat/sessions/{}", url_encode(id)),
            )
            .await?
            .json(&serde_json::json!({"title": title}))
            .send()
            .await?;
        Self::check_json::<Value>(response, None).await?;
        Ok(())
    }

    pub async fn update_navigation(&self, id: &str, patch: Value) -> Result<()> {
        self.request(
            Method::PATCH,
            &format!("/api/chat/sessions/{}/navigation", url_encode(id)),
        )
        .await?
        .timeout(SESSION_RPC_TIMEOUT)
        .json(&patch)
        .send()
        .await?
        .error_for_status()?;
        Ok(())
    }

    pub async fn delete_session(&self, session_id: &str) -> Result<DeleteSessionOutcome> {
        let mut path = format!("/api/chat/sessions/{}", url_encode(session_id));
        if self.shared_runs() {
            let snap = self.run_state(session_id).await?;
            anyhow::ensure!(snap.queue.is_empty(), "请先处理共享队列中的待发项再删除");
            path.push_str(&format!(
                "?operationId={}&issuedAt={}&historyEpoch={}&expectedRevision={}",
                session_runs::operation(),
                session_runs::issued(),
                snap.history_epoch,
                snap.revision
            ));
        }
        let resp = self
            .request(Method::DELETE, &path)
            .await?
            .timeout(SESSION_RPC_TIMEOUT)
            .send()
            .await?;
        let status = resp.status();
        if status.is_success() {
            return Ok(DeleteSessionOutcome::Deleted);
        }
        let text = resp.text().await.unwrap_or_default();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(DeleteSessionOutcome::NotFound);
        }
        if let Ok(err) = serde_json::from_str::<ErrorView>(&text)
            && !err.message.is_empty()
        {
            return Err(anyhow!("{}", err.message));
        }
        Err(anyhow!("delete session failed ({status})"))
    }

    pub async fn steer_run(&self, session_id: &str, message: &str) -> Result<SteerRunOutcome> {
        let resp = self
            .request(
                Method::POST,
                &format!("/api/chat/sessions/{}/steer", url_encode(session_id)),
            )
            .await?
            .json(&json!({ "message": message }))
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await.context("read steer_run response")?;
        if status == reqwest::StatusCode::CONFLICT
            && let Ok(err) = serde_json::from_str::<ErrorView>(&text)
            && matches!(err.code.as_str(), "not_running" | "compacting")
        {
            return Ok(SteerRunOutcome::NotRunning);
        }
        if !status.is_success() {
            if let Ok(err) = serde_json::from_str::<ErrorView>(&text)
                && !err.message.is_empty()
            {
                return Err(anyhow!("{}", err.message));
            }
            return Err(anyhow!("steer run failed ({status})"));
        }
        #[derive(Deserialize)]
        struct Wrap {
            steer: SteerMessage,
        }
        let wrapped: Wrap = serde_json::from_str(&text).context("插话响应格式错误")?;
        Ok(SteerRunOutcome::Queued(wrapped.steer))
    }

    pub async fn browser_bridge_connected(&self) -> Result<Option<bool>> {
        let snapshot: Value = Self::check_json(
            self.request(Method::GET, "/api/chat/control-runs")
                .await?
                .timeout(std::time::Duration::from_secs(3))
                .send()
                .await?,
            None,
        )
        .await?;
        Ok(snapshot["browserBridgeConnected"].as_bool())
    }

    pub async fn async_enabled(&self) -> bool {
        if self.remote.is_some() {
            return self.caps().features.get("asyncTasksV1") == Some(&true);
        }
        let ep = self.endpoint();
        if ep.base_url.is_empty() {
            return false;
        }
        if let Some((url, token, enabled, ..)) = self.local_async.read().unwrap().as_ref()
            && *url == ep.base_url
            && *token == ep.token
        {
            return *enabled;
        }
        match self.capabilities(false).await {
            Ok(caps) => {
                let enabled = caps.features.get("asyncTasksV1") == Some(&true);
                let current = self.endpoint();
                if current.base_url == ep.base_url && current.token == ep.token {
                    *self.local_async.write().unwrap() = Some((
                        ep.base_url,
                        ep.token,
                        enabled,
                        caps.features.get("sessionRunsV1") == Some(&true),
                        caps.instance_id,
                        caps.boot_id,
                    ));
                }
                enabled
            }
            Err(_) => false,
        }
    }

    pub async fn subagent_updates(
        &self,
        sid: &str,
        ids: &[String],
    ) -> Result<Vec<SubagentTaskUpdate>> {
        #[derive(Deserialize)]
        struct Batch {
            updates: Vec<SubagentTaskUpdate>,
        }
        let path = format!(
            "/api/chat/sessions/{}/async-tasks?subagentIds={}",
            url_encode(sid),
            url_encode(&ids.join(","))
        );
        let response = self
            .request(Method::GET, &path)
            .await?
            .timeout(SESSION_RPC_TIMEOUT)
            .send()
            .await?;
        let mut batch = Self::check_json::<Batch>(response, None).await?;
        batch
            .updates
            .retain(|u| u.session_id == sid && ids.contains(&u.task_id));
        Ok(batch.updates)
    }

    pub async fn async_tasks(&self, sid: &str) -> Result<Vec<AsyncTaskView>> {
        let path = format!("/api/chat/sessions/{}/async-tasks", url_encode(sid));
        let resp = self.request(Method::GET, &path).await?.send().await?;
        Ok(Self::check_json::<AsyncTaskPage>(resp, None).await?.tasks)
    }

    pub async fn async_output(
        &self,
        sid: &str,
        id: &str,
        shell: bool,
        stderr: bool,
        query: AsyncOutputQuery,
    ) -> Result<Value> {
        let mut path = format!(
            "/api/chat/sessions/{}/async-tasks/{}/output",
            url_encode(sid),
            url_encode(id)
        );
        if shell {
            let stream = if stderr { "stderr" } else { "stdout" };
            path.push_str(&format!("?stream={stream}"));
            query.append(&mut path)?;
        }
        let resp = self.request(Method::GET, &path).await?.send().await?;
        Self::check_json(resp.error_for_status()?, None).await
    }

    pub async fn inline_shell_output(
        &self,
        sid: &str,
        invocation_id: &str,
        call_id: &str,
        stderr: bool,
        cursor: Option<u64>,
        limit: Option<usize>,
        align_line: bool,
    ) -> Result<Value> {
        let stream = if stderr { "stderr" } else { "stdout" };
        let mut path = format!(
            "/api/chat/sessions/{}/shell-output?invocationId={}&callId={}&stream={stream}",
            url_encode(sid),
            url_encode(invocation_id),
            url_encode(call_id),
        );
        AsyncOutputQuery {
            cursor,
            limit,
            align_line,
            before: None,
        }
        .append(&mut path)?;
        let resp = self.request(Method::GET, &path).await?.send().await?;
        Self::check_json(resp, None).await
    }

    async fn raw_response(
        &self,
        sid: &str,
        id: &str,
        stderr: bool,
        strip_ansi: bool,
        max_bytes: Option<u64>,
    ) -> Result<(reqwest::Response, RawAsyncOutput)> {
        let stream = if stderr { "stderr" } else { "stdout" };
        let mut path = format!(
            "/api/chat/sessions/{}/async-tasks/{}/output/raw?stream={stream}&stripAnsi={}",
            url_encode(sid),
            url_encode(id),
            u8::from(strip_ansi)
        );
        if let Some(max) = max_bytes {
            path.push_str(&format!("&maxBytes={max}"));
        }
        let response = self
            .request(Method::GET, &path)
            .await?
            .send()
            .await?
            .error_for_status()?;
        let header = |key: &str| -> Result<&str> {
            Ok(response
                .headers()
                .get(key)
                .with_context(|| format!("missing {key}"))?
                .to_str()?)
        };
        let meta = RawAsyncOutput {
            total_bytes: header("X-Tuka-Total-Bytes")?.parse()?,
            from_bytes: header("X-Tuka-From-Bytes")?.parse()?,
            log_truncated: header("X-Tuka-Log-Truncated")?.parse()?,
            logs_expired: header("X-Tuka-Logs-Expired")?.parse()?,
            text: String::new(),
        };
        Ok((response, meta))
    }

    pub async fn async_output_raw(
        &self,
        sid: &str,
        id: &str,
        stderr: bool,
        strip_ansi: bool,
        max_bytes: Option<u64>,
    ) -> Result<RawAsyncOutput> {
        let (response, mut output) = self
            .raw_response(sid, id, stderr, strip_ansi, max_bytes)
            .await?;
        output.text = response.text().await?;
        Ok(output)
    }

    pub async fn export_async_output(
        &self,
        sid: &str,
        id: &str,
        stderr: bool,
        path: &Path,
    ) -> Result<RawAsyncOutput> {
        use tokio::io::AsyncWriteExt;
        let (mut response, meta) = self.raw_response(sid, id, stderr, true, None).await?;
        // Publish only a completed transfer, preserving an existing destination on failure.
        let temp = tempfile::NamedTempFile::new_in(path.parent().context("无效的导出目录")?)?;
        let mut file = tokio::fs::File::from_std(temp.reopen()?);
        while let Some(chunk) = response.chunk().await? {
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
        drop(file);
        temp.persist(path)?;
        Ok(meta)
    }

    pub async fn cancel_task(&self, sid: &str, id: &str) -> Result<()> {
        let path = format!("/api/chat/sessions/{}/async-tasks/{}/cancel", url_encode(sid), url_encode(id));
        self.request(Method::POST, &path).await?.send().await?.error_for_status()?;
        Ok(())
    }

    pub async fn cancel_run(&self, session_id: &str) -> Result<()> {
        let resp = self
            .request(
                Method::POST,
                &format!("/api/chat/sessions/{}/cancel", url_encode(session_id)),
            )
            .await?
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!("cancel run failed: {}", resp.status()));
        }
        Ok(())
    }

    pub async fn restore_artifact(&self, sid: &str, id: &str, file: &str, content: &str) -> Result<String> {
        let path = format!("/api/chat/sessions/{}/artifacts/restore", url_encode(sid));
        let resp = self
            .request(Method::POST, &path)
            .await?
            .json(&json!({"id":id,"file":file,"content":content}))
            .send()
            .await?;
        let data: Value = Self::check_json(resp, None).await?;
        data["file_path"].as_str().map(str::to_owned).ok_or_else(|| anyhow!("缺少恢复路径"))
    }

    pub async fn get_subagent_session(
        &self,
        parent_session_id: &str,
        subagent_session_id: &str,
    ) -> Result<SessionDetailResponse> {
        let path = format!(
            "/api/chat/sessions/{}/subagent-sessions/{}",
            url_encode(parent_session_id),
            url_encode(subagent_session_id),
        );
        let resp = self.request(Method::GET, &path).await?
            .timeout(SESSION_RPC_TIMEOUT).send().await?;
        Self::check_json(resp, None).await
    }

    pub async fn rollback_session(
        &self,
        session_id: &str,
        event_id: &str,
        observed: Option<(u64, u64)>,
    ) -> Result<SessionDetailResponse> {
        let mut body = json!({"eventId":event_id});
        let observed = if observed.is_none() && self.shared_runs() {
            let state = self.run_state(session_id).await?;
            Some((state.history_epoch, state.revision))
        } else {
            observed
        };
        if let Some((epoch, revision)) = observed {
            body["historyEpoch"] = json!(epoch);
            body["expectedRevision"] = json!(revision);
            body["operationId"] = json!(session_runs::operation());
            body["issuedAt"] = json!(session_runs::issued());
        }
        let resp = self
            .request(
                Method::POST,
                &format!("/api/chat/sessions/{}/rollback", url_encode(session_id)),
            )
            .await?
            .timeout(SESSION_RPC_TIMEOUT)
            .json(&body)
            .send()
            .await?;
        Self::check_json(resp, None).await
    }

    pub async fn compact_session(&self, session_id: &str) -> Result<CompactSessionResponse> {
        let path = format!("/api/chat/sessions/{}/compact", url_encode(session_id));
        let mut request = self
            .request(Method::POST, &path)
            .await?
            .timeout(SESSION_RPC_TIMEOUT);
        if self.shared_runs() {
            let snap = self.run_state(session_id).await?;
            request=request.json(&json!({"historyEpoch":snap.history_epoch,"expectedRevision":snap.revision,"operationId":session_runs::operation(),"issuedAt":session_runs::issued()}));
        }
        let resp=request
            .send()
            .await?;
        Self::check_json(resp, None).await
    }

    pub async fn export_session_markdown(&self, session_id: &str) -> Result<String> {
        let resp = self
            .request(
                Method::GET,
                &format!("/api/chat/sessions/{}/export", url_encode(session_id)),
            )
            .await?
            .send()
            .await?;
        let status = resp.status();
        let body = resp.text().await?;
        if !status.is_success() {
            return Err(anyhow!("export failed ({status})"));
        }
        Ok(body)
    }

    pub async fn import_local_media(&self, local_path: &Path) -> Result<MediaObject> {
        if self.remote.is_some() {
            let filename = local_path
                .file_name()
                .context("无效文件名")?
                .to_string_lossy()
                .into_owned();
            let path = local_path.to_owned();
            let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
                use std::io::Read;
                let mut data = vec![];
                let file = std::fs::File::open(path)?;
                anyhow::ensure!(file.metadata()?.is_file(), "只能上传普通文件");
                file.take(MAX_MEDIA_BYTES as u64 + 1)
                    .read_to_end(&mut data)?;
                anyhow::ensure!(data.len() <= MAX_MEDIA_BYTES, "附件超过 50 MiB");
                Ok(data)
            })
            .await??;
            return self
                .upload_media_bytes(bytes, &filename, "application/octet-stream")
                .await;
        }
        let resp = self
            .request(Method::POST, "/api/chat/media")
            .await?
            .json(&json!({ "path": local_path.to_string_lossy() }))
            .send()
            .await?;
        #[derive(Deserialize)]
        struct Wrap {
            media: MediaObject,
        }
        let wrapped: Wrap = Self::check_json(resp, None).await?;
        Ok(wrapped.media)
    }

    pub async fn upload_media_bytes(
        &self,
        bytes: Vec<u8>,
        filename: &str,
        mime_type: &str,
    ) -> Result<MediaObject> {
        let part = reqwest::multipart::Part::bytes(bytes)
            .file_name(filename.to_string())
            .mime_str(mime_type)
            .with_context(|| format!("invalid media MIME type: {mime_type}"))?;
        let form = reqwest::multipart::Form::new().part("file", part);
        let resp = self
            .request(Method::POST, "/api/chat/media")
            .await?
            .multipart(form)
            .send()
            .await?;
        #[derive(Deserialize)]
        struct Wrap {
            media: MediaObject,
        }
        let wrapped: Wrap = Self::check_json(resp, None).await?;
        Ok(wrapped.media)
    }

    pub async fn run_sse(
        &self,
        req: RunSSERequest,
        tx: async_channel::Sender<RunStreamMessage>,
    ) -> Result<()> {
        if let Some(remote) = &self.remote {
            let closed = remote.close.notified();
            if remote.closed.load(std::sync::atomic::Ordering::SeqCst) {
                return Ok(());
            }
            tokio::select! {
                _ = closed => Ok(()),
                _ = tx.closed() => Ok(()),
                result = self.read_run(req, tx.clone()) => result,
            }
        } else {
            self.read_run(req, tx).await
        }
    }
    async fn read_run(
        &self,
        req: RunSSERequest,
        tx: async_channel::Sender<RunStreamMessage>,
    ) -> Result<()> {
        let generation = self.generation();
        self.async_enabled().await;
        if self.shared_runs() {
            return self.read_shared(req, tx, session_runs::operation()).await;
        }
        let mut body = serde_json::to_value(req)?;
        if self.async_enabled().await { body["asyncTasksV1"] = Value::Bool(true); }
        let request = self.request(Method::POST, "/api/chat/run_sse").await?.json(&body);
        let resp = if self.remote.is_some() {
            tokio::time::timeout(SESSION_RPC_TIMEOUT, request.send()).await?
        } else {
            request.send().await
        }
        .context("connect run_sse")?;
        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            if let Ok(err) = serde_json::from_str::<ErrorView>(&text) {
                let _ = tx.send(RunStreamMessage::Error(err)).await;
                return Ok(());
            }
            return Err(anyhow!("消息提交结果未确认，请刷新会话"));
        }

        self.consume_run_sse(resp, generation, tx, &mut Default::default())
            .await
    }

    async fn consume_run_sse(
        &self,
        resp: reqwest::Response,
        generation: u64,
        tx: async_channel::Sender<RunStreamMessage>,
        state: &mut session_runs::StreamState<'_>,
    ) -> Result<()> {
        let mut stream = resp.bytes_stream();
        let mut buffer = Vec::<u8>::new();
        let mut current_event = String::new();
        let mut current_data = String::new();

        while let Some(chunk) = stream.next().await {
            anyhow::ensure!(generation == self.generation(), "服务连接已变更");
            let bytes = chunk.context("read SSE chunk")?;
            buffer.extend_from_slice(&bytes);

            // A multibyte code point may be split across transport chunks.
            while let Some(pos) = buffer.iter().position(|&b| b == b'\n') {
                let mut line = String::from_utf8_lossy(&buffer[..pos]).into_owned();
                buffer.drain(..=pos);
                if line.ends_with('\r') {
                    line.pop();
                }
                if line.is_empty() {
                    if !current_data.is_empty()
                        && state.dispatch(&current_event, &current_data, &tx).await?
                    {
                        return Ok(());
                    }
                    current_event.clear();
                    current_data.clear();
                    continue;
                }
                if line.starts_with(':') {
                    continue;
                }
                if let Some(ev) = line.strip_prefix("event:") {
                    current_event = ev.trim().to_string();
                } else if let Some(d) = line.strip_prefix("data:") {
                    if !current_data.is_empty() {
                        current_data.push('\n');
                    }
                    current_data.push_str(d.trim_start());
                }
            }
        }
        if !current_data.is_empty() && state.dispatch(&current_event, &current_data, &tx).await? {
            return Ok(());
        }
        anyhow::ensure!(
            state.binding.is_none() && self.remote.is_none(),
            "消息结果待确认，请刷新会话"
        );
        Ok(())
    }

    pub async fn subscribe_global_events(
        &self,
        tx: async_channel::Sender<GlobalEvent>,
        notification_titles: bool,
    ) -> Result<()> {
        let mut request = self.request(Method::GET, "/api/chat/events").await?;
        if notification_titles {
            request = request.header("X-Tuka-Notification-Titles", "1");
        }
        let resp = tokio::time::timeout(SESSION_RPC_TIMEOUT, request.send())
            .await?
            .context("connect global events")?;
        if !resp.status().is_success() {
            return Err(anyhow!("global events HTTP {}", resp.status()));
        }
        if tx
            .send(GlobalEvent {
                event_type: "global_connected".into(),
                payload: serde_json::Value::Null,
                timestamp: String::new(),
                received_at: std::time::Instant::now(),
            })
            .await
            .is_err()
        {
            return Ok(());
        }
        let mut stream = resp.bytes_stream();
        let mut buffer = Vec::<u8>::new();
        let mut current_data = String::new();

        while let Some(chunk) = stream.next().await {
            let bytes = chunk?;
            buffer.extend_from_slice(&bytes);
            // A multibyte code point may be split across transport chunks.
            while let Some(pos) = buffer.iter().position(|&b| b == b'\n') {
                let mut line = String::from_utf8_lossy(&buffer[..pos]).into_owned();
                buffer.drain(..=pos);
                if line.ends_with('\r') {
                    line.pop();
                }
                if line.is_empty() {
                    if !current_data.is_empty() {
                        if let Ok(evt) = serde_json::from_str::<GlobalEvent>(&current_data)
                            && tx.send(evt).await.is_err()
                        {
                            return Ok(());
                        }
                        current_data.clear();
                    }
                    continue;
                }
                if let Some(d) = line.strip_prefix("data:") {
                    if !current_data.is_empty() {
                        current_data.push('\n');
                    }
                    current_data.push_str(d.trim_start());
                }
            }
        }
        Ok(())
    }

    pub async fn get_settings(&self) -> Result<PublicSettings> {
        #[derive(Deserialize)]
        struct Wrap {
            settings: PublicSettings,
        }
        let resp = self
            .request(Method::GET, "/api/chat/settings")
            .await?
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp, None).await?.settings)
    }

    pub async fn opencode_usage(&self) -> Result<OpenCodeUsageSnapshot> {
        #[derive(Deserialize, Default)]
        struct ResetTimes {
            rolling: Option<String>,
            weekly: Option<String>,
            monthly: Option<String>,
        }
        #[derive(Deserialize)]
        struct Usage {
            rolling: u8,
            weekly: u8,
            monthly: u8,
            #[serde(default, rename = "resetsAt")]
            resets_at: ResetTimes,
        }
        let resp = self
            .request(Method::GET, "/api/chat/settings/opencode-go/usage")
            .await?
            .timeout(SESSION_RPC_TIMEOUT)
            .send()
            .await?;
        let usage: Usage = Self::check_json(resp, None).await?;
        let parse = |value: Option<String>| {
            value
                .as_deref()
                .and_then(crate::ui::sidebar_model::parse_rfc3339_unix_secs)
                .map(|(unix, _, _)| unix)
        };
        Ok(OpenCodeUsageSnapshot {
            percentages: [usage.rolling, usage.weekly, usage.monthly],
            resets_at: [
                parse(usage.resets_at.rolling),
                parse(usage.resets_at.weekly),
                parse(usage.resets_at.monthly),
            ],
        })
    }

    pub async fn discover_models(
        &self,
        provider: &str,
        key: &str,
        base_url: Option<&str>,
        prefer_cache: bool,
    ) -> Result<ProviderCatalog> {
        self.discover_models_with_catalog(provider, key, base_url, None, prefer_cache)
            .await
    }

    pub async fn discover_models_with_catalog(
        &self,
        provider: &str,
        key: &str,
        base_url: Option<&str>,
        catalog: Option<(&str, bool)>,
        prefer_cache: bool,
    ) -> Result<ProviderCatalog> {
        if self.remote.is_some()
            && key.trim().is_empty()
            && base_url.is_none_or(|v| v.is_empty())
            && catalog.is_none()
        {
            return Self::check_json(
                self.request(Method::GET, "/api/chat/model-catalog")
                    .await?
                    .query(&[("provider", provider)])
                    .send()
                    .await?,
                None,
            )
            .await;
        }
        let mut payload = json!({"provider":provider,"apiKey":key,"preferCache":prefer_cache});
        if let Some(base_url) = base_url
            .filter(|url| !url.trim().is_empty() && (!key.trim().is_empty() || catalog.is_some()))
        {
            payload["baseUrl"] = json!(base_url);
        }
        if let Some((catalog_url, send_key)) = catalog {
            payload["catalogSendKey"] = json!(send_key);
            payload["catalogUrl"] = json!(catalog_url);
        }
        let resp = self
            .request(Method::POST, "/api/chat/settings/models")
            .await?
            .timeout(SESSION_RPC_TIMEOUT)
            .json(&payload)
            .send()
            .await?;
        Self::check_json(resp, None).await
    }

    pub async fn update_model_choice(&self, provider: &str, model: &ChatModel) -> Result<()> {
        let resp = self.request(Method::PUT,"/api/chat/settings/model-choice").await?
            .json(&json!({
                "provider": provider,
                "defaultProvider": provider,
                "model": model.id,
                "thinkingLevel": model.thinking_level
            }))
            .send().await?;
        Self::check_json::<Value>(resp, None).await?;
        Ok(())
    }
    pub async fn update_settings(
        &self,
        payload: Value,
        revision: &str,
    ) -> Result<(PublicSettings, bool)> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Wrap {
            settings: PublicSettings,
            #[serde(default)]
            restart_required: bool,
        }
        let resp = self
            .request(Method::PUT, "/api/chat/settings")
            .await?
            .header("If-Match", revision)
            .json(&payload)
            .send()
            .await?;
        let wrapped: Wrap = Self::check_json(resp, None).await?;
        Ok((wrapped.settings, wrapped.restart_required))
    }

    pub async fn start_openai_oauth(
        &self,
        add_account: bool,
        account_id: Option<&str>,
    ) -> Result<StartOpenAiOAuthResponse> {
        let listener = self.bind_callback().await?;
        let port = listener
            .as_ref()
            .and_then(|l| l.local_addr().ok())
            .map(|a| a.port())
            .unwrap_or_default();
        let resp = self
            .request(Method::POST, "/api/chat/auth/openai/start")
            .await?
            .json(&json!({
                "addAccount": add_account,"callbackPort":port,
                "accountId": account_id.unwrap_or(""),
            }))
            .send()
            .await?;
        let flow = Self::check_json(resp, None).await?;
        if let Some(listener) = listener {
            self.start_callback(listener, &flow)?
        }
        Ok(flow)
    }

    pub async fn openai_oauth_usage(&self) -> Result<CodexUsageSnapshot> {
        let resp = self
            .request(Method::GET, "/api/chat/auth/openai/usage")
            .await?
            .timeout(SESSION_RPC_TIMEOUT)
            .send()
            .await?;
        Self::check_json(resp, None).await
    }

    pub async fn switch_openai_oauth_account(
        &self,
        account_id: &str,
    ) -> Result<(OpenAiOAuthStatus, bool)> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Wrap {
            #[serde(default)]
            status: OpenAiOAuthStatus,
            #[serde(default)]
            restart_required: bool,
        }
        let resp = self
            .request(Method::POST, "/api/chat/auth/openai/switch")
            .await?
            .json(&json!({ "accountId": account_id }))
            .send()
            .await?;
        let wrapped: Wrap = Self::check_json(resp, None).await?;
        Ok((wrapped.status, wrapped.restart_required))
    }

    pub async fn cancel_openai_oauth(&self) -> Result<OpenAiOAuthStatus> {
        self.cancel_callback();
        #[derive(Deserialize)]
        struct Wrap {
            #[serde(default)]
            status: OpenAiOAuthStatus,
        }
        let resp = self
            .request(Method::POST, "/api/chat/auth/openai/cancel")
            .await?
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp, None).await?.status)
    }

    pub async fn logout_openai_oauth(
        &self,
        account_id: Option<&str>,
        reset_client: bool,
    ) -> Result<(OpenAiOAuthStatus, bool)> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Wrap {
            #[serde(default)]
            status: OpenAiOAuthStatus,
            #[serde(default)]
            restart_required: bool,
        }
        let resp = self
            .request(Method::POST, "/api/chat/auth/openai/logout")
            .await?
            .json(&json!({
                "accountId": account_id.unwrap_or(""),
                "resetClient": reset_client,
            }))
            .send()
            .await?;
        let wrapped: Wrap = Self::check_json(resp, None).await?;
        Ok((wrapped.status, wrapped.restart_required))
    }

    pub async fn get_feishu_status(&self) -> Result<FeishuRuntimeStatus> {
        let resp = self
            .request(Method::GET, "/api/chat/feishu/status")
            .await?
            .send()
            .await?;
        Self::check_json(resp, None).await
    }

    pub async fn get_feishu_bind(&self) -> Result<FeishuBindStatus> {
        let resp = self
            .request(Method::GET, "/api/chat/feishu/bind")
            .await?
            .send()
            .await?;
        Self::check_json(resp, None).await
    }

    pub async fn confirm_feishu_bind(&self, code: &str) -> Result<()> {
        let resp = self
            .request(Method::POST, "/api/chat/feishu/bind")
            .await?
            .json(&json!({ "code": code.trim() }))
            .send()
            .await?;
        let _: Value = Self::check_json(resp, None).await?;
        Ok(())
    }

    pub async fn unbind_feishu(&self) -> Result<()> {
        let resp = self
            .request(Method::DELETE, "/api/chat/feishu/bind")
            .await?
            .send()
            .await?;
        let _: Value = Self::check_json(resp, None).await?;
        Ok(())
    }

    pub async fn get_weixin_status(&self) -> Result<WeixinRuntimeStatus> {
        let resp = self
            .request(Method::GET, "/api/chat/weixin/status")
            .await?
            .send()
            .await?;
        Self::check_json(resp, None).await
    }

    pub async fn start_weixin_login(&self) -> Result<WeixinLoginState> {
        let resp = self
            .request(Method::POST, "/api/chat/weixin/login/start")
            .await?
            .send()
            .await?;
        Self::check_json(resp, None).await
    }

    pub async fn get_weixin_login_status(&self, session_id: &str) -> Result<WeixinLoginState> {
        let mut req = self
            .request(Method::GET, "/api/chat/weixin/login/status")
            .await?;
        if !session_id.trim().is_empty() {
            req = req.query(&[("sessionId", session_id.trim())]);
        }
        let resp = req.send().await?;
        Self::check_json(resp, None).await
    }

    pub async fn submit_weixin_verify_code(
        &self,
        session_id: &str,
        code: &str,
    ) -> Result<WeixinLoginState> {
        let resp = self
            .request(Method::POST, "/api/chat/weixin/login/verify")
            .await?
            .json(&json!({
                "sessionId": session_id.trim(),
                "code": code.trim(),
            }))
            .send()
            .await?;
        Self::check_json(resp, None).await
    }

    pub async fn reconnect_weixin(&self) -> Result<WeixinRuntimeStatus> {
        let resp = self
            .request(Method::POST, "/api/chat/weixin/reconnect")
            .await?
            .send()
            .await?;
        Self::check_json(resp, None).await
    }

    pub async fn logout_weixin(&self) -> Result<WeixinRuntimeStatus> {
        #[derive(Deserialize)]
        struct Wrap {
            #[serde(default)]
            status: WeixinRuntimeStatus,
        }
        let resp = self
            .request(Method::DELETE, "/api/chat/weixin/account")
            .await?
            .send()
            .await?;
        let wrapped: Wrap = Self::check_json(resp, None).await?;
        Ok(wrapped.status)
    }

    pub async fn list_schedules(&self) -> Result<Vec<ScheduleView>> {
        #[derive(Deserialize)]
        struct Wrap {
            #[serde(default)]
            schedules: Vec<ScheduleView>,
        }
        let resp = self
            .request(Method::GET, "/api/chat/schedules")
            .await?
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp, None).await?.schedules)
    }

    pub async fn create_schedule(&self, draft: &ScheduleDraft) -> Result<ScheduleView> {
        #[derive(Deserialize)]
        struct Wrap {
            schedule: ScheduleView,
        }
        let resp = self
            .request(Method::POST, "/api/chat/schedules")
            .await?
            .json(draft)
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp, None).await?.schedule)
    }

    pub async fn delete_schedule(&self, id: i64) -> Result<()> {
        let resp = self
            .request(Method::DELETE, &format!("/api/chat/schedules/{}", id))
            .await?
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!("delete schedule failed"));
        }
        Ok(())
    }

    pub async fn run_schedule_now(&self, id: i64) -> Result<ScheduleView> {
        #[derive(Deserialize)]
        struct Wrap {
            schedule: ScheduleView,
        }
        let resp = self
            .request(Method::POST, &format!("/api/chat/schedules/{}/run", id))
            .await?
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp, None).await?.schedule)
    }

    pub async fn list_memories(&self) -> Result<Vec<MemoryEntryView>> {
        let resp = self
            .request(Method::GET, "/api/chat/memories")
            .await?
            .send()
            .await?;
        if resp.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE {
            return Ok(Vec::new());
        }
        let val: Value = Self::check_json(resp, None).await?;
        Ok(Self::parse_memory_entries(&val))
    }

    fn parse_memory_entries(val: &Value) -> Vec<MemoryEntryView> {
        ["notes", "entries", "files"]
            .into_iter()
            .find_map(|key| val.get(key).and_then(Value::as_array))
            .into_iter()
            .flatten()
            .filter_map(|entry| serde_json::from_value(entry.clone()).ok())
            .collect()
    }

    pub async fn read_memory_file(&self, path: &str) -> Result<MemoryFileView> {
        let resp = self
            .request(Method::GET, &memory_file_route(path))
            .await?
            .send()
            .await?;
        Self::check_json(resp, None).await
    }

    pub async fn search_memories(&self, query: &str) -> Result<Vec<MemorySearchMatch>> {
        let resp = self
            .request(Method::GET, "/api/chat/memories/search")
            .await?
            .query(&[("q", query)])
            .send()
            .await?;
        if resp.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE {
            return Ok(Vec::new());
        }
        Self::check_json(resp, None).await
    }

    pub async fn write_memory_file(
        &self,
        path: &str,
        content: &str,
        expected_revision: &str,
    ) -> Result<MemoryEntryView> {
        let resp = self
            .memory_mutation_request(Method::PUT, path, expected_revision, Some(content))
            .await?
            .send()
            .await?;
        Self::check_json(resp, None).await
    }

    pub async fn delete_memory_file(&self, path: &str, expected_revision: &str) -> Result<()> {
        let resp = self
            .memory_mutation_request(Method::DELETE, path, expected_revision, None)
            .await?
            .send()
            .await?;
        if resp.status().is_success() {
            return Ok(());
        }
        Self::check_json(resp, None).await
    }

    async fn memory_mutation_request(
        &self,
        method: Method,
        path: &str,
        expected_revision: &str,
        content: Option<&str>,
    ) -> Result<ApiRequest> {
        let mut body = json!({ "expectedRevision": expected_revision });
        if let Some(content) = content {
            body["content"] = json!(content);
        }
        Ok(self
            .request(method, &memory_file_route(path))
            .await?
            .json(&body))
    }

    pub async fn get_remote_status(&self) -> Result<RemoteRuntimeStatus> {
        #[derive(Deserialize)]
        struct Wrap {
            remote: RemoteRuntimeStatus,
        }
        let resp = self
            .request(Method::GET, "/api/chat/remote/status")
            .await?
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp, None).await?.remote)
    }

    pub async fn revoke_device(&self, id: &str) -> Result<()> {
        anyhow::ensure!(self.remote.is_none() && id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()), "无效设备");
        self.request(Method::DELETE, &format!("/api/chat/remote/devices/{id}"))
            .await?.send().await?.error_for_status()?;
        Ok(())
    }

    pub async fn reveal_remote_token(&self) -> Result<RemoteTokenReveal> {
        if let Some(r) = &self.remote {
            let crate::targets::Transport::Direct(base) = &r.profile.transport else {
                anyhow::bail!("请在目标本机生成配对链接，SSH 本地转发端口不能分享")
            };
            anyhow::ensure!(r.relay.is_none(), "请在目标本机生成加密配对码");
            let token = self.endpoint().token;
            let mut url = reqwest::Url::parse("tuka://connect")?;
            url.query_pairs_mut()
                .append_pair("v", "1")
                .append_pair("url", base)
                .append_pair("token", &token)
                .append_pair("name", &r.profile.name);
            return Ok(RemoteTokenReveal {
                token,
                base_url: base.clone(),
                connect_url: url.to_string(),
                lan_base_url: base.clone(),
                lan_connect_url: url.to_string(),
                ..Default::default()
            });
        }
        let resp = self
            .request(Method::POST, "/api/chat/remote/token/reveal")
            .await?
            .send()
            .await?;
        Self::check_json(resp, None).await
    }

    pub fn can_rotate_remote_token(&self) -> bool {
        self.remote
            .as_ref()
            .is_none_or(|r| r.relay.is_none() && r.caps.read().unwrap().can("manageRemoteAccess"))
    }

    pub async fn rotate_remote_token(&self) -> Result<RemoteTokenReveal> {
        anyhow::ensure!(
            self.can_rotate_remote_token(),
            "当前连接不能重置共享配对 Token"
        );
        let resp = self
            .request(Method::POST, "/api/chat/remote/token/rotate")
            .await?
            .send()
            .await
            .context("轮换结果未确认，请在目标本机检查配对状态，不要重复轮换")?;
        let info: RemoteTokenReveal = Self::check_json(resp, None)
            .await
            .context("未获取新凭据，请在目标本机检查配对状态")?;
        if let Some(r) = &self.remote {
            anyhow::ensure!(!info.token.is_empty(), "轮换结果未知，请从目标本机恢复");
            self.endpoint.write().unwrap().token = info.token.clone();
            r.retry.notify_one();
            if r.remembered.load(std::sync::atomic::Ordering::Acquire) {
                let key = r.profile.credential_key();
                let token = info.token.clone();
                tokio::task::spawn_blocking(move || crate::target_secrets::store(&key, &token))
                    .await?
                    .context("已轮换，系统凭据库更新失败，请在目标本机恢复配对")?;
            }
            if matches!(r.profile.transport, crate::targets::Transport::Direct(_)) {
                return self.reveal_remote_token().await;
            }
        }
        Ok(info)
    }
}

fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => {
                use std::fmt::Write;
                let _ = write!(&mut out, "%{:02X}", byte);
            }
        }
    }
    out
}

fn memory_file_route(path: &str) -> String {
    let path = path
        .split('/')
        .map(url_encode)
        .collect::<Vec<_>>()
        .join("/");
    format!("/api/chat/memories/files/{path}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[tokio::test]
    async fn shell_output_queries_raw_headers_and_streamed_export() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = ApiClient::new(DaemonEndpoint {
            base_url: format!("http://{}", listener.local_addr().unwrap()),
            token: String::new(),
            data_dir: String::new(),
            managed: false,
        });
        let server = tokio::spawn(async move {
            for path in [
                "async-tasks/t/output?stream=stdout&limit=262144&alignLine=1",
                "async-tasks/t/output?stream=stderr&before=300000&limit=262144&alignLine=1",
                "async-tasks/t/output?stream=stdout&cursor=42&limit=262144",
                "async-tasks/t/output",
                "shell-output?invocationId=i&callId=c&stream=stderr&limit=65536&alignLine=1",
                "async-tasks/t/output/raw?stream=stdout&stripAnsi=1&maxBytes=8388608",
                "async-tasks/t/output/raw?stream=stderr&stripAnsi=1",
            ] {
                let (socket, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(socket);
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                assert!(
                    line.starts_with(&format!("GET /api/chat/sessions/s/{path} ")),
                    "{line}"
                );
                while line != "\r\n" {
                    line.clear();
                    assert!(reader.read_line(&mut line).await.unwrap() > 0);
                }
                let text = if path.contains("/raw?") {
                    "你好\n"
                } else {
                    "{}"
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\
                     X-Tuka-Total-Bytes: 123\r\nX-Tuka-From-Bytes: 116\r\n\
                     X-Tuka-Log-Truncated: true\r\nX-Tuka-Logs-Expired: false\r\n\r\n{text}",
                    text.len()
                );
                reader
                    .get_mut()
                    .write_all(response.as_bytes())
                    .await
                    .unwrap();
            }
        });
        let mut query = AsyncOutputQuery {
            limit: Some(262144),
            align_line: true,
            ..Default::default()
        };
        client
            .async_output("s", "t", true, false, query)
            .await
            .unwrap();
        query.before = Some(300000);
        client
            .async_output("s", "t", true, true, query)
            .await
            .unwrap();
        query.cursor = Some(42);
        assert!(
            client
                .async_output("s", "t", true, false, query)
                .await
                .is_err()
        );
        query.before = None;
        query.align_line = false;
        client
            .async_output("s", "t", true, false, query)
            .await
            .unwrap();
        client
            .async_output("s", "t", false, true, query)
            .await
            .unwrap();
        client
            .inline_shell_output("s", "i", "c", true, None, Some(65536), true)
            .await
            .unwrap();
        let raw = client
            .async_output_raw("s", "t", false, true, Some(8388608))
            .await
            .unwrap();
        assert_eq!(raw.text, "你好\n");
        assert_eq!((raw.total_bytes, raw.from_bytes), (123, 116));
        assert!(raw.log_truncated && !raw.logs_expired);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stderr.log");
        client
            .export_async_output("s", "t", true, &path)
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), "你好\n");
        server.await.unwrap();
    }

    #[test]
    fn external_loopback_is_not_a_managed_terminal_target() {
        let client = ApiClient::new(DaemonEndpoint {
            base_url: "http://127.0.0.1:1".into(),
            token: String::new(),
            data_dir: String::new(),
            managed: false,
        });
        assert!(!client.is_managed_local());
        client.update_endpoint(DaemonEndpoint {
            managed: true,
            ..client.endpoint()
        });
        assert!(client.is_managed_local());
    }

    #[test]
    fn memory_list_accepts_current_and_legacy_notes() {
        let entries = ApiClient::parse_memory_entries(&json!({
            "index": "MEMORY.md",
            "notes": [{"path":"notes/coffee.md","name":"咖啡","summary":"不加糖","category":"preference","scope":"global","revision":"r1","updatedAt":"2000-01-01T00:00:00Z"}],
            "entries": [{"path":"notes/legacy.md","title":"旧笔记"}]
        }));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "咖啡");
        assert_eq!(entries[0].summary, "不加糖");
        assert_eq!(entries[0].scope, "global");
        assert_eq!(entries[0].category, "preference");
        assert_eq!(entries[0].revision, "r1");
        assert_eq!(entries[0].updated_at, "2000-01-01T00:00:00Z");
        for key in ["entries", "files"] {
            let entries = ApiClient::parse_memory_entries(&json!({
                (key): [{"path":"notes/legacy.md","title":"旧笔记"}]
            }));
            assert_eq!(entries[0].name, "旧笔记");
            assert!(entries[0].revision.is_empty());
        }
        assert!(ApiClient::parse_memory_entries(&json!({"notes": null})).is_empty());
        let settings: MemorySettings = serde_json::from_value(json!({"enabled": true})).unwrap();
        assert!(settings.enabled);
        assert!(!MemorySettings::default().enabled);

        let file: MemoryFileView = serde_json::from_value(json!({
            "path": "notes/coffee.md", "content": "不加糖", "revision": "r1",
            "offset": 0, "totalBytes": 9,
        }))
        .unwrap();
        assert_eq!(file.path, "notes/coffee.md");
        assert_eq!(file.content, "不加糖");
        assert_eq!(file.revision, "r1");
    }

    #[tokio::test]
    async fn memory_mutations_send_revisions_and_surface_conflicts() {
        let api = ApiClient::new(DaemonEndpoint {
            base_url: "http://127.0.0.1:1".to_string(),
            token: String::new(),
            data_dir: String::new(),
            managed: false,
        });
        let path = "notes/咖啡#.md";
        for (method, content, expected) in [
            (
                Method::PUT,
                Some("新内容"),
                json!({"content":"新内容","expectedRevision":"r1"}),
            ),
            (Method::DELETE, None, json!({"expectedRevision":"r1"})),
        ] {
            let req = api
                .memory_mutation_request(method.clone(), path, "r1", content)
                .await
                .unwrap()
                .build()
                .unwrap();
            assert_eq!(req.method(), &method);
            assert_eq!(
                req.url().path(),
                "/api/chat/memories/files/notes/%E5%92%96%E5%95%A1%23.md"
            );
            assert_eq!(
                serde_json::from_slice::<Value>(req.body().unwrap().as_bytes().unwrap()).unwrap(),
                expected
            );
        }

        let success = gpui::http_client::http::Response::builder()
            .status(200)
            .body(r#"{"path":"notes/咖啡#.md","name":"咖啡","revision":"r2"}"#)
            .unwrap();
        let updated = ApiClient::check_json::<MemoryEntryView>(success.into(), None)
            .await
            .unwrap();
        assert_eq!(updated.revision, "r2");

        let failure = gpui::http_client::http::Response::builder()
            .status(409)
            .body(r#"{"code":"revision_conflict","message":"请读取当前版本后重试"}"#)
            .unwrap();
        let err = ApiClient::check_json::<()>(failure.into(), None)
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "请读取当前版本后重试");
    }

    #[tokio::test]
    async fn session_load_sends_request_id_and_counts_chunked_response_bytes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let body = r#"{"session":{"id":"chat","title":"会话","updatedAt":""},"events":[],"running":false}"#;
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut buffer = [0; 1024];
                let count = stream.read(&mut buffer).unwrap();
                assert!(count > 0);
                request.extend_from_slice(&buffer[..count]);
            }
            let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
            assert!(request.starts_with("get /api/chat/sessions/chat "));
            assert!(request.contains("\r\nx-tuka-session-load-id: desktop-request\r\n"));
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                body.len(),
                body
            )
            .unwrap();
        });
        let client = ApiClient::new(DaemonEndpoint {
            base_url: format!("http://{addr}"),
            token: String::new(),
            data_dir: String::new(),
            managed: false,
        });
        let mut timing = SessionHttpTiming::default();
        let result = client
            .get_session("chat", Some(("desktop-request", &mut timing)))
            .await
            .unwrap();
        assert_eq!(result.session.id, "chat");
        assert_eq!(timing.status, Some(200));
        assert_eq!(timing.response_bytes, Some(body.len()));
        assert!(timing.finished_at.unwrap() >= timing.started_at.unwrap());
        server.join().unwrap();
    }

    #[tokio::test]
    async fn upload_media_bytes_sends_multipart_payload_and_parses_response() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
        let addr = listener.local_addr().unwrap();

        let server_thread = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept request");
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let mut content_length = 0usize;
            let mut header_end = None;
            loop {
                let n = stream.read(&mut buf).expect("read request");
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if header_end.is_none()
                    && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    header_end = Some(pos + 4);
                    let headers = String::from_utf8_lossy(&raw[..pos]);
                    for line in headers.lines() {
                        if let Some((k, v)) = line.split_once(':')
                            && k.eq_ignore_ascii_case("content-length")
                        {
                            content_length = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                if let Some(end) = header_end
                    && raw.len() >= end + content_length
                {
                    break;
                }
            }

            let body = r#"{"media":{"id":"abc123","uri":"tuka-media://abc123","url":"/api/chat/media/abc123","mimeType":"image/png","size":8,"width":1,"height":1,"name":"pasted-image-1.png"}}"#;
            let resp = format!(
                "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).expect("write response");
            raw
        });

        let client = ApiClient::new(DaemonEndpoint {
            base_url: format!("http://{addr}"),
            token: "secret-token".into(),
            data_dir: String::new(),
            managed: false,
        });
        let png_sig = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let media = client
            .upload_media_bytes(png_sig.clone(), "pasted-image-1.png", "image/png")
            .await
            .expect("upload_media_bytes should succeed");

        let raw_req = server_thread.join().expect("server thread");
        let req_text = String::from_utf8_lossy(&raw_req);
        assert!(req_text.starts_with("POST /api/chat/media HTTP/1.1\r\n"));
        assert!(req_text.contains("authorization: Bearer secret-token"));
        assert!(req_text.contains("x-tuka-user-id: local"));
        assert!(req_text.contains("multipart/form-data"));
        assert!(req_text.contains("name=\"file\""));
        assert!(req_text.contains("filename=\"pasted-image-1.png\""));
        assert!(raw_req.windows(png_sig.len()).any(|w| w == png_sig.as_slice()));

        assert_eq!(media.id, "abc123");
        assert_eq!(media.uri, "tuka-media://abc123");
        assert_eq!(media.mime_type, "image/png");
        assert_eq!(media.name, "pasted-image-1.png");
    }

    #[tokio::test]
    async fn steer_run_parses_queued_and_not_running_responses() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
        let addr = listener.local_addr().unwrap();

        let server_thread = std::thread::spawn(move || {
            for idx in 0..2 {
                let (mut stream, _) = listener.accept().expect("accept request");
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let resp = if idx == 0 {
                    let body = r#"{"steer":{"id":"st-1","sessionId":"sess-1","text":"拖动三列符号","createdAt":"2026-12-04T13:00:00Z"}}"#;
                    format!(
                        "HTTP/1.1 202 Accepted\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else {
                    let body = r#"{"code":"not_running","message":"当前会话未在运行"}"#;
                    format!(
                        "HTTP/1.1 409 Conflict\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                };
                stream.write_all(resp.as_bytes()).expect("write response");
            }
        });

        let client = ApiClient::new(DaemonEndpoint {
            base_url: format!("http://{addr}"),
            token: "secret-token".into(),
            data_dir: String::new(),
            managed: false,
        });

        match client
            .steer_run("sess-1", "拖动三列符号")
            .await
            .expect("queued steer")
        {
            SteerRunOutcome::Queued(msg) => {
                assert_eq!(msg.id, "st-1");
                assert_eq!(msg.text, "拖动三列符号");
            }
            SteerRunOutcome::NotRunning => panic!("expected queued outcome"),
        }

        match client
            .steer_run("sess-1", "拖动三列符号")
            .await
            .expect("not running steer")
        {
            SteerRunOutcome::NotRunning => {}
            SteerRunOutcome::Queued(_) => panic!("expected not_running outcome"),
        }

        server_thread.join().expect("server thread");
    }

    #[tokio::test]
    async fn delete_session_handles_deleted_not_found_and_error_message() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
        let addr = listener.local_addr().unwrap();

        let server_thread = std::thread::spawn(move || {
            for idx in 0..3 {
                let (mut stream, _) = listener.accept().expect("accept request");
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let resp = match idx {
                    0 => "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string(),
                    1 => {
                        let body = r#"{"code":"not_found","message":"会话不存在"}"#;
                        format!(
                            "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    }
                    _ => {
                        let body = r#"{"code":"session_busy","message":"会话正在处理另一项请求"}"#;
                        format!(
                            "HTTP/1.1 409 Conflict\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    }
                };
                stream.write_all(resp.as_bytes()).expect("write response");
            }
        });

        let client = ApiClient::new(DaemonEndpoint {
            base_url: format!("http://{addr}"),
            token: "secret-token".into(),
            data_dir: String::new(),
            managed: false,
        });

        assert_eq!(
            client.delete_session("sess-1").await.unwrap(),
            DeleteSessionOutcome::Deleted
        );
        assert_eq!(
            client.delete_session("sess-1").await.unwrap(),
            DeleteSessionOutcome::NotFound
        );
        let err = client.delete_session("sess-busy").await.unwrap_err();
        assert_eq!(err.to_string(), "会话正在处理另一项请求");

        server_thread.join().expect("server thread");
    }

    #[tokio::test]
    async fn list_sessions_supports_cursor_and_bounded_multipage_limit() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
        let addr = listener.local_addr().unwrap();

        let server_thread = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for idx in 0..3 {
                let (mut stream, _) = listener.accept().expect("accept request");
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).expect("read request");
                let line = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_string();
                requests.push(line);
                let body = match idx {
                    0 => r#"{"sessions":[{"projectId":"p1","id":"s7","title":"s7","updatedAt":"2026-12-23T01:00:00Z"},{"projectId":"p1","id":"s8","title":"s8","updatedAt":"2026-12-23T00:59:00Z"}],"nextCursor":"cur-2"}"#.to_string(),
                    1 => {
                        let items: Vec<_> = (0..100)
                            .map(|i| format!(r#"{{"projectId":"p1","id":"m{i}","title":"m{i}","updatedAt":"2026-12-23T01:00:00Z"}}"#))
                            .collect();
                        format!(r#"{{"sessions":[{}],"nextCursor":"cur-100"}}"#, items.join(","))
                    }
                    _ => {
                        let items: Vec<_> = (100..105)
                            .map(|i| format!(r#"{{"projectId":"p1","id":"m{i}","title":"m{i}","updatedAt":"2026-12-23T00:58:00Z"}}"#))
                            .collect();
                        format!(r#"{{"sessions":[{}],"nextCursor":"cur-105"}}"#, items.join(","))
                    }
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(resp.as_bytes()).expect("write response");
            }
            requests
        });

        let client = ApiClient::new(DaemonEndpoint {
            base_url: format!("http://{addr}"),
            token: "secret-token".into(),
            data_dir: String::new(),
            managed: false,
        });

        // 1. Single-page incremental cursor fetch stops once target count is satisfied.
        let page = client
            .list_sessions(SessionListQuery {
                project: Some("p1"),
                pinned: Some(false),
                limit_override: Some(2),
                cursor: Some("cur-1"),
                ..Default::default()
            })
            .await
            .expect("cursor page");
        assert_eq!(page.sessions.len(), 2);
        assert_eq!(page.next_cursor, "cur-2");

        // 2. Bounded multi-page fetch (> 100) stops cleanly at 105 items.
        let multipage = client
            .list_sessions(SessionListQuery {
                project: Some("p1"),
                pinned: Some(false),
                limit_override: Some(105),
                ..Default::default()
            })
            .await
            .expect("multipage");
        assert_eq!(multipage.sessions.len(), 105);
        assert_eq!(multipage.next_cursor, "cur-105");

        let requests = server_thread.join().expect("server thread");
        assert!(requests[0].contains("projectId=p1"));
        assert!(requests[0].contains("pinned=false"));
        assert!(requests[0].contains("limit=2"));
        assert!(requests[0].contains("cursor=cur-1"));
        assert!(requests[1].contains("limit=100"));
        assert!(requests[2].contains("limit=5"));
        assert!(requests[2].contains("cursor=cur-100"));
    }
}

#[cfg(test)]
mod harness;
