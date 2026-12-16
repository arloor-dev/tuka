use axum::body::{to_bytes, Body};
use axum::extract::{FromRequest, Multipart, Path, Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::Response;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use tracing::info;

use crate::app::error::{ApiError, AppResult};
use crate::app::state::AppState;
use crate::service::agent_service::ModelCatalog;

/// Limits mirror the web client contract (web/app/routes/api/agent).
const MAX_MESSAGE_LENGTH: usize = 32_000;
const MAX_SESSION_ID_LENGTH: usize = 200;
const MAX_TITLE_LENGTH: usize = 100;
const MAX_UPSTREAM_BODY_BYTES: usize = 64 * 1024;
const MAX_REQUEST_BODY_BYTES: usize = 256 * 1024;
const MAX_RUN_REQUEST_BODY_BYTES: usize = 64 * 1024;
const MAX_MEDIA_BYTES: usize = 10 * 1024 * 1024;
const MAX_IMAGES_PER_TURN: usize = 4;
const MAX_FILES_PER_TURN: usize = 4;
const MAX_ATTACHMENTS_PER_TURN: usize = 4;
const MAX_PROXIED_IMAGE_URL_LENGTH: usize = 4096;
const MAX_MEMORY_PATH_BYTES: usize = 200;

#[derive(Deserialize)]
struct RunSseInput {
    message: String,
    #[serde(rename = "sessionId")]
    session_id: Option<String>,
    model: Option<String>,
    #[serde(default)]
    images: Vec<ImageInput>,
    #[serde(default)]
    files: Vec<FileInput>,
}

#[derive(Deserialize)]
struct ImageInput {
    name: String,
    #[serde(rename = "mimeType")]
    mime_type: String,
    url: String,
}

#[derive(Deserialize)]
struct FileInput {
    name: String,
    #[serde(rename = "mimeType")]
    mime_type: String,
    url: String,
}

pub async fn upload_media(
    State(state): State<AppState>,
    request: Request,
) -> AppResult<(StatusCode, Json<Value>)> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let mut multipart = Multipart::from_request(request, &state)
        .await
        .map_err(|_| ApiError::bad_request("文件上传格式无效。"))?;
    let mut upload: Option<(String, String, Vec<u8>)> = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|_| ApiError::bad_request("文件上传格式无效。"))?
    {
        if field.name() != Some("file") || upload.is_some() {
            continue;
        }
        let name = field.file_name().unwrap_or("file").trim().to_string();
        let declared_mime = field.content_type().unwrap_or("").trim();
        let mime_type = normalized_upload_mime(&name, declared_mime)
            .ok_or_else(|| ApiError::bad_request("不支持这种文件格式。"))?;
        let bytes = field
            .bytes()
            .await
            .map_err(|_| ApiError::bad_request("读取文件失败。"))?;
        if bytes.is_empty() || bytes.len() > MAX_MEDIA_BYTES {
            return Err(ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "单个文件不能超过 10 MiB。",
            ));
        }
        upload = Some((
            if name.is_empty() || name.len() > 200 {
                "file".into()
            } else {
                name
            },
            mime_type,
            bytes.to_vec(),
        ));
    }
    let (name, mime_type, bytes) = upload.ok_or_else(|| ApiError::bad_request("缺少文件。"))?;
    let uploaded = state
        .agent_service
        .upload_media(&name, &mime_type, bytes)
        .await?;
    info!(
        user_id = user.user_id,
        sha256 = uploaded.sha256,
        "mobile agent media uploaded"
    );
    let status = if uploaded.deduplicated {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((
        status,
        Json(json!({
            "name": name,
            "mimeType": uploaded.content_type,
            "url": uploaded.url,
            "size": uploaded.size,
            "sha256": uploaded.sha256,
            "deduplicated": uploaded.deduplicated,
            "expiresAt": uploaded.expires_at,
        })),
    ))
}

#[derive(Deserialize)]
struct AgentSettingsInput {
    #[serde(rename = "defaultModel")]
    default_model: String,
}

#[derive(Deserialize)]
struct RenameInput {
    title: Option<String>,
    starred: Option<bool>,
}

pub async fn get_settings(
    State(state): State<AppState>,
    request: Request,
) -> AppResult<Json<Value>> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let catalog = state.agent_service.model_catalog().await;
    let stored = state.users_repo.get_default_model(&user.user_id).await?;
    let default_model = normalize_model(&stored, &catalog);
    Ok(Json(settings_json(&default_model, &catalog)))
}

