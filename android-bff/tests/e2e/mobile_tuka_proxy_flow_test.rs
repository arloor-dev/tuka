use std::convert::Infallible;
use std::sync::Arc;

use android_bff::app::router::create_router;
use android_bff::app::state::AppState;
use android_bff::service::tuka_proxy_service::TukaProxyService;
use axum::body::{to_bytes, Body};
use axum::extract::{OriginalUri, Request};
use axum::http::{header, Method, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::Json;
use futures_util::stream;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tower::ServiceExt;

use crate::common::request_json;

const TEST_CLOUD_TUKA_TOKEN: &str = "tuka-cloud-secret-token-0123456789abcdef0123456789abcdef";
const TEST_DEMO_USER_ID: &str = "demo@example.com";

fn assert_tuka_auth(headers: &axum::http::HeaderMap) {
    assert_eq!(
        headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok()),
        Some(format!("Bearer {TEST_CLOUD_TUKA_TOKEN}").as_str()),
        "upstream must receive server TUKA_DEFAULT_TOKEN, never the client session token"
    );
    assert_eq!(
        headers
            .get("x-tuke-user-id")
            .and_then(|value| value.to_str().ok()),
        Some(TEST_DEMO_USER_ID),
        "upstream must receive authenticated user's X-Tuke-User-ID"
    );
}

async fn mock_cloud_tukad() -> String {
    async fn healthz(headers: axum::http::HeaderMap) -> Json<Value> {
        assert_tuka_auth(&headers);
        Json(json!({ "ok": true }))
    }

    async fn capabilities(headers: axum::http::HeaderMap) -> Json<Value> {
        assert_tuka_auth(&headers);
        Json(json!({
            "app": "tukad",
            "version": "1.0.0",
            "mode": "headless",
            "features": { "memories": true, "schedules": true }
        }))
    }

    async fn sessions(
        headers: axum::http::HeaderMap,
        OriginalUri(uri): OriginalUri,
    ) -> Json<Value> {
        assert_tuka_auth(&headers);
        Json(json!({
            "query": uri.query().unwrap_or(""),
            "sessions": []
        }))
    }

    async fn run_sse(headers: axum::http::HeaderMap, body: String) -> impl IntoResponse {
        assert_tuka_auth(&headers);
        let parsed: Value = serde_json::from_str(&body).expect("run_sse json body");
        let message = parsed["message"].as_str().unwrap_or_default().to_string();
        let events = stream::iter(vec![
            Ok::<Event, Infallible>(Event::default().event("session").data(r#"{"sessionId":"s-1"}"#)),
            Ok::<Event, Infallible>(
                Event::default()
                    .event("done")
                    .data(json!({ "echo": message }).to_string()),
            ),
        ]);
        Sse::new(events)
    }

    async fn upload_media(headers: axum::http::HeaderMap, request: Request) -> Json<Value> {
        assert_tuka_auth(&headers);
        assert!(headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .starts_with("multipart/form-data; boundary="));
        let bytes = to_bytes(request.into_body(), 1024 * 1024)
            .await
            .expect("read multipart upload");
        assert!(bytes.windows(b"hello-tuka".len()).any(|w| w == b"hello-tuka"));
        Json(json!({
            "media": {
                "id": "abcd",
                "uri": "tuka-media://abcd",
                "url": "/api/chat/media/abcd",
                "mimeType": "text/plain",
                "size": 10,
                "name": "note.txt"
            }
        }))
    }

    async fn get_media(headers: axum::http::HeaderMap) -> impl IntoResponse {
        assert_tuka_auth(&headers);
        (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "image/png"),
                (header::ETAG, "\"etag-123\""),
                (header::CACHE_CONTROL, "private, max-age=300"),
            ],
            b"\x89PNG".to_vec(),
        )
    }

    async fn memories(headers: axum::http::HeaderMap) -> Json<Value> {
        assert_tuka_auth(&headers);
        let user_id = headers
            .get("x-tuke-user-id")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        Json(json!({
            "index": "MEMORY.md",
            "userId": user_id,
            "notes": []
        }))
    }

    let app = axum::Router::new()
        .route("/healthz", get(healthz))
        .route("/api/chat/capabilities", get(capabilities))
        .route("/api/chat/sessions", get(sessions))
        .route("/api/chat/memories", get(memories))
        .route("/api/chat/run_sse", post(run_sse))
        .route("/api/chat/media", post(upload_media))
        .route("/api/chat/media/abcd", get(get_media));

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock cloud tukad");
    let addr = listener.local_addr().expect("mock cloud tukad addr");
    tokio::spawn(async move {
        axum::serve(listener, app)
            .await
            .expect("serve mock cloud tukad");
    });
    format!("http://{addr}")
}

