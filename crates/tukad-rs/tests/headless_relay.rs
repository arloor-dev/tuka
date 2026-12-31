//! Real product process and CLI, no account, external relay or user's home.
use reqwest::{Client, Method, RequestBuilder};
use serde_json::{Value, json};
use std::{fs, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
};
const MAIN: &str = "synthetic-primary-for-headless-listener-only";
const LAN: &str = "synthetic-independent-lan-listener-token";
fn command(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tukad"));
    cmd.env_clear();
    for k in ["PATH", "SystemRoot", "WINDIR", "COMSPEC"] {
        if let Some(v) = std::env::var_os(k) {
            cmd.env(k, v);
        }
    }
    for k in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "TMPDIR",
        "TEMP",
        "TMP",
    ] {
        cmd.env(k, dir);
    }
    cmd.env("TUKA_DATA_DIR", dir.join("data"))
        .env("TUKA_DAEMON_TOKEN", MAIN)
        .env("TUKA_MANAGED_RESTART_V1", "1")
        .env("TUKA_DAEMON_URL", "http://127.0.0.1:1")
        .kill_on_drop(true);
    cmd
}
async fn cli(dir: &Path, args: &[&str], ok: bool) -> Vec<u8> {
    let o = command(dir).args(args).output().await.unwrap();
    assert_eq!(o.status.success(), ok, "CLI {}", args[0]);
    for raw in [&o.stdout, &o.stderr] {
        let s = String::from_utf8_lossy(raw);
        assert!(!s.contains(MAIN));
        if args != ["lan", "pair"] {
            assert!(!s.contains(LAN) && !s.contains("tuka://connect"));
        }
    }
    o.stdout
}
async fn start(dir: &Path, managed: bool) -> (Child, Value) {
    let mut cmd = command(dir);
    cmd.args(["--headless", "--addr", "0.0.0.0:0", "--watch-stdin"]);
    if managed {
        cmd.arg("--external-managed-restart");
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let line = tokio::time::timeout(
        Duration::from_secs(20),
        BufReader::new(child.stdout.take().unwrap())
            .lines()
            .next_line(),
    )
    .await
    .unwrap()
    .unwrap()
    .expect("product ready");
    assert!(!line.contains(MAIN) && !line.contains(LAN));
    (child, serde_json::from_str(&line).unwrap())
}
fn url(ready: &Value) -> String {
    format!(
        "http://127.0.0.1:{}/api/chat",
        ready["addr"].as_str().unwrap().rsplit(':').next().unwrap()
    )
}
fn req(c: &Client, method: Method, base: &str, path: &str, auth: &str) -> RequestBuilder {
    c.request(method, format!("{base}/{path}"))
        .header("Authorization", auth)
}
async fn value(r: RequestBuilder) -> Value {
    let r = r.send().await.unwrap();
    assert!(r.status().is_success(), "HTTP {}", r.status());
    r.json().await.unwrap()
}
async fn status(r: RequestBuilder) -> u16 {
    r.send().await.unwrap().status().as_u16()
}
async fn stop(mut child: Child) {
    drop(child.stdin.take());
    assert!(child.wait().await.unwrap().success());
}
fn http() -> Client {
    Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap()
}
fn configure_model(data: &Path, base: &str) {
    let config = json!({"thirdPartyResponses": [{
        "id":"responses-fixture", "name":"test", "baseUrl":base,
        "model":"fixture", "apiKey":"synthetic"
    }]});
    fs::write(data.join("config.json"), config.to_string()).unwrap();
}

fn reply_message(text: &str) -> Value {
    json!({"type":"message", "role":"assistant",
        "content":[{"type":"output_text", "text":text}]})
}

#[tokio::test]
async fn reject_external_restart_outside_headless() {
    let tmp = tempfile::tempdir().unwrap();
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        command(tmp.path())
            .args([
                "--external-managed-restart",
                "--addr",
                "127.0.0.1:0",
                "--watch-stdin",
            ])
            .stdin(Stdio::null())
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!result.status.success());
    assert!(!tmp.path().join("data").exists());
}