pub async fn update_settings(
    State(state): State<AppState>,
    request: Request,
) -> AppResult<Json<Value>> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let input: AgentSettingsInput = read_json_body(request, MAX_REQUEST_BODY_BYTES).await?;
    let catalog = state.agent_service.model_catalog().await;
    let default_model = validate_model(&input.default_model, &catalog)?;
    state
        .users_repo
        .set_default_model(&user.user_id, &default_model)
        .await?;
    Ok(Json(settings_json(&default_model, &catalog)))
}

fn settings_json(default_model: &str, catalog: &ModelCatalog) -> Value {
    json!({
        "defaultModel": default_model,
        "models": catalog.names(),
    })
}

/// Clamp a stored per-user default onto the live catalog so a provider that
/// was removed from the legacy upstream silently falls back to its default.
fn normalize_model(stored: &str, catalog: &ModelCatalog) -> String {
    let model = stored.trim().to_ascii_lowercase();
    if catalog.contains(&model) {
        model
    } else {
        catalog.default_model.clone()
    }
}

pub async fn list_sessions(State(state): State<AppState>, request: Request) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let query = request
        .uri()
        .query()
        .map(|value| format!("?{value}"))
        .unwrap_or_default();
    let upstream = state
        .agent_service
        .forward(
            reqwest::Method::GET,
            &format!("/api/chat/sessions{query}"),
            &user.user_id,
            "application/json",
            None,
        )
        .await?;
    info!(
        user_id = user.user_id,
        "mobile agent list sessions forwarded"
    );
    project_upstream(upstream).await
}

/// List the user's custom skills (metadata only). Skill create/update/delete
/// is intentionally not exposed to mobile clients: management happens on the
/// web, mobile is read-only.
pub async fn list_skills(State(state): State<AppState>, request: Request) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let upstream = state
        .agent_service
        .forward(
            reqwest::Method::GET,
            "/api/chat/skills",
            &user.user_id,
            "application/json",
            None,
        )
        .await?;
    project_upstream(upstream).await
}

pub async fn get_skill(
    State(state): State<AppState>,
    Path(name): Path<String>,
    request: Request,
) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let name = validate_skill_name(&name)?;
    let upstream = state
        .agent_service
        .forward(
            reqwest::Method::GET,
            &format!("/api/chat/skills/{}", urlencoding(&name)),
            &user.user_id,
            "application/json",
            None,
        )
        .await?;
    project_upstream(upstream).await
}

/// Read the current user's Feishu binding status (bound / openId / boundAt).
/// Binding confirmation itself stays on the web: the /bind link issued in a
/// Feishu DM opens the web confirm page. Mobile only shows and removes it.
pub async fn get_feishu_bind(
    State(state): State<AppState>,
    request: Request,
) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let upstream = state
        .agent_service
        .forward(
            reqwest::Method::GET,
            "/api/chat/feishu/bind",
            &user.user_id,
            "application/json",
            None,
        )
        .await?;
    project_upstream(upstream).await
}

pub async fn delete_feishu_bind(
    State(state): State<AppState>,
    request: Request,
) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let upstream = state
        .agent_service
        .forward(
            reqwest::Method::DELETE,
            "/api/chat/feishu/bind",
            &user.user_id,
            "application/json",
            None,
        )
        .await?;
    info!(
        user_id = user.user_id,
        "mobile agent feishu unbind forwarded"
    );
    project_upstream(upstream).await
}

pub async fn list_schedules(
    State(state): State<AppState>,
    request: Request,
) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let upstream = state
        .agent_service
        .forward(
            reqwest::Method::GET,
            "/api/chat/schedules",
            &user.user_id,
            "application/json",
            None,
        )
        .await?;
    info!(
        user_id = user.user_id,
        "mobile agent list schedules forwarded"
    );
    project_upstream(upstream).await
}

pub async fn create_schedule(
    State(state): State<AppState>,
    request: Request,
) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let body = to_bytes(request.into_body(), MAX_REQUEST_BODY_BYTES)
        .await
        .map_err(|_| ApiError::bad_request("请求内容必须是有效的 JSON。"))?;
    let upstream = state
        .agent_service
        .forward(
            reqwest::Method::POST,
            "/api/chat/schedules",
            &user.user_id,
            "application/json",
            Some(body.to_vec()),
        )
        .await?;
    info!(
        user_id = user.user_id,
        "mobile agent create schedule forwarded"
    );
    project_upstream(upstream).await
}

