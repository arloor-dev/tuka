//! The local endpoint replaces only the language model. Everything between
//! requests runs in the actual tuka-code process, including filesystem I/O.
#![cfg(unix)]
use axum::{Json, Router, extract::State, http::HeaderMap, routing::post};
use serde_json::{Value, json};
use std::{
    fs,
    sync::{Arc, Mutex},
};
use tokio::{net::TcpListener, process::Command};
use tuka_agent::CodingReport;
type Requests = Arc<Mutex<Vec<Value>>>;
const VERIFY: &str = "cmp fixture.txt check.txt && printf verified";

async fn model(
    State(requests): State<Requests>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> String {
    let mut log = requests.lock().unwrap();
    let n = log.len();
    assert_eq!(
        headers["session_id"],
        body["prompt_cache_key"].as_str().unwrap()
    );
    assert_eq!(body["input"][0]["role"], "developer");
    assert!(body.get("instructions").is_none());
    if let Some(first) = log.first() {
        assert_eq!(first["tools"], body["tools"]);
        assert_eq!(first["input"][0], body["input"][0]);
        let input = body["input"].as_array().unwrap();
        let previous = log.last().unwrap()["input"].as_array().unwrap();
        assert_eq!(previous.as_slice(), &input[..previous.len()]);
        let last = input.last().unwrap();
        let receipt = last["output"].as_str().unwrap();
        assert!(!receipt.contains("\"error\""), "{receipt}");
        match n {
            1 => assert!(receipt.contains("fixture.txt")),
            2 => assert!(receipt.contains("broken")),
            3 => assert!(receipt.contains("replacements")),
            4 => {
                assert_eq!(last["type"], "custom_tool_call_output");
                assert!(receipt.contains("A check.txt"));
            }
            5 => assert!(receipt.contains("verified")),
            _ => panic!("unexpected step"),
        }
    }
    let call = |name: &str, args: Value| json!({"type":"function_call","call_id":format!("c{n}"),"name":name,"arguments":args.to_string()});
    let item = match n {
        0 => call("Grep", json!({"pattern":"broken"})),
        1 => call("Read", json!({"path":"fixture.txt"})),
        2 => call(
            "Edit",
            json!({"path":"fixture.txt","old_string":"broken","new_string":"fixed"}),
        ),
        3 => {
            json!({"type":"custom_tool_call","name":"apply_patch","call_id":"c3","input":"*** Begin Patch\n*** Add File: check.txt\n+fixed\n*** End Patch"})
        }
        4 => call("shell", json!({"command":VERIFY,"timeout_seconds":5})),
        _ => {
            json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"verified"}]})
        }
    };
    log.push(body);
    let done = json!({"type":"response.completed","response":{"status":"completed","output":[item],"usage":{"input_tokens":5,"output_tokens":1}}});
    format!("event: response.completed\r\ndata: {done}\r\n\r\n")
}

