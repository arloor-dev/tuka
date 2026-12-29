//! Private, atomic discovery for the browser and computer-use CLIs.
use super::*;
use std::{fs, io::Write, path::Path};
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Discovery {
    pub url: String,
    pub token: String,
    pub pid: u32,
}
pub(super) struct Endpoint {
    path: PathBuf,
    contents: Zeroizing<Vec<u8>>,
}
impl Endpoint {
    pub fn publish(dir: &Path, addr: SocketAddr, token: &str) -> Result<Self> {
        let path = dir.join("computer-endpoint.json");
        let mut file = tempfile::Builder::new()
            .prefix(".computer-endpoint-")
            .tempfile_in(dir)
            .map_err(|_| Error::Storage)?;
        let data = Discovery {
            url: format!("http://{addr}"),
            token: token.into(),
            pid: std::process::id(),
        };
        let contents = Zeroizing::new(serde_json::to_vec(&data).map_err(|_| Error::Storage)?);
        file.write_all(&contents)
            .and_then(|_| file.as_file().sync_all())
            .map_err(|_| Error::Storage)?;
        file.persist(&path).map_err(|_| Error::Storage)?;
        Ok(Self { path, contents })
    }
}
impl Drop for Endpoint {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path)
            .is_ok_and(|info| info.is_file() && info.len() == self.contents.len() as u64)
            && fs::read(&self.path).is_ok_and(|bytes| Zeroizing::new(bytes) == self.contents)
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}
use serde_json::Value;
use std::time::Duration;
#[derive(Clone)]
struct Client {
    data: PathBuf,
    url: Option<String>,
}
impl Client {
    fn discovery(&self) -> Result<Discovery> {
        let mut endpoint = if let Some(url) = self.url.as_ref().filter(|s| !s.is_empty()) {
            Discovery {
                url: url.clone(),
                token: std::env::var("TUKA_DAEMON_TOKEN").map_err(|_| Error::Auth)?,
                pid: 0,
            }
        } else {
            let path = self.data.join("computer-endpoint.json");
            let info = fs::symlink_metadata(&path).map_err(|_| Error::Config)?;
            if !info.is_file() {
                return Err(Error::Denied);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if info.permissions().mode() & 0o077 != 0 {
                    return Err(Error::Denied);
                }
            }
            serde_json::from_slice(&Zeroizing::new(fs::read(path).map_err(|_| Error::Config)?))
                .map_err(|_| Error::Config)?
        };
        let u = url::Url::parse(&endpoint.url).map_err(|_| Error::Input)?;
        let local = match u.host() {
            Some(url::Host::Domain("localhost")) => true,
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            _ => false,
        };
        if !local
            || u.scheme() != "http"
            || !u.username().is_empty()
            || u.password().is_some()
            || u.path() != "/"
            || u.query().is_some()
            || u.fragment().is_some()
        {
            return Err(Error::Denied);
        }
        if endpoint.token.len() < 32 {
            return Err(Error::Auth);
        }
        endpoint.url = u.origin().ascii_serialization();
        Ok(endpoint)
    }
    async fn request(&self, path: &str, payload: Option<&Value>) -> Result<Value> {
        let endpoint = self.discovery()?;
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| Error::Transport)?;
        let address = format!("{}{path}", endpoint.url);
        let req = match payload {
            Some(input) if input.is_null() => client.post(address),
            Some(input) => client.post(address).json(input),
            None => client.get(address).timeout(Duration::from_secs(720)),
        };
        let mut res = req
            .header("X-Tuka-User-ID", "local")
            .header("Content-Type", "application/json")
            .bearer_auth(&endpoint.token)
            .send()
            .await
            .map_err(|_| Error::Transport)?;
        let status = res.status();
        let mut raw = Zeroizing::new(vec![]);
        while let Some(chunk) = res.chunk().await.map_err(|_| Error::Transport)? {
            if raw.len() + chunk.len() > 2 << 20 {
                return Err(Error::OutputLimit);
            }
            raw.extend_from_slice(&chunk)
        }
        if status != 200 {
            if !path.starts_with("/api/chat/remote/token/") {
                let error = serde_json::from_slice::<Value>(&raw).unwrap_or(Value::Null);
                let detail = error["message"]
                    .as_str()
                    .or_else(|| error["error"]["message"].as_str())
                    .unwrap_or_default();
                eprintln!("daemon HTTP {} {}", status.as_u16(), detail);
            }
            return Err(match status.as_u16() {
                400 => Error::Input,
                401 => Error::Auth,
                403 => Error::Denied,
                409 => Error::Conflict,
                503 => Error::Unsupported,
                _ => Error::Transport,
            });
        }
        serde_json::from_slice(&raw).map_err(|_| Error::Transport)
    }
    async fn pair(&self, ttl: &str) -> Result<String> {
        let settings = self.request("/api/chat/settings", None).await?;
        let tunnel = &settings["settings"]["remoteAccess"]["tunnel"];
        if tunnel["enabled"] != true {
            eprintln!("请先在桌面端「设置 → 远程访问」启用公网中继 V2");
            return Err(Error::Config);
        }
        let status = self.request("/api/chat/remote/status", None).await?;
        if status["remote"]["tunnel"]["state"] != "connected"
            || status["remote"]["tunnel"]["instanceId"] != tunnel["instanceId"]
        {
            eprintln!("公网中继尚未连接，请连接后重试");
            return Err(Error::Conflict);
        }
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("ttl", ttl)
            .finish();
        let result = self
            .request(
                &format!("/api/chat/remote/token/reveal?{query}"),
                Some(&Value::Null),
            )
            .await?;
        let link = result["relayConnectUrl"].as_str().ok_or(Error::Conflict)?;
        let u = url::Url::parse(link).map_err(|_| Error::Conflict)?;
        if u.scheme() != "tuka"
            || u.host_str() != Some("connect")
            || u.port().is_some()
            || !u.path().is_empty()
            || !u.username().is_empty()
            || u.password().is_some()
            || u.fragment().is_some()
            || u.query_pairs().any(|(k, _)| k == "token")
        {
            return Err(Error::Conflict);
        }
        let field = |key: &str| -> Result<String> {
            let mut found = u.query_pairs().filter(|(k, _)| k == key);
            let (_, value) = found.next().ok_or(Error::Conflict)?;
            if found.next().is_some() || value.is_empty() {
                return Err(Error::Conflict);
            }
            Ok(value.into_owned())
        };
        let code = field("pair")?;
        if field("v")? != "2"
            || code.len() != 64
            || !code.bytes().all(|b| b.is_ascii_hexdigit())
            || tunnel["publicBaseUrl"] != field("url")?
        {
            return Err(Error::Conflict);
        }
        Ok(link.to_owned())
    }
}