pub async fn get_schedule(
    State(state): State<AppState>,
    Path(id): Path<String>,
    request: Request,
) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let id = validate_schedule_id(&id)?;
    let upstream = state
        .agent_service
        .forward(
            reqwest::Method::GET,
            &format!("/api/chat/schedules/{id}"),
            &user.user_id,
            "application/json",
            None,
        )
        .await?;
    project_upstream(upstream).await
}

pub async fn update_schedule(
    State(state): State<AppState>,
    Path(id): Path<String>,
    request: Request,
) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let id = validate_schedule_id(&id)?;
    let body = to_bytes(request.into_body(), MAX_REQUEST_BODY_BYTES)
        .await
        .map_err(|_| ApiError::bad_request("请求内容必须是有效的 JSON。"))?;
    let upstream = state
        .agent_service
        .forward(
            reqwest::Method::PUT,
            &format!("/api/chat/schedules/{id}"),
            &user.user_id,
            "application/json",
            Some(body.to_vec()),
        )
        .await?;
    info!(
        user_id = user.user_id,
        "mobile agent update schedule forwarded"
    );
    project_upstream(upstream).await
}

pub async fn delete_schedule(
    State(state): State<AppState>,
    Path(id): Path<String>,
    request: Request,
) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let id = validate_schedule_id(&id)?;
    let upstream = state
        .agent_service
        .forward(
            reqwest::Method::DELETE,
            &format!("/api/chat/schedules/{id}"),
            &user.user_id,
            "application/json",
            None,
        )
        .await?;
    info!(
        user_id = user.user_id,
        "mobile agent delete schedule forwarded"
    );
    project_upstream(upstream).await
}

pub async fn run_schedule(
    State(state): State<AppState>,
    Path(id): Path<String>,
    request: Request,
) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let id = validate_schedule_id(&id)?;
    let upstream = state
        .agent_service
        .forward(
            reqwest::Method::POST,
            &format!("/api/chat/schedules/{id}/run"),
            &user.user_id,
            "application/json",
            None,
        )
        .await?;
    info!(
        user_id = user.user_id,
        "mobile agent run schedule forwarded"
    );
    project_upstream(upstream).await
}

pub async fn get_session(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    request: Request,
) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let session_id = validate_session_id(&session_id)?;
    let upstream = state
        .agent_service
        .forward(
            reqwest::Method::GET,
            &format!("/api/chat/sessions/{}", urlencoding(&session_id)),
            &user.user_id,
            "application/json",
            None,
        )
        .await?;
    project_upstream(upstream).await
}

/// Return the active run's temporary projected event stream. The cursor query
/// is forwarded unchanged so the Android client only receives events added
/// since its previous poll, including partial events that SessionService does
/// not persist.
pub async fn get_run_events(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    request: Request,
) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let session_id = validate_session_id(&session_id)?;
    let query = request
        .uri()
        .query()
        .map(|value| format!("?{value}"))
        .unwrap_or_default();
    let upstream = state
        .agent_service
        .forward(
            reqwest::Method::GET,
            &format!(
                "/api/chat/sessions/{}/run_events{}",
                urlencoding(&session_id),
                query
            ),
            &user.user_id,
            "application/json",
            None,
        )
        .await?;
    project_upstream(upstream).await
}

pub async fn rename_session(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    request: Request,
) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let session_id = validate_session_id(&session_id)?;
    let input: RenameInput = read_json_body(request, MAX_REQUEST_BODY_BYTES).await?;
    if input.title.is_none() && input.starred.is_none() {
        return Err(ApiError::bad_request("请提供 title 或 starred。"));
    }
    let mut payload = serde_json::Map::new();
    if let Some(title) = input.title {
        let title = title.trim();
        if title.is_empty() {
            return Err(ApiError::bad_request("会话名称不能为空。"));
        }
        if title.chars().count() > MAX_TITLE_LENGTH {
            return Err(ApiError::bad_request(format!(
                "会话名称不能超过 {MAX_TITLE_LENGTH} 个字符。"
            )));
        }
        payload.insert(
            "title".to_string(),
            serde_json::Value::String(title.to_string()),
        );
    }
    if let Some(starred) = input.starred {
        payload.insert("starred".to_string(), serde_json::Value::Bool(starred));
    }
    let payload = serde_json::to_vec(&serde_json::Value::Object(payload))
        .map_err(|_| ApiError::server_error("serialize agent payload failed"))?;
    let upstream = state
        .agent_service
        .forward(
            reqwest::Method::PATCH,
            &format!("/api/chat/sessions/{}", urlencoding(&session_id)),
            &user.user_id,
            "application/json",
            Some(payload),
        )
        .await?;
    info!(
        user_id = user.user_id,
        "mobile agent rename session forwarded"
    );
    project_upstream(upstream).await
}

