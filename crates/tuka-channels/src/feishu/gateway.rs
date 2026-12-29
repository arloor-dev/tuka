use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt, stream::FuturesUnordered};
use prost::Message as _;
use std::collections::{BTreeMap, HashMap};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Message,
        handshake::{client::generate_key, derive_accept_key},
        protocol::Role,
    },
};

#[derive(Clone, prost::Message)]
struct Header {
    #[prost(string, required, tag = "1")]
    key: String,
    #[prost(string, required, tag = "2")]
    value: String,
}
#[derive(Clone, prost::Message)]
struct Frame {
    #[prost(uint64, required, tag = "1")]
    seq: u64,
    #[prost(uint64, required, tag = "2")]
    log: u64,
    #[prost(int32, required, tag = "3")]
    service: i32,
    #[prost(int32, required, tag = "4")]
    method: i32,
    #[prost(message, repeated, tag = "5")]
    headers: Vec<Header>,
    #[prost(string, tag = "6")]
    encoding: String,
    #[prost(string, tag = "7")]
    kind: String,
    #[prost(bytes = "vec", tag = "8")]
    payload: Vec<u8>,
    #[prost(string, tag = "9")]
    new_log: String,
}
impl Frame {
    fn get(&self, key: &str) -> &str {
        self.headers
            .iter()
            .find(|h| h.key == key)
            .map_or("", |h| &h.value)
    }
    fn add(&mut self, key: &str, value: impl ToString) {
        self.headers.push(Header {
            key: key.into(),
            value: value.to_string(),
        })
    }
}
#[derive(Clone)]
pub struct Reconnect {
    pub count: i64,
    pub interval: Duration,
    pub nonce: u64,
    ping: Duration,
}
impl Default for Reconnect {
    fn default() -> Self {
        Self {
            count: -1,
            interval: Duration::from_secs(120),
            nonce: 30,
            ping: Duration::from_secs(120),
        }
    }
}
impl Reconnect {
    fn update(&mut self, v: &Value) {
        if let Some(sec) = v["PingInterval"].as_u64().filter(|n| *n > 0) {
            self.ping = Duration::from_secs(sec)
        }
        if let Some(sec) = v["ReconnectInterval"].as_u64().filter(|n| *n > 0) {
            self.interval = Duration::from_secs(sec)
        }
        if let Some(n) = v["ReconnectNonce"].as_u64() {
            self.nonce = n;
        }
        if let Some(n) = v["ReconnectCount"].as_i64() {
            self.count = n;
        }
    }
    pub fn backoff(&self, failures: i64) -> Option<Duration> {
        if self.count >= 0 && failures > self.count {
            return None;
        }
        if failures == 1 && self.nonce > 0 {
            let n = getrandom::u64().unwrap_or(0) % self.nonce.saturating_mul(1000);
            Some(Duration::from_millis(n))
        } else {
            Some(self.interval)
        }
    }
}
struct Parts {
    at: Instant,
    bytes: usize,
    parts: BTreeMap<usize, Vec<u8>>,
}
pub struct Socket {
    connection: WebSocketStream<reqwest::Upgraded>,
    service: i32,
    next: tokio::time::Instant,
    partial: HashMap<String, Parts>,
}
pub struct Event {
    pub body: Value,
    frame: Frame,
    start: Instant,
}
impl Client {
    pub async fn connect(&self, config: &mut Reconnect) -> Result<Socket> {
        let data=check(response(self.http.client().await?.post(format!("{BASE}/callback/ws/endpoint"))
            .header("locale","zh")
            .json(&json!({"AppID":self.cfg.app,"AppSecret":self.cfg.secret,"ClientAssertion":""})).timeout(Duration::from_secs(15))).await?)?;
        let data = &data["data"];
        config.update(&data["ClientConfig"]);
        let url = field(data, "URL");
        let target = url
            .strip_prefix("wss://")
            .map(|s| format!("https://{s}"))
            .or_else(|| url.strip_prefix("ws://").map(|s| format!("http://{s}")))
            .ok_or(Error::Protocol)?;
        let parsed = reqwest::Url::parse(&target).map_err(|_| Error::Protocol)?;
        let service = parsed
            .query_pairs()
            .find_map(|(key, value)| (key == "service_id").then(|| value.parse().ok()).flatten())
            .unwrap_or(0);
        let key = generate_key();
        let req = self
            .http
            .client()
            .await?
            .get(parsed)
            .header("Connection", "Upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Key", &key)
            .header("Sec-WebSocket-Version", "13");
        let res = tokio::time::timeout(Duration::from_secs(20), req.send())
            .await
            .map_err(|_| Error::Timeout)??;
        if res.status() != 101 {
            return Err(Error::Http(res.status().as_u16()));
        }
        if !res
            .headers()
            .get("Sec-WebSocket-Accept")
            .is_some_and(|h| h.as_bytes() == derive_accept_key(key.as_bytes()).as_bytes())
            || !res
                .headers()
                .get("Upgrade")
                .is_some_and(|h| h.as_bytes().eq_ignore_ascii_case(b"websocket"))
        {
            return Err(Error::Protocol);
        }
        let connection =
            WebSocketStream::from_raw_socket(res.upgrade().await?, Role::Client, None).await;
        Ok(Socket {
            connection,
            service,
            next: tokio::time::Instant::now(),
            partial: HashMap::new(),
        })
    }
}
impl Socket {
    async fn write(&mut self, frame: Frame) -> Result<()> {
        self.connection
            .send(Message::Binary(frame.encode_to_vec().into()))
            .await
            .map_err(|_| Error::Transport)
    }
    pub async fn acknowledge(&mut self, event: Event, reply: Result<Option<Value>>) -> Result<()> {
        let mut frame = event.frame;
        let code = if reply.is_ok() { 200 } else { 500 };
        let body = reply.ok().flatten().map(|v| STANDARD.encode(v.to_string()));
        frame.add("biz_rt", event.start.elapsed().as_millis());
        frame.payload = json!({"code":code,"headers":null,"data":body})
            .to_string()
            .into_bytes();
        self.write(frame).await
    }
    /// One socket owner drives heartbeats, inbound frames and replies. A send
    /// is never cancelled to service a different event. At capacity apply
    /// backpressure to new frames only, not to heartbeats or completions.
    pub async fn read<F>(
        &mut self,
        cfg: &mut Reconnect,
        pending: &mut FuturesUnordered<F>,
    ) -> Result<Event>
    where
        F: Future<Output = (Event, Result<Option<Value>>)>,
    {
        const IN_FLIGHT: usize = 16;
        loop {
            let packet = tokio::select! {
                Some((event, reply)) = pending.next(), if !pending.is_empty() => {
                    self.acknowledge(event, reply).await?;
                    continue
                }
                _=tokio::time::sleep_until(self.next)=>{
                    let mut ping=Frame{service:self.service,..Default::default()};
                    ping.add("type","ping");
                    self.write(ping).await?;
                    self.next=tokio::time::Instant::now()+cfg.ping;
                    continue
                }
                msg=self.connection.next(), if pending.len() < IN_FLIGHT => msg.ok_or(Error::Transport)?.map_err(|_|Error::Transport)?,
            };
            let raw = match packet {
                Message::Binary(bytes) => bytes,
                Message::Close(_) => return Err(Error::Transport),
                _ => continue,
            };
            let mut frame = Frame::decode(raw).map_err(|_| Error::Protocol)?;
            if frame.method == 0 {
                if frame.get("type") == "pong"
                    && let Ok(v) = serde_json::from_slice::<Value>(&frame.payload)
                {
                    cfg.update(&v);
                    self.next = tokio::time::Instant::now() + cfg.ping;
                }
                continue;
            }
            if frame.method != 1 || frame.get("type") != "event" {
                continue;
            }
            let total = frame.get("sum").parse::<usize>().unwrap_or(1);
            self.partial
                .retain(|_, parts| parts.at.elapsed() < Duration::from_secs(30));
            let data = if total <= 1 {
                std::mem::take(&mut frame.payload)
            } else {
                let i = frame
                    .get("seq")
                    .parse::<usize>()
                    .map_err(|_| Error::Protocol)?;
                let id = frame.get("message_id").to_owned();
                if i >= total || id.is_empty() {
                    return Err(Error::Protocol);
                }
                let parts = self.partial.entry(id.clone()).or_insert_with(|| Parts {
                    at: Instant::now(),
                    bytes: 0,
                    parts: Default::default(),
                });
                if !parts.parts.contains_key(&i) {
                    parts.bytes += frame.payload.len();
                    if parts.bytes > 8 << 20 {
                        return Err(Error::Size);
                    }
                    parts.parts.insert(i, std::mem::take(&mut frame.payload));
                }
                if parts.parts.len() != total {
                    continue;
                }
                self.partial
                    .remove(&id)
                    .ok_or(Error::Protocol)?
                    .parts
                    .into_values()
                    .flatten()
                    .collect()
            };
            let body = serde_json::from_slice(&data).map_err(|_| Error::Protocol)?;
            return Ok(Event {
                body,
                frame,
                start: Instant::now(),
            });
        }
    }
    pub async fn close(mut self) {
        let _ = self.connection.close(None).await;
    }
}