#[derive(Parser)]
#[command(
    bin_name = "tukad pair",
    about = "Print a one-time Relay V2 link from a running Desktop daemon."
)]
struct Pair {
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// Valid from 1m through 720h. Replaces the previous unused link.
    #[arg(long, default_value = "4h")]
    ttl: String,
}
#[derive(Parser)]
#[command(bin_name = "tukad browser")]
struct Browser {
    #[arg(value_parser=["run"])]
    command: String,
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long)]
    task: String,
    #[arg(long, default_value = "")]
    url: String,
    #[arg(long, default_value = "")]
    tab_group: String,
    #[arg(long, default_value = "edge")]
    browser: String,
    #[arg(long,default_value_t=true,action=clap::ArgAction::Set,require_equals=true,num_args=0..=1,default_missing_value="true")]
    require_live: bool,
    #[arg(long, default_value = "")]
    profile: String,
    #[arg(long, default_value = "")]
    model: String,
    #[arg(long,default_value_t=false,action=clap::ArgAction::Set,require_equals=true,num_args=0..=1,default_missing_value="true")]
    close_after: bool,
}
#[derive(Parser)]
#[command(bin_name = "tukad computer-use")]
struct Computer {
    #[arg(value_parser=["run","mcp","status"])]
    command: String,
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long)]
    url: Option<String>,
    #[arg(long, default_value = "")]
    task: String,
    #[arg(long, default_value = "")]
    app: String,
    #[arg(long, default_value = "")]
    title: String,
    #[arg(long, default_value = "")]
    model: String,
    #[arg(long, default_value_t = 0)]
    window: u64,
}
pub(super) async fn run(command: &str) -> Result<()> {
    let args = crate::product_args().into_iter().skip(1);
    let server = std::env::var("TUKA_DAEMON_URL").ok();
    let (client, path, body) = match command {
        "pair" => {
            let args = Pair::parse_from(args);
            if tukad_rs::pairing_ttl(&args.ttl).is_none() {
                eprintln!("配对码有效期需在 1 分钟到 30 天之间，请使用如 30m、24h 的时长");
                return Err(Error::Input);
            }
            let client = Client {
                data: profile_dir(args.data_dir),
                url: None,
            };
            let link = tokio::time::timeout(Duration::from_secs(10), client.pair(&args.ttl))
                .await
                .map_err(|_| Error::Timeout)??;
            println!("{link}");
            return Ok(());
        }
        "browser" => {
            let a = Browser::parse_from(args);
            if a.task.trim().is_empty() || a.require_live && !a.profile.trim().is_empty() {
                return Err(Error::Input);
            }
            let payload = json!({"task":a.task,"url":a.url,"tab_group":a.tab_group,"browser":a.browser,"require_live":a.require_live,"profile":a.profile,"model":a.model,"close_after":a.close_after});
            (
                Client {
                    data: profile_dir(a.data_dir),
                    url: server,
                },
                "/api/browser/tasks",
                Some(payload),
            )
        }
        _ => {
            let a = Computer::parse_from(args);
            let client = Client {
                data: profile_dir(a.data_dir),
                url: a.url.or(server),
            };
            match a.command.as_str() {
                "mcp" => return mcp(client).await,
                "status" => (client, "/api/chat/control-runs", None),
                "run" if !a.task.is_empty() => {
                    let mut payload =
                        json!({"task":a.task,"app":a.app,"title":a.title,"model":a.model});
                    if a.window != 0 {
                        payload["window_id"] = json!(a.window)
                    }
                    (client, "/api/computer/tasks", Some(payload))
                }
                _ => return Err(Error::Input),
            }
        }
    };
    let output = client.request(path, body.as_ref()).await?;
    println!("{output}");
    if output["partial"] == true {
        eprintln!("{command} task incomplete, inspect partial and stop_reason");
        return Err(Error::Unresolved);
    }
    Ok(())
}
fn reply(id: &Value, body: Value) -> Result<()> {
    let msg = if body.get("code").is_some() {
        json!({"jsonrpc":"2.0","id":id,"error":body})
    } else {
        json!({"jsonrpc":"2.0","id":id,"result":body})
    };
    let mut out = std::io::stdout().lock();
    writeln!(out, "{msg}")
        .and_then(|_| out.flush())
        .map_err(|_| Error::Transport)
}
fn rpc_error(code: i32, msg: &str) -> Value {
    json!({"code":code,"message":msg})
}