pub async fn delete_session(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    request: Request,
) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let session_id = validate_session_id(&session_id)?;
    let upstream = state
        .agent_service
        .forward(
            reqwest::Method::DELETE,
            &format!("/api/chat/sessions/{}", urlencoding(&session_id)),
            &user.user_id,
            "application/json",
            None,
        )
        .await?;
    info!(
        user_id = user.user_id,
        "mobile agent delete session forwarded"
    );
    project_upstream(upstream).await
}

/// Forward an explicit cancel for the session's active run. The legacy upstream returns
/// 204 whether or not a run is active, so this is safe to call after the local
/// stream already ended.
pub async fn cancel_run(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    request: Request,
) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let session_id = validate_session_id(&session_id)?;
    let upstream = state
        .agent_service
        .forward(
            reqwest::Method::POST,
            &format!("/api/chat/sessions/{}/cancel", urlencoding(&session_id)),
            &user.user_id,
            "application/json",
            None,
        )
        .await?;
    info!(user_id = user.user_id, "mobile agent cancel run forwarded");
    project_upstream(upstream).await
}

/// Forward share-link creation for one session. The legacy upstream verifies ownership
/// and returns a stable public token plus the web landing-page URL.
pub async fn share_session(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    request: Request,
) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let session_id = validate_session_id(&session_id)?;
    let upstream = state
        .agent_service
        .forward(
            reqwest::Method::POST,
            &format!("/api/chat/sessions/{}/share", urlencoding(&session_id)),
            &user.user_id,
            "application/json",
            None,
        )
        .await?;
    info!(
        user_id = user.user_id,
        "mobile agent share session forwarded"
    );
    project_upstream(upstream).await
}

/// Forward share-link revocation. The legacy upstream deletes the share row and the
/// public token 404s immediately; the endpoint is idempotent (204).
pub async fn unshare_session(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    request: Request,
) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let session_id = validate_session_id(&session_id)?;
    let upstream = state
        .agent_service
        .forward(
            reqwest::Method::DELETE,
            &format!("/api/chat/sessions/{}/share", urlencoding(&session_id)),
            &user.user_id,
            "application/json",
            None,
        )
        .await?;
    info!(
        user_id = user.user_id,
        "mobile agent unshare session forwarded"
    );
    project_upstream(upstream).await
}

