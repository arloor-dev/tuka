//! Local CLI clients for Relay/LAN management and desktop automation.
use super::*;
use serde_json::Value;
use std::time::Duration;
use std::{fs, io::Write, path::Path};
use tukad_rs::discovery::Discovery;
#[derive(Clone)]
struct Client {
    control: bool,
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
                mode: String::new(),
                instance_id: String::new(),
                boot_id: String::new(),
            }
        } else {
            let path = self.data.join(if self.control {
                "relay-endpoint.json"
            } else {
                "computer-endpoint.json"
            });
            #[cfg(unix)]
            if self.control {
                tukad_rs::discovery::check_control_dir(&self.data)?;
            }
            let info = fs::symlink_metadata(&path).map_err(|_| Error::Config)?;
            if !info.is_file() || info.len() > 16384 {
                return Err(Error::Denied);
            }
            let mut opts = fs::OpenOptions::new();
            opts.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
            }
            #[cfg(windows)]
            if self.control {
                tukad_rs::discovery::control_acl(&path, false)?;
            }
            let file = opts.open(path).map_err(|_| Error::Config)?;
            let meta = file.metadata().map_err(|_| Error::Config)?;
            if !meta.is_file() {
                return Err(Error::Denied);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.mode() & 0o077 != 0 || meta.uid() != nix::unistd::geteuid().as_raw() {
                    return Err(Error::Denied);
                }
            }
            let mut bytes = Zeroizing::new(Vec::new());
            file.take(16385)
                .read_to_end(&mut bytes)
                .map_err(|_| Error::Config)?;
            if bytes.len() > 16384 {
                return Err(Error::Denied);
            }
            serde_json::from_slice(&bytes).map_err(|_| Error::Config)?
        };
        let u = url::Url::parse(&endpoint.url).map_err(|_| Error::Input)?;
        let local = match u.host() {
            Some(url::Host::Domain("localhost")) => !self.control,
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
        self.conditional(path, payload, None).await
    }
    async fn conditional(
        &self,
        path: &str,
        payload: Option<&Value>,
        rev: Option<&str>,
    ) -> Result<Value> {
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
        let mut req = if self.control {
            req.header("Tuka-Expected-Boot", &endpoint.boot_id)
                .header("Tuka-Expected-Pid", endpoint.pid)
                .timeout(Duration::from_secs(10))
        } else {
            req.header("X-Tuka-User-ID", "local")
        };
        if let Some(rev) = rev {
            req = req.header("If-Match", rev);
        }
        if self.url.is_none() && (self.control || !endpoint.instance_id.is_empty()) {
            let id = profile_instance(&self.data)?;
            if id != endpoint.instance_id {
                return Err(Error::Conflict);
            }
            req = req.header("Tuka-Expected-Instance", id);
        }
        let mut res = req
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
            if path.starts_with("/api/browser/")
                || path.starts_with("/api/computer/")
                || path == "/api/chat/control-runs"
            {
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
        if self.control {
            let result = self.request("/pair", Some(&json!({"ttl":ttl}))).await?;
            return validate_pair(&result, &result);
        }
        let id = profile_instance(&self.data)?;
        let caps = self.request("/api/chat/capabilities", None).await?;
        if caps["instanceId"] != id || caps["mode"] != "desktop" {
            return Err(Error::Conflict);
        }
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
        validate_pair(&result, tunnel)
    }
}
fn profile_instance(dir: &Path) -> Result<String> {
    let path = dir.join("instance-id");
    if !path
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() < 1024)
    {
        return Err(Error::Config);
    }
    uuid::Uuid::parse_str(fs::read_to_string(path).map_err(|_| Error::Storage)?.trim())
        .map(|u| u.to_string())
        .map_err(|_| Error::Config)
}
fn validate_pair(result: &Value, tunnel: &Value) -> Result<String> {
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
    let pin = tunnel["instanceId"].as_str().ok_or(Error::Conflict)?;
    let base = url::Url::parse(&field("url")?).map_err(|_| Error::Conflict)?;
    if pin.len() != 64
        || !pin.bytes().all(|b| b.is_ascii_hexdigit())
        || base.scheme() != "https"
        || base.path() != format!("/i/{pin}")
        || base.query().is_some()
        || base.fragment().is_some()
        || !base.username().is_empty()
        || base.password().is_some()
        || field("v")? != "2"
        || code.len() != 64
        || !code.bytes().all(|b| b.is_ascii_hexdigit())
        || tunnel["publicBaseUrl"] != field("url")?
    {
        return Err(Error::Conflict);
    }
    Ok(link.to_owned())
}

