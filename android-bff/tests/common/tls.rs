use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use axum::Router;
use rcgen::CertificateParams;
use tempfile::TempDir;

use android_bff::app::tls::{TlsRuntimeConfig, ValidatedTlsConfig};

pub struct TlsFixture {
    pub cert_path: PathBuf,
    pub key_path: PathBuf,
    _dir: TempDir,
}

impl TlsFixture {
    pub fn valid(common_name: &str) -> Self {
        let mut params =
            CertificateParams::new(vec![common_name.to_string()]).expect("build cert params");
        params.not_before = rcgen::date_time_ymd(2024, 1, 1);
        params.not_after = rcgen::date_time_ymd(2035, 1, 1);
        write_fixture_from_params(params)
    }

    #[allow(dead_code)]
    pub fn expired(common_name: &str) -> Self {
        let mut params =
            CertificateParams::new(vec![common_name.to_string()]).expect("build cert params");
        params.not_before = rcgen::date_time_ymd(2020, 1, 1);
        params.not_after = rcgen::date_time_ymd(2021, 1, 1);
        write_fixture_from_params(params)
    }
}

fn write_fixture_from_params(params: CertificateParams) -> TlsFixture {
    let key = rcgen::KeyPair::generate().expect("generate key");
    let cert = params.self_signed(&key).expect("generate cert");

    let dir = tempfile::tempdir().expect("create temp dir");
    let cert_path = dir.path().join("tls.crt");
    let key_path = dir.path().join("tls.key");

    std::fs::write(&cert_path, cert.pem()).expect("write cert pem");
    std::fs::write(&key_path, key.serialize_pem()).expect("write key pem");

    TlsFixture {
        cert_path,
        key_path,
        _dir: dir,
    }
}

#[allow(dead_code)]
pub async fn spawn_tls_app(
    app: Router,
    fixture: &TlsFixture,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let cfg = TlsRuntimeConfig {
        enabled: true,
        cert_path: Some(fixture.cert_path.clone()),
        key_path: Some(fixture.key_path.clone()),
    };
    let validated: ValidatedTlsConfig = cfg
        .validate()
        .expect("validate tls config")
        .expect("tls enabled");
    let addr = pick_free_addr();

    let handle = tokio::spawn(async move {
        let _ = android_bff::app::tls::serve(addr, app, Some(&validated)).await;
    });

    wait_for_port(addr).await;
    (addr, handle)
}

#[allow(dead_code)]
fn pick_free_addr() -> SocketAddr {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let addr = listener.local_addr().expect("read local addr");
    drop(listener);
    addr
}

#[allow(dead_code)]
async fn wait_for_port(addr: SocketAddr) {
    for _ in 0..50 {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for server {addr}");
}