pub async fn run_sse(State(state): State<AppState>, request: Request) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let input: RunSseInput = read_json_body(request, MAX_RUN_REQUEST_BODY_BYTES).await?;
    let message = input.message.trim();
    if message.is_empty() && input.images.is_empty() && input.files.is_empty() {
        return Err(ApiError::bad_request("消息不能为空。"));
    }
    if input.images.len() > MAX_IMAGES_PER_TURN {
        return Err(ApiError::bad_request("每条消息最多上传 4 张图片。"));
    }
    if input.files.len() > MAX_FILES_PER_TURN
        || input.images.len() + input.files.len() > MAX_ATTACHMENTS_PER_TURN
    {
        return Err(ApiError::bad_request("每条消息最多上传 4 个附件。"));
    }
    let mut images = Vec::with_capacity(input.images.len());
    for image in &input.images {
        let mime_type = image.mime_type.trim();
        if !matches!(
            mime_type,
            "image/jpeg" | "image/png" | "image/webp" | "image/gif"
        ) {
            return Err(ApiError::bad_request(
                "仅支持 JPEG、PNG、WebP 或 GIF 图片。",
            ));
        }
        let name = image.name.trim();
        let stable_url = state.agent_service.validate_media_url(image.url.trim())?;
        images.push(json!({
            "name": if name.is_empty() || name.len() > 200 { "image" } else { name },
            "mimeType": mime_type,
            "url": stable_url,
        }));
    }
    let mut files = Vec::with_capacity(input.files.len());
    for file in &input.files {
        let name = file.name.trim();
        let mime_type = file.mime_type.trim();
        if name.is_empty() || name.len() > 200 || document_mime_type(name) != Some(mime_type) {
            return Err(ApiError::bad_request("不支持这种文件格式。"));
        }
        let stable_url = state.agent_service.validate_media_url(file.url.trim())?;
        files.push(json!({"name": name, "mimeType": mime_type, "url": stable_url}));
    }
    if message.chars().count() > MAX_MESSAGE_LENGTH {
        return Err(ApiError::bad_request(format!(
            "消息不能超过 {MAX_MESSAGE_LENGTH} 个字符。"
        )));
    }
    let session_id = input
        .session_id
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    if let Some(value) = &session_id {
        validate_session_id(value)?;
    }

    let catalog = if input.model.is_some() || session_id.is_none() {
        Some(state.agent_service.model_catalog().await)
    } else {
        None
    };
    let mut model = match (input.model, catalog.as_ref()) {
        (Some(value), Some(catalog)) => Some(validate_model(&value, catalog)?),
        _ => None,
    };
    if session_id.is_none() && model.is_none() {
        let stored = state.users_repo.get_default_model(&user.user_id).await?;
        model = Some(normalize_model(
            &stored,
            catalog.as_ref().expect("catalog loaded for new sessions"),
        ));
    }
    if let (None, Some(catalog)) = (&session_id, catalog.as_ref()) {
        let selected = model.as_deref().unwrap_or(&catalog.default_model);
        let info = catalog.info(selected);
        let supports_images = info.map(|value| value.supports_images).unwrap_or(false);
        let supports_files = info.map(|value| value.supports_files).unwrap_or(false);
        if (!images.is_empty() && !supports_images) || (!files.is_empty() && !supports_files) {
            return Err(ApiError::bad_request("当前模型不支持附件输入。"));
        }
    }

    let mut payload_value = serde_json::json!({ "message": message });
    if !images.is_empty() {
        payload_value["images"] = Value::Array(images);
    }
    if !files.is_empty() {
        payload_value["files"] = Value::Array(files);
    }
    if let Some(value) = &session_id {
        payload_value["sessionId"] = serde_json::Value::String(value.clone());
    }
    if let Some(value) = model {
        payload_value["model"] = serde_json::Value::String(value);
    }
    let payload = serde_json::to_vec(&payload_value)
        .map_err(|_| ApiError::server_error("serialize agent payload failed"))?;
    if payload.len() > MAX_UPSTREAM_BODY_BYTES {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "消息或图片数据过大，请缩小后重试。",
        ));
    }

    let upstream = state
        .agent_service
        .forward(
            reqwest::Method::POST,
            "/api/chat/run_sse",
            &user.user_id,
            "text/event-stream",
            Some(payload),
        )
        .await?;
    info!(user_id = user.user_id, "mobile agent run_sse forwarded");

    let mut response = project_upstream(upstream).await?;
    if response.status() == StatusCode::OK {
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream; charset=utf-8"),
        );
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache, no-store, no-transform"),
        );
    }
    Ok(response)
}

/// List long-term memory notes. Without `cursor`/`limit` the legacy upstream returns the full
/// management list; with either, a bounded catalog page.
pub async fn list_memories(State(state): State<AppState>, request: Request) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let query = request
        .uri()
        .query()
        .map(|value| format!("?{value}"))
        .unwrap_or_default();
    let upstream = state
        .agent_service
        .forward(
            reqwest::Method::GET,
            &format!("/api/chat/memories{query}"),
            &user.user_id,
            "application/json",
            None,
        )
        .await?;
    project_upstream(upstream).await
}

pub async fn get_memory_file(
    State(state): State<AppState>,
    Path(path): Path<String>,
    request: Request,
) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let path = memory_file_upstream_path(&path)?;
    let query = request
        .uri()
        .query()
        .map(|value| format!("?{value}"))
        .unwrap_or_default();
    let upstream = state
        .agent_service
        .forward(
            reqwest::Method::GET,
            &format!("/api/chat/memories/files/{path}{query}"),
            &user.user_id,
            "application/json",
            None,
        )
        .await?;
    project_upstream(upstream).await
}

