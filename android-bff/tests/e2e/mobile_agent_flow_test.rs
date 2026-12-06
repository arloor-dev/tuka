use axum::body::{to_bytes, Body};
use axum::extract::{OriginalUri, Request};
use axum::http::{Method, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::Json;
use futures_util::stream;
use serde_json::{json, Value};
use std::convert::Infallible;
use std::sync::Arc;
use android_bff::app::router::create_router;
use android_bff::app::state::AppState;
use android_bff::service::agent_service::AgentService;
use tokio::net::TcpListener;
use tower::ServiceExt;

use crate::common::request_json;

const TEST_TUKE_INTERNAL_API_KEY: &str = "0123456789abcdef0123456789abcdef";
const TEST_MEDIA_GATEWAY_SECRET: &str = "abcdef0123456789abcdef0123456789";
const TEST_MEDIA_PUBLIC_BASE_URL: &str = "https://file.example/cargo";

async fn mock_media_gateway() -> String {
    async fn upload(headers: axum::http::HeaderMap, request: Request) -> Json<Value> {
        assert_eq!(
            headers
                .get("authorization")
                .and_then(|value| value.to_str().ok()),
            Some("Bearer abcdef0123456789abcdef0123456789")
        );
        assert!(headers
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .starts_with("multipart/form-data; boundary="));
        let body = to_bytes(request.into_body(), 1024 * 1024)
            .await
            .expect("gateway multipart body");
        let is_document = body
            .windows(b"hello attachment".len())
            .any(|window| window == b"hello attachment");
        assert!(is_document || body.windows(3).any(|window| window == b"png"));
        Json(json!({
            "sha256": "abcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcd",
            "url": format!("{TEST_MEDIA_PUBLIC_BASE_URL}/v1/media/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
            "contentType": if is_document { "text/markdown" } else { "image/png" },
            "size": if is_document { 16 } else { 3 },
            "deduplicated": false,
            "expiresAt": "2026-11-11T00:00:00Z"
        }))
    }

    let app = axum::Router::new().route("/v1/media", post(upload));
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock media gateway");
    let addr = listener.local_addr().expect("mock media gateway addr");
    tokio::spawn(async move {
        axum::serve(listener, app)
            .await
            .expect("serve mock media gateway");
    });
    format!("http://{addr}")
}

/// A canned tuke-agent upstream: every handler asserts the identity header the
/// proxy is supposed to attach, then returns a fixed payload.
async fn mock_tuke_upstream() -> String {
    async fn sessions(
        headers: axum::http::HeaderMap,
        OriginalUri(uri): OriginalUri,
    ) -> Json<Value> {
        assert_internal_auth(&headers);
        assert_eq!(
            headers.get("x-tuke-user-id").and_then(|v| v.to_str().ok()),
            Some("demo@example.com")
        );
        match uri.query() {
            Some("limit=20&starred=true") => Json(json!({
                "sessions": [
                    {"id": "s-1", "title": "第一段对话", "updatedAt": "2026-08-08T00:00:00Z", "starred": true}
                ],
                "hasMore": false,
                "nextCursor": ""
            })),
            Some("limit=20&q=%E8%8A%AF%E7%89%87") => Json(json!({
                "sessions": [
                    {"id": "s-1", "title": "第一段对话", "updatedAt": "2026-08-08T00:00:00Z"}
                ],
                "hasMore": false,
                "nextCursor": ""
            })),
            other => panic!("unexpected sessions query: {other:?}"),
        }
    }

    async fn session_detail(headers: axum::http::HeaderMap) -> Json<Value> {
        assert_internal_auth(&headers);
        assert_eq!(
            headers.get("x-tuke-user-id").and_then(|v| v.to_str().ok()),
            Some("demo@example.com")
        );
        Json(json!({
            "session": {"id": "s-1", "title": "第一段对话", "updatedAt": "2026-08-08T00:00:00Z", "eventCount": 1},
            "running": true,
            "events": [
                {"id": "e-1", "author": "user", "timestamp": "2026-08-08T00:00:00Z", "parts": [{"type": "text", "text": "你好"}]}
            ]
        }))
    }

    async fn rename(headers: axum::http::HeaderMap, body: String) -> Json<Value> {
        assert_internal_auth(&headers);
        assert_eq!(
            headers.get("x-tuke-user-id").and_then(|v| v.to_str().ok()),
            Some("demo@example.com")
        );
        let payload: Value = serde_json::from_str(&body).expect("rename body");
        if payload.get("starred").is_some() {
            assert_eq!(payload["starred"].as_bool(), Some(true));
            assert!(payload.get("title").is_none());
            return Json(json!({
                "session": {"id": "s-1", "title": "第一段对话", "updatedAt": "2026-08-08T00:00:01Z", "eventCount": 1, "starred": true}
            }));
        }
        assert_eq!(payload["title"].as_str(), Some("新名字"));
        Json(json!({
            "session": {"id": "s-1", "title": "新名字", "updatedAt": "2026-08-08T00:00:01Z", "eventCount": 1}
        }))
    }

    async fn delete(headers: axum::http::HeaderMap) -> StatusCode {
        assert_internal_auth(&headers);
        assert_eq!(
            headers.get("x-tuke-user-id").and_then(|v| v.to_str().ok()),
            Some("demo@example.com")
        );
        StatusCode::NO_CONTENT
    }

    async fn cancel(headers: axum::http::HeaderMap) -> StatusCode {
        assert_internal_auth(&headers);
        assert_eq!(
            headers.get("x-tuke-user-id").and_then(|v| v.to_str().ok()),
            Some("demo@example.com")
        );
        StatusCode::NO_CONTENT
    }

    async fn share(headers: axum::http::HeaderMap) -> Json<Value> {
        assert_internal_auth(&headers);
        assert_eq!(
            headers.get("x-tuke-user-id").and_then(|v| v.to_str().ok()),
            Some("demo@example.com")
        );
        Json(json!({
            "token": "0123456789abcdef0123456789abcdef",
            "url": "https://stock.example.com/share/0123456789abcdef0123456789abcdef",
            "createdAt": "2026-08-08T00:00:02Z"
        }))
    }

    async fn unshare(headers: axum::http::HeaderMap) -> StatusCode {
        assert_internal_auth(&headers);
        assert_eq!(
            headers.get("x-tuke-user-id").and_then(|v| v.to_str().ok()),
            Some("demo@example.com")
        );
        StatusCode::NO_CONTENT
    }

    async fn run_events(
        headers: axum::http::HeaderMap,
        OriginalUri(uri): OriginalUri,
    ) -> Json<Value> {
        assert_internal_auth(&headers);
        assert_eq!(
            headers.get("x-tuke-user-id").and_then(|v| v.to_str().ok()),
            Some("demo@example.com")
        );
        assert_eq!(uri.query(), Some("cursor=7"));
        Json(json!({
            "events": [
                {"id": "e-partial", "responseId": "r-1", "author": "assistant", "partial": true, "parts": [{"type": "text", "text": "正在"}]}
            ],
            "nextCursor": 8,
            "running": true
        }))
    }

    async fn image_proxy(
        headers: axum::http::HeaderMap,
        OriginalUri(uri): OriginalUri,
    ) -> impl IntoResponse {
        assert_internal_auth(&headers);
        assert_eq!(
            headers.get("x-tuke-user-id").and_then(|v| v.to_str().ok()),
            Some("demo@example.com")
        );
        let target = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
            .find(|(name, _)| name == "url")
            .map(|(_, value)| value.into_owned());
        assert_eq!(
            target.as_deref(),
            Some("https://img.example/a b.png?x=1&y=2")
        );
        (
            [
                ("content-type", "image/png"),
                ("cache-control", "private, max-age=86400"),
                ("content-security-policy", "default-src 'none'; sandbox"),
            ],
            b"\x89PNG-bytes".to_vec(),
        )
    }

    async fn run_sse(headers: axum::http::HeaderMap, body: String) -> impl IntoResponse {
        assert_internal_auth(&headers);
        assert_eq!(
            headers.get("x-tuke-user-id").and_then(|v| v.to_str().ok()),
            Some("demo@example.com")
        );
        let payload: Value = serde_json::from_str(&body).expect("run_sse body");
        let message = payload["message"].as_str().expect("message");
        let expected_model = match message {
            "使用默认模型" | "图片测试" | "文件测试" => "openai",
            "Grok图片测试" => "grok",
            _ => "deepseek",
        };
        assert_eq!(payload["model"].as_str(), Some(expected_model));
        if message == "图片测试" || message == "Grok图片测试" || message == "DeepSeek图片测试"
        {
            assert_eq!(payload["images"][0]["name"], "fixture.png");
            assert_eq!(payload["images"][0]["mimeType"], "image/png");
            assert!(payload["images"][0]["url"]
                .as_str()
                .unwrap_or_default()
                .starts_with(TEST_MEDIA_PUBLIC_BASE_URL));
            assert!(payload["images"][0].get("data").is_none());
            assert!(payload.get("files").is_none());
        }
        if message == "文件测试" {
            assert_eq!(payload["files"][0]["name"], "notes.md");
            assert_eq!(payload["files"][0]["mimeType"], "text/markdown");
            assert!(payload["files"][0]["url"]
                .as_str()
                .unwrap_or_default()
                .starts_with(TEST_MEDIA_PUBLIC_BASE_URL));
            assert!(payload["files"][0].get("data").is_none());
            assert!(payload.get("images").is_none());
        }
        let events = vec![
            Ok::<Event, Infallible>(Event::default().event("session").data(r#"{"sessionId":"s-1","title":"你好","isNew":false}"#)),
            Ok(Event::default().event("event").data(r#"{"id":"e-2","author":"assistant","timestamp":"2026-08-08T00:00:02Z","parts":[{"type":"text","text":"你好，有什么可以帮你？"}]}"#)),
            Ok(Event::default().event("done").data(r#"{"sessionId":"s-1","status":"completed"}"#)),
        ];
        Sse::new(stream::iter(events))
    }

    fn assert_internal_auth(headers: &axum::http::HeaderMap) {
        assert_eq!(
            headers.get("authorization").and_then(|v| v.to_str().ok()),
            Some("Bearer 0123456789abcdef0123456789abcdef")
        );
    }

    async fn models(headers: axum::http::HeaderMap) -> Json<Value> {
        assert_internal_auth(&headers);
        Json(json!({
            "defaultModel": "deepseek",
            "models": [
                {"name": "deepseek", "supportsImages": true, "supportsFiles": false},
                {"name": "openai", "supportsImages": true, "supportsFiles": true},
                {"name": "grok", "supportsImages": true, "supportsFiles": false}
            ]
        }))
    }

    async fn list_schedules(headers: axum::http::HeaderMap) -> Json<Value> {
        assert_internal_auth(&headers);
        Json(json!({
            "schedules": [{
                "id": 1,
                "name": "早报",
                "prompt": "总结行情",
                "scheduleKind": "weekdays",
                "timeOfDay": "08:30",
                "timezone": "Asia/Shanghai",
                "enabled": true,
                "scheduleLabel": "每个工作日 08:30"
            }]
        }))
    }

    async fn create_schedule(headers: axum::http::HeaderMap) -> (StatusCode, Json<Value>) {
        assert_internal_auth(&headers);
        (
            StatusCode::CREATED,
            Json(json!({
                "schedule": {
                    "id": 2,
                    "name": "晚报",
                    "prompt": "复盘",
                    "scheduleKind": "daily",
                    "timeOfDay": "15:10",
                    "timezone": "Asia/Shanghai",
                    "enabled": true,
                    "scheduleLabel": "每天 15:10"
                }
            })),
        )
    }

    async fn update_schedule(headers: axum::http::HeaderMap) -> Json<Value> {
        assert_internal_auth(&headers);
        Json(json!({
            "schedule": {
                "id": 1,
                "name": "早报",
                "prompt": "总结行情",
                "scheduleKind": "weekdays",
                "timeOfDay": "08:30",
                "timezone": "Asia/Shanghai",
                "enabled": false,
                "scheduleLabel": "每个工作日 08:30"
            }
        }))
    }

    async fn delete_schedule(headers: axum::http::HeaderMap) -> StatusCode {
        assert_internal_auth(&headers);
        StatusCode::NO_CONTENT
    }

    async fn run_schedule(headers: axum::http::HeaderMap) -> (StatusCode, Json<Value>) {
        assert_internal_auth(&headers);
        (
            StatusCode::ACCEPTED,
            Json(json!({
                "schedule": {
                    "id": 1,
                    "name": "早报",
                    "prompt": "总结行情",
                    "scheduleKind": "weekdays",
                    "timeOfDay": "08:30",
                    "timezone": "Asia/Shanghai",
                    "enabled": true,
                    "scheduleLabel": "每个工作日 08:30",
                    "lastStatus": "running"
                }
            })),
        )
    }

    async fn list_memories(
        headers: axum::http::HeaderMap,
        OriginalUri(uri): OriginalUri,
    ) -> Json<Value> {
        assert_internal_auth(&headers);
        assert_eq!(
            headers.get("x-tuke-user-id").and_then(|v| v.to_str().ok()),
            Some("demo@example.com")
        );
        match uri.query() {
            None => Json(json!({
                "index": "MEMORY.md",
                "notes": [{"path": "notes/回答 语言.md", "name": "回答语言", "summary": "默认中文",
                    "category": "preference", "scope": "global", "revision": "r1",
                    "updatedAt": "2026-11-06T08:00:00Z", "sources": []}]
            })),
            Some("limit=20") => Json(json!({
                "index": "MEMORY.md", "notes": [], "total": 1, "revision": "c1", "nextCursor": ""
            })),
            other => panic!("unexpected memories query: {other:?}"),
        }
    }

    async fn memory_file(
        method: Method,
        headers: axum::http::HeaderMap,
        OriginalUri(uri): OriginalUri,
        body: String,
    ) -> axum::response::Response {
        assert_internal_auth(&headers);
        assert_eq!(
            headers.get("x-tuke-user-id").and_then(|v| v.to_str().ok()),
            Some("demo@example.com")
        );
        assert_eq!(
            uri.path(),
            "/api/chat/memories/files/notes/%E5%9B%9E%E7%AD%94%20%E8%AF%AD%E8%A8%80.md"
        );
        match method {
            Method::GET => {
                assert_eq!(uri.query(), Some("offset=0"));
                Json(json!({"path": "notes/回答 语言.md", "content": "---\nname: 回答语言\n---\n\n中文\n",
                    "revision": "r1", "offset": 0, "nextOffset": 30, "totalBytes": 30}))
                .into_response()
            }
            Method::PUT => {
                let payload: Value = serde_json::from_str(&body).expect("memory put body");
                assert_eq!(payload["expectedRevision"], "r1");
                assert!(payload["content"]
                    .as_str()
                    .unwrap_or_default()
                    .starts_with("---\n"));
                Json(json!({"path": "notes/回答 语言.md", "name": "回答语言", "revision": "r2"}))
                    .into_response()
            }
            Method::DELETE => {
                let payload: Value = serde_json::from_str(&body).expect("memory delete body");
                if payload["expectedRevision"] == "stale" {
                    return (
                        StatusCode::CONFLICT,
                        Json(json!({"code": "revision_conflict", "message": "conflict"})),
                    )
                        .into_response();
                }
                assert_eq!(payload["expectedRevision"], "r2");
                StatusCode::NO_CONTENT.into_response()
            }
            other => panic!("unexpected memory file method: {other}"),
        }
    }

    let upstream = axum::Router::new()
        .route("/api/chat/memories", get(list_memories))
        .route(
            "/api/chat/memories/files/*path",
            get(memory_file).put(memory_file).delete(memory_file),
        )
        .route("/api/chat/models", get(models))
        .route("/api/chat/sessions", get(sessions))
        .route(
            "/api/chat/sessions/s-1",
            get(session_detail).patch(rename).delete(delete),
        )
        .route("/api/chat/sessions/s-1/cancel", post(cancel))
        .route("/api/chat/sessions/s-1/share", post(share).delete(unshare))
        .route("/api/chat/sessions/s-1/run_events", get(run_events))
        .route("/api/chat/run_sse", post(run_sse))
        .route("/api/chat/image_proxy", get(image_proxy))
        .route(
            "/api/chat/schedules",
            get(list_schedules).post(create_schedule),
        )
        .route(
            "/api/chat/schedules/1",
            get(update_schedule)
                .put(update_schedule)
                .delete(delete_schedule),
        )
        .route("/api/chat/schedules/1/run", post(run_schedule));

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock upstream");
    let addr = listener.local_addr().expect("mock upstream addr");
    tokio::spawn(async move {
        axum::serve(listener, upstream)
            .await
            .expect("serve upstream");
    });
    format!("http://{addr}")
}

async fn agent_test_app() -> (axum::Router, String) {
    let upstream_url = mock_tuke_upstream().await;
    let media_gateway_url = mock_media_gateway().await;
    let agent_service = AgentService::new(upstream_url, TEST_TUKE_INTERNAL_API_KEY)
        .with_media_gateway(media_gateway_url, TEST_MEDIA_GATEWAY_SECRET)
        .expect("configure mock media gateway");
    let state = AppState::test_default_with_agent(Arc::new(agent_service));
    let app = create_router(state);

    let (login_status, login_body) = request_json(
        &app,
        Method::POST,
        "/api/mobile/login",
        Some(json!({"username":"demo@example.com","password":"password123"})),
        None,
    )
    .await;
    assert_eq!(login_status, StatusCode::OK);
    let token = login_body["token"].as_str().expect("token").to_string();
    (app, token)
}

async fn raw_request(
    app: &axum::Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    token: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let payload = body
        .map(|v| serde_json::to_vec(&v).expect("serialize request body"))
        .unwrap_or_default();
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(token) = token {
        req = req.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .clone()
        .oneshot(req.body(Body::from(payload)).expect("build request"))
        .await
        .expect("request should succeed");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = http_body_util::BodyExt::collect(response.into_body())
        .await
        .expect("read body")
        .to_bytes();
    (status, headers, bytes.to_vec())
}

async fn upload_image_request(app: &axum::Router, token: &str) -> (StatusCode, Value) {
    let boundary = "agent-media-test-boundary";
    let body = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"fixture.png\"\r\nContent-Type: image/png\r\n\r\npng\r\n--{boundary}--\r\n");
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/agent/media")
                .header("authorization", format!("Bearer {token}"))
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body))
                .expect("multipart request"),
        )
        .await
        .expect("upload request");
    let status = response.status();
    let bytes = http_body_util::BodyExt::collect(response.into_body())
        .await
        .expect("upload body")
        .to_bytes();
    (status, serde_json::from_slice(&bytes).expect("upload json"))
}

async fn upload_file_request(app: &axum::Router, token: &str) -> (StatusCode, Value) {
    let boundary = "agent-file-test-boundary";
    let body = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"notes.md\"\r\nContent-Type: text/markdown\r\n\r\nhello attachment\r\n--{boundary}--\r\n");
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/agent/media")
                .header("authorization", format!("Bearer {token}"))
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body))
                .expect("multipart request"),
        )
        .await
        .expect("upload request");
    let status = response.status();
    let bytes = http_body_util::BodyExt::collect(response.into_body())
        .await
        .expect("upload body")
        .to_bytes();
    (status, serde_json::from_slice(&bytes).expect("upload json"))
}

#[tokio::test]
async fn agent_sessions_forward_to_tuke_with_user_header() {
    let (app, token) = agent_test_app().await;

    let (status, body) = request_json(
        &app,
        Method::GET,
        "/api/agent/sessions?limit=20&q=%E8%8A%AF%E7%89%87",
        None,
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["sessions"][0]["id"].as_str(), Some("s-1"));

    let (status, body) = request_json(
        &app,
        Method::GET,
        "/api/agent/sessions/s-1",
        None,
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["events"][0]["id"].as_str(), Some("e-1"));
    assert_eq!(body["running"].as_bool(), Some(true));

    let (status, body) = request_json(
        &app,
        Method::GET,
        "/api/agent/sessions/s-1/run_events?cursor=7",
        None,
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["events"][0]["partial"].as_bool(), Some(true));
    assert_eq!(body["nextCursor"].as_u64(), Some(8));

    let (status, body) = request_json(
        &app,
        Method::PATCH,
        "/api/agent/sessions/s-1",
        Some(json!({"title": "新名字"})),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["session"]["title"].as_str(), Some("新名字"));

    let (status, _, _) = raw_request(
        &app,
        Method::DELETE,
        "/api/agent/sessions/s-1",
        None,
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn agent_image_proxy_forwards_bytes_and_cache_policy() {
    let (app, token) = agent_test_app().await;

    let (status, headers, body) = raw_request(
        &app,
        Method::GET,
        "/api/agent/image_proxy?url=https%3A%2F%2Fimg.example%2Fa%20b.png%3Fx%3D1%26y%3D2",
        None,
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"\x89PNG-bytes");
    assert_eq!(
        headers.get("content-type").and_then(|v| v.to_str().ok()),
        Some("image/png")
    );
    assert_eq!(
        headers.get("cache-control").and_then(|v| v.to_str().ok()),
        Some("private, max-age=86400")
    );
    assert!(headers.get("content-security-policy").is_some());

    let (status, _, _) = raw_request(
        &app,
        Method::GET,
        "/api/agent/image_proxy?url=file%3A%2F%2F%2Fetc%2Fpasswd",
        None,
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _, _) = raw_request(
        &app,
        Method::GET,
        "/api/agent/image_proxy?url=https%3A%2F%2Fimg.example%2Fa.png",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn agent_session_star_forwards_to_tuke() {
    let (app, token) = agent_test_app().await;

    let (status, body) = request_json(
        &app,
        Method::PATCH,
        "/api/agent/sessions/s-1",
        Some(json!({"starred": true})),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["session"]["starred"].as_bool(), Some(true));

    let (status, body) = request_json(
        &app,
        Method::GET,
        "/api/agent/sessions?limit=20&starred=true",
        None,
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["sessions"][0]["starred"].as_bool(), Some(true));
}

#[tokio::test]
async fn agent_run_sse_streams_upstream_frames() {
    let (app, token) = agent_test_app().await;

    let (status, headers, bytes) = raw_request(
        &app,
        Method::POST,
        "/api/agent/run_sse",
        Some(json!({"sessionId": "s-1", "message": "你好", "model": "deepseek"})),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let content_type = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(
        content_type.starts_with("text/event-stream"),
        "unexpected content type: {content_type}"
    );
    let body = String::from_utf8(bytes).expect("utf8 sse body");
    assert!(
        body.contains("event: session"),
        "missing session frame: {body}"
    );
    assert!(body.contains("event: event"), "missing event frame: {body}");
    assert!(body.contains("event: done"), "missing done frame: {body}");
    assert!(body.contains("s-1"), "missing session id: {body}");
}

#[tokio::test]
async fn agent_run_sse_uploads_images_and_forwards_stable_urls() {
    let (app, token) = agent_test_app().await;
    let (upload_status, uploaded) = upload_image_request(&app, &token).await;
    assert_eq!(upload_status, StatusCode::CREATED);
    let stable_url = uploaded["url"].as_str().expect("stable URL");
    assert!(stable_url.contains("/v1/media/"));

    let (status, _, _) = raw_request(
        &app,
        Method::POST,
        "/api/agent/run_sse",
        Some(json!({
            "message": "图片测试",
            "model": "openai",
            "images": [{"name": "fixture.png", "mimeType": "image/png", "url": stable_url}]
        })),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn agent_run_sse_uploads_files_and_forwards_stable_urls() {
    let (app, token) = agent_test_app().await;
    let (upload_status, uploaded) = upload_file_request(&app, &token).await;
    assert_eq!(upload_status, StatusCode::CREATED);
    let stable_url = uploaded["url"].as_str().expect("stable URL");
    assert_eq!(uploaded["mimeType"], "text/markdown");

    let (status, _, _) = raw_request(
        &app,
        Method::POST,
        "/api/agent/run_sse",
        Some(json!({
            "message": "文件测试",
            "model": "openai",
            "files": [{"name": "notes.md", "mimeType": "text/markdown", "url": stable_url}]
        })),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn agent_run_sse_allows_grok_image_inputs() {
    let (app, token) = agent_test_app().await;
    let (upload_status, uploaded) = upload_image_request(&app, &token).await;
    assert_eq!(upload_status, StatusCode::CREATED);
    let stable_url = uploaded["url"].as_str().expect("stable URL");

    let (status, _, _) = raw_request(
        &app,
        Method::POST,
        "/api/agent/run_sse",
        Some(json!({
            "message": "Grok图片测试",
            "model": "grok",
            "images": [{"name": "fixture.png", "mimeType": "image/png", "url": stable_url}]
        })),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn agent_run_sse_allows_deepseek_image_inputs() {
    let (app, token) = agent_test_app().await;
    let (upload_status, uploaded) = upload_image_request(&app, &token).await;
    assert_eq!(upload_status, StatusCode::CREATED);
    let stable_url = uploaded["url"].as_str().expect("stable URL");

    let (status, _, _) = raw_request(
        &app,
        Method::POST,
        "/api/agent/run_sse",
        Some(json!({
            "message": "DeepSeek图片测试",
            "model": "deepseek",
            "images": [{"name": "fixture.png", "mimeType": "image/png", "url": stable_url}]
        })),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn agent_media_authenticates_before_parsing_multipart() {
    let (app, _) = agent_test_app().await;
    let (status, _, _) = raw_request(&app, Method::POST, "/api/agent/media", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn agent_settings_are_stored_locally_and_used_for_new_sessions() {
    let (app, token) = agent_test_app().await;
    let (status, body) =
        request_json(&app, Method::GET, "/api/agent/settings", None, Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["defaultModel"].as_str(), Some("deepseek"));
    assert_eq!(body["models"], json!(["deepseek", "openai", "grok"]));

    let (status, body) = request_json(
        &app,
        Method::PATCH,
        "/api/agent/settings",
        Some(json!({"defaultModel": "openai"})),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["defaultModel"].as_str(), Some("openai"));

    let (status, body) = request_json(
        &app,
        Method::PATCH,
        "/api/agent/settings",
        Some(json!({"defaultModel": "grok"})),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["defaultModel"].as_str(), Some("grok"));

    let (status, _) = request_json(
        &app,
        Method::PATCH,
        "/api/agent/settings",
        Some(json!({"defaultModel": "openai"})),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, _) = raw_request(
        &app,
        Method::POST,
        "/api/agent/run_sse",
        Some(json!({"message": "使用默认模型"})),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn agent_cancel_run_forwards_to_tuke() {
    let (app, token) = agent_test_app().await;

    let (status, _, _) = raw_request(
        &app,
        Method::POST,
        "/api/agent/sessions/s-1/cancel",
        None,
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, _, _) = raw_request(
        &app,
        Method::POST,
        "/api/agent/sessions/s-1/cancel",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn agent_share_session_forwards_to_tuke() {
    let (app, token) = agent_test_app().await;

    let (status, _, body) = raw_request(
        &app,
        Method::POST,
        "/api/agent/sessions/s-1/share",
        None,
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let payload: Value = serde_json::from_slice(&body).expect("share payload");
    assert_eq!(
        payload["token"].as_str(),
        Some("0123456789abcdef0123456789abcdef")
    );
    assert_eq!(
        payload["url"].as_str(),
        Some("https://stock.example.com/share/0123456789abcdef0123456789abcdef")
    );

    let (status, _, _) = raw_request(
        &app,
        Method::POST,
        "/api/agent/sessions/s-1/share",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _, _) = raw_request(
        &app,
        Method::DELETE,
        "/api/agent/sessions/s-1/share",
        None,
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, _, _) = raw_request(
        &app,
        Method::DELETE,
        "/api/agent/sessions/s-1/share",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn agent_endpoints_require_mobile_token() {
    let (app, _) = agent_test_app().await;

    let (status, _) = request_json(&app, Method::GET, "/api/agent/sessions", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _) = request_json(
        &app,
        Method::POST,
        "/api/agent/run_sse",
        Some(json!({"message": "你好"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn agent_run_sse_validates_message() {
    let (app, token) = agent_test_app().await;

    let (status, _) = request_json(
        &app,
        Method::POST,
        "/api/agent/run_sse",
        Some(json!({"message": "   "})),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = request_json(
        &app,
        Method::PATCH,
        "/api/agent/sessions/s-1",
        Some(json!({"title": "   "})),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn agent_memories_are_forwarded_with_encoded_note_paths() {
    let (app, token) = agent_test_app().await;
    let file = "/api/agent/memories/files/notes/%E5%9B%9E%E7%AD%94%20%E8%AF%AD%E8%A8%80.md";

    let (status, body) =
        request_json(&app, Method::GET, "/api/agent/memories", None, Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["notes"][0]["name"], "回答语言");

    let (status, body) = request_json(
        &app,
        Method::GET,
        "/api/agent/memories?limit=20",
        None,
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 1);

    let (status, body) = request_json(
        &app,
        Method::GET,
        &format!("{file}?offset=0"),
        None,
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["revision"], "r1");

    let (status, body) = request_json(
        &app,
        Method::PUT,
        file,
        Some(json!({"content": "---\nname: 回答语言\n---\n\n中文\n", "expectedRevision": "r1"})),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["revision"], "r2");

    let (status, _, _) = raw_request(
        &app,
        Method::DELETE,
        file,
        Some(json!({"expectedRevision": "stale"})),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, _, _) = raw_request(
        &app,
        Method::DELETE,
        file,
        Some(json!({"expectedRevision": "r2"})),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    for invalid in [
        "/api/agent/memories/files/MEMORY.md",
        "/api/agent/memories/files/notes/..%2Fsecret.md",
        "/api/agent/memories/files/notes/%2E%2E.md",
        "/api/agent/memories/files/notes/a/b.md",
        "/api/agent/memories/files/notes/a.txt",
    ] {
        let (status, _, _) = raw_request(&app, Method::GET, invalid, None, Some(&token)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");
    }

    let (status, _, _) = raw_request(&app, Method::GET, file, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn agent_schedules_are_forwarded() {
    let (app, token) = agent_test_app().await;

    let (status, body) = request_json(
        &app,
        Method::GET,
        "/api/agent/schedules",
        None,
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["schedules"][0]["name"], "早报");

    let (status, body) = request_json(
        &app,
        Method::POST,
        "/api/agent/schedules",
        Some(json!({
            "name": "晚报",
            "prompt": "复盘",
            "scheduleKind": "daily",
            "timeOfDay": "15:10",
            "enabled": true
        })),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["schedule"]["id"], 2);

    let (status, body) = request_json(
        &app,
        Method::PUT,
        "/api/agent/schedules/1",
        Some(json!({
            "name": "早报",
            "prompt": "总结行情",
            "scheduleKind": "weekdays",
            "timeOfDay": "08:30",
            "enabled": false
        })),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["schedule"]["enabled"], false);

    let (status, body) = request_json(
        &app,
        Method::POST,
        "/api/agent/schedules/1/run",
        None,
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(body["schedule"]["lastStatus"], "running");

    let (status, _, _) = raw_request(
        &app,
        Method::DELETE,
        "/api/agent/schedules/1",
        None,
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}
