use crate::api::types::*;
use crate::sidecar::DaemonEndpoint;
use anyhow::{Context, Result, anyhow};
use futures_util::StreamExt;
use reqwest::{Client, Method, RequestBuilder};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, RwLock};

#[derive(Clone)]
pub struct ApiClient {
    http: Client,
    endpoint: Arc<RwLock<DaemonEndpoint>>,
}

impl ApiClient {
    pub fn new(endpoint: DaemonEndpoint) -> Self {
        let http = Client::builder()
            .no_proxy()
            .build()
            .expect("build reqwest client");
        Self {
            http,
            endpoint: Arc::new(RwLock::new(endpoint)),
        }
    }

    pub fn update_endpoint(&self, endpoint: DaemonEndpoint) {
        *self.endpoint.write().unwrap() = endpoint;
    }

    pub fn endpoint(&self) -> DaemonEndpoint {
        self.endpoint.read().unwrap().clone()
    }

    /// Resolves a relative `/api/chat/media/...` or `tuka-media://<sha256>` URI
    /// to a loopback URL carrying the daemon auth token.
    pub fn authenticated_media_url(&self, raw_url: &str) -> String {
        let ep = self.endpoint();
        let trimmed = raw_url.trim();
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
        let ep = self.endpoint();
        format!(
            "{}/api/chat/image_proxy?url={}&token={}",
            ep.base_url,
            url_encode(target_url.trim()),
            url_encode(&ep.token)
        )
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let ep = self.endpoint();
        let url = format!("{}{path}", ep.base_url);
        let mut req = self.http.request(method, url);
        if !ep.token.is_empty() {
            req = req.bearer_auth(&ep.token);
        }
        req.header("X-Tuke-User-ID", "local")
    }

    async fn check_json<T: serde::de::DeserializeOwned>(resp: reqwest::Response) -> Result<T> {
        let status = resp.status();
        let text = resp.text().await.context("read HTTP response body")?;
        if !status.is_success() {
            if let Ok(err) = serde_json::from_str::<ErrorView>(&text) {
                if !err.message.is_empty() {
                    return Err(anyhow!("{}", err.message));
                }
            }
            return Err(anyhow!("HTTP {status}: {text}"));
        }
        serde_json::from_str(&text).with_context(|| format!("decode JSON: {text}"))
    }