/// Create or replace a note. The body is `{content, expectedRevision}`; the legacy upstream
/// rejects stale revisions with 409.
pub async fn put_memory_file(
    State(state): State<AppState>,
    Path(path): Path<String>,
    request: Request,
) -> AppResult<Response> {
    forward_memory_mutation(state, reqwest::Method::PUT, &path, request).await
}

/// Forget a note. The body is `{expectedRevision}`; success is 204.
pub async fn delete_memory_file(
    State(state): State<AppState>,
    Path(path): Path<String>,
    request: Request,
) -> AppResult<Response> {
    forward_memory_mutation(state, reqwest::Method::DELETE, &path, request).await
}

async fn forward_memory_mutation(
    state: AppState,
    method: reqwest::Method,
    path: &str,
    request: Request,
) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let path = memory_file_upstream_path(path)?;
    let body = to_bytes(request.into_body(), MAX_REQUEST_BODY_BYTES)
        .await
        .map_err(|_| ApiError::bad_request("请求内容必须是有效的 JSON。"))?;
    let upstream = state
        .agent_service
        .forward(
            method.clone(),
            &format!("/api/chat/memories/files/{path}"),
            &user.user_id,
            "application/json",
            Some(body.to_vec()),
        )
        .await?;
    info!(
        user_id = user.user_id,
        method = %method,
        status = upstream.status().as_u16(),
        "mobile agent memory mutation forwarded"
    );
    project_upstream(upstream).await
}

/// Only `notes/<name>.md` is addressable, matching the legacy upstream. The name is
/// re-encoded as one path segment so `..` or an encoded slash cannot reach
/// another upstream route.
fn memory_file_upstream_path(raw: &str) -> AppResult<String> {
    let raw = raw.trim_start_matches('/');
    let name = raw
        .strip_prefix("notes/")
        .filter(|name| {
            raw.len() <= MAX_MEMORY_PATH_BYTES
                && name.len() > ".md".len()
                && name.ends_with(".md")
                && !name.starts_with('.')
                && !name.contains(['/', '\\', ':', '\r', '\n', '\0'])
        })
        .ok_or_else(|| ApiError::bad_request("无效的记忆文件。"))?;
    let mut url = url::Url::parse("http://memory.invalid/notes")
        .map_err(|_| ApiError::bad_request("无效的记忆文件。"))?;
    url.path_segments_mut()
        .map_err(|_| ApiError::bad_request("无效的记忆文件。"))?
        .push(name);
    Ok(url.path().trim_start_matches('/').to_string())
}

fn validate_schedule_id(raw: &str) -> AppResult<String> {
    let id = raw.trim();
    if id.is_empty()
        || id.len() > 18
        || !id.chars().all(|c| c.is_ascii_digit())
        || id.starts_with('0')
    {
        return Err(ApiError::bad_request("无效的定时任务。"));
    }
    Ok(id.to_string())
}

fn validate_session_id(raw: &str) -> AppResult<String> {
    let session_id = raw.trim();
    if session_id.is_empty() || session_id.chars().count() > MAX_SESSION_ID_LENGTH {
        return Err(ApiError::bad_request("无效的会话 ID。"));
    }
    Ok(session_id.to_string())
}

/// Mirrors the ADK skill name rules (lowercase alphanumeric plus single
/// hyphens, at most 64 characters).
fn validate_skill_name(raw: &str) -> AppResult<String> {
    let name = raw.trim();
    let valid = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !valid {
        return Err(ApiError::bad_request("无效的技能名。"));
    }
    Ok(name.to_string())
}

fn validate_model(raw: &str, catalog: &ModelCatalog) -> AppResult<String> {
    let model = raw.trim().to_ascii_lowercase();
    if catalog.contains(&model) {
        Ok(model)
    } else {
        Err(ApiError::bad_request("不支持的 AI 模型。"))
    }
}

fn normalized_upload_mime(name: &str, declared: &str) -> Option<String> {
    if matches!(
        declared,
        "image/jpeg" | "image/png" | "image/webp" | "image/gif"
    ) {
        return Some(declared.to_string());
    }
    document_mime_type(name).map(str::to_string)
}

