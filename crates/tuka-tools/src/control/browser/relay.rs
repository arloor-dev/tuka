//! Private loopback bridge shared by the original Tuka extension and agent-browser.
//! Connections for parallel tab groups have independent tokens and CDP namespaces.
use super::{Error, Lease, Result};
use axum::{
    Router,
    extract::{
        Path as Param, Query, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::get,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
    path::Path,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot, watch},
    time::timeout,
};
use tuka_runtime::CancellationToken;

pub(super) struct Hub {
    address: SocketAddr,
    pub(super) main: Arc<Bridge>,
    workers: Mutex<HashMap<String, Arc<Bridge>>>,
    stop: CancellationToken,
}
fn new_token() -> Result<String> {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).map_err(|_| Error::Storage)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
fn write(path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().ok_or(Error::Storage)?)
        .map_err(|_| Error::Storage)?;
    tmp.write_all(data).map_err(|_| Error::Storage)?;
    tmp.persist(path).map_err(|_| Error::Storage)?;
    Ok(())
}
fn extension(root: &Path, addr: SocketAddr) -> Result<String> {
    let path = root.join("browser-relay-token");
    let token = match std::fs::read_to_string(&path) {
        Ok(s) if s.trim().len() >= 32 => s.trim().to_owned(),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(Error::Storage),
        _ => {
            let token = new_token()?;
            write(&path, format!("{token}\n").as_bytes())?;
            token
        }
    };
    let dir = root.join("browser-extension");
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    if let Err(e) = builder.create(&dir)
        && e.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(Error::Storage);
    }
    if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Err(Error::Denied);
    }
    macro_rules! embed {($($name:literal),*)=>{$(
        write(&dir.join($name),include_bytes!(concat!("../../../assets/extension/",$name)))?;
    )*}}
    embed!(
        "background.js",
        "manifest.json",
        "cursor-overlay.js",
        "popup.html",
        "popup.js"
    );
    let cfg = json!({"relayUrl":format!("ws://{addr}/extension"),"token":token});
    write(&dir.join("relay-config.json"), cfg.to_string().as_bytes())?;
    Ok(token)
}
impl Hub {
    pub(super) async fn listen(
        root: &Path,
        addr: &str,
        stop: CancellationToken,
    ) -> Result<Arc<Self>> {
        let addr = match addr.trim() {
            "" => "127.0.0.1:19222".into(),
            s if s.starts_with("localhost:") => s.replacen("localhost:", "127.0.0.1:", 1),
            s => s.to_owned(),
        }
        .parse::<SocketAddr>()
        .map_err(|_| Error::Input)?;
        if !matches!(addr.ip(), std::net::IpAddr::V4(a) if a.is_loopback() && a.octets()==[127,0,0,1])
            && !matches!(addr.ip(),std::net::IpAddr::V6(a) if a.is_loopback())
        {
            return Err(Error::Denied);
        }
        let listener = TcpListener::bind(addr)
            .await
            .map_err(|_| Error::Unsupported)?;
        let address = listener.local_addr().map_err(|_| Error::Unsupported)?;
        let token = extension(root, address)?;
        let main = Arc::new(Bridge::new(token, address, stop.child_token()));
        let hub = Arc::new(Self {
            main,
            address,
            workers: Mutex::default(),
            stop: stop.clone(),
        });
        let router = Router::new()
            .route("/extension", get(extension_socket))
            .route("/devtools/browser/{token}", get(client_socket))
            .with_state(hub.clone());
        tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(stop.cancelled_owned())
                .await;
        });
        Ok(hub)
    }
    fn find(&self, token: &str) -> Option<Arc<Bridge>> {
        if self.main.token.as_bytes().ct_eq(token.as_bytes()).into() {
            return Some(self.main.clone());
        }
        self.workers.lock().ok()?.get(token).cloned()
    }
    pub(super) async fn worker(self: &Arc<Self>, group: &Value, kind: &str) -> Result<Worker> {
        let token = new_token()?;
        let bridge = Arc::new(Bridge::new(
            token.clone(),
            self.address,
            self.stop.child_token(),
        ));
        self.workers
            .lock()
            .unwrap()
            .insert(token.clone(), bridge.clone());
        let run = Worker {
            hub: self.clone(),
            bridge,
        };
        {
            let state = self.main.state.lock().unwrap();
            if state.kind != kind || !state.features.contains("parallel_runs") {
                return Err(Error::Unsupported);
            }
            state.send(json!({"type":"open_run","id":token,"group":group}))?;
        }
        run.bridge.wait_connected(Duration::from_secs(5)).await?;
        let hello = run.bridge.hello();
        if hello.kind != kind || !hello.has("control_leases") || !hello.has("named_tab_groups") {
            return Err(Error::Unsupported);
        }
        Ok(run)
    }
}
pub(super) struct Worker {
    hub: Arc<Hub>,
    pub(super) bridge: Arc<Bridge>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        let token = &self.bridge.token;
        self.hub.workers.lock().unwrap().remove(token);
        let msg = json!({"type":"close_run","id":token});
        if self.hub.main.post(msg.clone()).is_err() {
            let _ = self.bridge.post(msg);
        }
        self.bridge.stop.cancel();
    }
}
fn origin(h: &HeaderMap) -> &str {
    h.get("origin")
        .map_or("", |v| v.to_str().unwrap_or("invalid").trim())
}
async fn extension_socket(
    State(hub): State<Arc<Hub>>,
    Query(q): Query<HashMap<String, String>>,
    h: HeaderMap,
    ws: WebSocketUpgrade,
) -> std::result::Result<Response, StatusCode> {
    let o = origin(&h);
    if !(o.starts_with("chrome-extension://") || o.starts_with("extension://")) {
        return Err(StatusCode::FORBIDDEN);
    }
    let bridge = q
        .get("token")
        .and_then(|v| hub.find(v.trim()))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    Ok(ws.on_upgrade(move |socket| bridge.serve(socket, true)))
}
async fn client_socket(
    State(hub): State<Arc<Hub>>,
    Param(token): Param<String>,
    h: HeaderMap,
    ws: WebSocketUpgrade,
) -> std::result::Result<Response, StatusCode> {
    if !origin(&h).is_empty() {
        return Err(StatusCode::FORBIDDEN);
    }
    let bridge = hub.find(&token).ok_or(StatusCode::UNAUTHORIZED)?;
    if !bridge.state.lock().unwrap().authorized() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(ws.on_upgrade(move |socket| bridge.serve(socket, false)))
}