#[derive(Parser)]
#[command(
    bin_name = "tukad pair",
    about = "Print a one-time Relay V2 link from the running local daemon."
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
            let data = profile_dir(args.data_dir);
            let primary = Client {
                data: data.clone(),
                url: None,
                control: false,
            };
            let client = Client {
                control: match data.join("relay-endpoint.json").symlink_metadata() {
                    // A desktop process may have replaced a crashed headless process.
                    // In that case verify the live desktop identity in pair() before issuing.
                    Ok(_) => !primary.discovery().is_ok_and(|d| d.mode == "desktop"),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                    _ => return Err(Error::Config),
                },
                data,
                url: None,
            };
            let link = tokio::time::timeout(Duration::from_secs(10), client.pair(&args.ttl))
                .await
                .map_err(|_| Error::Timeout)??;
            println!("{link}");
            return Ok(());
        }
        "relay" | "lan" => return management(command, args).await,
        "browser" => {
            let a = Browser::parse_from(args);
            if a.task.trim().is_empty() || a.require_live && !a.profile.trim().is_empty() {
                return Err(Error::Input);
            }
            let payload = json!({"task":a.task,"url":a.url,"tab_group":a.tab_group,"browser":a.browser,"require_live":a.require_live,"profile":a.profile,"model":a.model,"close_after":a.close_after});
            (
                Client {
                    control: false,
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
                control: false,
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
#[derive(Parser)]
#[command(
    bin_name = "tukad relay",
    about = "Configure Relay V2 on this profile's local headless service"
)]
struct RelayArgs {
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    action: RelayAction,
}
#[derive(clap::Subcommand)]
enum RelayAction {
    Status,
    Devices,
    Revoke {
        id: String,
    },
    Disable,
    Enable {
        #[arg(long)]
        url: String,
        #[arg(long, conflicts_with = "clear_access_token")]
        access_token_stdin: bool,
        #[arg(long)]
        clear_access_token: bool,
    },
}
#[derive(Parser)]
#[command(bin_name = "tukad lan")]
struct LanArgs {
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    action: LanAction,
}
#[derive(clap::Subcommand)]
enum LanAction {
    Pair,
    /// Reset LAN credentials and revoke all Relay devices.
    Rotate {
        #[arg(long)]
        yes: bool,
    },
}
async fn management(command: &str, args: impl Iterator<Item = std::ffi::OsString>) -> Result<()> {
    let local = |dir| Client {
        data: profile_dir(dir),
        url: None,
        control: true,
    };
    if command == "lan" {
        let a = LanArgs::parse_from(args);
        let client = local(a.data_dir);
        match a.action {
            LanAction::Pair => {
                let v = client.request("/lan/pair", Some(&Value::Null)).await?;
                println!("{}", v["link"].as_str().ok_or(Error::Transport)?);
            }
            LanAction::Rotate { yes: true } => {
                eprintln!("轮换 LAN Token 将撤销所有 Relay 设备授权");
                client.request("/lan/rotate", Some(&Value::Null)).await?;
                println!("LAN Token 已轮换");
            }
            _ => return Err(Error::Input),
        }
    } else {
        let a = RelayArgs::parse_from(args);
        let client = local(a.data_dir);
        let result = match a.action {
            RelayAction::Status => client.request("/status", None).await?,
            RelayAction::Devices => client.request("/devices", None).await?,
            RelayAction::Revoke { id } => {
                if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(Error::Input);
                }
                client
                    .request(&format!("/devices/{id}"), Some(&Value::Null))
                    .await?
            }
            action => {
                let mut p = json!({"enabled":false});
                if let RelayAction::Enable {
                    url,
                    access_token_stdin,
                    clear_access_token,
                } = action
                {
                    p = json!({"enabled":true,"relayUrl":url});
                    if clear_access_token {
                        p["clearAccessToken"] = json!(true);
                    }
                    if access_token_stdin {
                        use std::io::IsTerminal;
                        if std::io::stdin().is_terminal() {
                            eprintln!("请通过受保护的文件或管道传入令牌");
                            return Err(Error::Input);
                        }
                        let token = input_line(false)?;
                        if token.is_empty() || token.chars().any(char::is_whitespace) {
                            return Err(Error::Input);
                        }
                        p["accessToken"] = json!(token.as_str());
                    }
                }
                let status = client.request("/status", None).await?;
                client
                    .conditional(
                        "/relay",
                        Some(&p),
                        Some(status["revision"].as_str().ok_or(Error::Conflict)?),
                    )
                    .await?
            }
        };
        println!("{result}");
    }
    Ok(())
}