async fn login_demo(app: &axum::Router) -> String {
    let (status, body) = request_json(
        app,
        Method::POST,
        "/api/mobile/login",
        Some(json!({
            "username": "demo@example.com",
            "password": "password123"
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    body["token"]
        .as_str()
        .expect("login token")
        .to_string()
}

#[tokio::test]
async fn tuka_proxy_requires_login_even_for_healthz_and_capabilities() {
    let upstream = mock_cloud_tukad().await;
    let proxy = Arc::new(
        TukaProxyService::new(&upstream, TEST_CLOUD_TUKA_TOKEN).expect("tuka proxy config"),
    );
    let app = create_router(AppState::test_default().with_tuka_proxy(proxy));

    for path in [
        "/api/agent/tuka/healthz",
        "/api/agent/tuka/api/chat/capabilities",
        "/api/agent/tuka/capabilities",
    ] {
        let (status, body) = request_json(&app, Method::GET, path, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "path {path} must reject anonymous");
        assert_eq!(body["ok"], Value::Bool(false));

        let (invalid_status, _) =
            request_json(&app, Method::GET, path, None, Some("invalid.token.value")).await;
        assert_eq!(
            invalid_status,
            StatusCode::UNAUTHORIZED,
            "path {path} must reject invalid mobile token"
        );
    }
}

#[tokio::test]
async fn tuka_proxy_forwards_json_sse_multipart_and_media_for_authenticated_user() {
    let upstream = mock_cloud_tukad().await;
    let proxy = Arc::new(
        TukaProxyService::new(&upstream, TEST_CLOUD_TUKA_TOKEN).expect("tuka proxy config"),
    );
    let app = create_router(AppState::test_default().with_tuka_proxy(proxy));
    let mobile_token = login_demo(&app).await;

    let forged = Request::builder()
        .uri("/api/agent/tuka/capabilities")
        .header(header::AUTHORIZATION, "Tuka-Instance spoofed")
        .header("x-tuke-user-id", "local")
        .body(Body::empty())
        .unwrap();
    assert_eq!(app.clone().oneshot(forged).await.unwrap().status(), StatusCode::UNAUTHORIZED);

    // 1. healthz
    let (status, body) = request_json(
        &app,
        Method::GET,
        "/api/agent/tuka/healthz",
        None,
        Some(&mobile_token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], Value::Bool(true));

    // 2. capabilities via both `/api/agent/tuka/api/chat/*` and `/api/agent/tuka/*`
    for path in [
        "/api/agent/tuka/api/chat/capabilities",
        "/api/agent/tuka/capabilities",
    ] {
        let (status, body) =
            request_json(&app, Method::GET, path, None, Some(&mobile_token)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["mode"], Value::String("headless".to_string()));
    }

    // 3. query string forwarding
    let (status, body) = request_json(
        &app,
        Method::GET,
        "/api/agent/tuka/api/chat/sessions?limit=20&archived=false",
        None,
        Some(&mobile_token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["query"],
        Value::String("limit=20&archived=false".to_string())
    );

    // 4. SSE streaming
    let sse_request = Request::builder()
        .method(Method::POST)
        .uri("/api/agent/tuka/api/chat/run_sse")
        .header(header::AUTHORIZATION, format!("Bearer {mobile_token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "text/event-stream")
        .body(Body::from(json!({ "message": "hello-sse" }).to_string()))
        .expect("build sse request");
    let sse_response = app.clone().oneshot(sse_request).await.expect("sse response");
    assert_eq!(sse_response.status(), StatusCode::OK);
    assert_eq!(
        sse_response
            .headers()
            .get("x-accel-buffering")
            .and_then(|v| v.to_str().ok()),
        Some("no")
    );
    let sse_bytes = to_bytes(sse_response.into_body(), 1024 * 1024)
        .await
        .expect("read sse body");
    let sse_text = String::from_utf8(sse_bytes.to_vec()).expect("utf8 sse");
    assert!(sse_text.contains("event: session"));
    assert!(sse_text.contains("hello-sse"));

    // 5. multipart upload
    let boundary = "----tuka-test-boundary";
    let multipart_body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"note.txt\"\r\nContent-Type: text/plain\r\n\r\nhello-tuka\r\n--{boundary}--\r\n"
    );
    let upload_request = Request::builder()
        .method(Method::POST)
        .uri("/api/agent/tuka/api/chat/media")
        .header(header::AUTHORIZATION, format!("Bearer {mobile_token}"))
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(multipart_body))
        .expect("build upload request");
    let upload_response = app
        .clone()
        .oneshot(upload_request)
        .await
        .expect("upload response");
    assert_eq!(upload_response.status(), StatusCode::OK);
    let upload_json: Value = serde_json::from_slice(
        &to_bytes(upload_response.into_body(), 1024 * 1024)
            .await
            .expect("upload body"),
    )
    .expect("parse upload json");
    assert_eq!(
        upload_json["media"]["uri"],
        Value::String("tuka-media://abcd".to_string())
    );

    // 6. media binary response with nosniff + ETag
    let media_request = Request::builder()
        .method(Method::GET)
        .uri("/api/agent/tuka/api/chat/media/abcd?w=640")
        .header(header::AUTHORIZATION, format!("Bearer {mobile_token}"))
        .body(Body::empty())
        .expect("build media request");
    let media_response = app
        .clone()
        .oneshot(media_request)
        .await
        .expect("media response");
    assert_eq!(media_response.status(), StatusCode::OK);
    assert_eq!(
        media_response
            .headers()
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        media_response
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok()),
        Some("\"etag-123\"")
    );
    let media_bytes = to_bytes(media_response.into_body(), 1024 * 1024)
        .await
        .expect("read media body");
    assert_eq!(&media_bytes[..], b"\x89PNG");

    // 7. memories endpoint receives authenticated X-Tuke-User-ID and ignores spoofed client header
    let spoofed_memories_request = Request::builder()
        .method(Method::GET)
        .uri("/api/agent/tuka/api/chat/memories")
        .header(header::AUTHORIZATION, format!("Bearer {mobile_token}"))
        .header("x-tuke-user-id", "spoofed@example.com")
        .body(Body::empty())
        .expect("build memories request");
    let memories_response = app
        .clone()
        .oneshot(spoofed_memories_request)
        .await
        .expect("memories response");
    assert_eq!(memories_response.status(), StatusCode::OK);
    let memories_json: Value = serde_json::from_slice(
        &to_bytes(memories_response.into_body(), 1024 * 1024)
            .await
            .expect("memories body"),
    )
    .expect("parse memories json");
    assert_eq!(
        memories_json["userId"],
        Value::String(TEST_DEMO_USER_ID.to_string())
    );
}

#[tokio::test]
async fn tuka_proxy_rejects_path_traversal_and_unconfigured_upstream() {
    // Unconfigured returns 503 for authenticated user (still 401 for anonymous).
    let unconfigured_app = create_router(AppState::test_default());
    let (anon_status, _) = request_json(
        &unconfigured_app,
        Method::GET,
        "/api/agent/tuka/api/chat/capabilities",
        None,
        None,
    )
    .await;
    assert_eq!(anon_status, StatusCode::UNAUTHORIZED);

    let mobile_token = login_demo(&unconfigured_app).await;
    let (unconf_status, _) = request_json(
        &unconfigured_app,
        Method::GET,
        "/api/agent/tuka/api/chat/capabilities",
        None,
        Some(&mobile_token),
    )
    .await;
    assert_eq!(unconf_status, StatusCode::SERVICE_UNAVAILABLE);

    // Path traversal rejected with 400.
    let upstream = mock_cloud_tukad().await;
    let proxy = Arc::new(
        TukaProxyService::new(&upstream, TEST_CLOUD_TUKA_TOKEN).expect("tuka proxy config"),
    );
    let app = create_router(AppState::test_default().with_tuka_proxy(proxy));
    let token = login_demo(&app).await;
    let (traversal_status, _) = request_json(
        &app,
        Method::GET,
        "/api/agent/tuka/api/chat/../../secret",
        None,
        Some(&token),
    )
    .await;
    assert_eq!(traversal_status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn tuka_proxy_fails_fast_on_partial_config_or_missing_database_and_runtime_drops_demo_user() {
    // Partial config must fail startup instead of silently turning into 503.
    assert!(TukaProxyService::from_parts(Some("http://192.168.5.16:18790"), None).is_err());
    assert!(TukaProxyService::from_parts(None, Some(TEST_CLOUD_TUKA_TOKEN)).is_err());
    assert!(
        !TukaProxyService::from_parts(None, None)
            .expect("both unset allowed")
            .is_configured()
    );

    let configured = TukaProxyService::from_parts(
        Some("http://192.168.5.16:18790"),
        Some(TEST_CLOUD_TUKA_TOKEN),
    )
    .expect("complete config succeeds");
    assert!(configured.is_configured());

    // Cloud Tuka proxy must not run against in-memory auth without DATABASE_URL.
    assert!(TukaProxyService::validate_auth_backing(false, &configured).is_err());
    assert!(TukaProxyService::validate_auth_backing(true, &configured).is_ok());

    // Runtime in-memory store (without DATABASE_URL) must NOT seed demo@example.com / password123.
    let runtime_repo = android_bff::repository::users_repo::runtime_user_repository(None);
    let demo_auth = runtime_repo
        .validate_credentials("demo@example.com", "password123")
        .await
        .expect("validate demo credentials");
    assert!(
        demo_auth.is_none(),
        "runtime in-memory repository must not accept hardcoded demo@example.com account"
    );
}
