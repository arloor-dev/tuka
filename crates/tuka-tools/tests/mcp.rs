//! A local service that reports every tools/call. No external MCP config.
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tuka_runtime::{
    message::{Call, MessageId, RunId},
    *,
};
use tuka_tools::mcp::{Manager, display_args};

#[tokio::test]
async fn trusted_session_validates_and_redacts_before_delivery() {
    async fn serve(
        State((seen, overlap)): State<(Arc<AtomicUsize>, Arc<tokio::sync::Barrier>)>,
        headers: HeaderMap,
        Json(req): Json<Value>,
    ) -> Response {
        let method = req["method"].as_str().unwrap();
        let modern = headers.contains_key("x-test");
        if method == "server/discover" || modern {
            assert_eq!(headers["mcp-protocol-version"], "2026-07-28");
            assert_eq!(headers["mcp-method"], method);
            assert_eq!(
                req["params"]["_meta"]["io.modelcontextprotocol/clientInfo"]["name"],
                "tuka"
            );
            if !modern {
                return StatusCode::BAD_REQUEST.into_response();
            }
        } else if method != "initialize" {
            assert_eq!(headers["mcp-session-id"], "fixture");
        }
        if modern && method == "tools/call" {
            assert_eq!(headers["mcp-name"], "compute");
            if headers["mcp-param-size"] == "42" {
                overlap.wait().await;
                return Json(json!({"jsonrpc":"2.0","id":req["id"],"result":{"content":[{"type":"text","text":"overlapped"}]}})).into_response();
            }
            assert_eq!(headers["mcp-param-size"], "9007199254740991");
        }
        let result = match method {
            "server/discover" => json!({"resultType":"complete","supportedVersions":["2026-07-28"],
                "_meta":{"io.modelcontextprotocol/serverInfo":{"name":"fixture"}},"capabilities":{"tools":{}},"instructions":"line one\nline two"}),
            "initialize" => {
                json!({"protocolVersion":"2025-06-18","serverInfo":{"name":"fixture"},"capabilities":{"tools":{}},"instructions":"line one\nline two"})
            }
            "notifications/initialized" => return StatusCode::ACCEPTED.into_response(),
            "tools/list" => {
                json!({"ttlMs":0,"tools":[{"name":"compute","description":"test number","inputSchema":{"type":"object","properties":{"value":{"type":"integer","x-mcp-header":"Size"}},"required":["value"],"additionalProperties":false}}]})
            }
            "tools/call" => {
                if seen.fetch_add(1, Ordering::SeqCst) > 0 {
                    return StatusCode::BAD_GATEWAY.into_response();
                }
                assert_eq!(
                    req["params"]["arguments"]["value"],
                    9_007_199_254_740_991_u64
                );
                json!({"content":[{"type":"text","text":"value=fixture-secret"}],"structuredContent":{"token":"discard-me","id":12}})
            }
            _ => panic!(),
        };
        let frame = json!({"jsonrpc":"2.0","id":req["id"],"result":result});
        if method == "tools/list" {
            return (
                [("content-type", "text/event-stream")],
                format!("event: message\ndata: {frame}\n\n"),
            )
                .into_response();
        }
        ([("mcp-session-id", "fixture")], Json(frame)).into_response()
    }
    let seen = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route("/mcp", post(serve))
        .with_state((seen.clone(), Arc::new(tokio::sync::Barrier::new(2))));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("servers.json");
    let cfg=json!({"mcpServers":{"fixture":{"enabled":true,"url":url,"headers":{"x-test":"fixture-secret"}}}}).to_string();
    std::fs::write(&path, &cfg).unwrap();
    let admin = tuka_tools::mcp::Administration::open(dir.path()).unwrap();
    let legacy=json!({"mcpServers":{"fixture":{"enabled":true,"url":url,"headers":{"x-legacy":"fixture-secret"}}}}).to_string();
    let imported = admin.import(None, legacy.as_bytes()).unwrap();
    let rev = imported["servers"][0]["revision"].as_str().unwrap();
    assert!(admin.manager().authority().is_none());
    assert!(admin.change("fixture", rev, "enable", b"{}").await.is_err());
    let view = admin
        .change("fixture", rev, "enable", br#"{"confirm":true}"#)
        .await
        .unwrap();
    assert_eq!(view["toolCount"], 1);
    assert!(!view.to_string().contains("fixture-secret"));
    let from_disk = tuka_tools::mcp::Administration::open(dir.path()).unwrap();
    assert_eq!(admin.manager().authority(), from_disk.manager().authority());
    assert_eq!(from_disk.page("fixture", 0).unwrap()["total"], 1);
    let disabled = json!({"disabledTools":["compute"]});
    let v = admin
        .change(
            "fixture",
            view["revision"].as_str().unwrap(),
            "disabled-tools",
            disabled.to_string().as_bytes(),
        )
        .await
        .unwrap();
    assert_eq!(v["toolCount"], 0);
    assert_eq!(
        admin.page("fixture", 0).unwrap()["tools"][0]["disabled"],
        true
    );
    let updated = json!({"url":url,"keepHeaders":["x-legacy"]});
    let v = admin
        .import(
            Some(("fixture", v["revision"].as_str().unwrap())),
            updated.to_string().as_bytes(),
        )
        .unwrap();
    assert_eq!(v["trusted"], true);
    assert_eq!(v["enabled"], false);
    assert!(admin.manager().authority().is_none());
    assert!(Manager::trusted(&path, "wrong").is_err());
    let manager = Manager::trusted(&path, &format!("{:x}", Sha256::digest(&cfg))).unwrap();
    let scope = Scope {
        app: "tuka".into(),
        user: "local".into(),
        session: "test".into(),
        agent: "main".into(),
    };
    let client = manager.session(&scope);
    let run = RunId("run".into());
    let cancel = CancellationToken::new();
    let mut ctx = RunContext {
        run: &run,
        cancel: &cancel,
        turn_cancel: None,
        scope: &scope,
        origin: Origin::default(),
    };
    let key = MessageId("anchor".into());
    let mut call = Call {
        id: "read".into(),
        name: "mcp_search".into(),
        arguments: r#"{"server":"fixture"}"#.into(),
    };
    macro_rules! invoke {
        () => {
            client
                .invoke(&ToolContext {
                    run: &ctx,
                    anchor: &key,
                    input: &key,
                    call: &call,
                })
                .await
        };
    }
    assert_eq!(invoke!().body["error_code"], "unavailable");
    assert_eq!(manager.servers()[0]["toolCount"], 0);
    ctx.origin.mcp_authority = manager.authority();
    assert_eq!(invoke!().body["tools"][0]["name"], "compute");
    assert_eq!(manager.servers()[0]["instructions"], "line one\nline two");
    call.name = "mcp_call".into();
    let args =
        |v: &str| json!({"server":"fixture","name":"compute","arguments_json":v}).to_string();
    for raw in [
        r#"{"value":9007199254740992}"#,
        r#"{"value":2,"value":3}"#,
        r#"{"value":"1"}"#,
    ] {
        call.arguments = args(raw);
        assert_eq!(invoke!().body["error_code"], "invalid_arguments")
    }
    assert_eq!(seen.load(Ordering::SeqCst), 0);
    // Independent sessions must be able to reach the same server together.
    call.arguments = args(r#"{"value":42}"#);
    let other_scope = Scope {
        session: "other".into(),
        ..scope.clone()
    };
    let other = manager.session(&other_scope);
    let other_ctx = RunContext {
        scope: &other_scope,
        ..ctx
    };
    let one = ToolContext {
        run: &ctx,
        anchor: &key,
        input: &key,
        call: &call,
    };
    let two = ToolContext {
        run: &other_ctx,
        ..one
    };
    let (a, b) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(client.invoke(&one), other.invoke(&two))
    })
    .await
    .expect("MCP server serialized independent connections");
    for result in [a, b] {
        assert_eq!(result.body["content"][0], "overlapped", "{:?}", result.body);
    }
    call.arguments = args(r#"{"value":9007199254740991}"#);
    let result = invoke!().body;
    assert_eq!(result["structuredContent"]["id"], 12, "{result}");
    assert_eq!(result["structuredContent"]["token"], "[redacted]");
    assert_eq!(result["content"][0], "value=[redacted]");
    let unknown = invoke!();
    assert_eq!(unknown.outcome, Outcome::Interrupted);
    assert_eq!(unknown.body["error_code"], "outcome_unknown");
    assert_eq!(seen.load(Ordering::SeqCst), 2);
    let ui = display_args("mcp_call", &args(r#"{"key":"safe","password":"hidden"}"#)).unwrap();
    assert_eq!(ui["arguments"]["password"], "[redacted]");
    server.abort();
}
