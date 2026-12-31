//! The daemon and its SQLCipher store run in a fresh process. Only the
//! upstream model is synthetic. No network connection leaves loopback.
use axum::{Json, Router, extract::State, routing::post};
use futures_util::TryStreamExt;
use reqwest::{
    Client, StatusCode,
    header::{AUTHORIZATION, HeaderMap, HeaderValue},
};
use serde_json::{Value, json};
use std::{
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    process::{Child, Command},
};
use tuka_store::queue::now_ms;

const TOKEN: &str = "test-only-synthetic-rust-host-credential";
type Requests = Arc<Mutex<Vec<Value>>>;
fn migration() -> Value {
    serde_json::from_str(include_str!("../../../testdata/harness/migration.json")).unwrap()
}
async fn model(State(log): State<Requests>, Json(body): Json<Value>) -> String {
    let mut log = log.lock().unwrap();
    let index = log.len();
    log.push(body);
    let call = |name: &str, args: Value| json!({"type":"function_call","name":name,"call_id":format!("c{index}"),"arguments":args.to_string()});
    let item = match index {
        0 => call("Read", json!({"path":"task.txt"})),
        1 => call(
            "ask_user",
            json!({"questions":[{"question":"Which part?","options":null}]}),
        ),
        _ => {
            json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"confirmed"}]})
        }
    };
    let frame = json!({"type":"response.completed","response":{"status":"completed","output":[item],"usage":{"input_tokens":20,"output_tokens":2}}});
    let mut stream = String::new();
    if index == 0 {
        for delta in ["checking", " file"] {
            let part = json!({"type":"response.reasoning_summary_text.delta","delta":delta});
            stream.push_str(&format!(
                "event: response.reasoning_summary_text.delta\ndata: {part}\n\n"
            ));
        }
    }
    format!("{stream}event: response.completed\ndata: {frame}\n\n")
}
async fn start(dir: &Path, endpoint: &str, extra: &[&str]) -> (Child, String, Value) {
    let mut process = Command::new(env!("CARGO_BIN_EXE_tukad"));
    process.env_clear().env("HOME", dir);
    if extra.contains(&"--model-route") {
        process
            .env("TUKA_MODEL_TOKEN", "default-only")
            .env("TUKA_ROUTE_TEST_CHAT_MODEL_TOKEN", "opt-in-only");
    }
    if extra.contains(&"--coding-route") {
        process
            .env("TUKA_MODEL_TOKEN", "parent-only")
            .env("TUKA_CODING_MODEL_TOKEN", "child-only");
    }
    #[cfg(unix)]
    process.env("PATH", "/usr/bin:/bin");
    let mut child = process
        .args([
            "--profile",
            "responses",
            "--base-url",
            endpoint,
            "--model",
            "fixture",
            "--token-stdin",
            "--db-key-stdin",
            "--watch-stdin",
        ])
        .args(extra)
        .arg("--workspace")
        .arg(dir.join("project"))
        .arg("--state-dir")
        .arg(dir.join("state"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let envelope = json!({"version":1,"mode":"encrypted","key":"AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE="});
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(format!("{TOKEN}\n{envelope}\n").as_bytes())
        .await
        .unwrap();
    let line = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .next_line()
        .await
        .unwrap()
        .unwrap();
    let handshake: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(handshake["ready"], true);
    let addr = handshake["addr"].as_str().unwrap();
    (child, format!("http://{addr}/api/chat"), handshake)
}
async fn stop(mut child: Child) {
    drop(child.stdin.take());
    assert!(child.wait().await.unwrap().success());
}
fn last_frame(s: &str, kind: &str) -> Value {
    s.rsplit("\n\n")
        .find_map(|line| {
            let (header, data) = line.split_once("\ndata: ")?;
            (header == format!("event: {kind}")).then(|| serde_json::from_str(data).unwrap())
        })
        .unwrap_or_else(|| panic!("missing {kind} in {s}"))
}
async fn get_json(client: &Client, url: String) -> Value {
    client
        .get(url)
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn notices_until(events: reqwest::Response, done: impl Fn(&Value) -> bool) -> Vec<Value> {
    let mut lines =
        tokio_util::io::StreamReader::new(events.bytes_stream().map_err(std::io::Error::other))
            .lines();
    let mut notices = vec![];
    loop {
        let line = lines.next_line().await.unwrap().unwrap();
        if let Some(data) = line.strip_prefix("data: ") {
            let event: Value = serde_json::from_str(data).unwrap();
            let finished = done(&event);
            notices.push(event);
            if finished {
                return notices;
            }
        }
    }
}

#[tokio::test]
async fn rollback_stops_only_the_observed_run_and_replays_the_original_receipt() {
    let started = Arc::new(tokio::sync::Notify::new());
    let running = started.clone();
    let app = Router::new().route(
        "/v1/responses",
        post(move |Json(body): Json<Value>| {
            let running = running.clone();
            async move {
                if body["input"].to_string().contains("hold this run") {
                    running.notify_one();
                    std::future::pending::<()>().await;
                }
                Json(
                    json!({"status":"completed","output":[{"type":"message","role":"assistant",
                "content":[{"type":"output_text","text":"finished"}]}]}),
                )
            }
        }),
    );
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", socket.local_addr().unwrap());
    let provider = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("project")).unwrap();
    let (child, url, _) = start(temp.path(), &base, &[]).await;
    let c = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap();
    let send = |sid: &str, message: &str| {
        c.post(format!("{url}/run_sse"))
            .bearer_auth(TOKEN)
            .json(&json!({"sessionId":sid,"message":message}))
    };
    let first = send("", "keep").send().await.unwrap().text().await.unwrap();
    let first = last_frame(&first, "done");
    let sid = first["sessionId"].as_str().unwrap();
    let path = format!("{url}/sessions/{sid}");
    let second = send(sid, "remove")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let target = last_frame(&second, "done")["eventId"].clone();
    let submit = |op: &str| {
        c.post(format!("{url}/submissions")).bearer_auth(TOKEN)
        .json(&json!({"sessionId":sid,"message":op,"operationId":op,"issuedAt":now_ms(),"historyEpoch":0}))
    };
    submit("hold this run")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .unwrap();
    let state = || get_json(&c, format!("{path}/run-state"));
    let before = state().await;
    submit("queued")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let current = state().await;
    let rollback = |input: &Value| {
        c.post(format!("{path}/rollback"))
            .bearer_auth(TOKEN)
            .json(input)
    };
    let mut edit = json!({"eventId":target,"operationId":"rollback-running","issuedAt":now_ms(),
        "historyEpoch":0,"expectedRevision":before["revision"]});
    assert_eq!(
        rollback(&edit).send().await.unwrap().status(),
        StatusCode::CONFLICT
    );
    edit["expectedRevision"] = current["revision"].clone();
    let mut invalid = edit.clone();
    invalid["eventId"] = json!("missing");
    assert_eq!(
        rollback(&invalid).send().await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(state().await["active"], before["active"]);
    // A second session still completes while this worker is blocked.
    let other = send("", "independent")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_ne!(last_frame(&other, "done")["sessionId"], sid);
    for _ in 0..2 {
        let detail = rollback(&edit)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(detail["running"], false);
        assert_eq!(detail["events"].as_array().unwrap().len(), 2);
        assert_eq!(detail["events"][0]["id"], first["eventId"]);
    }
    let after = state().await;
    assert_eq!(after["historyEpoch"], 1);
    assert!(after["active"].is_null());
    assert!(after["queue"].as_array().is_none_or(Vec::is_empty));
    let next = send(sid, "after rollback")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(last_frame(&next, "done")["sessionId"], sid);
    stop(child).await;
    provider.abort();
}

#[tokio::test]
async fn cursor_recovery_after_live_events_are_evicted() {
    let gate = Arc::new(tokio::sync::Notify::new());
    let release = gate.clone();
    let app = Router::new().route("/v1/responses", post(move || {
        let release = release.clone();
        async move {
            axum::body::Body::from_stream(async_stream::stream! {
                for count in [1, 4100] {
                    let mut batch = String::new();
                    for i in 0..count {
                        let frame = json!({"type":"response.output_text.delta","delta":format!("{i} ")});
                        batch.push_str(&format!("event: response.output_text.delta\ndata: {frame}\n\n"));
                    }
                    yield Ok::<_, std::io::Error>(batch);
                    release.notified().await;
                }
            })
        }
    }));
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", socket.local_addr().unwrap());
    let provider = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("project")).unwrap();
    let (child, url, _) = start(temp.path(), &base, &[]).await;
    let c = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap();
    let live = c
        .post(format!("{url}/run_sse"))
        .bearer_auth(TOKEN)
        .json(&json!({"message":"long response"}))
        .send()
        .await
        .unwrap();
    let mut lines =
        tokio_util::io::StreamReader::new(live.bytes_stream().map_err(std::io::Error::other))
            .lines();
    let mut kind = String::new();
    let mut session = Value::Null;
    let mut cursors = vec![];
    let mut partials = 0;
    let mut released = false;
    while let Some(line) = lines.next_line().await.unwrap() {
        if let Some(name) = line.strip_prefix("event: ") {
            kind = name.to_owned();
        }
        let Some(data) = line.strip_prefix("data: ") else {
            continue;
        };
        let frame: Value = serde_json::from_str(data).unwrap();
        match kind.as_str() {
            "session" if frame["runId"].is_string() => session = frame,
            "event" if frame["partial"] == true => partials += 1,
            "cursor" => {
                cursors.push(frame);
                if partials == 1 && !released {
                    released = true;
                    gate.notify_one()
                }
                if partials == 4101 {
                    break;
                }
            }
            "error" | "reset" => panic!("unexpected {kind} {frame}"),
            _ => {}
        }
    }
    assert_eq!(partials, 4101);
    let sid = session["sessionId"].as_str().unwrap();
    let run = session["runId"].as_str().unwrap();
    let boot = session["bootId"].as_str().unwrap();
    let path = format!("{url}/sessions/{sid}/run_events");
    let tail = get_json(&c, format!("{path}?cursor=0")).await;
    assert_eq!(tail["running"], true);
    assert_eq!(tail["events"].as_array().unwrap().len(), 4096);
    assert_eq!(tail["nextCursor"], cursors.last().unwrap()["nextCursor"]);
    assert_eq!(tail["hasMore"], false);
    assert!(cursors[0]["pendingSteers"].is_array());
    assert!(
        cursors[1..]
            .iter()
            .all(|v| v.get("pendingSteers").is_none())
    );
    let bound = format!("{path}?runId={run}&bootId={boot}");
    for query in [
        format!("{bound}&cursor=1"),
        format!("{path}?runId=&bootId={boot}"),
        format!("{path}?runId={run}&bootId=old"),
    ] {
        let reset = get_json(&c, query).await;
        assert_eq!(reset["resetRequired"], true);
        assert_eq!(reset["nextCursor"], 0);
    }
    let cursor = tail["nextCursor"].as_u64().unwrap();
    let page = get_json(&c, format!("{bound}&cursor={cursor}")).await;
    assert_eq!(page["running"], true);
    assert_eq!(page["events"], json!([]));
    let cancel = c
        .post(format!("{url}/sessions/{sid}/cancel"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(cancel.status(), StatusCode::NO_CONTENT);
    let mut terminal = String::new();
    while let Some(line) = lines.next_line().await.unwrap() {
        terminal.push_str(&line);
        terminal.push('\n');
    }
    assert_eq!(last_frame(&terminal, "done")["status"], "cancelled");
    let stopped = get_json(&c, format!("{bound}&cursor={cursor}")).await;
    assert_eq!(stopped["status"], "cancelled");
    assert!(stopped["error"].is_null());
    let reset = &stopped["events"][0];
    assert_eq!(reset["reset"], true);
    assert_eq!(
        reset["responseId"],
        tail["events"].as_array().unwrap().last().unwrap()["responseId"]
    );
    assert_eq!(last_frame(&terminal, "event"), *reset);
    stop(child).await;
    provider.abort();
}

#[tokio::test]
async fn quota_explanation_survives_restart_without_retaining_the_upstream_body() {
    let upstream = Router::new().route(
        "/v1/responses",
        post(|| async {
            (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({"error":{
                    "code":"insufficient_quota","message":"private-upstream-detail"
                }})),
            )
        }),
    );
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", socket.local_addr().unwrap());
    let provider = tokio::spawn(async move { axum::serve(socket, upstream).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("project")).unwrap();
    let c = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let (child, url, _) = start(dir.path(), &base, &[]).await;
    let live = c
        .post(format!("{url}/run_sse"))
        .bearer_auth(TOKEN)
        .json(&json!({"message":"check quota"}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let session = last_frame(&live, "session");
    let sid = session["sessionId"].as_str().unwrap();
    let error = last_frame(&live, "error");
    assert_eq!(error["code"], "rate_limited");
    assert!(error["message"].as_str().unwrap().contains("额度"));
    assert!(!live.contains("private-upstream-detail"));
    let shared = c.post(format!("{url}/submissions")).bearer_auth(TOKEN)
        .json(&json!({"message":"quick failure","operationId":"quota","issuedAt":now_ms(),"historyEpoch":0}))
        .send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let receipt = get_json(&c, format!("{url}/operations/quota")).await;
            if receipt["state"] == "error" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    stop(child).await;
    let (child, url, _) = start(dir.path(), &base, &[]).await;
    let receipt = get_json(&c, format!("{url}/operations/quota")).await;
    assert_eq!(receipt["sessionId"], shared["sessionId"]);
    assert_eq!(receipt["error"]["runId"], receipt["runId"]);
    assert_eq!(receipt["error"]["message"], error["message"]);
    assert!(!receipt.to_string().contains("private-upstream-detail"));
    for suffix in ["", "/run-state", "/run_events"] {
        let state = get_json(&c, format!("{url}/sessions/{sid}{suffix}")).await;
        let stored = &state[if suffix == "/run_events" {
            "error"
        } else {
            "lastRunError"
        }];
        assert_eq!(stored["runId"], session["runId"]);
        assert_eq!(stored["message"], error["message"]);
        assert_ne!(stored["retryable"], true);
        assert!(!state.to_string().contains("private-upstream-detail"));
    }
    stop(child).await;
    provider.abort();
}

#[tokio::test]
async fn steering_notifies_other_clients_in_delivery_order() {
    let entered = Arc::new(tokio::sync::Notify::new());
    let ready = entered.clone();
    let app = Router::new().route("/v1/responses", post(move |Json(body): Json<Value>| {
        let ready = ready.clone();
        async move {
            if !body["input"].to_string().contains("change direction") {
                ready.notify_one();
                std::future::pending::<()>().await;
            }
            Json(json!({"status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"new answer"}]}]}))
        }
    }));
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", socket.local_addr().unwrap());
    let provider = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("project")).unwrap();
    let (child, url, _) = start(temp.path(), &base, &[]).await;
    let c = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let events = c
        .get(format!("{url}/events"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    let mut live = c
        .post(format!("{url}/run_sse"))
        .bearer_auth(TOKEN)
        .json(&json!({"message":"start"}))
        .send()
        .await
        .unwrap();
    let mut data = Vec::new();
    while !data.windows(2).any(|p| p == b"\n\n") {
        data.extend_from_slice(&live.chunk().await.unwrap().unwrap());
    }
    let session = last_frame(std::str::from_utf8(&data).unwrap(), "session");
    let sid = session["sessionId"].as_str().unwrap();
    let path = format!("{url}/sessions/{sid}");
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    let response = c
        .post(format!("{path}/steer"))
        .bearer_auth(TOKEN)
        .json(&json!({"message":format!("change direction {}", "长".repeat(4096))}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let steer = response.json::<Value>().await.unwrap()["steer"].clone();
    let rest = live.text().await.unwrap();
    assert!(rest.contains("new answer"), "{rest}");
    assert_eq!(last_frame(&rest, "done")["status"], "completed");
    c.patch(&path)
        .bearer_auth(TOKEN)
        .json(&json!({"title":"barrier"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let received = notices_until(events, |e| {
        e["type"] == "session_title_updated" && e["payload"]["title"] == "barrier"
    })
    .await;
    let mut notices = vec![];
    for event in received {
        let payload = &event["payload"];
        if payload["sessionId"] != sid {
            continue;
        }
        match event["type"].as_str().unwrap() {
            "run_steered" => assert_eq!(payload["steer"], steer),
            "run_steer_delivered" => {
                assert_eq!(payload["ids"], json!([steer["id"]]));
                assert_eq!(payload["messages"], json!([steer]));
                assert_eq!(payload["target"], "main");
            }
            "run_finished" => {
                assert_eq!(payload["status"], "completed");
                assert_eq!(payload["sessionTitle"], "start");
                assert_eq!(payload["runId"], session["runId"]);
            }
            "session_updated" => {}
            _ => continue,
        }
        notices.push(event["type"].clone());
    }
    assert_eq!(
        notices,
        ["run_steered", "run_steer_delivered", "run_finished"]
    );
    stop(child).await;
    provider.abort();
}

#[tokio::test]
async fn steering_waits_for_foreground_compaction_but_stop_does_not() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let app = Router::new().route("/v1/responses", post(move |Json(body): Json<Value>| {
        let tx = tx.clone();
        async move {
            let input = body["input"].to_string();
            let output = if input.contains("function_call_output") {
                // Hold the summary until the client has enqueued its steers.
                let (release, wait) = tokio::sync::oneshot::channel();
                tx.send((input, release)).unwrap();
                wait.await.unwrap();
                json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"fresh-checkpoint"}]})
            } else if input.contains("fresh-checkpoint") {
                assert!(input.contains("first-update"));
                assert!(input.contains("second-update"));
                json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"updated answer"}]})
            } else {
                json!({"type":"function_call","name":"Read","call_id":"read","arguments":"{\"path\":\"task.txt\"}"})
            };
            Json(json!({"status":"completed","output":[output]}))
        }
    }));
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", socket.local_addr().unwrap());
    let provider = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("project")).unwrap();
    std::fs::write(temp.path().join("project/task.txt"), "fixture").unwrap();
    let (child, url, _) = start(temp.path(), &base, &["--trigger-ratio", "0.001"]).await;
    let timeout = Duration::from_secs(10);
    let c = Client::builder()
        .no_proxy()
        .timeout(timeout)
        .build()
        .unwrap();
    let begin = |message: &'static str| {
        let req = c
            .post(format!("{url}/run_sse"))
            .bearer_auth(TOKEN)
            .json(&json!({"message":message}));
        async move {
            let mut live = req.send().await.unwrap().error_for_status().unwrap();
            let mut data = Vec::new();
            while !data.windows(2).any(|p| p == b"\n\n") {
                data.extend_from_slice(&live.chunk().await.unwrap().unwrap());
            }
            let session = last_frame(std::str::from_utf8(&data).unwrap(), "session");
            (session, live)
        }
    };
    let ((keep, live), (other, cancelled)) = tokio::join!(begin("keep-run"), begin("stop-run"));
    let path = format!("{url}/sessions/{}", keep["sessionId"].as_str().unwrap());
    let other_path = format!("{url}/sessions/{}", other["sessionId"].as_str().unwrap());
    // Both sessions must enter the summarizer before either can finish.
    let mut barriers = std::collections::HashMap::new();
    for _ in 0..2 {
        let (input, release) = tokio::time::timeout(timeout, rx.recv())
            .await
            .unwrap()
            .unwrap();
        barriers.insert(input.contains("keep-run"), release);
    }
    assert_eq!(barriers.len(), 2);
    for message in ["first-update", "second-update"] {
        let response = c
            .post(format!("{path}/steer"))
            .bearer_auth(TOKEN)
            .json(&json!({"message":message}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
    }
    let pending = get_json(&c, format!("{path}/run_events")).await;
    assert_eq!(pending["pendingSteers"][0]["text"], "first-update");
    assert_eq!(pending["pendingSteers"][1]["text"], "second-update");
    assert_eq!(
        pending["events"].as_array().unwrap().last().unwrap()["parts"][0]["status"],
        "compacting"
    );
    c.post(format!("{other_path}/cancel"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(
        last_frame(&cancelled.text().await.unwrap(), "done")["status"],
        "cancelled"
    );
    barriers.remove(&true).unwrap().send(()).unwrap();
    let rest = live.text().await.unwrap();
    assert_eq!(last_frame(&rest, "done")["status"], "completed");
    assert!(!rest.contains("\"status\":\"failed\""));
    assert!(
        rx.try_recv().is_err(),
        "steering triggered a second summary"
    );
    let detail = get_json(&c, path).await;
    let events = detail["events"].as_array().unwrap();
    assert_eq!(events.len(), 6);
    assert!(events.iter().all(|e| e["invocationId"] == keep["runId"]));
    assert_eq!(events[3]["parts"][0]["type"], "compaction");
    assert_eq!(events[3]["parts"][0]["status"], "completed");
    assert_eq!(events[4]["author"], "user");
    assert_eq!(
        events[4]["parts"][0]["text"],
        "first-update\n\nsecond-update"
    );
    assert_eq!(events[5]["parts"][0]["text"], "updated answer");
    stop(child).await;
    provider.abort();
}

#[tokio::test]
async fn local_daemon_parks_and_resumes_after_restart() {
    tokio::time::timeout(Duration::from_secs(20), scenario())
        .await
        .unwrap()
}
async fn scenario() {
    let log = Requests::default();
    // The last two requests are the manual summary and the reviewed run.
    // Stop the mock at each request until the client sees the live cursor.
    let live = Arc::new(tokio::sync::Barrier::new(2));
    let upstream = {
        let live = live.clone();
        move |state: State<Requests>, body: Json<Value>| {
            let live = live.clone();
            async move {
                let index = state.0.lock().unwrap().len();
                if matches!(index, 4 | 5) {
                    live.wait().await;
                    live.wait().await;
                }
                model(state, body).await
            }
        }
    };
    let app = Router::new()
        .route("/v1/responses", post(upstream))
        .with_state(log.clone());
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", socket.local_addr().unwrap());
    let provider = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    std::fs::create_dir(dir.join("project")).unwrap();
    std::fs::write(dir.join("project/task.txt"), "real workspace contents").unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(
        AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {TOKEN}")).unwrap(),
    );
    let c = Client::builder()
        .default_headers(headers)
        .no_proxy()
        .build()
        .unwrap();
    let (child, url, ready) = start(dir, &base, &[]).await;
    let untrusted = Client::builder().no_proxy().build().unwrap();
    assert_eq!(
        untrusted
            .get(format!("{url}/sessions"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let stream = c
        .post(format!("{url}/run_sse"))
        .json(&json!({"message":"read then ask","mode":"plan"}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let info = last_frame(&stream, "session");
    let sid = info["sessionId"].as_str().unwrap();
    let run = info["runId"].as_str().unwrap();
    let boot = info["bootId"].as_str().unwrap();
    let done = last_frame(&stream, "done");
    assert_eq!(done["status"], "waiting_for_user");
    assert_eq!(last_frame(&stream, "event")["usage"]["totalTokens"], 22);
    assert!(last_frame(&stream, "input_committed")["eventId"].is_string());
    let id = done["pendingQuestion"]["requestId"].as_str().unwrap();
    let idle = c
        .get(format!("{url}/sessions/{sid}/run_events?cursor=99"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(idle["resetRequired"], false);
    assert_eq!(idle["running"], false);
    assert_eq!(idle["nextCursor"], 0);
    assert_eq!(idle["pendingQuestion"]["requestId"], id);
    let replay = c
        .get(format!(
            "{url}/sessions/{sid}/run-stream?runId={run}&bootId={boot}&cursor=1"
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(
        last_frame(&replay, "done")["nextCursor"],
        done["nextCursor"]
    );
    assert!(replay.contains("real workspace contents"));
    stop(child).await;
    // Reproduce a crash between the model commit and a tool receipt in a
    // different, synthetic session, using the actual emitted model event.
    let uncertain = {
        use tuka_agent::main_agent::{APP, PRIMARY};
        use tuka_runtime::{Documents, Journal};
        use tuka_store::{Key, Store, queue::Queue};
        let store = Arc::new(Store::open(dir.join("state"), Some(&Key::new([1; 32]))).unwrap());
        let queue = Queue::new(store.clone(), APP, "local", PRIMARY).unwrap();
        let receipt = queue
            .submit(
                "",
                tuka_store::queue::Command::fresh("submit"),
                json!({"message":"read then ask"}),
            )
            .unwrap();
        let pending = receipt.session_id;
        let flight = queue.claim(&pending).unwrap().unwrap();
        // A persisted prefix is tied to the original launch settings.
        // Preserve the same documents as a real fork or process restart.
        for key in ["workspace.v1", "calendar.v1", "launcher.v1"] {
            let record = store.get(&queue.scope(sid), key).unwrap().unwrap();
            store
                .put(&queue.scope(&pending), key, 0, &record.body)
                .unwrap();
        }
        for mut entry in store.read(&queue.scope(sid)).unwrap().into_iter().take(2) {
            entry.scope = queue.scope(&pending);
            entry.run = flight.run.clone();
            store.append(&entry.scope, &entry).unwrap();
        }
        pending
    };
    let (child, url, reopened) = start(dir, &base, &[]).await;
    assert_eq!(ready["instanceId"], reopened["instanceId"]);
    let current = reopened["bootId"].as_str().unwrap();
    assert_ne!(current, boot);
    let stale = c
        .get(format!(
            "{url}/sessions/{sid}/run-stream?runId={run}&bootId={boot}"
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(last_frame(&stale, "reset")["resetRequired"], true);
    let state = c
        .get(format!("{url}/sessions/{sid}/run-state"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(state["gate"], "waiting_for_user");
    assert_eq!(state["questionId"], id);
    let input = json!({"sessionId":sid,"operationId":"submit-2","issuedAt":now_ms(),"historyEpoch":0,"message":"continue"});
    for _ in 0..2 {
        let response = c
            .post(format!("{url}/submissions"))
            .json(&input)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
    }
    let lane = c
        .get(format!("{url}/sessions/{sid}/run-state"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(lane["queue"].as_array().unwrap().len(), 1);
    let answer_events = c.get(format!("{url}/events")).send().await.unwrap();
    let answer=c.post(format!("{url}/sessions/{sid}/questions/{id}/answer")).json(&json!({"status":"answered","answers":[{"questionId":"q1","customText":"chapter two"}]})).send().await.unwrap();
    assert_eq!(answer.status(), StatusCode::OK);
    for (text, expected) in [
        (" chapter two ", StatusCode::OK),
        ("chapter three", StatusCode::CONFLICT),
    ] {
        let reply = c
            .post(format!("{url}/sessions/{sid}/questions/{id}/answer"))
            .json(&json!({"answers":[{"customText":text}]}))
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), expected);
    }
    let notices = notices_until(answer_events, |n| {
        n["type"] == "run_finished" && n["payload"]["runId"] == run
    })
    .await;
    let resolved: Vec<_> = notices
        .iter()
        .filter(|n| n["type"] == "user_question_resolved")
        .collect();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0]["payload"]["sessionId"], sid);
    assert_eq!(resolved[0]["payload"]["requestId"], id);
    assert_eq!(resolved[0]["payload"]["status"], "answered");
    // The first request after answering and the queued turn run on the same
    // model connection. Wait for durable state changes via the global stream.
    let mut events = c.get(format!("{url}/events")).send().await.unwrap();
    loop {
        let lane = c
            .get(format!("{url}/sessions/{sid}/run-state"))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        if lane["active"].is_null() && lane["queue"].as_array().unwrap().is_empty() {
            break;
        }
        assert!(lane["lastRunError"].is_null(), "{lane}");
        events.chunk().await.unwrap().unwrap();
    }
    drop(events);
    let previous = c
        .get(format!(
            "{url}/sessions/{sid}/run_events?runId={run}&bootId={current}"
        ))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(previous["status"], "completed");
    assert_eq!(previous["resetRequired"], false);
    assert!(
        previous["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["invocationId"] == run)
    );
    let detail = c
        .get(format!("{url}/sessions/{sid}"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let history = detail["events"].as_array().unwrap();
    // Page boundaries count only visible events, including after resolving
    // a question with a hidden waiting result.
    let mut end = history.len();
    while end > 0 {
        let query = if end == history.len() {
            "tail=2".to_string()
        } else {
            format!("before={end}&limit=2")
        };
        let page = get_json(&c, format!("{url}/sessions/{sid}?{query}")).await;
        let start = end.saturating_sub(2);
        assert_eq!(page["totalEvents"], history.len());
        assert_eq!(page["eventsOffset"], start);
        assert_eq!(page["hasMoreEvents"], start > 0);
        assert_eq!(page["events"].as_array().unwrap(), &history[start..end]);
        end = start;
    }
    // History after restart, live SSE and cursor replay must agree even
    // when the response starts with multiple thinking deltas.
    let read = &history[1];
    assert_eq!(read["parts"][0]["name"], "Read");
    assert!(read["id"].is_string() && read["responseId"].is_string());
    for frames in [&stream, &replay] {
        let response: Vec<_> = frames
            .split("\n\n")
            .filter_map(|frame| frame.strip_prefix("event: event\ndata: "))
            .map(|data| serde_json::from_str::<Value>(data).unwrap())
            .filter(|event| event["responseId"] == read["responseId"])
            .collect();
        assert_eq!(response.len(), 3);
        assert_eq!(response[0]["parts"][0]["text"], "checking");
        assert_eq!(response[1]["parts"][0]["text"], " file");
        assert_eq!(response[2]["parts"][0]["type"], "tool_call");
        assert!(response.iter().all(|event| event["id"] == read["id"]));
    }
    assert_eq!(history[0]["mode"], "plan");
    assert_eq!(history[0]["parts"][0]["text"], "read then ask");
    assert_eq!(history.last().unwrap()["parts"][0]["text"], "confirmed");
    let markdown = c
        .get(format!("{url}/sessions/{sid}/export"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(markdown.contains("Which part?") && markdown.contains("chapter two"));
    assert!(!markdown.contains("## Tuka\n\n##"));
    assert!(!markdown.contains("real workspace contents"));
    assert!(detail["pendingQuestion"].is_null());
    let state_url = format!("{url}/sessions/{sid}/run-state");
    let current_lane = c
        .get(&state_url)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let pause = json!({"operationId":"hold-1","action":"pause","historyEpoch":lane["historyEpoch"],"expectedRevision":current_lane["revision"],"issuedAt":now_ms()});
    c.post(format!("{url}/sessions/{sid}/queue-actions"))
        .json(&pause)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let held = json!({"sessionId":sid,"operationId":"held-1","issuedAt":now_ms(),"historyEpoch":lane["historyEpoch"],"message":"keep pending"});
    c.post(format!("{url}/submissions"))
        .json(&held)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let operation =
        json!({"operationId":"summary-1","issuedAt":now_ms(),"historyEpoch":lane["historyEpoch"]});
    let endpoint = format!("{url}/sessions/{sid}/compact");
    let start = c.post(&endpoint).json(&operation).send().await.unwrap();
    assert_eq!(start.status(), StatusCode::ACCEPTED);
    let start = start.json::<Value>().await.unwrap();
    assert_eq!(start["status"], "compacting");
    let attempt = start["runId"].as_str().unwrap();
    let stream_url = format!("{url}/sessions/{sid}/run-stream?runId={attempt}&bootId={current}");
    let read_live = async |endpoint: &str| {
        live.wait().await;
        let response = c.get(endpoint).send().await.unwrap();
        let mut reader = tokio_util::io::StreamReader::new(
            response.bytes_stream().map_err(std::io::Error::other),
        );
        let mut stream = String::new();
        while !stream.ends_with("\n\n") || !stream.contains("event: cursor\n") {
            assert_ne!(reader.read_line(&mut stream).await.unwrap(), 0);
        }
        assert_eq!(last_frame(&stream, "cursor")["running"], true);
        live.wait().await;
        tokio::io::AsyncReadExt::read_to_string(&mut reader, &mut stream)
            .await
            .unwrap();
        stream
    };
    let stream = read_live(&stream_url).await;
    let (started, _) = stream.split_once("event: cursor\n").unwrap();
    assert_eq!(
        last_frame(started, "event")["parts"][0]["status"],
        "compacting"
    );
    assert_eq!(last_frame(&stream, "cursor")["nextCursor"], 1);
    assert_eq!(last_frame(&stream, "done")["status"], "completed");
    assert!(stream.contains("compacting"));
    assert_eq!(
        last_frame(&stream, "event")["parts"][0]["status"],
        "completed"
    );
    let compact_replay = c
        .get(&stream_url)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    // A terminal replay omits the transient cursor. All event bodies, the
    // session header, and the terminal page must be byte-for-byte identical.
    let recorded = stream
        .split("\n\n")
        .filter(|frame| !frame.starts_with("event: cursor\n"))
        .collect::<Vec<_>>()
        .join("\n\n");
    assert_eq!(recorded, compact_replay);
    let replay = c
        .post(&endpoint)
        .json(&operation)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(replay["runId"], attempt);
    let paused = c
        .get(&state_url)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(paused["pauseReason"], "manual");
    assert_eq!(paused["queue"].as_array().unwrap().len(), 1);
    assert!(!log.lock().unwrap()[4].to_string().contains("keep pending"));
    let path = format!("{url}/sessions/{uncertain}");
    let review = c
        .get(format!("{path}/recovery"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(review["state"], "needs_review");
    let call = &review["calls"][0];
    assert_eq!(call["name"], "Read");
    let settle = json!({"historyEpoch":0,"cursor":review["cursor"],"receipts":[{"callId":call["callId"],"name":"Read","result":{"content":"independently verified"}}]});
    let ready = c
        .post(format!("{path}/review"))
        .json(&settle)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(ready["state"], "resumable", "{ready}");
    assert_eq!(
        c.post(format!("{path}/review"))
            .json(&settle)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(log.lock().unwrap().len(), 5);
    let op = json!({"operationId":"continue-1","historyEpoch":0,"issuedAt":now_ms(),"expectedRevision":ready["revision"],"cursor":ready["cursor"]});
    for _ in 0..2 {
        let res = c
            .post(format!("{path}/resume"))
            .json(&op)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::ACCEPTED);
    }
    let resume_url = format!(
        "{path}/run-stream?runId={}&bootId={current}",
        review["cursor"]["run"].as_str().unwrap()
    );
    let resumed = read_live(&resume_url).await;
    assert_eq!(last_frame(&resumed, "cursor")["nextCursor"], 0);
    assert_eq!(last_frame(&resumed, "done")["status"], "completed");
    stop(child).await;
    provider.abort();
    let requests = log.lock().unwrap();
    assert_eq!(requests.len(), 6);
    assert!(requests[5].to_string().contains("independently verified"));
    assert!(!requests[5].to_string().contains("real workspace contents"));
    assert_eq!(requests[4]["tool_choice"], "none");
    let first = requests[0]["input"].as_array().unwrap();
    let second = requests[1]["input"].as_array().unwrap();
    assert_eq!(&second[..first.len()], first);
    assert_eq!(second.len(), first.len() + 2);
    let call = &second[first.len()];
    assert_eq!(call["type"], "function_call");
    assert_eq!(call["name"], "Read");
    assert_eq!(call["call_id"], "c0");
    assert_eq!(call["arguments"], r#"{"path":"task.txt"}"#);
    let result = second.last().unwrap();
    assert_eq!(result["type"], "function_call_output");
    assert_eq!(result["call_id"], call["call_id"]);
    assert!(
        result["output"]
            .to_string()
            .contains("real workspace contents")
    );
    assert_eq!(
        &requests[2]["input"].as_array().unwrap()[..second.len()],
        second
    );
    assert!(requests[2].to_string().contains("chapter two"));
    // The summary belongs to the original session. The reviewed turn is
    // bound to a different session even though its model event was copied.
    for (index, session) in [(0, sid), (5, uncertain.as_str())] {
        let scope = tuka_runtime::Scope {
            app: tuka_agent::main_agent::APP.into(),
            user: "local".into(),
            session: session.into(),
            agent: tuka_agent::main_agent::PRIMARY.into(),
        };
        assert_eq!(requests[index]["model"], "fixture");
        assert_eq!(
            requests[index]["prompt_cache_key"],
            scope.cache_key("fixture").unwrap()
        );
    }
    for req in &requests[1..5] {
        assert_eq!(req["tools"], requests[0]["tools"]);
        assert_eq!(req["input"][0], requests[0]["input"][0]);
        assert_eq!(req["prompt_cache_key"], requests[0]["prompt_cache_key"]);
    }
}
#[tokio::test]
#[cfg(unix)]
async fn authorized_background_shell_has_durable_logs() {
    const CMD: &str = "printf '甲乙\\n'; printf 'warning' >&2";
    let app=Router::new().route("/v1/responses",post(|Json(body):Json<Value>|async move {
        let outputs=body["input"].as_array().unwrap().iter().filter(|m|m["type"]=="function_call_output")
            .map(|v|serde_json::from_str::<Value>(v["output"].as_str().unwrap()).unwrap()).collect::<Vec<_>>();
        let call=|name:&str,args:Value|json!({"type":"function_call","name":name,"call_id":format!("t{}",outputs.len()),"arguments":args.to_string()});
        let item=match outputs.len() {
            0=>call("shell",json!({"command":CMD,"background":true})),
            1=>{
                assert!(outputs[0].get("subagent_session_id").is_none());
                call("await_task",json!({"task_ids":[outputs[0]["task_id"]],"timeout_seconds":3}))
            }
            2=>{
                assert_eq!(outputs[1]["tasks"][0]["result"]["stdout"],"甲乙\n");
                call("Read",json!({"path":outputs[0]["stderr_path"]}))
            }
            _=>{
                assert_eq!(outputs[2]["content"],"1\twarning");
                json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]})
            }
        };
        Json(json!({"status":"completed","output":[item]}))
    }));
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", socket.local_addr().unwrap());
    let provider = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("project")).unwrap();
    let args = ["--allow-command", CMD];
    let (child, url, _) = start(temp.path(), &base, &args).await;
    let c = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let stream = c
        .post(format!("{url}/run_sse"))
        .bearer_auth(TOKEN)
        .json(&json!({"message":"command","asyncTasksV1":true}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let sid = last_frame(&stream, "session")["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        last_frame(&stream, "done")["status"],
        "completed",
        "{stream}"
    );
    stop(child).await;
    let (child, url, _) = start(temp.path(), &base, &args).await;
    let tasks = format!("{url}/sessions/{sid}/async-tasks");
    let list: Value = c
        .get(&tasks)
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let job = &list["tasks"][0];
    assert_eq!(job["status"], "succeeded", "{list}");
    assert_eq!(job["exitCode"], 0);
    let output = format!("{tasks}/{}/output", job["taskId"].as_str().unwrap());
    let page: Value = c
        .get(format!("{output}?cursor=0&limit=4"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(page["text"], "甲");
    assert_eq!(page["next"], 3);
    let raw = c
        .get(format!("{output}/raw?stream=stderr"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(raw.headers()["x-tuka-total-bytes"], "7");
    assert_eq!(raw.text().await.unwrap(), "warning");
    stop(child).await;
    provider.abort();
}
#[cfg(unix)]
#[tokio::test]
async fn concurrent_shells_and_writes_do_not_wait_for_other_sessions() {
    const HOLD: &str = "printf 'ready\\n'; sleep 20";
    const FOREGROUND: &str = "printf ready > foreground; sleep 20";
    const SIBLING: &str = "printf started > sibling";
    const NEXT: &str = "printf next > marker";
    let app = Router::new().route("/v1/responses", post(
        |State(log): State<Requests>, Json(body): Json<Value>| async move {
            let mut log = log.lock().unwrap();
            log.push(body);
            let shell = |id: &str, command: &str, background: bool| {
                json!({"type":"function_call","name":"shell","call_id":id,
                    "arguments":json!({"command":command,"background":background}).to_string()})
            };
            let output = match log.len() {
                1 => vec![
                    shell("a", HOLD, true), shell("b", HOLD, true), shell("fg", FOREGROUND, false),
                    shell("sibling", SIBLING, false),
                    json!({"type":"function_call","name":"Write","call_id":"create",
                        "arguments":json!({"path":"batch/file","content":"first"}).to_string()}),
                    json!({"type":"function_call","name":"Read","call_id":"read",
                        "arguments":json!({"path":"./batch/file"}).to_string()}),
                    json!({"type":"function_call","name":"Edit","call_id":"edit",
                        "arguments":json!({"path":"batch/file","old_string":"first","new_string":"second"}).to_string()}),
                    json!({"type":"function_call","name":"Write","call_id":"append",
                        "arguments":json!({"path":"batch/file","content":"!","mode":"append"}).to_string()}),
                ],
                2 => vec![shell("quick", NEXT, false), json!({"type":"function_call","name":"Write",
                    "call_id":"write","arguments":json!({"path":"written","content":"ok"}).to_string()})],
                _ => vec![json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]})],
            };
            Json(json!({"status":"completed","output":output}))
        },
    )).with_state(Requests::default());
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", socket.local_addr().unwrap());
    let provider = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let (child, url, _) = start(
        temp.path(),
        &base,
        &[
            "--allow-command",
            HOLD,
            "--allow-command",
            FOREGROUND,
            "--allow-command",
            SIBLING,
            "--allow-command",
            NEXT,
            "--allow-write",
        ],
    )
    .await;
    let c = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let send = || {
        c.post(format!("{url}/run_sse"))
            .bearer_auth(TOKEN)
            .json(&json!({"message":"run","asyncTasksV1":true}))
    };
    let mut first = send().send().await.unwrap();
    let mut data = String::new();
    while !data.contains("event: session\n") || !data.ends_with("\n\n") {
        data.push_str(&String::from_utf8_lossy(
            &first.chunk().await.unwrap().unwrap(),
        ));
    }
    let sid = last_frame(&data, "session")["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let tasks = format!("{url}/sessions/{sid}/async-tasks");
    // The two detached jobs share an invocation. Both must actually produce
    // output while the foreground call is alive, not merely return receipts.
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let list = get_json(&c, tasks.clone()).await;
            let jobs = list["tasks"].as_array().unwrap();
            if project.join("foreground").exists()
                && project.join("sibling").exists()
                && std::fs::read_to_string(project.join("batch/file")).is_ok_and(|s| s == "second!")
                && jobs.len() == 2
                && jobs
                    .iter()
                    .all(|job| job["status"] == "running" && job["stdoutBytes"] == 6)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("same-run workers and foreground command did not start together");
    let second = send().send().await.unwrap().text().await.unwrap();
    assert_ne!(last_frame(&second, "session")["sessionId"], sid);
    assert_eq!(last_frame(&second, "done")["status"], "completed");
    assert_eq!(
        std::fs::read_to_string(project.join("marker")).unwrap(),
        "next"
    );
    assert_eq!(
        std::fs::read_to_string(project.join("written")).unwrap(),
        "ok"
    );
    let active = get_json(&c, format!("{url}/sessions/{sid}/run_events?cursor=0")).await;
    assert_eq!(active["running"], true);
    c.post(format!("{url}/sessions/{sid}/cancel"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    data.push_str(&first.text().await.unwrap());
    assert_eq!(last_frame(&data, "done")["status"], "cancelled");
    stop(child).await;
    provider.abort();
}

const PIXEL: &str = "R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==";

#[tokio::test]
async fn steer_delivers_saved_media_in_the_same_run_and_replays_once() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let app = Router::new().route("/v1/responses", post(move |Json(body): Json<Value>| {
        let tx = tx.clone();
        async move {
            let input = body["input"].to_string();
            let done = input.contains("finish with file");
            tx.send(input).unwrap();
            if !done {
                std::future::pending::<()>().await;
            }
            Json(json!({"status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"received"}]}]}))
        }
    }));
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", socket.local_addr().unwrap());
    let provider = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("project")).unwrap();
    let (child, url, _) = start(temp.path(), &base, &["--images", "--files"]).await;
    let timeout = Duration::from_secs(10);
    let c = Client::builder()
        .no_proxy()
        .timeout(timeout)
        .build()
        .unwrap();
    assert_eq!(
        get_json(&c, format!("{url}/capabilities")).await["features"]["steerAttachmentsV1"],
        true
    );
    let upload = |name: &'static str, bytes: Vec<u8>| {
        let part = reqwest::multipart::Part::bytes(bytes).file_name(name);
        let req = c
            .post(format!("{url}/media"))
            .bearer_auth(TOKEN)
            .multipart(reqwest::multipart::Form::new().part("file", part));
        async move {
            let reply = req
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
            let m = &reply["media"];
            json!({"name":name,"mimeType":m["mimeType"],"url":m["uri"]})
        }
    };
    let (image, file) = tokio::join!(
        upload("pixel.gif", STANDARD.decode(PIXEL).unwrap()),
        upload("demo.rs", b"Rust".to_vec())
    );
    let send = |path: &str, body: &Value| {
        c.post(format!("{url}/{path}"))
            .bearer_auth(TOKEN)
            .json(body)
    };
    let receipt = send(
        "submissions",
        &json!({"operationId":"start","issuedAt":now_ms(),"historyEpoch":0,"message":"start"}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap()
    .json::<Value>()
    .await
    .unwrap();
    let sid = receipt["sessionId"].as_str().unwrap();
    let path = format!("sessions/{sid}");
    let direct = format!("{path}/steer");
    let action = format!("{path}/queue-actions");
    let snapshot = || get_json(&c, format!("{url}/{path}/run-state"));
    let first = tokio::time::timeout(timeout, rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(!first.contains("base64,"));
    let run = snapshot().await["active"]["runId"].clone();
    let mut bad = file.clone();
    bad["url"] = json!("0".repeat(64));
    let rejected = send(
        &direct,
        &json!({"message":"do not interrupt","files":[bad]}),
    )
    .send()
    .await
    .unwrap();
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        rejected.json::<Value>().await.unwrap()["code"],
        "media_missing"
    );
    for invalid in [
        json!({"images":[{"name":"pixel.gif","mimeType":"image/gif","data":PIXEL}]}),
        json!({"message":"do not interrupt","files":[image]}),
        json!({"message":"do not interrupt","images":vec![image.clone(); 5]}),
        json!({"message":"/plan","files":[file]}),
    ] {
        assert_eq!(
            send(&direct, &invalid).send().await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
    }

    // Android uses /steer; no text is required with an uploaded image.
    let mut cmd = json!({"operationId":"image","issuedAt":now_ms(),"historyEpoch":0,"targetRunId":run,"images":[image]});
    let accepted = send(&direct, &cmd)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(accepted["steer"]["attachmentCount"], 1);
    assert!(!accepted.to_string().contains("tuka-media://"));
    let second = tokio::time::timeout(timeout, rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(second.contains(PIXEL) && !second.contains("do not interrupt"));
    assert_eq!(
        send(&direct, &cmd).send().await.unwrap().status(),
        StatusCode::OK
    );
    cmd["images"][0]["name"] = json!("changed.gif");
    assert_eq!(
        send(&direct, &cmd).send().await.unwrap().status(),
        StatusCode::CONFLICT
    );

    // Convert an attachment-only FIFO item, preserving its original contents.
    send("submissions", &json!({"sessionId":sid,"operationId":"queue","issuedAt":now_ms(),"historyEpoch":0,"files":[file]}))
        .send().await.unwrap().error_for_status().unwrap();
    let state = snapshot().await;
    let item = &state["queue"][0];
    assert!(
        item["allowedActions"]
            .as_array()
            .unwrap()
            .contains(&json!("convert_to_steer"))
    );
    send(
        &action,
        &json!({"action":"convert_to_steer","operationId":"convert","issuedAt":now_ms(),
        "historyEpoch":0,"expectedRevision":state["revision"],"targetRunId":run,
        "itemId":item["itemId"],"itemVersion":item["itemVersion"]}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    let third = tokio::time::timeout(timeout, rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(third.contains("data:text/plain;base64,UnVzdA=="));
    assert_eq!(snapshot().await["queue"], json!([]));

    // Desktop uses queue-actions for direct, mixed guidance.
    let events = c
        .get(format!("{url}/events"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    send(&action, &json!({"action":"steer","operationId":"mixed","issuedAt":now_ms(),
        "historyEpoch":0,"targetRunId":run,"message":"finish with file","images":[image],"files":[file]}))
        .send().await.unwrap().error_for_status().unwrap();
    let last = tokio::time::timeout(timeout, rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(last.matches(PIXEL).count(), 2);
    assert_eq!(last.matches("data:text/plain;base64,UnVzdA==").count(), 2);
    let notices = notices_until(events, |n| n["type"] == "run_finished").await;
    let finished = &notices.last().unwrap()["payload"];
    assert_eq!(finished["runId"], run);
    assert_eq!(finished["status"], "completed");
    stop(child).await;
    let (child, url, _) = start(temp.path(), &base, &["--images", "--files"]).await;
    let detail = get_json(&c, format!("{url}/{path}")).await;
    let users: Vec<_> = detail["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["author"] == "user")
        .collect();
    assert_eq!(users.len(), 4);
    assert!(users.iter().all(|e| e["invocationId"] == run));
    assert_eq!(users[1]["parts"][0]["name"], "pixel.gif");
    assert_eq!(users[2]["parts"][0]["name"], "demo.rs");
    assert_eq!(users[3]["parts"].as_array().unwrap().len(), 3);
    let history = detail["events"].to_string();
    assert!(!history.contains(PIXEL) && !history.contains("tuka-media://"));
    stop(child).await;
    provider.abort();
}

#[tokio::test]
async fn attachments_are_references_on_disk_and_data_on_wire() {
    let log = Requests::default();
    let capture = log.clone();
    let app=Router::new().route("/v1/responses",post(move|Json(body):Json<Value>|{
        let captured=capture.clone();
        async move{
            captured.lock().unwrap().push(body);
            Json(json!({"status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"received"}]}]}))
        }
    }));
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", socket.local_addr().unwrap());
    let provider = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("project")).unwrap();
    let (child, url, _) = start(temp.path(), &base, &["--images", "--files"]).await;
    let c = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let part = reqwest::multipart::Part::bytes(b"Rust".to_vec())
        .file_name("demo.rs")
        .mime_str("text/plain")
        .unwrap();
    let upload = c
        .post(format!("{url}/media"))
        .bearer_auth(TOKEN)
        .multipart(reqwest::multipart::Form::new().part("file", part))
        .send()
        .await
        .unwrap();
    assert_eq!(upload.status(), StatusCode::CREATED);
    let media = upload.json::<Value>().await.unwrap()["media"].clone();
    let file = json!({"url":media["url"],"mimeType":media["mimeType"],"name":media["name"]});
    let mut missing = file.clone();
    missing["url"] = json!(format!("/api/chat/media/{}", "0".repeat(64)));
    let rejected = c.post(format!("{url}/submissions")).bearer_auth(TOKEN)
        .json(&json!({"files":[missing],"operationId":"missing-file","issuedAt":now_ms(),"historyEpoch":0}))
        .send().await.unwrap();
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
    let error = rejected.json::<Value>().await.unwrap();
    assert_eq!(error["code"], "media_missing");
    assert!(error["message"].as_str().unwrap().contains("重新上传"));
    let image = json!({"name":"pixel.gif","mimeType":"image/gif","data":PIXEL});
    let stream = c
        .post(format!("{url}/run_sse"))
        .bearer_auth(TOKEN)
        .json(&json!({"images":[image],"files":[file]}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let id = last_frame(&stream, "session")["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    let exported = c
        .get(format!("{url}/sessions/{id}/export"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        exported.contains("[demo.rs](/api/chat/media/"),
        "{exported}"
    );
    assert!(exported.contains("![pixel.gif](/api/chat/media/") && !exported.contains(PIXEL));
    assert_eq!(
        last_frame(&stream, "done")["status"],
        "completed",
        "{stream}"
    );
    stop(child).await;
    let store = tuka_store::Store::open(
        temp.path().join("state"),
        Some(&tuka_store::Key::new([1; 32])),
    )
    .unwrap();
    let scope = store
        .scopes("tuka", "local", "tuka_general_agent")
        .unwrap()
        .pop()
        .unwrap();
    let history = serde_json::to_string(&store.after(&scope, 0).unwrap()).unwrap();
    assert!(history.contains("tuka-media://") && !history.contains(PIXEL));
    drop(store);
    let (child, url, _) = start(temp.path(), &base, &["--images", "--files"]).await;
    let detail = c
        .get(format!("{url}/sessions/{id}"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(detail.contains("/api/chat/media/") && !detail.contains(PIXEL));
    let raw = c
        .get(format!("{url}/media/{}", media["id"].as_str().unwrap()))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(raw, "Rust");
    let grant = c
        .post(format!("{url}/media-ticket"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let ticket = grant["ticket"].as_str().unwrap();
    let read = format!("{url}/media/{}", media["id"].as_str().unwrap());
    let response = c
        .get(&read)
        .query(&[("ticket", ticket)])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let etag = response.headers()["etag"].to_owned();
    assert_eq!(response.text().await.unwrap(), "Rust");
    let conditional = c
        .get(&read)
        .query(&[("token", TOKEN)])
        .header("if-none-match", format!("W/{}", etag.to_str().unwrap()))
        .send()
        .await
        .unwrap();
    assert_eq!(conditional.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(
        c.get(&read)
            .query(&[("ticket", format!("{ticket}x"))])
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        c.get(format!("{url}/sessions"))
            .query(&[("ticket", ticket)])
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let non_image = c
        .get(format!("{url}/image_proxy"))
        .query(&[("url", media["uri"].as_str().unwrap()), ("ticket", ticket)])
        .send()
        .await
        .unwrap();
    assert_eq!(non_image.status(), StatusCode::BAD_GATEWAY);
    stop(child).await;
    let logs = log.lock().unwrap();
    let data = logs[0]["input"].to_string();
    assert!(
        data.contains(PIXEL)
            && data.contains("data:text/plain;base64,UnVzdA==")
            && !data.contains("tuka-media://")
    );
    provider.abort();
}
#[tokio::test]
async fn coding_uses_an_independent_chat_connection() {
    let child=Router::new().route("/v1/chat/completions",post(|headers:HeaderMap,Json(body):Json<Value>|async move{
        assert_eq!(headers[AUTHORIZATION],"Bearer child-only");
        assert_eq!(body["model"],"code");
        assert_eq!(body["thinking"]["type"],"high");
        assert!(body["tools"].as_array().unwrap().iter().all(|t|t["function"]["name"]!="coding_agent"));
        let read=body["messages"].as_array().unwrap().last().unwrap();
        let choice=if read["role"]=="tool" {
            assert!(read["content"].as_str().unwrap().contains("temporary file"));
            json!({"delta":{"content":"child checked"},"finish_reason":"stop"})
        }else{
            assert!(!body.to_string().contains("parent private data"));
            json!({"delta":{"tool_calls":[{"index":0,"id":"read","type":"function","function":{"name":"Read","arguments":r#"{"path":"x"}"#}}]},"finish_reason":"tool_calls"})
        };
        let frame=json!({"choices":[choice],"usage":{"prompt_tokens":10,"completion_tokens":5}});
        format!("data: {frame}\n\ndata: [DONE]\n\n")
    }));
    let parent=Router::new().route("/v1/responses",post(|headers:HeaderMap,Json(body):Json<Value>|async move{
        assert_eq!(headers[AUTHORIZATION],"Bearer parent-only");
        assert_eq!(body["model"],"fixture");
        let last=body["input"].as_array().unwrap().last().unwrap();
        let item=if last["type"]=="function_call_output" {
            assert!(last["output"].as_str().unwrap().contains("child checked"),"{last}");
            assert!(!last.to_string().contains("temporary file"));
            json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"parent confirmed"}]})
        }else{
            json!({"type":"function_call","name":"coding_agent","call_id":"job","arguments":migration()["nullable"]["coding_agent"].to_string()})
        };
        let frame=json!({"type":"response.completed","response":{"status":"completed","output":[item]}});
        format!("event: response.completed\ndata: {frame}\n\n")
    }));
    let a = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let b = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", a.local_addr().unwrap());
    let route=json!({"provider":"worker","model":"code","profile":"chat","thinkingLevel":"high","baseUrl":format!("http://{}/v1",b.local_addr().unwrap())}).to_string();
    let main = tokio::spawn(async move { axum::serve(a, parent).await.unwrap() });
    let worker = tokio::spawn(async move { axum::serve(b, child).await.unwrap() });
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("project")).unwrap();
    std::fs::write(temp.path().join("project/x"), "temporary file").unwrap();
    let (host, url, _) = start(
        temp.path(),
        &base,
        &["--allow-coding", "--coding-route", &route],
    )
    .await;
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let models = client
        .get(format!("{url}/models"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(
        models["subagentModels"]["coding"]["effectiveProvider"],
        "worker"
    );
    let events = client
        .get(format!("{url}/events"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    let stream = client
        .post(format!("{url}/run_sse"))
        .bearer_auth(TOKEN)
        .json(&json!({"message":"/coding parent private data"}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(last_frame(&stream, "done")["status"], "completed");
    assert!(stream.contains("parent confirmed"));
    let event = last_frame(&stream, "session");
    let sid = event["sessionId"].as_str().unwrap();
    let detail = client
        .get(format!("{url}/sessions/{sid}"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let report = &detail["events"][2]["parts"][0]["result"];
    assert_eq!(report["summary"], "child checked");
    assert_eq!(report["step_records"][0]["action"], "Read x");
    assert_eq!(report["usage"]["totalTokens"], 30);
    let child_id = report["subagent_session_id"].as_str().unwrap();
    assert!(stream.contains(child_id));
    let sub = client
        .get(format!("{url}/sessions/{sid}/subagent-sessions/{child_id}"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(sub["session"]["model"], "worker");
    assert_eq!(sub["running"], false);
    assert_eq!(sub["subagent"]["callId"], "job");
    let notices = notices_until(events, |e| e["type"] == "run_finished").await;
    for kind in [
        "coding_agent_event",
        "coding_agent_progress",
        "coding_agent_usage",
    ] {
        let p = &notices
            .iter()
            .rev()
            .find(|e| e["type"] == kind)
            .unwrap_or_else(|| panic!("missing {kind}"))["payload"];
        assert_eq!(p["sessionId"], sid);
        assert_eq!(p["subagentSessionId"], child_id);
        assert_eq!(p["invocationId"], event["runId"]);
        assert_eq!(p["callId"], "job");
        match kind {
            "coding_agent_progress" => assert_eq!(p["step"], 1),
            "coding_agent_usage" => assert_eq!(p["usage"]["totalTokens"], 30),
            _ => assert_eq!(
                p["event"],
                *sub["events"].as_array().unwrap().last().unwrap()
            ),
        }
    }
    let preview = &notices
        .iter()
        .find(|e| e["type"] == "coding_agent_event" && e["payload"]["event"]["partial"] == true)
        .unwrap()["payload"]["event"];
    assert!(
        sub["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["id"] == preview["id"] && e["responseId"] == preview["responseId"])
    );
    stop(host).await;
    main.abort();
    worker.abort();
}
#[tokio::test]
async fn isolated_catalog_and_notes() {
    let server=Router::new().route("/v1/responses",post(||async{
        let event=json!({"type":"response.completed","response":{"status":"completed","output":[
            {"type":"message","role":"assistant","content":[{"type":"output_text","text":"note verified"}]}]}});
        format!("event: response.completed\ndata: {event}\n\n")
    }));
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", socket.local_addr().unwrap());
    let model = tokio::spawn(async move { axum::serve(socket, server).await.unwrap() });
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("project")).unwrap();
    let (host, url, _) = start(temp.path(), &base, &["--allow-memory-write"]).await;
    let mut headers = HeaderMap::new();
    headers.insert(
        AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {TOKEN}")).unwrap(),
    );
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .default_headers(headers)
        .build()
        .unwrap();
    let note = format!("{url}/memories/files/notes/item.md");
    let body = json!({"content":"---\nname: note\nsummary: 分享记忆\nscope: global\ncategory: fact\n---\n测试项"});
    let saved = client
        .put(&note)
        .json(&body)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(saved["revision"].is_string(), "{saved}");
    assert_eq!(
        client.put(&note).json(&body).send().await.unwrap().status(),
        StatusCode::CONFLICT
    );
    let found = client
        .get(format!("{url}/memories/search?q=分享记忆"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(found[0]["snippet"], "测试项");
    let mut ids = vec![];
    for message in ["first", "second"] {
        let text = client
            .post(format!("{url}/run_sse"))
            .json(&json!({"message":message}))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        ids.push(
            last_frame(&text, "session")["sessionId"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    let first = format!("{url}/sessions/{}", ids[0]);
    let detail = client
        .get(&first)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let events = client.get(format!("{url}/events")).send().await.unwrap();
    let read = json!({"readThrough":detail["session"]["updatedAt"]});
    for patch in [
        json!({"pinned":true,"unread":false}),
        json!({"unread":true}),
        read.clone(),
        read,
        json!({"readThrough":"2022-01-01T00:00:00Z"}),
    ] {
        assert_eq!(
            client
                .patch(format!("{first}/navigation"))
                .json(&patch)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
    }
    // The rename follows all navigation writes on the same SSE stream. Wait
    // for its event instead of guessing how long a quiet stream should stay idle.
    let mut navigation_updates = 0;
    let updated = client
        .patch(&first)
        .json(&json!({"title":"Session   one"}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(updated["session"]["title"], "Session one");
    let mut lines =
        tokio_util::io::StreamReader::new(events.bytes_stream().map_err(std::io::Error::other))
            .lines();
    loop {
        let line = lines.next_line().await.unwrap().unwrap();
        let Some(data) = line.strip_prefix("data: ") else {
            continue;
        };
        let event: Value = serde_json::from_str(data).unwrap();
        if event["payload"]["sessionId"] != ids[0] {
            continue;
        }
        assert_ne!(event["type"], "session_updated", "{event}");
        if event["type"] == "session_navigation_updated" {
            navigation_updates += 1;
        }
        if event["type"] == "session_title_updated" && event["payload"]["title"] == "Session one" {
            break;
        }
    }
    // Pin + mark read, mark unread, then read through the latest activity.
    // Repeated and older read receipts do not cause extra refreshes.
    assert_eq!(navigation_updates, 3);
    drop(lines);
    let listing = format!("{url}/sessions?limit=1");
    let page = client
        .get(&listing)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(page["sessions"][0]["id"], ids[0]);
    assert_eq!(page["sessions"][0]["unread"], false);
    for field in [
        "updatedAt",
        "title",
        "pinned",
        "archived",
        "unread",
        "running",
    ] {
        assert_eq!(
            updated["session"][field], page["sessions"][0][field],
            "{field}"
        );
    }
    let next = client
        .get(format!(
            "{listing}&cursor={}",
            page["nextCursor"].as_str().unwrap()
        ))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(next["sessions"][0]["id"], ids[1]);
    let md = client
        .get(format!("{first}/export"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        md.starts_with("# Session one") && md.contains("note verified") && !md.contains("分享记忆")
    );
    // Rewind through a completed compaction. The earlier generation and
    // first input survive, including after the workspace rules changed.
    let extra = client
        .post(format!("{url}/run_sse"))
        .json(&json!({"sessionId":ids[0],"message":"remove me"}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let old = last_frame(&extra, "input_committed");
    let boot = last_frame(&extra, "session")["bootId"]
        .as_str()
        .unwrap()
        .to_owned();
    let summary = client
        .post(format!("{first}/compact"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let summary_run = summary["runId"].as_str().unwrap();
    let stream = client
        .get(format!(
            "{first}/run-stream?bootId={boot}&runId={summary_run}"
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(last_frame(&stream, "done")["status"], "completed");
    std::fs::write(temp.path().join("project/AGENTS.md"), "new generation").unwrap();
    let fresh = client
        .post(format!("{url}/run_sse"))
        .json(&json!({"sessionId":ids[0],"message":"another turn"}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let latest = last_frame(&fresh, "done");
    let undo = json!({"eventId":old["eventId"],"operationId":"rollback-once","issuedAt":now_ms(),"historyEpoch":0,"expectedRevision":latest["revision"]});
    for _ in 0..2 {
        let rolled = client
            .post(format!("{first}/rollback"))
            .json(&undo)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(
            rolled["events"].as_array().map(Vec::len),
            Some(2),
            "{rolled}"
        );
        assert_eq!(rolled["session"]["title"], "Session one");
    }
    let stale=client.post(format!("{url}/submissions")).json(&json!({"sessionId":ids[0],"operationId":"stale-epoch","issuedAt":now_ms(),"historyEpoch":0,"message":"do not run"})).send().await.unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let resumed = client
        .post(format!("{url}/run_sse"))
        .json(&json!({"sessionId":ids[0],"message":"new branch"}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let result = last_frame(&resumed, "done");
    assert_eq!(result["status"], "completed");
    assert_eq!(result["historyEpoch"], 1);
    let delete = format!(
        "{first}?operationId=remove-once&issuedAt={}&historyEpoch=1&expectedRevision={}",
        now_ms(),
        result["revision"]
    );
    for _ in 0..2 {
        assert_eq!(
            client.delete(&delete).send().await.unwrap().status(),
            StatusCode::NO_CONTENT
        );
    }
    assert_eq!(
        client.get(&first).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client
            .delete(&note)
            .json(&json!({"expectedRevision":saved["revision"]}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    stop(host).await;
    model.abort();
}
/// A synthetic executable implements the approved controller argv. It never
/// opens a browser, attaches to a running app or uses a real CDP endpoint.
#[cfg(unix)]
#[tokio::test]
async fn bound_browser_child_uses_only_approved_calls() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use sha2::{Digest, Sha256};
    use std::{fs, os::unix::fs::PermissionsExt};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    fs::create_dir(root.join("project")).unwrap();
    let script = r#"#!/bin/sh
set -eu
test "$1 $2 $3 $4 $5 $6" = "--session fixture --cdp 4567 --pin-tab screenshot"
test -z "${TUKA_RUNTIME_KEY:-}${TUKA_MODEL_TOKEN:-}"
printf 'approved' >> "$HOME/driver-log"
cp "$HOME/pixel.png" "$7"
"#;
    let binary = root.join("driver");
    fs::write(&binary, script).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(root.join("pixel.png"),STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=").unwrap()).unwrap();
    fs::copy(root.join("pixel.png"), root.join("project/shot-1.png")).unwrap();
    let manifest=json!({"browser":{"binary":binary,"sha256":format!("{:x}",Sha256::digest(script)),"browser":"edge","profile":"Default","session":"fixture","cdpPort":4567,"calls":[["screenshot"]]}}).to_string();
    let path = root.join("controllers.json");
    fs::write(&path, &manifest).unwrap();
    let digest = format!("{:x}", Sha256::digest(&manifest));
    let log = Requests::default();
    // Pause the child until the live client can actually read both files.
    let seen = Arc::new(tokio::sync::Notify::new());
    let app=Router::new().route("/v1/responses",post(|State((log,seen)):State<(Requests, Arc<tokio::sync::Notify>)>,Json(v):Json<Value>|async move{
        if log.lock().unwrap().len() == 4 {
            seen.notified().await;
        }
        let mut list=log.lock().unwrap();
        let n=list.len();
        let call=|name:&str,a:Value|json!({"type":"function_call","call_id":format!("step{n}"),"name":name,"arguments":a.to_string()});
        let answer=|text:&str|json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]});
        let path = |key: &str| {
            v["input"].as_array().unwrap().iter().find_map(|p| {
                let result: Value = serde_json::from_str(p["output"].as_str()?).ok()?;
                result.get(key).cloned()
            }).unwrap_or_default()
        };
        let item=match n {
            0=>call("browser_agent",json!({"task":"read private fixture","require_live":true})),
            1|7|8=>call("agent_browser",json!({"args":["snapshot","--cdp","3333"]})),
            2|4=>call("agent_browser",json!({"args":["agent-browser","screenshot"]})),
            3=>call("crop_screenshot",json!({"path":path("screenshot_path"),"x":0,"y":0,"width":1,"height":1})),
            // Refresh the oldest image on its third visible turn, preserving comparison order.
            5=>call("inspect_image",json!({"images":[
                {"source":path("screenshot_path"),"label":"full"},
                {"source":path("crop_path"),"label":"detail"}],"question":"compare"})),
            // A workspace file with the same name and pixels is still a one-shot image.
            6=>call("inspect_image",json!({"source":"shot-1.png"})),
            9=>call("inspect_image",json!({"images":[
                {"source":path("crop_path"),"label":"first"},
                {"source":path("crop_path"),"label":"again"}]})),
            10=>answer("read complete\n<selected_screenshots>[\"crop-2.png\"]</selected_screenshots>"),
            _=>answer("parent complete")
        };
        list.push(v);
        let frame=json!({"type":"response.completed","response":{"status":"completed","output":[item]}});
        format!("data: {frame}\n\n")
    })).with_state((log.clone(), seen.clone()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (child, url, _) = start(
        &root,
        &endpoint,
        &[
            "--images",
            "--controllers",
            path.to_str().unwrap(),
            "--controllers-sha256",
            &digest,
        ],
    )
    .await;
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let events = client
        .get(format!("{url}/events"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    let watching = tokio::spawn(async move {
        notices_until(events, |event| {
            if event["type"] == "browser_agent_progress"
                && let Some(path) = event["payload"]["screenshotPath"].as_str()
            {
                assert!(fs::metadata(path).unwrap().len() > 0);
                if event["payload"]["step"] == 3 {
                    seen.notify_one();
                }
            }
            event["type"] == "run_finished"
        })
        .await
    });
    let stream = client
        .post(format!("{url}/run_sse"))
        .bearer_auth(TOKEN)
        .json(&json!({"message":"parent-only input"}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(last_frame(&stream, "done")["status"], "completed");
    let session = last_frame(&stream, "session");
    let sid = session["sessionId"].as_str().unwrap();
    let detail = client
        .get(format!("{url}/sessions/{sid}"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let job = &detail["events"][2]["parts"][0]["result"];
    assert_eq!(job["subagent_app_name"], "tuka_browser_subagent");
    assert_eq!(job["summary"], "read complete");
    assert_eq!(job["step_records"].as_array().unwrap().len(), 9);
    assert_eq!(
        fs::read_to_string(root.join("driver-log")).unwrap(),
        "approvedapproved"
    );
    let id = job["subagent_session_id"].as_str().unwrap();
    let notices = watching.await.unwrap();
    let progress: Vec<_> = notices
        .iter()
        .filter(|n| n["type"] == "browser_agent_progress")
        .map(|n| &n["payload"])
        .collect();
    // Completion patches the same step before the next command starts. The failed
    // snapshot has no image, and no command output or pixels belong in progress.
    let expected = [
        (1usize, "snapshot", None),
        (2, "screenshot", None),
        (2, "screenshot", Some("shot-1.png")),
        (3, "crop_screenshot", None),
        (3, "crop_screenshot", Some("crop-2.png")),
        (4, "screenshot", None),
        (4, "screenshot", Some("shot-3.png")),
        (5, "inspect_image", None),
        (6, "inspect_image", None),
        (7, "snapshot", None),
        (8, "snapshot", None),
        (9, "inspect_image", None),
    ];
    assert_eq!(progress.len(), expected.len());
    for (event, (step, action, shot)) in progress.iter().zip(expected) {
        assert_eq!(event["sessionId"], sid);
        assert_eq!(event["subagentSessionId"], id);
        assert_eq!(event["step"], step);
        assert_eq!(event["action"], action);
        let record = &job["step_records"][step - 1];
        assert_eq!(record["action"], action);
        assert!(event.get("result").is_none() && event.get("stdout").is_none());
        if let Some(name) = shot {
            assert!(event["screenshotPath"].as_str().unwrap().ends_with(name));
            assert_eq!(event["screenshotPath"], record["screenshot_path"]);
            assert_eq!(event["screenshotPath"], job["screenshots"][step - 2]);
        } else {
            assert!(event.get("screenshotPath").is_none());
        }
    }
    let history = client
        .get(format!("{url}/sessions/{sid}/subagent-sessions/{id}"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(history["subagent"]["tool"], "browser_agent");
    assert!(!history.to_string().contains("base64,"));
    assert_eq!(job["selected_screenshots"][0], "crop-2.png");
    stop(child).await;
    server.abort();
    let list = log.lock().unwrap();
    assert_eq!(list.len(), 12);
    assert_ne!(list[0]["prompt_cache_key"], list[1]["prompt_cache_key"]);
    assert_eq!(list[0]["tools"], list[11]["tools"]);
    assert!(!list[1].to_string().contains("parent-only input"));
    assert!(list[2]["input"].to_string().contains("permission denied"));
    for (i, count) in [0, 0, 0, 1, 2, 3, 3, 3, 2, 0, 1, 1].into_iter().enumerate() {
        assert_eq!(
            list[i]["input"].to_string().matches("base64,").count(),
            count,
            "request {i}"
        );
    }
    let input = |i: usize| list[i]["input"].to_string();
    assert!(input(4).contains("Zoomed Screenshot — historical, 1 turn ago"));
    let pair = input(6);
    let full = pair.find("Screenshot — historical, 3 turns ago").unwrap();
    let crop = pair
        .find("Zoomed Screenshot — historical, 3 turns ago")
        .unwrap();
    assert!(full < crop && crop < pair.find("Screenshot — historical, 1 turn ago").unwrap());
    assert!(pair.contains(r#"label=\"full\""#) && pair.contains(r#"label=\"detail\""#));
    assert!(pair.contains(r#"focus=\"compare\""#));
    assert!(input(7).contains("Temporary image 1, this request only"));
    assert_eq!(input(8).matches("historical, 5 turns ago").count(), 2);
    assert!(input(10).contains("Zoomed Screenshot — historical, 7 turns ago"));
    assert!(input(10).contains(r#"label=\"first\""#) && input(10).contains(r#"label=\"again\""#));
    assert!(!input(11).contains("driver-log"));
    assert!(input(11).contains("visible only on this turn"));
}
#[tokio::test]
async fn side_chat_keeps_its_frozen_workspace_across_a_live_parent_checkpoint() {
    let held = Arc::new(tokio::sync::Notify::new());
    let waiting = held.clone();
    let app = Router::new().route(
        "/v1/responses",
        post(move |Json(body): Json<Value>| {
            let waiting = waiting.clone();
            async move {
                let input = body["input"].to_string();
                let text = if input.contains("branch-input") {
                    assert!(input.contains("parent-checkpoint"));
                    assert!(input.contains("original-workspace"));
                    assert!(!input.contains("changed-workspace"));
                    "branch-answer"
                } else if input.contains("parent-checkpoint") {
                    // The summary is durable, but its owner has not finished the turn.
                    waiting.notify_one();
                    std::future::pending::<()>().await;
                    unreachable!()
                } else if input.contains("function_call_output") {
                    "parent-checkpoint"
                } else {
                    return Json(
                        json!({"status":"completed","output":[{"type":"function_call",
                    "name":"Read","call_id":"read","arguments":"{\"path\":\"task.txt\"}"}]}),
                    );
                };
                Json(
                    json!({"status":"completed","output":[{"type":"message","role":"assistant",
                "content":[{"type":"output_text","text":text}]}]}),
                )
            }
        }),
    );
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", socket.local_addr().unwrap());
    let provider = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("task.txt"), "fixture").unwrap();
    std::fs::write(project.join("AGENTS.md"), "original-workspace").unwrap();
    let (host, url, _) = start(tmp.path(), &base, &["--trigger-ratio", "0.001"]).await;
    let timeout = Duration::from_secs(10);
    let c = Client::builder()
        .no_proxy()
        .timeout(timeout)
        .build()
        .unwrap();
    let parent = c.post(format!("{url}/submissions")).bearer_auth(TOKEN)
        .json(&json!({"message":"parent-input","operationId":"parent","issuedAt":now_ms(),"historyEpoch":0}))
        .send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
    tokio::time::timeout(timeout, held.notified())
        .await
        .unwrap();
    let path = format!("{url}/sessions/{}", parent["sessionId"].as_str().unwrap());
    let active = get_json(&c, format!("{path}/run-state")).await;
    assert!(active["active"]["runId"].is_string());
    let fork = c
        .post(format!("{path}/side-chats"))
        .bearer_auth(TOKEN)
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let sid = fork["sideChat"]["id"].as_str().unwrap();
    let send = |url: &str, n: u32| {
        let req = c
            .post(format!("{url}/run_sse"))
            .bearer_auth(TOKEN)
            .json(&json!({"sessionId":sid,"message":format!("branch-input-{n}")}));
        async move {
            let body = req
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .text()
                .await
                .unwrap();
            assert!(body.contains("branch-answer"), "{body}");
            assert_eq!(last_frame(&body, "done")["status"], "completed");
        }
    };
    send(&url, 1).await;
    assert_eq!(
        get_json(&c, format!("{path}/run-state")).await["active"]["runId"],
        active["active"]["runId"]
    );
    c.post(format!("{path}/cancel"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    stop(host).await;
    std::fs::write(project.join("AGENTS.md"), "changed-workspace").unwrap();
    let (host, url, _) = start(tmp.path(), &base, &[]).await;
    send(&url, 2).await;
    send(&url, 3).await;
    let state = get_json(&c, format!("{url}/sessions/{sid}/run-state")).await;
    assert_eq!(state["queue"], json!([]));
    assert!(state["lastRunError"].is_null());
    let history = get_json(&c, format!("{url}/sessions/{sid}")).await;
    let inputs: Vec<_> = history["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["author"] == "user")
        .map(|e| e["parts"][0]["text"].as_str().unwrap())
        .collect();
    assert_eq!(
        inputs,
        ["branch-input-1", "branch-input-2", "branch-input-3"]
    );
    stop(host).await;
    provider.abort();
}

#[tokio::test]
async fn side_chat_forks_a_closed_batch_without_the_parent_question() {
    let log = Requests::default();
    let app = Router::new()
        .route("/v1/responses", post(model))
        .with_state(log.clone());
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", socket.local_addr().unwrap());
    let provider = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::create_dir(dir.join("project")).unwrap();
    std::fs::write(dir.join("project/task.txt"), "forked content").unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(
        AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {TOKEN}")).unwrap(),
    );
    let c = Client::builder()
        .default_headers(headers)
        .timeout(Duration::from_secs(10))
        .no_proxy()
        .build()
        .unwrap();
    let (host, url, _) = start(dir, &base, &[]).await;
    let stream = c
        .post(format!("{url}/run_sse"))
        .json(&json!({"message":"read then ask"}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(last_frame(&stream, "done")["status"], "waiting_for_user");
    let sid = last_frame(&stream, "session")["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let path = format!("{url}/sessions/{sid}/side-chats");
    let create =
        json!({"operationId":"fork-once","issuedAt":now_ms(),"historyEpoch":0,"title":"follow-up"});
    let response = c
        .post(&path)
        .json(&create)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(response["sideChat"]["forkTurnCount"], 1, "{response}");
    let branch = response["sideChat"]["id"].as_str().unwrap();
    let second = c
        .post(&path)
        .json(&create)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(response, second);
    let list = c
        .get(format!("{url}/sessions"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(list["sessions"].as_array().unwrap().len(), 1);
    let path = format!("{url}/sessions/{branch}");
    let before = c
        .get(&path)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(before["events"], json!([]));
    assert_eq!(before["sideChat"]["parentSessionId"], sid);
    let empty = c
        .get(format!("{path}/export"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(empty.trim(), "# follow-up");
    let full = c
        .get(format!("{path}/export?includeInherited=1"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(full.contains("调用工具") && !full.contains("Which part?"));
    let all = c
        .get(format!("{path}?includeInherited=1"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(all["events"].as_array().unwrap().len(), 3);
    assert!(all["pendingQuestion"].is_null());
    assert_eq!(
        c.post(format!("{path}/rollback"))
            .json(&json!({"eventId":all["events"][0]["id"]}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        c.post(format!("{path}/side-chats"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    stop(host).await;
    let (host, url, _) = start(dir, &base, &[]).await;
    for text in ["only discuss", "one more"] {
        let body = c
            .post(format!("{url}/run_sse"))
            .json(&json!({"sessionId":branch,"message":text}))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(last_frame(&body, "done")["status"], "completed", "{body}");
    }
    {
        let wire = log.lock().unwrap();
        assert_eq!(wire.len(), 4);
        assert_ne!(wire[1]["prompt_cache_key"], wire[2]["prompt_cache_key"]);
        assert_eq!(wire[2]["prompt_cache_key"], wire[3]["prompt_cache_key"]);
        assert_eq!(wire[1]["tools"], wire[2]["tools"]);
        for req in &wire[2..] {
            let input = req["input"].to_string();
            assert!(input.contains("forked content"));
            assert!(!input.contains("Which part?"));
            assert_eq!(input.matches("侧边会话边界").count(), 1);
            assert!(input.find("侧边会话边界").unwrap() < input.find("only discuss").unwrap());
        }
    }
    let parent = format!("{url}/sessions/{sid}");
    let source = c
        .get(&parent)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(source["pendingQuestion"].is_object());
    assert!(!source.to_string().contains("only discuss"));
    assert_eq!(
        c.delete(&parent).send().await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        c.get(format!("{url}/sessions/{branch}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    stop(host).await;
    provider.abort();
}
#[tokio::test]
async fn project_is_bound_on_admission_and_does_not_rebase_commands() {
    let log = Requests::default();
    let app=Router::new().route("/v1/responses",post(|State(log):State<Requests>,Json(body):Json<Value>|async move{
        let mut log=log.lock().unwrap();log.push(body);
        let out=match log.len(){
            1=>json!({"type":"function_call","call_id":"read","name":"Read","arguments":r#"{"path":"task.md"}"#}),
            2=>json!({"type":"function_call","call_id":"cmd","name":"shell","arguments":r#"{"command":"printf granted"}"#}),
            _=>json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"ack"}]})
        };
        let frame=json!({"type":"response.completed","response":{"status":"completed","output":[out]}});
        format!("event: response.completed\ndata: {frame}\n\n")
    })).with_state(log.clone());
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", socket.local_addr().unwrap());
    let provider = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().canonicalize().unwrap().join("project");
    let first = project.join("one");
    let second = project.join("two");
    std::fs::create_dir_all(&first).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    std::fs::write(first.join("task.md"), "child-one-only").unwrap();
    std::fs::write(first.join(".env"), "forbidden").unwrap();
    std::fs::write(second.join("task.md"), "child-two-only").unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(
        AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {TOKEN}")).unwrap(),
    );
    let c = Client::builder()
        .no_proxy()
        .default_headers(headers)
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let extra = ["--allow-command", "printf granted"];
    let (host, url, _) = start(temp.path(), &base, &extra).await;
    let projects = format!("{url}/projects");
    assert_eq!(
        c.post(&projects)
            .json(&json!({"roots":[temp.path()]}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let p = c
        .post(&projects)
        .json(&json!({"roots":[first]}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let id = p["project"]["id"].as_str().unwrap();
    let run = c
        .post(format!("{url}/run_sse"))
        .json(&json!({"projectId":id,"message":"check workspace"}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(last_frame(&run, "done")["status"], "completed", "{run}");
    let sid = last_frame(&run, "session")["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    {
        let requests = log.lock().unwrap();
        assert!(requests[1]["input"].to_string().contains("child-one-only"));
        assert!(
            requests[2]["input"]
                .to_string()
                .contains("working directory not authorized")
        );
    }
    assert!(
        c.put(format!("{projects}/{id}"))
            .json(&json!({"roots":[second]}))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    stop(host).await;
    let (host, url, _) = start(temp.path(), &base, &extra).await;
    let view = c
        .get(format!("{url}/workspace?sessionId={sid}"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(view["roots"], json!([first]));
    let view = c
        .get(format!("{url}/workspace?projectId={id}"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(view["roots"], json!([second]));
    let paths = c
        .get(format!("{url}/workspace/files?sessionId={sid}"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(paths["files"].as_array().unwrap().len(), 1);
    assert_eq!(paths["files"][0]["relPath"], "task.md");
    let file = format!("{url}/workspace/file?sessionId={sid}");
    assert_eq!(
        c.get(format!("{file}&path=task.md"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "child-one-only"
    );
    assert_eq!(
        c.get(format!("{file}&path=.env"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let view = c
        .get(format!("{url}/sessions?projectId={id}"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(view["sessions"][0]["id"], sid);
    let view = c
        .get(format!("{url}/sessions?projectId="))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(view["sessions"], json!([]));
    assert!(
        c.delete(format!("{url}/projects/{id}"))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    let run = c
        .post(format!("{url}/run_sse"))
        .json(&json!({"sessionId":sid,"message":"continue"}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(last_frame(&run, "done")["status"], "completed");
    assert!(
        !log.lock().unwrap().last().unwrap()["input"]
            .to_string()
            .contains("child-two-only")
    );
    stop(host).await;
    provider.abort();
}
#[tokio::test]
async fn alternate_main_stays_bound_across_restart_and_fork() {
    let log = Requests::default();
    let api=Router::new().route("/v1/chat/completions",post(|State(log):State<Requests>,headers:HeaderMap,Json(body):Json<Value>|async move{
        assert_eq!(headers[AUTHORIZATION],"Bearer opt-in-only");
        assert_eq!(body["model"],"other");
        assert_eq!(body["thinking"]["type"],if log.lock().unwrap().len()==2 {"low"}else{"high"});
        log.lock().unwrap().push(body);
        let frame=json!({"choices":[{"delta":{"content":"local chat"},"finish_reason":"stop"}]});
        format!("data: {frame}\n\ndata: [DONE]\n\n")
    })).with_state(log.clone());
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = format!("http://{}/v1", socket.local_addr().unwrap());
    let provider = tokio::spawn(async move { axum::serve(socket, api).await.unwrap() });
    let cfg=json!({"provider":"test-chat","profile":"chat","model":"starter","baseUrl":addr,"thinkingLevel":"low"}).to_string();
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("project")).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(
        AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {TOKEN}")).unwrap(),
    );
    let c = Client::builder()
        .no_proxy()
        .default_headers(headers)
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let extra = [
        "--model-route",
        cfg.as_str(),
        "--model-option",
        r#"{"provider":"test-chat","id":"other","thinkingLevel":"high"}"#,
        "--model-option",
        r#"{"provider":"test-chat","id":"other","thinkingLevel":"low"}"#,
    ];
    let (host, url, _) = start(dir.path(), &addr, &extra).await;
    let models = c
        .get(format!("{url}/models"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(models["models"][1]["name"], "test-chat");
    let catalog = c
        .get(format!("{url}/model-catalog?provider=test-chat"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(catalog["defaultModel"], "starter");
    assert_eq!(
        catalog["models"][1]["thinkingLevels"],
        json!(["high", "low"])
    );
    assert_eq!(catalog["models"][1]["id"], "other");
    assert_eq!(
        c.post(format!("{url}/settings/models"))
            .json(&json!({"provider":"test-chat","apiKey":"","preferCache":true}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap(),
        catalog
    );
    assert!(
        !c.post(format!("{url}/settings/models"))
            .json(&json!({"provider":"test-chat","baseUrl":"http://127.0.0.1:8079"}))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    let stream=c.post(format!("{url}/run_sse")).json(&json!({"model":"test-chat","chatModel":{"id":"other","thinkingLevel":"high"},"message":"a"})).send().await.unwrap().text().await.unwrap();
    assert_eq!(
        last_frame(&stream, "done")["status"],
        "completed",
        "{stream}"
    );
    let sid = last_frame(&stream, "session")["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    stop(host).await;
    let (host, url, _) = start(dir.path(), &addr, &extra).await;
    let session = format!("{url}/sessions/{sid}");
    let info = c
        .get(&session)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(info["chatModel"]["id"], "other");
    assert_eq!(info["chatModel"]["thinkingLevel"], "high");
    let refused=c.post(format!("{url}/submissions")).json(&json!({"sessionId":sid,"chatModel":{"id":"other","thinkingLevel":"max"},"message":"must not run","issuedAt":now_ms(),"operationId":"unapproved-level","historyEpoch":0})).send().await.unwrap();
    assert_eq!(refused.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(info["session"]["model"], "test-chat");
    let mismatch=c.post(format!("{url}/submissions")).json(&json!({"sessionId":sid,"model":models["defaultModel"],"message":"must not run","issuedAt":now_ms(),"operationId":"no-redirect","historyEpoch":0})).send().await.unwrap();
    assert_eq!(mismatch.status(), StatusCode::CONFLICT);
    let fork = c
        .post(format!("{session}/side-chats"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(fork["sideChat"]["model"], "test-chat");
    let stream = c
        .post(format!("{url}/run_sse"))
        .json(&json!({"sessionId":fork["sideChat"]["id"],"message":"b"}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(
        last_frame(&stream, "done")["status"],
        "completed",
        "{stream}"
    );
    assert_eq!(log.lock().unwrap().len(), 2);
    let changed=c.post(format!("{url}/run_sse")).json(&json!({"sessionId":sid,"chatModel":{"id":"other","thinkingLevel":"low"},"message":"c"}))
        .send().await.unwrap().text().await.unwrap();
    assert_eq!(
        last_frame(&changed, "done")["status"],
        "completed",
        "{changed}"
    );
    let info = c
        .get(&session)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(info["chatModel"]["thinkingLevel"], "low");
    assert_eq!(log.lock().unwrap().len(), 3);
    stop(host).await;
    // Simulate a saved selection that has since been retired, without changing
    // the daemon's launch binding or relaxing its allowed model list.
    {
        use tuka_agent::main_agent::{APP, PRIMARY};
        use tuka_runtime::{Error, Journal, Session, Stop};
        use tuka_store::{Key, Store, queue::Queue};
        let store =
            Arc::new(Store::open(dir.path().join("state"), Some(&Key::new([1; 32]))).unwrap());
        let queue = Queue::new(store.clone(), APP, "local", PRIMARY).unwrap();
        queue
            .submit(
                &sid,
                tuka_store::queue::Command::fresh("submit"),
                json!({
                    "message":"c","chatModel":{"id":"retired","thinkingLevel":"old"}
                }),
            )
            .unwrap();
        let flight = queue.claim(&sid).unwrap().unwrap();
        let scope = queue.scope(&sid);
        let rows = store.read(&scope).unwrap();
        let mut entry = rows.iter().rev().find(|e| e.is_input()).unwrap().clone();
        entry.revision = rows.len() as u64 + 1;
        entry.run = flight.run.clone();
        entry.id = "retired-input".into();
        entry.time_ms = now_ms();
        store.append(&scope, &entry).unwrap();
        let session = Session::open(scope, store).unwrap();
        queue
            .finish(&session, &flight.run, &Stop::Failed(Error::Unsupported))
            .unwrap();
    }
    let (host, url, _) = start(dir.path(), &addr, &extra).await;
    let session = format!("{url}/sessions/{sid}");
    let old = get_json(&c, session.clone()).await;
    assert_eq!(old["chatModel"]["id"], "retired");
    assert!(old["events"].as_array().unwrap().len() > 2);
    let continued = c
        .post(format!("{url}/run_sse"))
        .json(&json!({"sessionId":sid,
        "chatModel":{"id":"other","thinkingLevel":"high"},"message":"continue"}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(last_frame(&continued, "done")["status"], "completed");
    assert_eq!(get_json(&c, session).await["chatModel"]["id"], "other");
    assert_eq!(log.lock().unwrap().len(), 4);
    stop(host).await;
    provider.abort();
}
#[cfg(unix)]
#[tokio::test]
async fn inline_shell_is_observable_only_during_the_call() {
    const CMD: &str = "printf 'progress\\n'; read value < release";
    let app=Router::new().route("/v1/responses",post(|Json(body):Json<Value>|async move{
        let output=if let Some(out)=body["input"].as_array().unwrap().iter().find(|v|v["type"]=="function_call_output" && v["call_id"]=="sync"){
            assert_eq!(serde_json::from_str::<Value>(out["output"].as_str().unwrap()).unwrap()["stdout"],"progress\n");
            assert_eq!(body["input"].as_array().unwrap().iter().filter(|v|v["type"]=="function_call_output" && v["call_id"]=="question" && v["output"].as_str().unwrap().contains("继续")).count(),1);
            json!([{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]}])
        }else{
            json!([
                {"type":"function_call","name":"Read","call_id":"fast","arguments":json!({"path":"task.txt"}).to_string()},
                {"type":"function_call","name":"shell","call_id":"sync","arguments":json!({"command":CMD,"timeout_seconds":8}).to_string()},
                {"type":"function_call","name":"ask_user","call_id":"question","arguments":migration()["nullable"]["ask_user"].to_string()}
            ])
        };
        Json(json!({"status":"completed","output":output}))
    }));
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", socket.local_addr().unwrap());
    let provider = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("task.txt"), "private fixture content").unwrap();
    assert!(
        Command::new("mkfifo")
            .arg(root.join("release"))
            .status()
            .await
            .unwrap()
            .success()
    );
    let (child, url, _) = start(temp.path(), &base, &["--allow-command", CMD]).await;
    let c = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let mut events = c
        .get(format!("{url}/events"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    let run = c
        .post(format!("{url}/run_sse"))
        .bearer_auth(TOKEN)
        .json(&json!({"message":"test"}))
        .send()
        .await
        .unwrap();
    let mut data = String::new();
    let notice = loop {
        let bytes = events.chunk().await.unwrap().unwrap();
        data.push_str(&String::from_utf8_lossy(&bytes));
        if data.contains("event: shell_task_output_available")
            && data.contains("event: tool_completed")
            && data.contains("event: user_question_requested")
            && data.ends_with("\n\n")
        {
            let info = last_frame(&data, "shell_task_output_available");
            if info["payload"]["stdoutBytes"] == 9 {
                break info["payload"].clone();
            }
        }
    };
    assert!(!notice.to_string().contains("progress"));
    let sid = notice["sessionId"].as_str().unwrap();
    let request = last_frame(&data, "user_question_requested")["payload"]["requestId"]
        .as_str()
        .unwrap()
        .to_owned();
    let early = last_frame(&data, "tool_completed")["payload"].clone();
    assert_eq!(early["sessionId"], sid);
    assert_eq!(early["callId"], "fast");
    assert_eq!(early["invocationId"], notice["invocationId"]);
    assert!(early.get("result").is_none());
    for suffix in ["", "/run_events?cursor=0"] {
        let snapshot = get_json(&c, format!("{url}/sessions/{sid}{suffix}")).await;
        assert_eq!(snapshot["pendingQuestion"]["requestId"], request);
        assert_eq!(snapshot["earlyToolResults"][0]["callId"], "fast");
        assert!(!snapshot.to_string().contains("private fixture content"));
    }
    let path = format!(
        "{url}/sessions/{sid}/shell-output?invocationId={}&callId=sync&stream=stdout",
        notice["invocationId"].as_str().unwrap()
    );
    let page = c
        .get(&path)
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(page["promoted"], false);
    assert_eq!(page["text"], "progress\n");
    assert_eq!(page["totalBytes"], 9);
    let fixture = migration();
    let answer = &fixture["answer"];
    let post = |url: &str| {
        c.post(format!("{url}/sessions/{sid}/questions/{request}/answer"))
            .bearer_auth(TOKEN)
    };
    for (i, key) in ["first", "retry", "different"].iter().enumerate() {
        let reply = post(&url)
            .json(&answer[*key])
            .timeout(Duration::from_secs(2))
            .send()
            .await
            .unwrap();
        assert_eq!(
            reply.status().as_u16(),
            answer["statuses"][i].as_u64().unwrap() as u16
        );
    }
    let accepted = get_json(&c, format!("{url}/sessions/{sid}")).await;
    assert_eq!(accepted["running"], true);
    assert_eq!(accepted["questionContinuation"]["status"], "accepted");
    assert!(accepted["pendingQuestion"].is_null());
    assert!(!accepted["events"].to_string().contains("custom_text"));
    tokio::fs::write(root.join("release"), "continue\n")
        .await
        .unwrap();
    let stream = run.text().await.unwrap();
    assert!(stream.contains("private fixture content"));
    let done = last_frame(&stream, "done");
    assert_eq!(done["status"], "completed");
    assert_eq!(done["earlyToolResults"], json!([]));
    // The other client sees a single resolution, even though acceptance
    // happened while the shell was live and the answer was then committed.
    let notices = notices_until(events, |n| n["type"] == "run_finished").await;
    let questions: Vec<_> = notices
        .iter()
        .filter(|n| {
            matches!(
                n["type"].as_str(),
                Some("user_question_requested" | "user_question_resolved")
            )
        })
        .collect();
    assert_eq!(data.matches("event: user_question_requested\n").count(), 1);
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0]["type"], "user_question_resolved");
    assert_eq!(questions[0]["payload"]["status"], "answered");
    assert_eq!(questions[0]["payload"]["requestId"], request);
    assert_eq!(questions[0]["payload"]["sessionId"], sid);
    assert_eq!(
        c.get(path)
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    stop(child).await;
    let (child, url, _) = start(temp.path(), &base, &["--allow-command", CMD]).await;
    for (key, status) in [
        ("retry", StatusCode::OK),
        ("different", StatusCode::CONFLICT),
    ] {
        assert_eq!(
            post(&url).json(&answer[key]).send().await.unwrap().status(),
            status
        );
    }
    stop(child).await;
    provider.abort();
}
#[tokio::test]
#[cfg(unix)]
async fn explicit_client_gets_only_an_isolated_external_endpoint() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let stub = temp.path().join("client");
    std::fs::write(&stub, r#"#!/bin/sh
set -eu
test -z "${TUKA_MODEL_TOKEN-}" && test -z "${TUKA_RUNTIME_KEY-}" && test -z "${TUKA_DAEMON_BIN-}" || exit 2
test "$TUKA_DAEMON_TOKEN" != old && test "${#TUKA_DAEMON_TOKEN}" -ge 32 || exit 3
test -f "$TUKA_DATA_DIR/.tuka-rust-client"
printf 'header = "Authorization: Bearer %s"\n' "$TUKA_DAEMON_TOKEN" | curl --noproxy '*' --fail --silent --max-time 4 -K - "$TUKA_DAEMON_URL/api/chat/models" > "$TUKA_DATA_DIR/models"
"#).unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o700)).unwrap();
    let state = temp.path().join("session");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tukad"));
    cmd.env_clear()
        .env("HOME", temp.path())
        .env("PATH", "/usr/bin:/bin")
        .env("TUKA_DAEMON_TOKEN", "old")
        .env("TUKA_MODEL_TOKEN", "not-for-client")
        .env("TUKA_DAEMON_BIN", "ignored")
        .env("TUKA_RUNTIME_KEY", "19".repeat(32))
        .arg("--desktop-client")
        .arg(&stub)
        .arg("--workspace")
        .arg(&root)
        .arg("--state-dir")
        .arg(&state)
        .args([
            "--profile",
            "responses",
            "--base-url",
            "http://127.0.0.1:1/v1",
            "--model",
            "local",
        ])
        .kill_on_drop(true);
    let result = tokio::time::timeout(Duration::from_secs(8), cmd.output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let meta: Value = serde_json::from_slice(&result.stdout).unwrap();
    let client = temp.path().join("session-client");
    assert_eq!(
        std::fs::read_to_string(client.join(".tuka-rust-client")).unwrap(),
        meta["instanceId"]
    );
    let models: Value =
        serde_json::from_slice(&std::fs::read(client.join("models")).unwrap()).unwrap();
    assert_eq!(models["models"][0]["chatModel"]["id"], "local");
    assert!(!root.join("models").exists() && !state.join("models").exists());
}
#[cfg(unix)]
#[tokio::test]
async fn detached_delivery_is_acknowledged_by_the_model_commit() {
    const CMD: &str = "read value < release && printf delivered";
    let log = Requests::default();
    let app=Router::new().route("/v1/responses",post(|State(log):State<Requests>,Json(body):Json<Value>|async move{
        let mut requests=log.lock().unwrap();
        let index=requests.len();
        requests.push(body);
        if index==2{return (StatusCode::BAD_REQUEST,Json(json!({"error":{"code":"rejected"}})))}
        let item=if index==0{
            json!({"type":"function_call","name":"shell","call_id":"detached","arguments":json!({"command":CMD,"background":true,"timeout_seconds":8}).to_string()})
        }else{
            json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]})
        };
        (StatusCode::OK,Json(json!({"status":"completed","output":[item]})))
    })).with_state(log.clone());
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", socket.local_addr().unwrap());
    let provider = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    std::fs::create_dir(&root).unwrap();
    assert!(
        Command::new("mkfifo")
            .arg(root.join("release"))
            .status()
            .await
            .unwrap()
            .success()
    );
    let args = ["--allow-command", CMD];
    let (child, url, _) = start(temp.path(), &base, &args).await;
    let mut headers = HeaderMap::new();
    headers.insert(
        AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {TOKEN}")).unwrap(),
    );
    let c = Client::builder()
        .default_headers(headers)
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let mut events = c.get(format!("{url}/events")).send().await.unwrap();
    let run = c
        .post(format!("{url}/run_sse"))
        .json(&json!({"message":"first","asyncTasksV1":true}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(last_frame(&run, "done")["status"], "completed", "{run}");
    let sid = last_frame(&run, "session")["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    tokio::fs::write(root.join("release"), "finish\n")
        .await
        .unwrap();
    let mut data = String::new();
    loop {
        data.push_str(&String::from_utf8_lossy(
            &events.chunk().await.unwrap().unwrap(),
        ));
        if data.contains("event: async_task_updated")
            && data.ends_with("\n\n")
            && last_frame(&data, "async_task_updated")["payload"]["task"]["status"] == "succeeded"
        {
            break;
        }
    }
    drop(events);
    stop(child).await;
    assert_eq!(log.lock().unwrap().len(), 2);
    let (child, url, hello) = start(temp.path(), &base, &args).await;
    let path = format!("{url}/sessions/{sid}");
    let failed = c
        .post(format!("{url}/run_sse"))
        .json(&json!({"message":"second","asyncTasksV1":true,"sessionId":sid}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(last_frame(&failed, "error")["code"], "invalid_argument");
    assert_eq!(
        last_frame(&failed, "error")["message"],
        "模型服务未接受当前请求，请调整内容后重试。"
    );
    let ready = c
        .get(format!("{path}/recovery"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(ready["state"], "resumable", "{ready}");
    let replay = c
        .get(format!(
            "{path}/run-stream?runId={}&bootId={}",
            ready["cursor"]["run"].as_str().unwrap(),
            hello["bootId"].as_str().unwrap()
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let error = last_frame(&replay, "error");
    assert_eq!(error["message"], last_frame(&failed, "error")["message"]);
    assert_eq!(error["error"]["message"], error["message"]);
    let op = json!({"operationId":"resume-notice","historyEpoch":0,"issuedAt":now_ms(),"expectedRevision":ready["revision"],"cursor":ready["cursor"]});
    assert_eq!(
        c.post(format!("{path}/resume"))
            .json(&op)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
    let resumed = c
        .get(format!(
            "{path}/run-stream?runId={}&bootId={}",
            ready["cursor"]["run"].as_str().unwrap(),
            hello["bootId"].as_str().unwrap()
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(last_frame(&resumed, "done")["status"], "completed");
    let next = c
        .post(format!("{url}/run_sse"))
        .json(&json!({"message":"third","asyncTasksV1":true,"sessionId":sid}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(last_frame(&next, "done")["status"], "completed");
    stop(child).await;
    provider.abort();
    let data = log.lock().unwrap();
    assert_eq!(data.len(), 5);
    assert_eq!(data[2]["input"], data[3]["input"]);
    let history = data[4]["input"].as_array().unwrap();
    let offered = data[3]["input"].as_array().unwrap();
    assert_eq!(&history[..offered.len()], offered);
    assert!(offered.last().unwrap().to_string().contains("delivered"));
    assert_eq!(
        data[4]["input"]
            .to_string()
            .matches("Background tool data")
            .count(),
        1
    );
}

#[tokio::test]
async fn citations_and_failed_turn_manual_compaction() {
    let log = Requests::default();
    let app=Router::new().route("/v1/responses",post(|State(log):State<Requests>,Json(body):Json<Value>| async move {
        let mut log = log.lock().unwrap();
        let citation = &migration()["citation"];
        let output = match log.len() {
            0 => json!({"type":"output_text","text":citation["text"],"annotations":citation["annotations"]}),
            1 => {
                log.push(body);
                return Json(json!({"status":"completed","output":[{"type":"unknown"}]}))
            },
            2 => json!({"type":"output_text","text":(0..1500).map(|i|format!("item-{i} ")).collect::<String>()}),
            _ => json!({"type":"output_text","text":"short summary"}),
        };
        log.push(body);
        Json(json!({"status":"completed","output":[{"type":"message","role":"assistant","content":[output]}]}))
    })).with_state(log.clone());
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", socket.local_addr().unwrap());
    let provider = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("project")).unwrap();
    let (child, url, ready) = start(temp.path(), &base, &[]).await;
    let c = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let first = c
        .post(format!("{url}/run_sse"))
        .bearer_auth(TOKEN)
        .json(&json!({"message":"initial context ".repeat(300)}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let info = last_frame(&first, "session");
    let sid = info["sessionId"].as_str().unwrap();
    let path = format!("{url}/sessions/{sid}");
    let expected = &migration()["citation"]["markdown"];
    assert_eq!(&last_frame(&first, "event")["parts"][0]["text"], expected);
    assert_eq!(
        &get_json(&c, path.clone()).await["events"][1]["parts"][0]["text"],
        expected
    );
    let fail = c
        .post(format!("{url}/run_sse"))
        .bearer_auth(TOKEN)
        .json(&json!({"message":"failed input","sessionId":sid}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(fail.contains("event: error"));
    let before = get_json(&c, path.clone()).await;
    assert_eq!(before["canCompact"], true);
    for shrinking in [false, true] {
        let started = c
            .post(format!("{path}/compact"))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap();
        let status = started.status();
        let run = started.json::<Value>().await.unwrap();
        assert_eq!(status, StatusCode::ACCEPTED, "shrinking={shrinking}: {run}");
        let stream = c
            .get(format!(
                "{path}/run-stream?runId={}&bootId={}",
                run["runId"].as_str().unwrap(),
                ready["bootId"].as_str().unwrap()
            ))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let after = get_json(&c, path.clone()).await;
        if shrinking {
            assert_eq!(last_frame(&stream, "done")["status"], "completed");
            assert_eq!(after["canCompact"], false);
            let live = last_frame(&stream, "event");
            let stored = after["events"].as_array().unwrap().last().unwrap();
            assert_eq!(stored["responseId"], live["responseId"]);
            assert!(stored["responseId"].is_string());
            assert_eq!(stored["parts"], live["parts"]);
            let stats = &stored["parts"][0]["result"];
            assert!(
                stats["budgetBefore"].as_u64().unwrap() > stats["budgetAfter"].as_u64().unwrap()
            );
        } else {
            assert_eq!(
                last_frame(&stream, "error")["code"],
                "no_compaction_savings"
            );
            assert_eq!(after["events"], before["events"]);
        }
    }
    for req in &log.lock().unwrap()[1..] {
        let input = req["input"].to_string();
        assert!(input.contains("initial context") && input.contains("failed input"));
        assert!(input.contains("https://example.org/a") && !input.contains("来源 1"));
    }
    stop(child).await;
    provider.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn cancelling_live_and_parked_questions_closes_the_run_and_allows_follow_up() {
    const CMD: &str = "printf 'ready\\n'; sleep 20";
    let requests = Requests::default();
    let app = Router::new().route("/v1/responses", post(|State(log):State<Requests>, Json(body):Json<Value>| async move {
        let mut log = log.lock().unwrap();
        log.push(body);
        let ask = json!({"type":"function_call","name":"ask_user","call_id":"ask","arguments":migration()["nullable"]["ask_user"].to_string()});
        let shell = json!({"type":"function_call","name":"shell","call_id":"slow","arguments":json!({"command":CMD,"timeout_seconds":30}).to_string()});
        let output = match log.len() {
            1 => json!([shell, ask]),
            2 => json!([ask]),
            3 => json!([shell]),
            4 => json!([ask, {"type":"function_call","name":"current_time","call_id":"time","arguments":"{}"}]),
            _ => json!([{"type":"message","role":"assistant","content":[{"type":"output_text","text":"follow up"}]}]),
        };
        Json(json!({"status":"completed","output":output}))
    })).with_state(requests.clone());
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", socket.local_addr().unwrap());
    let provider = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("project")).unwrap();
    let (child, url, hello) = start(temp.path(), &base, &["--allow-command", CMD]).await;
    let c = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap();
    let send = |sid: &str, op: &str| {
        c.post(format!("{url}/submissions")).bearer_auth(TOKEN)
        .json(&json!({"sessionId":sid,"operationId":op,"issuedAt":now_ms(),"historyEpoch":0,"message":op}))
    };
    let mut sid = String::new();
    for (i, name) in ["live", "parked", "shell", "parallel"].iter().enumerate() {
        let watch = c
            .get(format!("{url}/events"))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap();
        let receipt = send(&sid, name)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        sid = receipt["sessionId"].as_str().unwrap().into();
        let path = format!("{url}/sessions/{sid}");
        let has_shell = matches!(i, 0 | 2);
        let notices = notices_until(watch, |n| {
            if !has_shell {
                n["type"] == "run_finished"
            } else {
                n["type"] == "shell_task_output_available" && n["payload"]["stdoutBytes"] == 6
            }
        })
        .await;
        let run = notices.iter().find(|n| n["type"] == "run_started").unwrap()["payload"]["runId"]
            .as_str()
            .unwrap();
        let state = get_json(&c, format!("{path}/run-state")).await;
        if has_shell {
            assert_eq!(state["active"]["itemId"], receipt["itemId"]);
            assert!(state["active"]["committedEventId"].is_string());
        }
        let mut stop_command = json!({"operationId":format!("stop-{i}"),"action":"stop","issuedAt":now_ms(),
            "targetRunId":run,"historyEpoch":state["historyEpoch"],"expectedRevision":state["revision"]});
        let action = |cmd: &Value| {
            c.post(format!("{path}/queue-actions"))
                .bearer_auth(TOKEN)
                .json(cmd)
        };
        if i != 2 {
            let questions = notices
                .iter()
                .filter(|n| n["type"] == "user_question_requested")
                .collect::<Vec<_>>();
            assert_eq!(questions.len(), 1);
            let payload = &questions[0]["payload"];
            let request = payload["requestId"].clone();
            assert_eq!(payload["question"]["sessionId"], sid);
            assert_eq!(payload["question"]["requestId"], request);
            assert!(payload["question"]["questions"][0]["question"].is_string());
            assert!(payload["sessionTitle"].is_string());
            assert_eq!(state["questionId"], request);
            assert_ne!(state["active"]["canSteer"], true);
            stop_command["action"] = json!("cancel_question");
            stop_command["targetQuestionId"] = json!("obsolete");
            assert_eq!(
                action(&stop_command).send().await.unwrap().status(),
                StatusCode::CONFLICT
            );
            stop_command["targetQuestionId"] = request;
        }
        for _ in 0..2 {
            action(&stop_command)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
        }
        let stream = c
            .get(format!(
                "{path}/run-stream?bootId={}&runId={run}",
                hello["bootId"].as_str().unwrap()
            ))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(
            last_frame(&stream, "done")["status"],
            "cancelled",
            "{stream}"
        );
        let history = get_json(&c, path.clone()).await;
        assert_eq!(history["running"], false);
        assert!(history["pendingQuestion"].is_null());
        assert!(history["lastRunError"].is_null());
        let results = history["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["invocationId"] == run)
            .flat_map(|e| e["parts"].as_array().unwrap())
            .filter(|p| p["type"] == "tool_result")
            .collect::<Vec<_>>();
        if has_shell {
            let result = &results.iter().find(|p| p["name"] == "shell").unwrap()["result"];
            assert_eq!(result["interrupted_by"], "stop");
            assert_eq!(result["stdout"], "ready\n");
        }
        if i != 2 {
            assert!(
                results
                    .iter()
                    .any(|p| p["name"] == "ask_user" && p["result"]["status"] == "cancelled")
            );
        }
        let lane = get_json(&c, format!("{path}/run-state")).await;
        assert_eq!(lane["gate"], "ready");
        assert!(lane["questionId"].is_null());
        let op = get_json(&c, format!("{url}/operations/{name}")).await;
        assert_eq!(op["state"], "cancelled");
        let stopped = get_json(&c, format!("{url}/operations/stop-{i}")).await;
        assert_eq!(stopped["state"], "cancelled");
        assert_eq!(stopped["runId"], run);
    }
    let reply = c
        .post(format!("{url}/run_sse"))
        .bearer_auth(TOKEN)
        .json(&json!({"sessionId":sid,"message":"next"}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(last_frame(&reply, "done")["status"], "completed");
    assert_eq!(requests.lock().unwrap().len(), 5);
    stop(child).await;
    provider.abort();
}