    pub async fn list_projects(&self) -> Result<Vec<Project>> {
        #[derive(Deserialize)]
        struct Wrap {
            projects: Vec<Project>,
        }
        let resp = self
            .request(Method::GET, "/api/chat/projects")
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp).await?.projects)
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
            .json(&json!({"name":name,"roots":roots}))
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp).await?.project)
    }

    pub async fn delete_project(&self, id: &str) -> Result<()> {
        let resp = self
            .request(
                Method::DELETE,
                &format!("/api/chat/projects/{}", url_encode(id)),
            )
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!(
                "delete project failed: {}",
                resp.text().await.unwrap_or_default()
            ));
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
        Self::check_json(self.request(Method::GET, &path).send().await?).await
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
        Self::check_json(self.request(Method::GET, &path).send().await?).await
    }

    pub async fn workspace_git_diff(
        &self,
        project: &str,
        session: &str,
        file_path: &str,
    ) -> Result<WorkspaceGitDiff> {
        let path = format!(
            "/api/chat/workspace/diff?projectId={}&sessionId={}&path={}",
            url_encode(project),
            url_encode(session),
            url_encode(file_path)
        );
        Self::check_json(self.request(Method::GET, &path).send().await?).await
    }

    pub async fn list_models(&self) -> Result<ModelsResponse> {
        let resp = self.request(Method::GET, "/api/chat/models").send().await?;
        Self::check_json(resp).await
    }

    pub async fn list_sessions(
        &self,
        query: &str,
        project: Option<&str>,
        unread: bool,
        archived: bool,
        expanded: bool,
    ) -> Result<SessionListResponse> {
        let limit = if expanded { 100 } else { TASK_PREVIEW_LIMIT };
        let mut path =
            format!("/api/chat/sessions?limit={limit}&unread={unread}&archived={archived}");
        if let Some(id) = project {
            path.push_str(&format!("&projectId={}", url_encode(id)));
        }
        if !query.trim().is_empty() {
            path.push_str(&format!("&q={}", url_encode(query.trim())));
        }
        let resp = self.request(Method::GET, &path).send().await?;
        let mut result: SessionListResponse = Self::check_json(resp).await?;
        let mut seen: std::collections::HashSet<_> =
            result.sessions.iter().map(|i| i.id.clone()).collect();
        while expanded && !result.next_cursor.is_empty() {
            let resp = self
                .request(
                    Method::GET,
                    &format!("{path}&cursor={}", url_encode(&result.next_cursor)),
                )
                .send()
                .await?;
            let page: SessionListResponse = Self::check_json(resp).await?;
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

    pub async fn get_session(&self, session_id: &str) -> Result<SessionDetailResponse> {
        let resp = self
            .request(Method::GET, &format!("/api/chat/sessions/{session_id}"))
            .send()
            .await?;
        Self::check_json(resp).await
    }

    pub async fn get_run_events(&self, session_id: &str, cursor: u64) -> Result<RunEventsResponse> {
        let resp = self
            .request(
                Method::GET,
                &format!("/api/chat/sessions/{session_id}/run_events?cursor={cursor}"),
            )
            .send()
            .await?;
        Self::check_json(resp).await
    }

    pub async fn list_pending_questions(&self) -> Result<Vec<PendingQuestion>> {
        #[derive(Deserialize)]
        struct Wrap {
            #[serde(default)]
            questions: Vec<PendingQuestion>,
        }
        let resp = self
            .request(Method::GET, "/api/chat/questions")
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp).await?.questions)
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
            .json(&req)
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            if let Ok(err) = serde_json::from_str::<ErrorView>(&text) {
                if !err.message.is_empty() {
                    return Err(anyhow!("{}", err.message));
                }
            }
            return Err(anyhow!("answer question failed ({status}): {text}"));
        }
        Ok(())
    }

    pub async fn update_navigation(&self, id: &str, patch: Value) -> Result<()> {
        self.request(
            Method::PATCH,
            &format!("/api/chat/sessions/{id}/navigation"),
        )
        .json(&patch)
        .send()
        .await?
        .error_for_status()?;
        Ok(())
    }

    pub async fn delete_session(&self, session_id: &str) -> Result<()> {
        let resp = self
            .request(Method::DELETE, &format!("/api/chat/sessions/{session_id}"))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!(
                "delete session failed: {}",
                resp.text().await.unwrap_or_default()
            ));
        }
        Ok(())
    }

    pub async fn cancel_run(&self, session_id: &str) -> Result<()> {
        let resp = self
            .request(
                Method::POST,
                &format!("/api/chat/sessions/{session_id}/cancel"),
            )
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!(
                "cancel run failed: {}",
                resp.text().await.unwrap_or_default()
            ));
        }
        Ok(())
    }

    pub async fn rollback_session(&self, session_id: &str, event_id: &str) -> Result<()> {
        let resp = self
            .request(
                Method::POST,
                &format!("/api/chat/sessions/{session_id}/rollback"),
            )
            .json(&json!({ "eventId": event_id }))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!(
                "rollback failed: {}",
                resp.text().await.unwrap_or_default()
            ));
        }
        Ok(())
    }

    pub async fn export_session_markdown(&self, session_id: &str) -> Result<String> {
        let resp = self
            .request(
                Method::GET,
                &format!("/api/chat/sessions/{session_id}/export"),
            )
            .send()
            .await?;
        let status = resp.status();
        let body = resp.text().await?;
        if !status.is_success() {
            return Err(anyhow!("export failed ({status}): {body}"));
        }
        Ok(body)
    }

    pub async fn import_local_media(&self, local_path: &Path) -> Result<MediaObject> {
        let resp = self
            .request(Method::POST, "/api/chat/media")
            .json(&json!({ "path": local_path.to_string_lossy() }))
            .send()
            .await?;
        #[derive(Deserialize)]
        struct Wrap {
            media: MediaObject,
        }
        let wrapped: Wrap = Self::check_json(resp).await?;
        Ok(wrapped.media)
    }

    pub async fn run_sse(
        &self,
        req: RunSSERequest,
        tx: async_channel::Sender<RunStreamMessage>,
    ) -> Result<()> {
        let resp = self
            .request(Method::POST, "/api/chat/run_sse")
            .json(&req)
            .send()
            .await
            .context("connect run_sse")?;
        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            if let Ok(err) = serde_json::from_str::<ErrorView>(&text) {
                let _ = tx.send(RunStreamMessage::Error(err.clone())).await;
                return Err(anyhow!("{}", err.message));
            }
            return Err(anyhow!("run_sse failed: {text}"));
        }

        let mut stream = resp.bytes_stream();
        let mut buffer = String::new();
        let mut current_event = String::new();
        let mut current_data = String::new();

        while let Some(chunk) = stream.next().await {
            let bytes = chunk.context("read SSE chunk")?;
            let text = String::from_utf8_lossy(&bytes);
            buffer.push_str(&text);

            while let Some(pos) = buffer.find('\n') {
                let mut line = buffer[..pos].to_string();
                buffer.drain(..=pos);
                if line.ends_with('\r') {
                    line.pop();
                }
                if line.is_empty() {
                    if !current_data.is_empty() {
                        dispatch_run_sse(&current_event, &current_data, &tx).await;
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
        if !current_data.is_empty() {
            dispatch_run_sse(&current_event, &current_data, &tx).await;
        }
        Ok(())
    }

    pub async fn subscribe_global_events(
        &self,
        tx: async_channel::Sender<GlobalEvent>,
    ) -> Result<()> {
        let resp = self
            .request(Method::GET, "/api/chat/events")
            .send()
            .await
            .context("connect global events")?;
        if !resp.status().is_success() {
            return Err(anyhow!("global events HTTP {}", resp.status()));
        }
        let mut stream = resp.bytes_stream();
        let mut buffer = String::new();
        let mut current_data = String::new();

        while let Some(chunk) = stream.next().await {
            let bytes = chunk?;
            buffer.push_str(&String::from_utf8_lossy(&bytes));
            while let Some(pos) = buffer.find('\n') {
                let mut line = buffer[..pos].to_string();
                buffer.drain(..=pos);
                if line.ends_with('\r') {
                    line.pop();
                }
                if line.is_empty() {
                    if !current_data.is_empty() {
                        if let Ok(evt) = serde_json::from_str::<GlobalEvent>(&current_data) {
                            if tx.send(evt).await.is_err() {
                                return Ok(());
                            }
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
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp).await?.settings)
    }

    pub async fn update_settings(&self, payload: Value) -> Result<(PublicSettings, bool)> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Wrap {
            settings: PublicSettings,
            #[serde(default)]
            restart_required: bool,
        }
        let resp = self
            .request(Method::PUT, "/api/chat/settings")
            .json(&payload)
            .send()
            .await?;
        let wrapped: Wrap = Self::check_json(resp).await?;
        Ok((wrapped.settings, wrapped.restart_required))
    }

    pub async fn get_feishu_status(&self) -> Result<FeishuRuntimeStatus> {
        let resp = self
            .request(Method::GET, "/api/chat/feishu/status")
            .send()
            .await?;
        Self::check_json(resp).await
    }

    pub async fn get_feishu_bind(&self) -> Result<FeishuBindStatus> {
        let resp = self
            .request(Method::GET, "/api/chat/feishu/bind")
            .send()
            .await?;
        Self::check_json(resp).await
    }

    pub async fn confirm_feishu_bind(&self, code: &str) -> Result<()> {
        let resp = self
            .request(Method::POST, "/api/chat/feishu/bind")
            .json(&json!({ "code": code.trim() }))
            .send()
            .await?;
        let _: Value = Self::check_json(resp).await?;
        Ok(())
    }

    pub async fn unbind_feishu(&self) -> Result<()> {
        let resp = self
            .request(Method::DELETE, "/api/chat/feishu/bind")
            .send()
            .await?;
        let _: Value = Self::check_json(resp).await?;
        Ok(())
    }

    pub async fn list_skills(&self) -> Result<Vec<SkillMetadataView>> {
        #[derive(Deserialize)]
        struct Wrap {
            #[serde(default)]
            skills: Vec<SkillMetadataView>,
        }
        let resp = self.request(Method::GET, "/api/chat/skills").send().await?;
        Ok(Self::check_json::<Wrap>(resp).await?.skills)
    }

    pub async fn import_skill_dir(&self, path: &Path) -> Result<SkillDetailView> {
        #[derive(Deserialize)]
        struct Wrap {
            skill: SkillDetailView,
        }
        let resp = self
            .request(Method::POST, "/api/chat/skills/import-dir")
            .json(&json!({ "path": path.to_string_lossy() }))
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp).await?.skill)
    }

    pub async fn delete_skill(&self, name: &str) -> Result<()> {
        let resp = self
            .request(Method::DELETE, &format!("/api/chat/skills/{name}"))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!(
                "delete skill failed: {}",
                resp.text().await.unwrap_or_default()
            ));
        }
        Ok(())
    }

    pub async fn list_schedules(&self) -> Result<Vec<ScheduleView>> {
        #[derive(Deserialize)]
        struct Wrap {
            #[serde(default)]
            schedules: Vec<ScheduleView>,
        }
        let resp = self
            .request(Method::GET, "/api/chat/schedules")
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp).await?.schedules)
    }

    pub async fn create_schedule(&self, draft: &ScheduleDraft) -> Result<ScheduleView> {
        #[derive(Deserialize)]
        struct Wrap {
            schedule: ScheduleView,
        }
        let resp = self
            .request(Method::POST, "/api/chat/schedules")
            .json(draft)
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp).await?.schedule)
    }

    pub async fn delete_schedule(&self, id: i64) -> Result<()> {
        let resp = self
            .request(Method::DELETE, &format!("/api/chat/schedules/{id}"))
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
            .request(Method::POST, &format!("/api/chat/schedules/{id}/run"))
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp).await?.schedule)
    }

    pub async fn list_memories(&self) -> Result<Vec<MemoryEntryView>> {
        let resp = self
            .request(Method::GET, "/api/chat/memories")
            .send()
            .await?;
        if resp.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE {
            return Ok(Vec::new());
        }
        let val: Value = Self::check_json(resp).await?;
        if let Some(arr) = val
            .get("entries")
            .or_else(|| val.get("files"))
            .and_then(|v| v.as_array())
        {
            let parsed: Vec<MemoryEntryView> = arr
                .iter()
                .filter_map(|v| serde_json::from_value(v.clone()).ok())
                .collect();
            return Ok(parsed);
        }
        Ok(Vec::new())
    }

    pub async fn read_memory_file(&self, path: &str) -> Result<String> {
        let resp = self
            .request(Method::GET, &format!("/api/chat/memories/files/{path}"))
            .send()
            .await?;
        let val: Value = Self::check_json(resp).await?;
        Ok(val
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string())
    }

    pub async fn write_memory_file(&self, path: &str, content: &str) -> Result<()> {
        let resp = self
            .request(Method::PUT, &format!("/api/chat/memories/files/{path}"))
            .json(&json!({ "content": content }))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!(
                "save memory failed: {}",
                resp.text().await.unwrap_or_default()
            ));
        }
        Ok(())
    }

    pub async fn delete_memory_file(&self, path: &str) -> Result<()> {
        let resp = self
            .request(Method::DELETE, &format!("/api/chat/memories/files/{path}"))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!("delete memory failed"));
        }
        Ok(())
    }
}

async fn dispatch_run_sse(
    event_name: &str,
    data: &str,
    tx: &async_channel::Sender<RunStreamMessage>,
) {
    match event_name {
        "session" => {
            if let Ok(ev) = serde_json::from_str::<SessionSSEEvent>(data) {
                let _ = tx.send(RunStreamMessage::Session(ev)).await;
            }
        }
        "event" => {
            if let Ok(ev) = serde_json::from_str::<EventView>(data) {
                let _ = tx.send(RunStreamMessage::Event(ev)).await;
            }
        }
        "done" => {
            let _ = tx.send(RunStreamMessage::Done).await;
        }
        "error" => {
            if let Ok(err) = serde_json::from_str::<ErrorView>(data) {
                let _ = tx.send(RunStreamMessage::Error(err)).await;
            }
        }
        _ => {}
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
