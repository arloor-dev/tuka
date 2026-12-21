//! Pinned HTTPS over an opaque WebSocket. The loopback adapter only carries
//! TLS records, so neither it nor the outer HTTP client receives credentials.
use anyhow::{Result, ensure};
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
        format!("{}…{}", &fingerprint[..8], &fingerprint[fingerprint.len() - 4..])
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
        rustls::crypto::verify_tls13_signature(
            msg,
            cert,
            sig,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ECDSA_NISTP256_SHA256]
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
        let id = pin(base)?;
        ensure!(
            token.starts_with(&format!("t2.{id}.")),
            "中继身份已变更，请重新扫码"
        );
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let mut tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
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
        let endpoint = format!("{base}/e2e");
        let listener = tokio::spawn(async move {
            let outer = Arc::new(crate::system_proxy::DynamicClient::default());
            let mut tasks = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    incoming = listener.accept() => {
                        let Ok((socket, _)) = incoming else { break };
                        if tasks.len() >= 8 { continue }
                        let url = endpoint.clone();
                        let pool = outer.clone();
                        tasks.spawn(bridge(socket, url, pool));
                    }
                    _ = tasks.join_next(), if !tasks.is_empty() => {}
                }
            }
        });
        Ok(Self {
            http,
            origin: format!("https://tuka.invalid:{}", addr.port()),
            listener,
        })
    }
}

async fn bridge(
    socket: TcpStream,
    url: String,
    pool: Arc<crate::system_proxy::DynamicClient>,
) -> Result<()> {
    socket.set_nodelay(true)?;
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
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(10))
        })
        .await?;
    let key = generate_key();
    let response = outer
        .get(url)
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", &key)
        .timeout(Duration::from_secs(10))
        .send()
        .await?;
    ensure!(
        response.status() == 101
            && response
                .headers()
                .get("Sec-WebSocket-Accept")
                .is_some_and(|v| v.as_bytes() == derive_accept_key(key.as_bytes()).as_bytes()),
        "中继握手失败"
    );
    let limits = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(1 << 20))
        .max_frame_size(Some(1 << 20));
    let ws =
        WebSocketStream::from_raw_socket(response.upgrade().await?, Role::Client, Some(limits))
            .await;
    let (mut sink, mut source) = ws.split();
    let (mut input, mut output) = socket.into_split();
    let upload = async {
        let mut buf = [0u8; 16384];
        loop {
            let n = input.read(&mut buf).await?;
            if n == 0 {
                return Ok(());
            }
            sink.send(Message::binary(buf[..n].to_vec())).await?;
        }
    };
    let download = async {
        while let Some(message) = source.next().await {
            match message? {
                Message::Binary(bytes) => output.write_all(&bytes).await?,
                Message::Close(_) => break,
                _ => {}
            }
        }
        Ok(())
    };
    tokio::select! {
        result = upload => result,
        result = download => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::targets::{Profile, Transport, pairing};

    #[test]
    fn secure_pairing_binds_generated_credential_to_pin() {
        let id = "b".repeat(64);
        let base = format!("https://relay.example/i/{id}");
        let link = format!("tuka://connect?v=2&url={base}&pair={}", "a".repeat(64));
        let (_, url, token) = pairing(&link).unwrap();
        assert_eq!(url, base);
        assert!(token.starts_with(&format!("t2.{id}.")));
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
        ensure!(
            caps.mode == "desktop"
                && caps.can("editSettings")
                && caps.can("browseDirectories")
                && caps.can("manageRemoteAccess")
        );
        ensure!(!api.can_rotate_remote_token());
        ensure!(!api.get_settings().await?.revision.is_empty());
        api.get_remote_status().await?;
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