#[derive(Default)]
struct Link {
    seq: u64,
    ext: Option<Peer>,
    client: Option<Peer>,
    kind: String,
    features: HashSet<String>,
    pending: HashMap<String, oneshot::Sender<Value>>,
    requests: HashMap<u64, Value>,
    owner: Weak<Lease>,
    current: String,
    previous: String,
    takeover: bool,
    released: bool,
    action_note: String,
    stateful: bool,
    seen: bool,
}
struct Peer {
    id: u64,
    tx: mpsc::Sender<Frame>,
    cancel: CancellationToken,
}
impl Drop for Peer {
    fn drop(&mut self) {
        self.cancel.cancel()
    }
}
struct Frame {
    raw: String,
    source: Option<u64>,
}
impl Peer {
    fn send(&self, v: Value, source: Option<u64>) -> Result<()> {
        self.tx
            .try_send(Frame {
                raw: v.to_string(),
                source,
            })
            .map_err(|_| {
                self.cancel.cancel();
                Error::Unsupported
            })
    }
}
impl Link {
    fn next(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }
    fn authorized(&self) -> bool {
        self.ext.is_some()
            && !self.current.is_empty()
            && self
                .owner
                .upgrade()
                .is_some_and(|l| !l.token().is_cancelled())
    }
    fn send(&self, v: Value) -> Result<()> {
        self.ext.as_ref().ok_or(Error::Unsupported)?.send(v, None)
    }
    // A revoke must retain the extension's tab inventory until it can
    // confirm every detach. Only a transient client reset discards it.
    fn detach_client(&mut self) {
        self.client = None;
        self.requests.clear();
        self.stateful = false;
    }
    fn client_off(&mut self) {
        self.client = None;
        self.requests.clear();
        if std::mem::take(&mut self.stateful) {
            let _ = self.send(json!({"type":"client_disconnected"}));
        }
    }
    fn disconnected(&mut self) {
        self.ext = None;
        self.client_off();
        self.kind.clear();
        self.features.clear();
        self.pending.clear();
        self.current.clear();
    }
    fn peer(&self, extension: bool) -> Option<u64> {
        if extension { &self.ext } else { &self.client }
            .as_ref()
            .map(|p| p.id)
    }
}
pub(super) struct Hello {
    pub(super) kind: String,
    features: HashSet<String>,
    pub(super) seen: bool,
}
impl Hello {
    pub(super) fn has(&self, key: &str) -> bool {
        self.features.contains(key)
    }
}
pub(super) struct Bridge {
    token: String,
    addr: SocketAddr,
    state: Mutex<Link>,
    change: watch::Sender<()>,
    stop: CancellationToken,
    operation: tokio::sync::Mutex<()>,
}
impl Bridge {
    fn new(token: String, addr: SocketAddr, stop: CancellationToken) -> Self {
        Self {
            token,
            addr,
            state: Mutex::default(),
            change: watch::channel(()).0,
            stop,
            operation: Default::default(),
        }
    }
    pub(super) fn hello(&self) -> Hello {
        let s = self.state.lock().unwrap();
        Hello {
            kind: s.kind.clone(),
            features: s.features.clone(),
            seen: s.seen,
        }
    }
    pub(super) fn url(&self) -> String {
        format!("ws://{}/devtools/browser/{}", self.addr, self.token)
    }
    pub(super) async fn wait_connected(&self, duration: Duration) -> Result<()> {
        let mut rx = self.change.subscribe();
        timeout(duration,async {
            loop {
                if !self.state.lock().unwrap().kind.is_empty(){return Ok(())}
                tokio::select!{_=self.stop.cancelled()=>return Err(Error::Cancelled),_=rx.changed()=>()}
            }
        }).await.map_err(|_|Error::Timeout)?
    }
    fn post(&self, value: Value) -> Result<()> {
        self.state.lock().unwrap().send(value)
    }
    async fn request(&self, mut value: Value, duration: Duration) -> Result<(Value, u64)> {
        let (tx, rx) = oneshot::channel();
        let (id, peer) = {
            let mut s = self.state.lock().unwrap();
            let id = format!(
                "{}-{}",
                value["type"].as_str().unwrap_or_default(),
                s.next()
            );
            let peer = s.peer(true).ok_or(Error::Unsupported)?;
            value["id"] = json!(id);
            s.send(value)?;
            s.pending.insert(id.clone(), tx);
            (id, peer)
        };
        let result = timeout(duration, rx).await;
        let mut s = self.state.lock().unwrap();
        s.pending.remove(&id);
        let v = result
            .map_err(|_| Error::Timeout)?
            .map_err(|_| Error::Unsupported)?;
        if s.peer(true) != Some(peer) || v["error"].as_str().is_some_and(|e| !e.is_empty()) {
            return Err(Error::Unsupported);
        }
        Ok((v, peer))
    }
    pub(super) async fn probe(&self) -> Result<()> {
        if self.hello().has("server_ping") {
            self.request(json!({"type":"ping"}), Duration::from_millis(2500))
                .await?;
        }
        Ok(())
    }
    pub(super) async fn grant(&self, owner: &Arc<Lease>, recovery: bool) -> Result<()> {
        let _guard = self.operation.lock().await;
        let mut req = json!({"type":"control_lease","allow":true});
        {
            let mut s = self.state.lock().unwrap();
            if owner.token().is_cancelled() {
                return Err(Error::Cancelled);
            }
            if !s.features.contains("control_leases") {
                return Err(Error::Unsupported);
            }
            if recovery {
                if !s.owner.ptr_eq(&Arc::downgrade(owner)) {
                    return Err(Error::Denied);
                }
                if s.authorized() {
                    return Ok(());
                }
                if s.previous.is_empty() || !s.features.contains("control_lease_recovery") {
                    return Err(Error::Denied);
                }
                req["recovery"] = json!(true);
                req["previousLeaseId"] = json!(s.previous);
            } else {
                if s.owner.upgrade().is_some() {
                    return Err(Error::Denied);
                }
                s.owner = Arc::downgrade(owner);
                s.released = false;
                s.previous.clear();
            }
        }
        let timeout = Duration::from_secs(if recovery { 10 } else { 8 });
        let (v, peer) = self.request(req, timeout).await?;
        let mut s = self.state.lock().unwrap();
        if s.peer(true) != Some(peer)
            || !s.owner.ptr_eq(&Arc::downgrade(owner))
            || owner.token().is_cancelled()
        {
            return Err(Error::Cancelled);
        }
        if s.takeover && s.features.contains("takeover_state") {
            s.send(json!({"type":"takeover_state","active":true}))?;
            if !s.action_note.is_empty() && s.features.contains("action_note") {
                s.send(json!({"type":"action_note","text":s.action_note}))?;
            }
        }
        s.current = v["id"].as_str().ok_or(Error::Unsupported)?.to_owned();
        s.previous = s.current.clone();
        Ok(())
    }
    pub(super) fn takeover(&self) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        if !s.authorized() {
            return Err(Error::Denied);
        }
        s.takeover = true;
        s.send(json!({"type":"takeover_state","active":true}))
    }
    pub(super) fn note(&self, text: &str) {
        let mut s = self.state.lock().unwrap();
        if s.authorized() && s.features.contains("action_note") {
            s.action_note = text.into();
            let _ = s.send(json!({"type":"action_note","text":text}));
        }
    }
    pub(super) async fn prepare(&self, group: &Value) -> Result<Value> {
        if !self.hello().has("named_tab_groups") {
            return Err(Error::Unsupported);
        }
        let mut v = group.clone();
        v["type"] = json!("prepare_tab_group");
        Ok(self.request(v, Duration::from_secs(4)).await?.0)
    }
    pub(super) fn reset(&self) {
        self.state.lock().unwrap().client_off()
    }
    pub(super) fn authorized(&self) -> bool {
        self.state.lock().unwrap().authorized()
    }
    pub(super) async fn release(&self, owner: &Arc<Lease>) -> Result<()> {
        let _guard = self.operation.lock().await;
        {
            let mut s = self.state.lock().unwrap();
            if !s.owner.ptr_eq(&Arc::downgrade(owner)) {
                return Ok(());
            }
            s.detach_client();
            s.action_note.clear();
            s.current.clear();
            s.owner = Weak::new();
            s.previous.clear();
            if std::mem::take(&mut s.takeover) {
                let _ = s.send(json!({"type":"takeover_state","active":false}));
            }
            if std::mem::take(&mut s.released) {
                return Ok(());
            }
        }
        let until = tokio::time::Instant::now() + Duration::from_secs(10);
        self.wait_connected(Duration::from_secs(10)).await?;
        if let Err(e) = self
            .request(
                json!({"type":"control_lease","allow":false}),
                until.saturating_duration_since(tokio::time::Instant::now()),
            )
            .await
        {
            self.state.lock().unwrap().disconnected();
            return Err(e);
        }
        Ok(())
    }

    fn receive(&self, id: u64, extension: bool, mut v: Value) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        if s.peer(extension) != Some(id) {
            return Err(Error::Cancelled);
        }
        if !extension {
            if !s.authorized() {
                return Err(Error::Denied);
            }
            if v["method"] != "Browser.getVersion" || v.get("sessionId").is_some() {
                s.stateful = true
            }
            if let Some(original) = v.get_mut("id") {
                let wire = s.next();
                s.requests.insert(wire, original.take());
                *original = json!(wire);
            }
            return s.ext.as_ref().ok_or(Error::Unsupported)?.send(v, Some(id));
        }
        let key = v["id"].as_str().unwrap_or_default();
        match v["type"].as_str() {
            Some("hello") => {
                s.kind = if v["browser"] == "chrome" {
                    "chrome"
                } else {
                    "edge"
                }
                .into();
                s.seen = true;
                s.features = v["capabilities"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect();
                if s.features.contains("takeover_state") {
                    s.send(json!({"type":"takeover_state","active":s.takeover&&s.authorized()}))?;
                }
                self.change.send_replace(());
            }
            Some("ping") => {
                v["type"] = json!("pong");
                s.send(v)?;
            }
            Some("human_takeover") => {
                if !key.is_empty() && (key == s.current || key == s.previous) {
                    s.released = key == s.current && v["error"].as_str().is_none_or(str::is_empty);
                    s.action_note.clear();
                    s.current.clear();
                    s.previous.clear();
                    s.detach_client();
                    if let Some(l) = s.owner.upgrade() {
                        l.handover()
                    }
                }
            }
            Some("pong" | "control_result" | "tab_group_result") => {
                if let Some(ch) = s.pending.remove(key) {
                    let _ = ch.send(v);
                }
            }
            Some(_) => (),
            None if s.authorized() && s.client.is_some() => {
                if v.get("method").is_none()
                    && let Some(wire) = v["id"].as_u64()
                {
                    let Some(orig) = s.requests.remove(&wire) else {
                        return Ok(());
                    };
                    v["id"] = orig;
                }
                if let Some(c) = &s.client {
                    let _ = c.send(v, Some(id));
                }
            }
            None => (),
        }
        Ok(())
    }

    async fn serve(self: Arc<Self>, mut ws: WebSocket, extension: bool) {
        let (tx, mut rx) = mpsc::channel(128);
        let cancel = self.stop.child_token();
        let id = {
            let mut s = self.state.lock().unwrap();
            let id = s.next();
            let peer = Peer {
                id,
                tx,
                cancel: cancel.clone(),
            };
            if extension {
                s.disconnected();
                s.ext = Some(peer);
            } else if s.authorized() {
                s.client_off();
                s.client = Some(peer);
            } else {
                return;
            }
            id
        };
        let period = Duration::from_secs(15);
        let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        let mut last = tokio::time::Instant::now();
        loop {
            let outgoing = tokio::select! {
                biased;
                _=cancel.cancelled()=>break,
                _=ping.tick(),if extension=>{
                    if last.elapsed()>Duration::from_secs(45){break}
                    if self.hello().has("server_ping"){Message::Text(r#"{"type":"ping"}"#.into())}else{Message::Ping(Default::default())}
                },
                frame=rx.recv()=>{
                    let Some(frame)=frame else{break};
                    if let Some(source)=frame.source{
                        let s=self.state.lock().unwrap();
                        if !s.authorized()||s.peer(!extension)!=Some(source){continue}
                    }
                    Message::Text(frame.raw.into())
                },
                frame=ws.recv()=>{
                    last=tokio::time::Instant::now();
                    match frame {
                        Some(Ok(Message::Text(raw)))=>{
                            if let Ok(v)=serde_json::from_str(&raw)&&self.receive(id,extension,v).is_err(){break}
                            continue
                        },
                        Some(Ok(Message::Close(_)))|Some(Err(_))|None=>break,
                        _=>continue,
                    }
                }
            };
            if !matches!(
                timeout(Duration::from_secs(5), ws.send(outgoing)).await,
                Ok(Ok(()))
            ) {
                break;
            }
        }
        let mut s = self.state.lock().unwrap();
        if s.peer(extension) == Some(id) {
            if extension {
                s.disconnected()
            } else {
                s.client_off()
            }
            self.change.send_replace(());
        }
    }
}
impl Bridge {
    pub(super) fn identity(&self, private: bool) -> String {
        if private {
            self.token.clone()
        } else {
            self.addr.to_string()
        }
    }
}