#[tokio::test]
async fn upgrades_opt_in_each_socket_and_keep_the_primary_credential() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let data = dir.join("data");
    fs::create_dir(&data).unwrap();
    let (child, first) = start(dir, false).await;
    let fresh: Value = serde_json::from_slice(&cli(dir, &["relay", "status"], true).await).unwrap();
    let pin = fresh["remote"]["tunnel"]["instanceId"].clone();
    assert!(pin.as_str().is_some_and(|s| s.len() == 64));
    assert_eq!(fresh["remote"]["state"], "disabled");
    stop(child).await;
    let f = data.join("config.json");
    let mut old: Value = serde_json::from_slice(&fs::read(&f).unwrap()).unwrap();
    old["remoteAccess"]["enabled"] = json!(true);
    old["remoteAccess"]["addr"] = json!("127.0.0.1:0");
    old["remoteAccess"]["token"] = json!(LAN);
    let t = &mut old["remoteAccess"]["tunnel"];
    t["enabled"] = json!(true);
    t["relayUrl"] = json!("https://127.0.0.1:1");
    t["publicBaseUrl"] = json!(format!("https://127.0.0.1:1/i/{}", pin.as_str().unwrap()));
    fs::write(&f, old.to_string()).unwrap();
    let (child, ready) = start(dir, false).await;
    assert_eq!(ready["instanceId"], first["instanceId"]);
    assert_ne!(ready["bootId"], first["bootId"]);
    let c = http();
    let base = url(&ready);
    let manager = format!("Tuka-Instance {MAIN}");
    let bearer = format!("Bearer {MAIN}");
    let get = |path, auth: &str| req(&c, Method::GET, &base, path, auth);
    let post = |path, auth: &str| req(&c, Method::POST, &base, path, auth);
    let settings = || get("settings", &manager);
    let v = value(settings()).await;
    let cfg = &v["settings"]["remoteAccess"];
    assert_eq!(cfg["enabled"], false);
    assert_eq!(cfg["tunnel"]["enabled"], false);
    assert_eq!(cfg["tunnel"]["instanceId"], pin);
    assert!(v["settings"]["openAiOAuth"].is_object());
    for (auth, admin) in [(&manager, true), (&bearer, false)] {
        let caps = value(get("capabilities", auth)).await;
        for k in [
            "editSettings",
            "manageRemoteAccess",
            "manageOAuth",
            "manageWeixin",
            "useTerminal",
        ] {
            assert_eq!(caps["permissions"][k], admin, "{k}");
        }
        for k in [
            "shareLan",
            "rotateRemoteToken",
            "restartEngine",
            "manageMcp",
        ] {
            assert_eq!(caps["permissions"][k], false, "{k}");
        }
    }
    for path in ["remote/token/reveal", "remote/token/rotate"] {
        assert_eq!(status(post(path, &manager)).await, 403);
    }
    assert_eq!(status(get("remote/devices", &manager)).await, 403);
    assert_eq!(status(get("remote/status", &bearer)).await, 403);
    assert_eq!(
        status(post("auth/openai/start", &manager).json(&json!({}))).await,
        400
    );
    value(get("auth/openai/status", &manager)).await;
    value(post("auth/openai/cancel", &manager)).await;
    value(get("weixin/status", &manager)).await;
    assert_eq!(
        status(
            post("instance/restart", &manager)
                .json(&json!({"requestId":"test","expectedBootId":ready["bootId"]}))
        )
        .await,
        403
    );
    cli(dir, &["pair", "--ttl", "10s"], false).await;
    cli(dir, &["lan", "pair"], false).await;
    cli(
        dir,
        &["relay", "enable", "--url", "http://127.0.0.1"],
        false,
    )
    .await;
    let put = |body: Value, rev: &str| {
        req(&c, Method::PUT, &base, "settings", &manager)
            .header("If-Match", rev)
            .json(&body)
    };
    let collide = json!({"remoteAccess":{"enabled":true,"addr":ready["addr"]}});
    let rev = v["settings"]["revision"].as_str().unwrap();
    assert_eq!(status(put(collide.clone(), "")).await, 409);
    let (x, y) = tokio::join!(status(put(collide.clone(), rev)), status(put(collide, rev)));
    assert!(matches!((x, y), (409, 200) | (200, 409)));
    let st = value(get("remote/status", &manager)).await;
    assert_eq!(st["remote"]["state"], "error");
    assert_eq!(st["remote"]["tunnel"]["state"], "disabled");
    cli(dir, &["lan", "pair"], false).await;
    let v = value(settings()).await;
    value(put(
        json!({"remoteAccess":{"addr":"127.0.0.1:0"}}),
        v["settings"]["revision"].as_str().unwrap(),
    ))
    .await;
    let lan = cli(dir, &["lan", "pair"], true).await;
    let u = url::Url::parse(std::str::from_utf8(&lan).unwrap().trim()).unwrap();
    assert!(u.query_pairs().any(|(k, v)| k == "token" && v == LAN));
    let ln = format!(
        "{}/api/chat",
        u.query_pairs().find(|(k, _)| k == "url").unwrap().1
    );
    let lc = value(req(
        &c,
        Method::GET,
        &ln,
        "capabilities",
        &format!("Tuka-Instance {LAN}"),
    ))
    .await;
    assert_eq!(lc["permissions"]["shareLan"], true);
    assert_eq!(lc["permissions"]["rotateRemoteToken"], true);
    assert_eq!(
        status(req(&c, Method::GET, &ln, "capabilities", &manager)).await,
        401
    );
    cli(dir, &["lan", "rotate"], false).await;
    cli(dir, &["lan", "rotate", "--yes"], true).await;
    assert_eq!(
        status(req(
            &c,
            Method::GET,
            &ln,
            "capabilities",
            &format!("Bearer {LAN}")
        ))
        .await,
        401
    );
    value(post("media-ticket", &bearer)).await;
    stop(child).await;
    let (child, ready) = start(dir, true).await;
    let base = url(&ready);
    let st = value(req(&c, Method::GET, &base, "remote/status", &manager)).await;
    assert_eq!(st["remote"]["state"], "listening");
    assert_eq!(st["remote"]["tunnel"]["state"], "disabled");
    let restart = |boot: &Value| {
        req(&c, Method::POST, &base, "instance/restart", &manager)
            .json(&json!({"requestId":"test","expectedBootId":boot}))
    };
    assert_eq!(status(restart(&first["bootId"])).await, 409);
    let (x, y) = tokio::join!(
        status(restart(&ready["bootId"])),
        status(restart(&ready["bootId"]))
    );
    assert!(matches!((x, y), (409, 202) | (202, 409)));
    let mut child = child;
    assert!(child.wait().await.unwrap().success());
    assert!(!data.join("relay-endpoint.json").exists());
}
#[tokio::test]
async fn discovery_is_local_and_narrow() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (child, _) = start(dir, false).await;
    let path = dir.join("data/relay-endpoint.json");
    let bytes = fs::read(&path).unwrap();
    let mut d: Value = serde_json::from_slice(&bytes).unwrap();
    let c = http();
    let primary: Value =
        serde_json::from_slice(&fs::read(dir.join("data/computer-endpoint.json")).unwrap())
            .unwrap();
    let primary_url = primary["url"]
        .as_str()
        .unwrap()
        .replace("0.0.0.0", "127.0.0.1");
    let response = c
        .post(format!("{primary_url}/api/chat/media"))
        .bearer_auth(MAIN)
        .json(&json!({"path":path,"name":"fixture.txt"}));
    assert_eq!(status(response).await, 403);
    let control = d["url"].as_str().unwrap();
    let key = d["token"].as_str().unwrap();
    let get = |p: &str| {
        c.get(format!("{control}/{p}"))
            .bearer_auth(key)
            .header("Tuka-Expected-Pid", d["pid"].as_u64().unwrap())
            .header("Tuka-Expected-Boot", d["bootId"].as_str().unwrap())
            .header("Tuka-Expected-Instance", d["instanceId"].as_str().unwrap())
    };
    assert_eq!(status(get("api/chat/settings")).await, 404);
    assert_eq!(status(get("status?token=x")).await, 401);
    assert_eq!(
        status(get("status").header("Origin", "http://localhost")).await,
        401
    );
    assert_eq!(status(get("status").bearer_auth(MAIN)).await, 401);
    assert_eq!(
        status(c.get(format!("{control}/status")).bearer_auth(key)).await,
        409
    );
    d["bootId"] = json!("not-current");
    fs::write(&path, d.to_string()).unwrap();
    cli(dir, &["relay", "status"], false).await;
    d["url"] = json!("http://192.0.2.1");
    fs::write(&path, d.to_string()).unwrap();
    cli(dir, &["relay", "status"], false).await;
    fs::write(&path, &bytes).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        cli(dir, &["relay", "status"], false).await;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let moved = path.with_extension("backup");
        fs::rename(&path, &moved).unwrap();
        symlink(&moved, &path).unwrap();
        cli(dir, &["relay", "status"], false).await;
        fs::remove_file(&path).unwrap();
        fs::rename(&moved, &path).unwrap();
    }
    cli(dir, &["relay", "status"], true).await;
    stop(child).await;
}