async fn computer_tool(client: Client, params: Value) -> Value {
    let mut body = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let status = params["name"] == "computer_status";
    if !status && params["name"] != "computer_agent" {
        return rpc_error(-32602, "unknown tool");
    }
    let Some(args) = body.as_object_mut() else {
        return rpc_error(-32602, "invalid arguments");
    };
    if status && !args.is_empty()
        || !status
            && (!args.get("task").is_some_and(Value::is_string)
                || args.iter().any(|(key, v)| match key.as_str() {
                    "task" | "app" | "title" | "model" => !v.is_string(),
                    "window_id" => !v.is_null() && !v.is_u64(),
                    _ => true,
                }))
    {
        return rpc_error(-32602, "invalid arguments");
    }
    if args.get("window_id").is_some_and(Value::is_null) {
        args.remove("window_id");
    }
    let response = if status {
        client.request("/api/chat/control-runs", None).await
    } else {
        client.request("/api/computer/tasks", Some(&body)).await
    };
    match response {
        Ok(output) => {
            let mut result = json!({"content":[{"type":"text","text":output.to_string()}],"structuredContent":output});
            if output["partial"] == true {
                result["isError"] = json!(true)
            }
            result
        }
        Err(err) => json!({"isError":true,"content":[{"type":"text","text":err.to_string()}]}),
    }
}