#[tokio::test]
async fn slow_handler_does_not_block_independent_acks_or_mix_frames() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/", listener.local_addr().unwrap());
    let release = tokio::sync::Notify::new();
    let gateway = async {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        for seq in 1..=2 {
            let mut frame = Frame {
                seq,
                method: 1,
                payload: b"{}".to_vec(),
                ..Default::default()
            };
            frame.add("type", "event");
            ws.send(Message::Binary(frame.encode_to_vec().into()))
                .await
                .unwrap();
        }
        // Do not release #1 until the complete reply to #2 is on the wire.
        for (seq, code) in [(2, 200), (1, 500)] {
            let packet = ws.next().await.unwrap().unwrap().into_data();
            let reply = Frame::decode(packet).unwrap();
            assert_eq!(reply.seq, seq);
            let body: Value = serde_json::from_slice(&reply.payload).unwrap();
            assert_eq!(body["code"], code);
            if seq == 2 {
                assert_eq!(body["data"], STANDARD.encode("\"card\""));
                release.notify_one();
            }
        }
        ws.close(None).await.unwrap();
    };
    let client = async {
        let res = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(endpoint)
            .header("Connection", "Upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Key", generate_key())
            .header("Sec-WebSocket-Version", "13")
            .send()
            .await
            .unwrap();
        let mut socket = Socket {
            connection: WebSocketStream::from_raw_socket(
                res.upgrade().await.unwrap(),
                Role::Client,
                None,
            )
            .await,
            service: 1,
            next: tokio::time::Instant::now() + Duration::from_secs(60),
            partial: HashMap::new(),
        };
        let mut cfg = Reconnect::default();
        let mut pending = FuturesUnordered::new();
        let release = &release;
        for _ in 0..2 {
            let event = socket.read(&mut cfg, &mut pending).await.unwrap();
            pending.push(async move {
                if event.frame.seq == 1 {
                    release.notified().await;
                    (event, Err(Error::Protocol))
                } else {
                    (event, Ok(Some(json!("card"))))
                }
            });
        }
        assert!(matches!(
            socket.read(&mut cfg, &mut pending).await,
            Err(Error::Transport)
        ));
        assert!(pending.is_empty());
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(gateway, client)
    })
    .await
    .unwrap();
}