fn document_mime_type(name: &str) -> Option<&'static str> {
    let extension = name.rsplit_once('.')?.1.to_ascii_lowercase();
    match extension.as_str() {
        "pdf" => Some("application/pdf"),
        "md" | "markdown" => Some("text/markdown"),
        "csv" => Some("text/csv"),
        "tsv" => Some("text/tsv"),
        "json" => Some("application/json"),
        "xml" => Some("text/xml"),
        "html" | "htm" => Some("text/html"),
        "yaml" | "yml" => Some("application/yaml"),
        "txt" | "text" | "log" | "conf" | "ini" | "toml" | "c" | "cc" | "cpp" | "cxx" | "h"
        | "hpp" | "java" | "kt" | "kts" | "go" | "rs" | "py" | "rb" | "php" | "swift" | "dart"
        | "lua" | "r" | "js" | "mjs" | "jsx" | "ts" | "tsx" | "css" | "sql" | "sh" | "bash"
        | "zsh" | "ps1" | "tex" => Some("text/plain"),
        _ => None,
    }
}

async fn read_json_body<T: for<'de> Deserialize<'de>>(
    request: Request,
    limit: usize,
) -> AppResult<T> {
    let bytes = to_bytes(request.into_body(), limit)
        .await
        .map_err(|_| ApiError::bad_request("请求内容必须是有效的 JSON。"))?;
    serde_json::from_slice(&bytes).map_err(|_| ApiError::bad_request("请求内容必须是有效的 JSON。"))
}

/// Project an upstream legacy response (status, content type, streamed
/// body) without buffering, so SSE frames flow through immediately.
async fn project_upstream(upstream: reqwest::Response) -> AppResult<Response> {
    let status = StatusCode::from_u16(upstream.status().as_u16())
        .map_err(|_| ApiError::upstream_error("AI 助手服务返回了无效的状态码"))?;
    let content_type = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/json")
        .to_string();

    let stream = upstream.bytes_stream();
    let mut response = Response::new(Body::from_stream(stream));
    *response.status_mut() = status;
    if let Ok(value) = HeaderValue::from_str(&content_type) {
        response.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// Proxy an external Markdown image referenced by an agent answer through
/// the legacy upstream, so the app never contacts arbitrary image origins directly.
pub async fn image_proxy(State(state): State<AppState>, request: Request) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let target = request
        .uri()
        .query()
        .and_then(|query| {
            url::form_urlencoded::parse(query.as_bytes())
                .find(|(name, _)| name == "url")
                .map(|(_, value)| value.trim().to_string())
        })
        .unwrap_or_default();
    let lower = target.to_ascii_lowercase();
    if target.len() > MAX_PROXIED_IMAGE_URL_LENGTH
        || !(lower.starts_with("http://") || lower.starts_with("https://"))
    {
        return Err(ApiError::bad_request("图片 URL 无效。"));
    }
    let upstream = state
        .agent_service
        .forward(
            reqwest::Method::GET,
            &format!("/api/chat/image_proxy?url={}", urlencoding(&target)),
            &user.user_id,
            "image/*",
            None,
        )
        .await?;
    let ok = upstream.status().is_success();
    let cache_control = upstream.headers().get(header::CACHE_CONTROL).cloned();
    let csp = upstream
        .headers()
        .get(header::CONTENT_SECURITY_POLICY)
        .cloned();
    let mut response = project_upstream(upstream).await?;
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    // Error bodies stay no-store so a transient origin failure can be retried.
    if ok {
        if let Some(value) = cache_control {
            headers.insert(header::CACHE_CONTROL, value);
        }
        if let Some(value) = csp {
            headers.insert(header::CONTENT_SECURITY_POLICY, value);
        }
    }
    Ok(response)
}

/// Percent-encode a session id for use inside an upstream path segment.
fn urlencoding(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

/// Truncate a saved turn and all later events; ownership is checked upstream.
pub async fn rollback_session(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    request: Request,
) -> AppResult<Response> {
    let user = state.auth_service.authenticate_headers(request.headers())?;
    let session_id = validate_session_id(&session_id)?;
    let body = to_bytes(request.into_body(), 4096)
        .await
        .map_err(|_| ApiError::bad_request("invalid rollback request"))?;
    let upstream = state
        .agent_service
        .forward(
            reqwest::Method::POST,
            &format!("/api/chat/sessions/{}/rollback", urlencoding(&session_id)),
            &user.user_id,
            "application/json",
            Some(body.to_vec()),
        )
        .await?;
    project_upstream(upstream).await
}