#[tokio::test]
async fn headless_restores_channel_and_oauth_profiles_without_real_accounts() {
    use axum::{Json, Router, routing::post};
    use std::sync::Arc;
    use tokio::sync::mpsc;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let data = dir.join("data");
    fs::create_dir(&data).unwrap();
    let data = data.canonicalize().unwrap();
    let sock = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", sock.local_addr().unwrap());
    let (tx, mut replies) = mpsc::unbounded_channel();
    let cooldown = Arc::new(tokio::sync::Notify::new());
    let delayed = cooldown.clone();
    let updates = post(move |Json(v): Json<Value>| {
        let delayed = delayed.clone();
        async move {
            if v["get_updates_buf"] == "processed" {
                delayed.notified().await;
                return Json(json!({"ret": -14}));
            }
            let incoming = |id, peer| {
                json!({
                    "message_id":id, "from_user_id":peer, "context_token":"synthetic-context",
                    "item_list":[{"type":1,"text_item":{"text":"/help"}}]
                })
            };
            Json(json!({"get_updates_buf":"processed",
                "msgs":[incoming("one","other"), incoming("two","peer")]}))
        }
    });
    let send = post(move |Json(v): Json<Value>| {
        let tx = tx.clone();
        async move {
            let msg = &v["msg"];
            tx.send((
                msg["to_user_id"].clone(),
                msg["item_list"][0]["text_item"]["text"].clone(),
            ))
            .unwrap();
            Json(json!({"message_id":"reply"}))
        }
    });
    let app = Router::new()
        .route("/ilink/bot/getupdates", updates)
        .route("/ilink/bot/sendmessage", send)
        .route("/v1/responses", post(||async {
            Json(json!({"status":"completed", "output":[reply_message("fixture schedule reply")]}))
        }))
        .fallback(||async{Json(json!({}))});
    let server = tokio::spawn(async move { axum::serve(sock, app).await.unwrap() });
    {
        let db = tuka_store::Store::desktop(
            &data,
            &tuka_store::desktop::Credentials::new(None, "", "").unwrap(),
        )
        .unwrap();
        let q = tuka_store::queue::Queue::new(Arc::new(db), "tuka", "local", "tuka_general_agent")
            .unwrap();
        q.bind_weixin("bot", "peer", "synthetic-account", &base, &base)
            .unwrap();
    }
    configure_model(&data, &format!("{base}/v1"));
    let acct = |id| {
        json!({
            "id":id, "grantedScopes":["chatgpt.tokens.use.direct"],
            "accessToken":"synthetic-oauth-only", "expiresAt":"2099-01-01T00:00:00Z"
        })
    };
    fs::write(
        data.join("openai-oauth.json"),
        json!({"activeAccountId":"one","accounts":[acct("one"),acct("two")]}).to_string(),
    )
    .unwrap();
    let (p, ready) = start(dir, false).await;
    let c = http();
    let auth = format!("Tuka-Instance {MAIN}");
    let api = url(&ready);
    let call = |method, path| req(&c, method, &api, path, &auth);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(8), replies.recv())
            .await
            .unwrap()
            .unwrap()
            .0,
        "peer"
    );
    let schedule = value(call(Method::POST, "schedules").json(&json!({
        "name":"test", "prompt":"respond", "scheduleKind":"daily",
        "timeOfDay":"12:34", "timezone":"UTC", "enabled":false
    })))
    .await;
    let path = format!(
        "schedules/{}/run",
        schedule["schedule"]["id"].as_i64().unwrap()
    );
    value(req(&c, Method::POST, &api, &path, &auth)).await;
    let (peer, text) = tokio::time::timeout(Duration::from_secs(8), replies.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(peer, "peer");
    assert!(text.as_str().unwrap().contains("fixture schedule reply"));
    cooldown.notify_one();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if value(call(Method::GET, "weixin/status")).await["state"] == "paused_cooldown" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(replies.try_recv().is_err());
    assert_eq!(
        value(call(Method::GET, "auth/openai/status")).await["status"]["activeAccountId"],
        "one"
    );
    value(call(Method::POST, "auth/openai/switch").json(&json!({"accountId":"two"}))).await;
    assert_eq!(
        value(call(Method::GET, "models")).await["defaultModel"],
        "openai"
    );
    assert_eq!(
        value(call(Method::DELETE, "weixin/account")).await["removed"],
        true
    );
    stop(p).await;
    let (p, ready) = start(dir, false).await;
    let api = url(&ready);
    let s = value(req(&c, Method::GET, &api, "settings", &auth)).await;
    assert_eq!(s["settings"]["openAiOAuth"]["activeAccountId"], "two");
    assert!(!s.to_string().contains("synthetic-oauth-only"));
    assert_eq!(
        value(req(&c, Method::GET, &api, "models", &auth)).await["defaultModel"],
        "openai"
    );
    assert_eq!(
        value(req(&c, Method::GET, &api, "weixin/status", &auth)).await["state"],
        "unconfigured"
    );
    stop(p).await;
    server.abort();
}

