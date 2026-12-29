//! Bounded JSON-RPC transports. Only this server can receive its credentials.
//! A failed tools/call is never retried, including on HTTP session expiry.
mod headers;
use super::{config::Target, privacy::unique};
use reqwest::{Response, header::HeaderValue};
use serde_json::{Value, json};
use std::{process::Stdio, time::Instant};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
};
use tuka_runtime::{Error, Result};

const LIMIT: usize = 8 << 20;
const STATELESS: &str = "2026-07-28";
const PROTOCOL: &str = "2025-11-25";
struct Process {
    #[cfg(unix)]
    _group: crate::shell::Group,
    _child: Child,
    output: BufReader<ChildStdout>,
    input: ChildStdin,
}
pub(super) struct Connection {
    process: Option<Process>,
    session: Option<HttpSession>,
    pub info: Value,
    version: String,
    next: u64,
    pub used: Instant,
    pub dirty: bool,
}
struct HttpSession {
    id: HeaderValue,
    close: reqwest::RequestBuilder,
}
impl Drop for HttpSession {
    fn drop(&mut self) {
        if let Ok(rt) = tokio::runtime::Handle::try_current()
            && let Some(req) = self.close.try_clone()
        {
            rt.spawn(async move {
                let _ = req.timeout(std::time::Duration::from_secs(1)).send().await;
            });
        }
    }
}
fn decode(data: &[u8]) -> Result<Value> {
    if data.len() > LIMIT || !unique(data) {
        return Err(Error::Protocol);
    }
    let v: Value = serde_json::from_slice(data).map_err(|_| Error::Protocol)?;
    if v["jsonrpc"] != "2.0" {
        return Err(Error::Protocol);
    }
    Ok(v)
}

impl Connection {
    pub async fn open(target: &Target) -> Result<Self> {
        let mut process = None;
        if let Target::Stdio {
            command,
            args,
            cwd,
            env,
        } = target
        {
            tuka_host::ready().await;
            let mut cmd = Command::new(command);
            cmd.args(args)
                .current_dir(cwd)
                .env_clear()
                .kill_on_drop(true)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            #[cfg(unix)]
            cmd.process_group(0);
            for key in [
                "PATH",
                "HOME",
                "TEMP",
                "TMP",
                "TMPDIR",
                "LANG",
                "USERPROFILE",
                "APPDATA",
                "LOCALAPPDATA",
                "WINDIR",
                "SYSTEMROOT",
                "PATHEXT",
                "http_proxy",
                "https_proxy",
                "no_proxy",
                "all_proxy",
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "NO_PROXY",
                "ALL_PROXY",
            ] {
                if let Some(value) = tuka_host::var_os(key) {
                    cmd.env(key, value);
                }
            }
            let mut child = cmd.envs(env).spawn().map_err(|_| Error::Transport)?;
            process = Some(Process {
                #[cfg(unix)]
                _group: crate::shell::Group(child.id().ok_or(Error::Transport)?),
                input: child.stdin.take().ok_or(Error::Transport)?,
                output: BufReader::new(child.stdout.take().ok_or(Error::Transport)?),
                _child: child,
            });
        }
        let mut conn = Self {
            process,
            session: None,
            info: Value::Null,
            version: STATELESS.into(),
            next: 0,
            used: Instant::now(),
            dirty: false,
        };
        // Match the product's stateless negotiation. Only discovery may
        // fall back to initialize. Never replay a tool RPC on transport loss.
        if let Ok(mut info) = conn.rpc(target, "server/discover", json!({})).await
            && info["supportedVersions"]
                .as_array()
                .is_some_and(|vs| vs.iter().any(|v| v == STATELESS))
        {
            info["serverInfo"] = info["_meta"]["io.modelcontextprotocol/serverInfo"].clone();
            info["protocolVersion"] = json!(STATELESS);
            conn.info = info;
            return Ok(conn);
        }
        conn.version = PROTOCOL.into();
        let info=conn.rpc(target,"initialize",json!({"protocolVersion":PROTOCOL,"capabilities":{},"clientInfo":{"name":"tuka","version":"1"}})).await?;
        let version = info["protocolVersion"].as_str().ok_or(Error::Protocol)?;
        if !matches!(
            version,
            STATELESS | PROTOCOL | "2025-06-18" | "2025-03-26" | "2024-11-05"
        ) || !info["capabilities"].is_object()
        {
            return Err(Error::Unsupported);
        }
        conn.version = version.to_string();
        conn.info = info;
        conn.rpc(target, "notifications/initialized", json!({}))
            .await?;
        Ok(conn)
    }

