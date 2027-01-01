use super::*;
use futures_util::{SinkExt, StreamExt};
use hyper_util::{
    rt::{TokioExecutor, TokioIo, TokioTimer},
    server::conn::auto::Builder,
    service::TowerToHyperService,
};
use std::future::poll_fn;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream},
    task::JoinSet,
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Message,
        handshake::{client::generate_key, derive_accept_key},
        protocol::{Role, WebSocketConfig},
    },
};
use tokio_util::compat::{FuturesAsyncReadCompatExt, TokioAsyncReadCompatExt};

type Socket = WebSocketStream<reqwest::Upgraded>;
async fn challenge(ws: &mut Socket) -> Op<[u8; 32]> {
    while let Some(Ok(message)) = ws.next().await {
        match message {
            Message::Binary(bytes) => return bytes.as_ref().try_into().map_err(|_| REGISTER),
            Message::Ping(_) | Message::Pong(_) => continue,
            _ => break,
        }
    }
    Err(REGISTER)
}
pub(super) async fn dial(cfg: &Config) -> Op<Socket> {
    let builder = reqwest::Client::builder()
        .http1_only()
        .tls_version_min(reqwest::tls::Version::TLS_1_3)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(HANDSHAKE);
    #[cfg(test)]
    let builder = if let Some(path) = std::env::var_os("TUKA_TEST_RELAY_CA") {
        let pem = std::fs::read(path).map_err(|_| UNAVAILABLE)?;
        builder.tls_certs_merge([reqwest::Certificate::from_pem(&pem).map_err(|_| UNAVAILABLE)?])
    } else {
        builder
    };
    let client = tuka_host::proxy::configure(builder)
        .await
        .build()
        .map_err(|_| UNAVAILABLE)?;
    let key = generate_key();
    let authority = cfg.relay.split_once("://").ok_or(UNAVAILABLE)?.1;
    let mut request = client
        .get(format!("https://{authority}/tunnel/v3/connect"))
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Key", &key)
        .header("Sec-WebSocket-Version", "13");
    if !cfg.token.is_empty() {
        request = request.bearer_auth(cfg.token.as_str())
    }
    let response = request.send().await.map_err(|err| {
        if err.is_timeout() {
            TIMED_OUT
        } else {
            UNAVAILABLE
        }
    })?;
    match response.status().as_u16() {
        401 | 403 => return Err(AUTH),
        404 | 410 => return Err(Failure("中继不支持 V3 协议或未开放 /tunnel/v3/connect")),
        429 => return Err(Failure("Relay 握手限流，稍后重试")),
        101 if response
            .headers()
            .get("Sec-WebSocket-Accept")
            .is_some_and(|v| v.as_bytes() == derive_accept_key(key.as_bytes()).as_bytes())
            && response
                .headers()
                .get("Upgrade")
                .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"websocket")) => {}
        _ => return Err(UNAVAILABLE),
    }
    let limits = WebSocketConfig::default()
        .max_message_size(Some(1 << 20))
        .max_frame_size(Some(1 << 20));
    let mut ws = WebSocketStream::from_raw_socket(
        response.upgrade().await.map_err(|_| UNAVAILABLE)?,
        Role::Client,
        Some(limits),
    )
    .await;
    let nonce = challenge(&mut ws).await?;
    let registration = cfg
        .identity
        .registration(authority, &nonce)
        .map_err(|_| REGISTER)?;
    ws.send(Message::binary(registration))
        .await
        .map_err(|_| REGISTER)?;
    let ack = challenge(&mut ws).await?;
    if !ack
        .iter()
        .enumerate()
        .all(|(i, b)| u8::from_str_radix(&cfg.pin[2 * i..2 * i + 2], 16) == Ok(*b))
    {
        return Err(REGISTER);
    }
    Ok(ws)
}

async fn bridge(ws: Socket, io: DuplexStream) {
    let (mut send, mut recv) = ws.split();
    let (mut read, mut write) = tokio::io::split(io);
    let upload = async {
        let mut buffer = [0; 16384];
        let mut ping = tokio::time::interval_at(
            Instant::now() + Duration::from_secs(20),
            Duration::from_secs(20),
        );
        loop {
            let message = tokio::select! {
                n=read.read(&mut buffer)=>match n{
                    Ok(0)|Err(_)=>break,
                    Ok(n)=>Message::binary(buffer[..n].to_vec())
                },
                _=ping.tick()=>Message::Ping(Default::default())
            };
            if send.send(message).await.is_err() {
                break;
            }
        }
    };
    let download = async {
        while let Ok(Some(Ok(msg))) = timeout(Duration::from_secs(60), recv.next()).await {
            match msg {
                Message::Binary(data) => {
                    if write.write_all(&data).await.is_err() {
                        break;
                    }
                }
                Message::Ping(_) | Message::Pong(_) => continue,
                _ => break,
            }
        }
    };
    tokio::select! {_ = upload=>(), _=download=>()}
}

pub(super) async fn serve(host: &Arc<Host>, ws: Socket, tls: &TlsAcceptor, pin: Arc<str>) {
    let (io, wire) = tokio::io::duplex(256 << 10);
    let mut cfg = yamux::Config::default();
    cfg.set_max_connection_receive_window(Some(512 * (256 << 10)));
    let mut conn = yamux::Connection::new(io.compat(), cfg, yamux::Mode::Server);
    let mut clients = JoinSet::new();
    let router = api::paired_router(host.clone(), pin);
    let bridge = bridge(ws, wire);
    tokio::pin!(bridge);
    loop {
        tokio::select! {
            _=&mut bridge=>break,
            _=clients.join_next(),if !clients.is_empty()=>(),
            incoming=poll_fn(|cx|conn.poll_next_inbound(cx))=>{
                let Some(Ok(stream))=incoming else{break};
                let tls=tls.clone();
                let app=router.clone();
                clients.spawn(async move {
                    let Ok(Ok(io))=timeout(HANDSHAKE,tls.accept(stream.compat())).await else{return};
                    let mut http=Builder::new(TokioExecutor::new());
                    http.http1().timer(TokioTimer::new()).header_read_timeout(Duration::from_secs(10)).max_buf_size(1<<20);
                    http.http2().max_concurrent_streams(64).max_header_list_size(1<<20);
                    let _=http.serve_connection(TokioIo::new(io),TowerToHyperService::new(app)).await;
                });
            }
        }
    }
}
