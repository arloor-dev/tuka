//! Pinned HTTPS over an opaque WebSocket. The loopback adapter only carries
//! TLS records, so neither it nor the outer HTTP client receives credentials.
use anyhow::{Context, Result, ensure};
use futures_util::{SinkExt, StreamExt};
use reqwest::{Client, Url};
use rustls::{
    DigitallySignedStruct, Error, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use sha2::{Digest, Sha256};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Message,
        handshake::{client::generate_key, derive_accept_key},
        protocol::Role,
    },
};

// Retired V2 credentials must never fall through to a direct HTTP request.
pub fn is_credential(token: &str) -> bool {
    token.starts_with("t3.") || token.starts_with("t2.")
}

pub fn pin(base: &str) -> Result<String> {
    let url = Url::parse(base)?;
    let id = url.path().strip_prefix("/i/").unwrap_or("");
    ensure!(
        url.scheme() == "https"
            && id.len() == 64
            && id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "加密中继地址无效"
    );
    Ok(id.to_owned())
}

pub fn endpoint_info(base: &str) -> Option<(String, String)> {
    let fingerprint = pin(base).ok()?;
    let url = Url::parse(base).ok()?;
    let host = url.host_str()?;
    let authority = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };
    Some((authority, fingerprint))
}

pub fn short_pin(fingerprint: &str) -> String {
    if fingerprint.len() >= 12 {
        format!(
            "{}…{}",
            &fingerprint[..8],
            &fingerprint[fingerprint.len() - 4..]
        )
    } else {
        fingerprint.to_owned()
    }
}

pub fn format_endpoint_summary(base: &str) -> Option<String> {
    let (host, fingerprint) = endpoint_info(base)?;
    Some(format!("{host} · 指纹 {}", short_pin(&fingerprint)))
}

#[derive(Debug)]
struct Pinned(String);
impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let cert = webpki::EndEntityCert::try_from(cert)
            .map_err(|_| Error::General("证书格式错误".into()))?;
        if format!(
            "{:x}",
            Sha256::digest(cert.subject_public_key_info().as_ref())
        ) != self.0
        {
            return Err(Error::General("设备公钥不匹配".into()));
        }
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::General("需要 TLS 1.3".into()))
    }
    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        if sig.scheme != SignatureScheme::ML_DSA_65 {
            return Err(Error::General("中继仅接受 ML-DSA-65 签名".into()));
        }
        rustls::crypto::verify_tls13_signature(
            msg,
            cert,
            sig,
            &rustls::crypto::aws_lc_rs::default_provider().signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ML_DSA_65]
    }
}

pub struct Relay {
    pub http: Client,
    pub origin: String,
    listener: JoinHandle<()>,
}
impl Drop for Relay {
    fn drop(&mut self) {
        self.listener.abort()
    }
}

impl Relay {
    pub async fn open(base: &str, token: &str) -> Result<Self> {
        ensure!(
            !token.starts_with("t2."),
            "旧版中继已停用，请重新扫码配对 V3"
        );
        let id = pin(base)?;
        ensure!(
            token.starts_with(&format!("t3.{id}.")),
            "中继身份已变更，请重新扫码"
        );
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        use rustls::crypto::aws_lc_rs::{self, cipher_suite, kx_group};
        let mut provider = aws_lc_rs::default_provider();
        provider.kx_groups = vec![kx_group::MLKEM768];
        provider.cipher_suites = vec![cipher_suite::TLS13_AES_256_GCM_SHA384];
        let mut tls = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Pinned(id)))
            .with_no_client_auth();
        tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        let http = Client::builder()
            .no_proxy()
            .resolve("tuka.invalid", addr)
            .redirect(reqwest::redirect::Policy::none())
            .use_preconfigured_tls(tls)
            .connect_timeout(Duration::from_secs(12))
            .read_timeout(Duration::from_secs(65))
            .build()?;
        let listener = tokio::spawn(serve(listener, format!("{base}/e2e")));
        Ok(Self {
            http,
            origin: format!("https://tuka.invalid:{}", addr.port()),
            listener,
        })
    }
}