    pub async fn rpc(&mut self, target: &Target, method: &str, params: Value) -> Result<Value> {
        self.send(target, method, params, &Value::Null).await
    }
    pub fn modern(&self) -> bool {
        self.version == STATELESS
    }
    pub fn valid_parameters(schema: &Value) -> bool {
        headers::parameters(schema, &Value::Null).is_ok()
    }
    pub async fn call(&mut self, target: &Target, params: Value, schema: &Value) -> Result<Value> {
        self.send(target, "tools/call", params, schema).await
    }
    async fn send(
        &mut self,
        target: &Target,
        method: &str,
        mut params: Value,
        schema: &Value,
    ) -> Result<Value> {
        if self.modern() {
            params["_meta"] = json!({
                "io.modelcontextprotocol/protocolVersion":STATELESS,
                "io.modelcontextprotocol/clientInfo":{"name":"tuka","version":"1"},
                "io.modelcontextprotocol/clientCapabilities":{}
            });
        }
        let notify = method.starts_with("notifications/");
        let mut body = json!({"jsonrpc":"2.0","method":method,"params":params});
        if !notify {
            self.next += 1;
            body["id"] = json!(self.next);
        }
        match target {
            Target::Stdio { .. } => {
                let p = self.process.as_mut().ok_or(Error::Transport)?;
                let mut bytes = body.to_string().into_bytes();
                bytes.push(b'\n');
                p.input
                    .write_all(&bytes)
                    .await
                    .map_err(|_| Error::Transport)?;
                p.input.flush().await.map_err(|_| Error::Transport)?;
                if notify {
                    return Ok(Value::Null);
                }
                let mut remaining = LIMIT + 1;
                loop {
                    let mut line = vec![];
                    let n = (&mut p.output)
                        .take(remaining as u64)
                        .read_until(b'\n', &mut line)
                        .await
                        .map_err(|_| Error::Transport)?;
                    if n == 0 || n >= remaining {
                        return Err(Error::Protocol);
                    }
                    remaining -= n;
                    let value = decode(&line)?;
                    if value["method"] == "ping" && !value["id"].is_null() {
                        let pong = json!({"jsonrpc":"2.0","id":value["id"],"result":{}});
                        p.input
                            .write_all(format!("{pong}\n").as_bytes())
                            .await
                            .map_err(|_| Error::Transport)?;
                        continue;
                    }
                    if let Some(result) = response(value, self.next, &mut self.dirty)? {
                        return Ok(result);
                    }
                }
            }
            Target::Http { url, client } => {
                let http_client = client.client().await.map_err(|_| Error::Transport)?;
                let mut req = http_client
                    .post(url.clone())
                    .header("accept", "application/json, text/event-stream")
                    .json(&body);
                if method != "initialize" {
                    req = req.header("mcp-protocol-version", &self.version)
                }
                if self.modern() {
                    req = req.headers(headers::build(method, &body["params"], schema)?)
                }
                if let Some(session) = &self.session {
                    req = req.header("mcp-session-id", session.id.clone())
                }
                let reply = req.send().await.map_err(|_| Error::Transport)?;
                if !reply.status().is_success() {
                    return Err(Error::Transport);
                }
                if method == "initialize"
                    && let Some(id) = reply.headers().get("mcp-session-id")
                {
                    if id.is_empty()
                        || id.len() > 512
                        || !id.as_bytes().iter().all(u8::is_ascii_graphic)
                    {
                        return Err(Error::Protocol);
                    }
                    let mut id = id.clone();
                    id.set_sensitive(true);
                    let close = http_client
                        .delete(url.clone())
                        .header("mcp-session-id", id.clone());
                    self.session = Some(HttpSession { id, close });
                }
                if notify {
                    return Ok(Value::Null);
                }
                http(reply, self.next, &mut self.dirty).await
            }
        }
    }
}

fn response(mut value: Value, id: u64, dirty: &mut bool) -> Result<Option<Value>> {
    if value.get("id").is_none() && value["method"].is_string() {
        *dirty |= value["method"] == "notifications/tools/list_changed";
        return Ok(None);
    }
    if value["id"].as_u64() != Some(id) || !value["error"].is_null() || !value["result"].is_object()
    {
        return Err(Error::Protocol);
    }
    Ok(Some(value["result"].take()))
}
async fn http(mut reply: Response, id: u64, dirty: &mut bool) -> Result<Value> {
    let sse = reply
        .headers()
        .get("content-type")
        .and_then(|t| t.to_str().ok())
        .is_some_and(|v| v.starts_with("text/event-stream"));
    let mut total = 0;
    let mut buf = Vec::new();
    let mut frame = vec![];
    while let Some(chunk) = reply.chunk().await.map_err(|_| Error::Transport)? {
        total += chunk.len();
        if total > LIMIT {
            return Err(Error::Protocol);
        }
        if !sse {
            buf.extend_from_slice(&chunk);
            continue;
        }
        for part in chunk.split_inclusive(|b| *b == b'\n') {
            buf.extend_from_slice(part);
            if buf.last() != Some(&b'\n') {
                continue;
            }
            let line = &buf[..buf.len() - 1];
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.is_empty() && !frame.is_empty() {
                if let Some(result) = response(decode(&frame)?, id, dirty)? {
                    return Ok(result);
                }
                frame.clear();
            } else if let Some(v) = line.strip_prefix(b"data:") {
                frame.extend_from_slice(v);
                frame.push(b'\n')
            }
            buf.clear()
        }
    }
    if sse {
        return Err(Error::Truncated);
    }
    response(decode(&buf)?, id, dirty)?.ok_or(Error::Protocol)
}