#[tokio::test]
async fn restart_rejects_active_and_persisted_waiting_runs() {
    use axum::{Json, Router, routing::post};
    use std::sync::Arc;
    use tokio::sync::Notify;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    fs::create_dir(&data).unwrap();
    let sock = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", sock.local_addr().unwrap());
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let inside = entered.clone();
    let gate = release.clone();
    let responses = post(move |Json(body): Json<Value>| {
        let inside = inside.clone();
        let gate = gate.clone();
        async move {
            let output = if body["tools"].as_array().is_some_and(|a| !a.is_empty()) {
                inside.notify_one();
                gate.notified().await;
                json!({"type":"function_call", "call_id":"fixture", "name":"ask_user",
                    "arguments":json!({"questions":[{"question":"Continue?","options":null}]}).to_string()})
            } else {
                reply_message("test")
            };
            Json(json!({"status":"completed", "output":[output]}))
        }
    });
    let app = Router::new().route("/v1/responses", responses);
    let server = tokio::spawn(async move { axum::serve(sock, app).await.unwrap() });
    configure_model(&data, &base);
    let (p, ready) = start(dir.path(), true).await;
    let api = url(&ready);
    let auth = format!("Tuka-Instance {MAIN}");
    let c = http();
    let model = req(&c, Method::POST, &api, "run_sse", &auth)
        .json(&json!({"message":"synthetic question"}));
    let response = tokio::spawn(async move { model.send().await.unwrap().text().await.unwrap() });
    tokio::time::timeout(Duration::from_secs(6), entered.notified())
        .await
        .unwrap();
    let restart = |ready: &Value| {
        req(&c, Method::POST, &url(ready), "instance/restart", &auth)
            .json(&json!({"requestId":"busy","expectedBootId":ready["bootId"]}))
    };
    assert_eq!(status(restart(&ready)).await, 409);
    release.notify_one();
    assert!(response.await.unwrap().contains("waiting_for_user"));
    assert_eq!(status(restart(&ready)).await, 409);
    stop(p).await;
    let (p, ready) = start(dir.path(), true).await;
    assert_eq!(status(restart(&ready)).await, 409);
    stop(p).await;
    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn restart_rejects_background_work_after_foreground_finishes() {
    use axum::{Json, Router, routing::post};
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    fs::create_dir(&data).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let responses = post(|Json(v): Json<Value>| async move {
        let first = v["tools"].as_array().is_some_and(|a| !a.is_empty())
            && !v["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["type"] == "function_call_output");
        let output = if first {
            let args = json!({
                "command":"while [ ! -f fixture-release ]; do sleep 0.05; done",
                "background":true, "timeout_seconds":15
            });
            json!({"type":"function_call", "call_id":"bg", "name":"shell", "arguments":args.to_string()})
        } else {
            reply_message("done")
        };
        Json(json!({"status":"completed", "output":[output]}))
    });
    let app = Router::new().route("/v1/responses", responses);
    let model = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    configure_model(&data, &base);
    let (mut p, ready) = start(dir.path(), true).await;
    let auth = format!("Tuka-Instance {MAIN}");
    let api = url(&ready);
    let c = http();
    let stream = req(&c, Method::POST, &api, "run_sse", &auth)
        .json(&json!({"message":"start fixture task","asyncTasksV1":true}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(stream.contains("event: done") && stream.contains("task_id"));
    let restart = || {
        req(&c, Method::POST, &api, "instance/restart", &auth)
            .json(&json!({"expectedBootId":ready["bootId"],"requestId":"bg"}))
    };
    assert_eq!(status(restart()).await, 409);
    fs::write(dir.path().join("tuka-workspace/fixture-release"), "").unwrap();
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            match status(restart()).await {
                202 => break,
                409 => tokio::time::sleep(Duration::from_millis(50)).await,
                s => panic!("restart HTTP {s}"),
            }
        }
    })
    .await
    .unwrap();
    assert!(p.wait().await.unwrap().success());
    model.abort();
}