async fn serve(listener: TcpListener, endpoint: String) {
    let outer = Arc::new(crate::system_proxy::DynamicClient::default());
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            incoming = listener.accept() => match incoming {
                Ok((socket, _)) => {
                    // HTTP/2 handshakes can overlap at startup. JoinSet also
                    // counts completed bridges until they have been reaped.
                    tasks.spawn(bridge(socket, endpoint.clone(), outer.clone()));
                }
                Err(err) => {
                    tracing::warn!(target: "tuka::relay", %err, "loopback accept failed");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            },
            Some(done) = tasks.join_next(), if !tasks.is_empty() => match done {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    let http = err.downcast_ref::<reqwest::Error>();
                    let io = err.chain().find_map(|e| e.downcast_ref::<std::io::Error>());
                    tracing::warn!(target: "tuka::relay", stage = %err,
                        timeout = http.is_some_and(|e| e.is_timeout()),
                        connect = http.is_some_and(|e| e.is_connect()),
                        io = ?io.map(std::io::Error::kind), "relay bridge failed");
                }
                Err(_) => tracing::warn!(target: "tuka::relay", "relay bridge task failed"),
            }
        }
    }
}

async fn bridge(
    socket: TcpStream,
    url: String,
    pool: Arc<crate::system_proxy::DynamicClient>,
) -> Result<()> {
    socket.set_nodelay(true)?;
    // Don't allocate an upstream connection for an idle/cancelled local dial.
    let mut first = [0u8; 1];
    if tokio::time::timeout(Duration::from_secs(12), socket.peek(&mut first))
        .await
        .context("loopback first byte timed out")??
        == 0
    {
        return Ok(());
    }
    let outer = pool
        .get(&url, || {
            let client = Client::builder();
            #[cfg(test)]
            let client = if let Ok(path) = std::env::var("TUKA_TEST_RELAY_CA") {
                client.add_root_certificate(
                    reqwest::Certificate::from_pem(&std::fs::read(path).unwrap()).unwrap(),
                )
            } else {
                client
            };
            client
                .http1_only()
                .min_tls_version(reqwest::tls::Version::TLS_1_3)
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(10))
        })
        .await
        .context("relay proxy setup")?;
    let key = generate_key();
    let response = outer
        .get(url)
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", &key)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(reqwest::Error::without_url)
        .context("relay handshake")?;
    ensure!(
        response.status() == 101
            && response
                .headers()
                .get("Sec-WebSocket-Accept")
                .is_some_and(|v| v.as_bytes() == derive_accept_key(key.as_bytes()).as_bytes()),
        "relay handshake rejected: HTTP {}",
        response.status().as_u16()
    );
    let limits = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(1 << 20))
        .max_frame_size(Some(1 << 20));
    let ws = WebSocketStream::from_raw_socket(
        response
            .upgrade()
            .await
            .map_err(reqwest::Error::without_url)
            .context("relay upgrade")?,
        Role::Client,
        Some(limits),
    )
    .await;
    let (mut sink, mut source) = ws.split();
    let (mut input, mut output) = socket.into_split();
    let upload = async {
        let mut buf = [0u8; 16384];
        loop {
            let n = input.read(&mut buf).await?;
            if n == 0 {
                return Ok::<(), anyhow::Error>(());
            }
            sink.send(Message::binary(buf[..n].to_vec())).await?;
        }
    };
    let download = async {
        while let Some(message) = source.next().await {
            match message? {
                Message::Binary(bytes) => output.write_all(&bytes).await?,
                Message::Close(frame) => {
                    if let Some(frame) = frame {
                        let code = u16::from(frame.code);
                        if code != 1000 {
                            tracing::warn!(target: "tuka::relay", code, "upstream WebSocket closed");
                        }
                    }
                    break;
                }
                _ => {}
            }
        }
        Ok::<(), anyhow::Error>(())
    };
    tokio::select! {
        result = upload => result.context("relay upload"),
        result = download => result.context("relay download"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::targets::{Profile, Transport, pairing};

    #[tokio::test]
    async fn overlapping_bridges_route_independently_and_close_with_listener() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(10), async {
            let upstream = TcpListener::bind("127.0.0.1:0").await?;
            let local = TcpListener::bind("127.0.0.1:0").await?;
            let addr = local.local_addr()?;
            let listener = crate::http::AbortOnDrop(tokio::spawn(serve(
                local,
                format!("http://{}/e2e", upstream.local_addr()?),
            )));
            let mut clients = Vec::new();
            let mut peers = Vec::new();
            // No bridge can finish before all twelve have connected.
            for id in 0..12u8 {
                let mut client = TcpStream::connect(addr).await?;
                client.write_all(&[id]).await?;
                let mut peer = tokio_tungstenite::accept_async(upstream.accept().await?.0).await?;
                assert_eq!(peer.next().await.unwrap()?.into_data()[..], [id]);
                clients.push(client);
                peers.push(peer);
            }
            drop(clients.pop());
            assert!(
                peers
                    .pop()
                    .unwrap()
                    .next()
                    .await
                    .is_none_or(|result| result.is_err())
            );
            for (id, peer) in peers.iter_mut().enumerate().rev() {
                peer.send(Message::binary(vec![id as u8])).await?;
            }
            for (id, client) in clients.iter_mut().enumerate() {
                assert_eq!(client.read_u8().await?, id as u8);
            }
            drop(listener);
            for mut client in clients {
                assert_eq!(client.read(&mut [0]).await?, 0);
            }
            Ok::<_, anyhow::Error>(())
        })
        .await?
    }

    #[tokio::test]
    async fn retired_credentials_cannot_use_direct_http_or_open_a_relay() {
        let pin = "a".repeat(64);
        let base = format!("https://relay.example/i/{pin}");
        let token = format!("t2.{pin}.fixture");
        assert!(is_credential(&token));
        assert!(Relay::open(&base, &token).await.is_err());
        assert!(pairing(&format!("tuka://connect?v=1&url={base}&token={token}")).is_err());
    }

    #[test]
    fn secure_pairing_binds_generated_credential_to_pin() {
        let id = "b".repeat(64);
        let base = format!("https://relay.example/i/{id}");
        let link = format!("tuka://connect?v=3&url={base}&pair={}", "a".repeat(64));
        let (_, url, token) = pairing(&link).unwrap();
        assert_eq!(url, base);
        assert!(pairing(&link.replace("v=3", "v=2")).is_err());
        assert!(token.starts_with(&format!("t3.{id}.")));
        assert_ne!(token, pairing(&link).unwrap().2);
        assert!(pairing(&link.replace("https:", "http:")).is_err());
        assert!(pairing(&format!("{link}&v=1")).is_err());
        assert!(pairing(&format!("{link}&token=abc")).is_err());
        assert_eq!(
            endpoint_info(&base),
            Some(("relay.example".into(), id.clone()))
        );
        assert_eq!(
            format_endpoint_summary(&base),
            Some("relay.example · 指纹 bbbbbbbb…bbbb".into())
        );
        let p = Profile {
            id: crate::targets::id(),
            name: "MacMini".into(),
            transport: Transport::Direct(base),
            background: Default::default(),
            expected: String::new(),
        };
        assert!(p.transport.is_relay());
        assert_eq!(p.label(), "MacMini · 加密中继");
    }

    #[tokio::test]
    #[ignore = "requires a running relay and a fresh local pairing file"]
    async fn live_relay() -> Result<()> {
        let raw = std::fs::read_to_string(std::env::var("TUKA_TEST_PAIR")?)?;
        let (_, url, token) = pairing(&raw)?;
        let profile = Profile {
            id: crate::targets::id(),
            name: "test".into(),
            transport: Transport::Direct(url),
            background: Default::default(),
            expected: String::new(),
        };
        let api = profile.connect(token).await?;
        let caps = api.caps();
        let mode = std::env::var("TUKA_TEST_RELAY_MODE").unwrap_or_else(|_| "desktop".into());
        ensure!(
            matches!(mode.as_str(), "desktop" | "headless")
                && caps.mode == mode
                && caps.can("editSettings")
                && caps.can("browseDirectories")
                && caps.can("manageRemoteAccess")
                && caps.can("manageOAuth")
                && caps.can("manageWeixin")
        );
        ensure!(!api.can_rotate_remote_token() && !api.can_share_lan());
        let (settings, status, _, _) = tokio::try_join!(
            api.get_settings(),
            api.get_remote_status(),
            api.get_weixin_status(),
            api.get_feishu_status()
        )?;
        ensure!(!settings.revision.is_empty() && settings.remote_access.tunnel.devices.is_empty());
        ensure!(status.tunnel.state == "connected");
        ensure!(status.tunnel.instance_id == settings.remote_access.tunnel.instance_id);
        if mode == "headless" {
            api.directories(&settings.workspace_dir, "").await?;
            if caps.can("useTerminal") {
                api.list_terminals().await?;
            }
        }
        let relay = api.remote.as_ref().unwrap().relay.as_ref().unwrap();
        let r = relay
            .http
            .get(format!("{}/healthz", relay.origin))
            .send()
            .await?;
        ensure!(r.status().is_success() && r.version() == reqwest::Version::HTTP_2);
        ensure!(profile.connect(pairing(&raw)?.2).await.is_err());
        Ok(())
    }
}