#[tokio::test]
async fn native_coding_loop() {
    let log = Requests::default();
    let app = Router::new()
        .route("/v1/responses", post(model))
        .with_state(log.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("fixture.txt"), "broken\n").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_tuka-code"))
        .env_clear()
        .env("HOME", root.parent().unwrap())
        .env("PATH", "/usr/bin:/bin")
        .arg("--workspace")
        .arg(root)
        .args([
            "--profile",
            "oauth",
            "--base-url",
            &base,
            "--model",
            "fixture",
            "--allow-write",
            "--task",
            "fixture_input",
            "--allow-command",
            VERIFY,
            "--verify",
            VERIFY,
        ])
        .output()
        .await
        .unwrap();
    server.abort();
    assert!(
        result.status.success(),
        "{} {}",
        String::from_utf8_lossy(&result.stderr),
        String::from_utf8_lossy(&result.stdout)
    );
    let report: CodingReport = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report.summary, "verified");
    assert_eq!(report.steps, 5);
    assert_eq!(report.changed_files.len(), 2);
    assert_eq!(report.file_checks.len(), 2);
    assert!(report.file_checks.iter().all(|c| c.matches == Some(true)));
    assert!(report.for_parent().get("file_checks").is_none());
    assert_eq!(report.verification[0].exit_code, Some(0));
    assert_eq!(report.usage["totalTokens"], 36);
    assert!(!report.partial);
    assert!(report.for_parent().get("verification").is_none());
    assert_eq!(
        fs::read_to_string(root.join("fixture.txt")).unwrap(),
        "fixed\n"
    );
    assert_eq!(log.lock().unwrap().len(), 6);
}
/// The second process receives no write capability. A failed model request
/// follows a committed append, so retrying a tool would corrupt the fixture.
#[tokio::test]
async fn resume_after_append_in_a_new_process() {
    use axum::http::StatusCode;
    let log = Requests::default();
    let app=Router::new().route("/v1/responses",post(|State(log):State<Requests>,Json(body):Json<Value>|async move{
        let mut reqs=log.lock().unwrap();
        reqs.push(body);
        let item=match reqs.len(){
            1=>json!({"type":"function_call","call_id":"once","name":"Write","arguments":json!({"path":"out","content":"one","mode":"append"}).to_string()}),
            2=>return (StatusCode::BAD_REQUEST,json!({"error":{"code":"context_length_exceeded"}}).to_string()),
            3=>json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"append already committed"}]}),
            4=>return (StatusCode::BAD_REQUEST,String::new()),
            _=>json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"restored"}]}),
        };
        let event=json!({"type":"response.completed","response":{"status":"completed","output":[item]}});
        (StatusCode::OK,format!("data: {event}\n\n"))
    })).with_state(log.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("AGENTS.md"), "frozen").unwrap();
    let command = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tuka-code"));
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .arg("--workspace")
            .arg(&root)
            .arg("--state-dir")
            .arg(dir.path().join("state"))
            .args([
                "--profile",
                "responses",
                "--base-url",
                &base,
                "--model",
                "fixture",
                "--session",
                "session",
            ]);
        cmd
    };
    let first = command()
        .args(["--allow-write", "--task", "append"])
        .output()
        .await
        .unwrap();
    assert_eq!(
        first.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    fs::write(root.join("AGENTS.md"), "changed").unwrap();
    let other = command()
        .args(["--connection", "another", "--resume"])
        .output()
        .await
        .unwrap();
    assert!(!other.status.success());
    let next = command().arg("--resume").output().await.unwrap();
    server.abort();
    assert!(
        next.status.success(),
        "{} {}",
        String::from_utf8_lossy(&next.stderr),
        String::from_utf8_lossy(&next.stdout)
    );
    let report: CodingReport = serde_json::from_slice(&next.stdout).unwrap();
    assert_eq!((report.steps, report.summary.as_str()), (1, "restored"));
    assert_eq!(report.file_checks[0].matches, Some(true));
    assert_eq!(fs::read_to_string(root.join("out")).unwrap(), "one");
    let output = dir.path().join("copy.db");
    let mut offline = Command::new(env!("CARGO_BIN_EXE_tuka-session"));
    offline
        .env_clear()
        .args([
            "--session",
            "session",
            "--kind",
            "coding",
            "export",
            "--backend",
            "openai",
            "--state-dir",
        ])
        .arg(dir.path().join("state"))
        .arg("--output")
        .arg(&output);
    let exported = offline.output().await.unwrap();
    assert!(
        exported.status.success(),
        "{}",
        String::from_utf8_lossy(&exported.stderr)
    );
    let check = Command::new(env!("CARGO_BIN_EXE_tuka-session"))
        .env_clear()
        .args([
            "--session",
            "session",
            "--kind",
            "coding",
            "inspect",
            "--backend",
            "openai",
            "--connection",
            "local",
            "--model",
            "fixture",
            "--archive",
        ])
        .arg(&output)
        .output()
        .await
        .unwrap();
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );
    let record: Value = serde_json::from_slice(&check.stdout).unwrap();
    assert_eq!(record["native"]["status"], "consistent");
    assert_eq!(record["native"]["revision"], 5);
    assert!(record["projection"]["privateItems"].as_u64().unwrap() > 0);
    let bodies = log.lock().unwrap();
    assert_eq!(bodies.len(), 5);
    let before = bodies[1]["input"].as_array().unwrap();
    let fork = bodies[2]["input"].as_array().unwrap();
    assert_eq!(&fork[..before.len()], before);
    assert_eq!(fork.len(), before.len() + 1);
    assert_eq!(bodies[2]["tool_choice"], "none");
    let compacted = bodies[3]["input"].as_array().unwrap();
    assert_eq!(compacted.len(), 3);
    assert!(
        compacted[1]
            .to_string()
            .contains("append already committed")
    );
    assert_eq!(compacted[2], before[1]);
    for body in &bodies[1..] {
        assert_eq!(body["input"][0], bodies[0]["input"][0]);
        assert_eq!(body["tools"], bodies[0]["tools"]);
        assert_eq!(body["prompt_cache_key"], bodies[0]["prompt_cache_key"]);
    }
    assert_eq!(bodies[3], bodies[4]);
}
#[tokio::test]
async fn verification_before_write_is_stale() {
    let app=Router::new().route("/v1/responses",post(|Json(body):Json<Value>|async move {
        let input=body["input"].as_array().unwrap();
        let last=input.last().unwrap();
        let item=match last["call_id"].as_str(){
            None=>json!({"type":"function_call","call_id":"before","name":"shell","arguments":json!({"command":"test ! -f out"}).to_string()}),
            Some("before")=>json!({"type":"function_call","call_id":"write","name":"Write","arguments":json!({"path":"out","content":"changed"}).to_string()}),
            Some("write")=>{
                let receipt:Value=serde_json::from_str(last["output"].as_str().unwrap()).unwrap();
                assert!(receipt.get("files").is_none() && receipt.get("after").is_none());
                json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]})
            },
            _=>unreachable!(),
        };
        let done=json!({"type":"response.completed","response":{"status":"completed","output":[item]}});
        format!("data: {done}\n\n")
    }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_tuka-code"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .arg("--workspace")
        .arg(dir.path())
        .args([
            "--profile",
            "oauth",
            "--base-url",
            &base,
            "--model",
            "fixture",
            "--allow-write",
            "--task",
            "check",
            "--allow-command",
            "test ! -f out",
            "--verify",
            "test ! -f out",
        ])
        .output()
        .await
        .unwrap();
    server.abort();
    assert_eq!(
        result.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report: CodingReport = serde_json::from_slice(&result.stdout).unwrap();
    assert!(report.partial);
    assert_eq!(report.stop_reason, "verification_incomplete");
    assert_eq!(report.verification[0].exit_code, Some(0));
    assert!(report.verification[0].stale);
    assert_eq!(report.file_checks[0].matches, Some(true));
    assert!(!report.for_parent().to_string().contains("test !"));
}
#[tokio::test]
async fn fresh_review_tracks_only_the_drifted_file() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a"), "local\n").unwrap();
    fs::write(dir.path().join("b"), "stable\n").unwrap();
    let log = Requests::default();
    let app=Router::new().route("/v1/responses",post(|State((log,root)):State<(Requests,std::path::PathBuf)>, Json(body):Json<Value>| async move {
        let mut log=log.lock().unwrap();
        let step=log.len();
        let call=|name:&str,args:Value|json!({"type":"function_call","call_id":format!("call{step}"),"name":name,"arguments":args.to_string()});
        let answer=|s:&str|json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":s}]});
        let item=match step{
            0=>call("Write",json!({"path":"a","content":"new\n"})),
            1=>answer("private writer reply"),
            2=>{
                assert_ne!(body["prompt_cache_key"],log[0]["prompt_cache_key"]);
                assert_eq!(body["tools"],log[0]["tools"]);
                let input=body["input"].to_string();
                assert!(input.contains("review the change")&&input.contains("-local")&&input.contains("+new"));
                assert!(!input.contains("private writer"));
                call("Write",json!({"path":"a","content":"unauthorized"}))
            }
            3=>{
                assert!(body["input"].as_array().unwrap().last().unwrap()["output"].as_str().unwrap().contains("error"));
                call("shell",json!({"command":"printf bad > a"}))
            }
            4=>{
                assert!(body["input"].as_array().unwrap().last().unwrap()["output"].as_str().unwrap().contains("error"));
                fs::write(root.join("b"),"someone else").unwrap();
                answer("reviewed")
            }
            _=>unreachable!()
        };
        log.push(body);
        let done=json!({"type":"response.completed","response":{"status":"completed","output":[item]}});
        format!("data: {done}\n\n")
    })).with_state((log,dir.path().to_owned()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let result = Command::new(env!("CARGO_BIN_EXE_tuka-code"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .arg("--workspace")
        .arg(dir.path())
        .args([
            "--profile",
            "oauth",
            "--base-url",
            &base,
            "--model",
            "fixture",
            "--allow-write",
            "--task",
            "private writer request",
            "--allow-command",
            "printf bad > a",
            "--scope-path",
            "a",
            "--scope-path",
            "b",
            "--review-task",
            "review the change",
        ])
        .output()
        .await
        .unwrap();
    server.abort();
    assert_eq!(
        result.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["stop_reason"], "inspection_incomplete");
    let audit = &report["inspection"];
    assert_eq!(audit["reviewer"]["summary"], "reviewed");
    assert_eq!(audit["files"][0]["current"], true);
    assert_eq!(audit["files"][0]["unattributed"], false);
    assert_eq!(audit["files"][1]["current"], false);
    assert_eq!(fs::read_to_string(dir.path().join("a")).unwrap(), "new\n");
}