// A blocking stdin worker must not prevent immediate cancellation of the HTTP
// request when the MCP client goes away. No tool is retried on disconnection.
async fn mcp(client: Client) -> Result<()> {
    use std::collections::HashMap;
    use tokio::sync::mpsc;
    let contract: [&serde_json::value::RawValue; 2] =
        serde_json::from_str(include_str!("../assets/computer-mcp.json"))
            .map_err(|_| Error::Config)?;
    let (tx, mut rx) = mpsc::channel(16);
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { return };
            if tx.blocking_send(line).is_err() {
                return;
            }
        }
    });
    let mut calls = tokio::task::JoinSet::new();
    let mut active = HashMap::new();
    let mut ready = false;
    loop {
        let line = tokio::select! {
            item=rx.recv()=>match item{Some(s)=>s,None=>break},
            item=calls.join_next(),if !calls.is_empty()=>{
                if let Some(Ok((id,output)))=item{
                    active.remove(&id);
                    reply(&id,output)?;
                }
                continue
            }
        };
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            reply(&Value::Null, rpc_error(-32700, "parse error"))?;
            continue;
        };
        let id = &v["id"];
        let method = v["method"].as_str().unwrap_or_default();
        let params = &v["params"];
        if v["jsonrpc"] != "2.0" || method.is_empty() {
            reply(id, rpc_error(-32600, "invalid request"))?;
            continue;
        }
        if id.is_null() {
            if method == "notifications/cancelled"
                && let Some(handle) = active.remove(&params["requestId"])
            {
                let handle: tokio::task::AbortHandle = handle;
                handle.abort();
            }
            continue;
        }
        let output = match method {
            "initialize" => {
                ready = true;
                let mut info: Value =
                    serde_json::from_str(contract[0].get()).map_err(|_| Error::Config)?;
                let version = params["protocolVersion"].as_str().unwrap_or("");
                info["protocolVersion"] = json!(match version {
                    "2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25" => version,
                    _ => "2025-11-25",
                });
                info
            }
            "ping" | "logging/setLevel" => json!({}),
            _ if !ready => rpc_error(-32600, "not initialized"),
            "tools/list" => {
                // Preserve field order as exposed by the original server.
                let mut out = std::io::stdout().lock();
                writeln!(
                    out,
                    r#"{{"jsonrpc":"2.0","id":{},"result":{}}}"#,
                    id,
                    contract[1].get()
                )
                .and_then(|_| out.flush())
                .map_err(|_| Error::Transport)?;
                continue;
            }
            "tools/call" => {
                if active.contains_key(id) {
                    reply(id, rpc_error(-32600, "duplicate request ID"))?;
                    continue;
                }
                let task = computer_tool(client.clone(), params.clone());
                let request = id.clone();
                let handle = calls.spawn(async move { (request, task.await) });
                active.insert(id.clone(), handle);
                continue;
            }
            _ => rpc_error(-32601, "method not found"),
        };
        reply(id, output)?;
    }
    calls.shutdown().await;
    Ok(())
}
