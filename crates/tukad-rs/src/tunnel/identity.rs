//! The long-lived SEC1 identity also signs the inner TLS leaf. Keep pairing
//! URLs and registrations tied to that public key, independently of the host UUID.
use super::*;
use aws_lc_rs::{
    encoding::{AsDer, EcPrivateKeyRfc5915Der, PublicKeyX509Der},
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_ASN1_SIGNING as P256, EcdsaKeyPair, KeyPair},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use rcgen::{
    CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, KeyUsagePurpose,
};
use rustls::pki_types::{PrivateKeyDer, PrivateSec1KeyDer};
use time::{Duration as Span, OffsetDateTime};
use tokio_rustls::TlsAcceptor;

pub(super) struct Identity {
    pub(super) pin: String,
    key: EcdsaKeyPair,
}

impl Identity {
    fn from_key(key: EcdsaKeyPair) -> Result<Self> {
        let public: PublicKeyX509Der = key.public_key().as_der().map_err(|_| Error::Config)?;
        let pin = format!("{:x}", Sha256::digest(public.as_ref()));
        Ok(Self { pin, key })
    }
    pub(super) fn read(t: &Value) -> Result<Self> {
        let bytes = zeroize::Zeroizing::new(
            STANDARD
                .decode(field(t, "identity"))
                .map_err(|_| Error::Config)?,
        );
        let key = EcdsaKeyPair::from_private_key_der(&P256, &bytes).map_err(|_| Error::Config)?;
        Self::from_key(key)
    }
    fn sec1(&self) -> Result<EcPrivateKeyRfc5915Der<'static>> {
        self.key.private_key().as_der().map_err(|_| Error::Config)
    }
    pub(super) fn tls(&self) -> Result<TlsAcceptor> {
        let secret = PrivateKeyDer::Sec1(PrivateSec1KeyDer::from(self.sec1()?.as_ref().to_vec()));
        let signer =
            rcgen::KeyPair::from_der_and_sign_algo(&secret, &rcgen::PKCS_ECDSA_P256_SHA256)
                .map_err(|_| Error::Config)?;
        let mut params =
            CertificateParams::new(vec!["tuka.invalid".into()]).map_err(|_| Error::Config)?;
        params.distinguished_name = DistinguishedName::new();
        params
            .distinguished_name
            .push(DnType::CommonName, "tuka.invalid");
        let now = OffsetDateTime::now_utc();
        params.not_before = now - Span::days(1);
        params.not_after = now + Span::days(365);
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let leaf = params.self_signed(&signer).map_err(|_| Error::Config)?;
        let mut tls = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|_| Error::Config)?
        .with_no_client_auth()
        .with_single_cert(vec![leaf.der().clone()], secret)
        .map_err(|_| Error::Config)?;
        tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Ok(TlsAcceptor::from(Arc::new(tls)))
    }
    pub(super) fn registration(&self, authority: &str, nonce: &[u8; 32]) -> Result<Vec<u8>> {
        let mut challenge = format!("tuka-relay-auth-v2\0{authority}\0").into_bytes();
        challenge.extend_from_slice(nonce);
        let signature = self
            .key
            .sign(&SystemRandom::new(), &challenge)
            .map_err(|_| Error::Storage)?;
        let mut answer = self.key.public_key().as_ref().to_vec();
        answer.extend_from_slice(signature.as_ref());
        Ok(answer)
    }
}

fn ensure(t: &mut Value) -> Result<()> {
    let identity = match Identity::read(t) {
        Ok(i) => i,
        Err(_) => {
            let i = Identity::from_key(EcdsaKeyPair::generate(&P256).map_err(|_| Error::Storage)?)?;
            t["identity"] = json!(STANDARD.encode(i.sec1()?.as_ref()));
            i
        }
    };
    t["instanceId"] = json!(identity.pin);
    Ok(())
}
pub(crate) fn provision(config: &mut Value) -> Result<()> {
    let c = &config["remoteAccess"];
    let t = &c["tunnel"];
    if (!c.is_null() && !c.is_object()) || (!t.is_null() && !t.is_object()) {
        return Err(Error::Config);
    }
    if t["enabled"] != true
        && ["identity", "instanceId", "publicBaseUrl"]
            .iter()
            .all(|&k| field(t, k).is_empty())
    {
        ensure(&mut config["remoteAccess"]["tunnel"])?;
    }
    Ok(())
}
pub(super) fn normalize(raw: &str) -> Result<String> {
    let raw = raw.trim();
    let (_, host) = raw.split_once("://").ok_or(Error::Input)?;
    let authority = host.strip_suffix('/').unwrap_or(host);
    if authority.is_empty()
        || authority.ends_with(':')
        || authority.contains(['/', '?', '#', '@', '\\'])
        || authority
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(Error::Input);
    }
    let url = url::Url::parse(raw).map_err(|_| Error::Input)?;
    if !matches!(url.scheme(), "https" | "wss") || url.port() == Some(0) || url.host_str().is_none()
    {
        return Err(Error::Input);
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}
pub(super) fn valid_token(s: &str) -> bool {
    !s.chars().any(|c| c.is_control() || c.is_whitespace())
}
pub(super) fn public(relay: &str, pin: &str) -> String {
    format!("{}/i/{pin}", relay.replacen("wss://", "https://", 1))
}

pub(crate) fn update(t: &mut Value, p: &Value) -> Result<()> {
    if !p.is_object() || (!t.is_null() && !t.is_object()) {
        return Err(Error::Input);
    }
    let disabling = t["enabled"] == true && p["enabled"] == false;
    if !p["enabled"].is_null() {
        t["enabled"] = json!(p["enabled"].as_bool().ok_or(Error::Input)?)
    }
    if p["clearAccessToken"] == true {
        t["accessToken"] = json!("");
    } else if !disabling && !p["accessToken"].is_null() {
        let token = p["accessToken"].as_str().ok_or(Error::Input)?.trim();
        if !token.is_empty() {
            t["accessToken"] = json!(token);
        }
    }
    if disabling {
        return Ok(());
    }
    if !valid_token(t["accessToken"].as_str().unwrap_or("")) {
        return Err(Error::Input);
    }
    let relay = normalize(if p["relayUrl"].is_null() {
        field(t, "relayUrl")
    } else {
        field(p, "relayUrl")
    })?;
    ensure(t)?;
    t["publicBaseUrl"] = json!(public(&relay, field(t, "instanceId")));
    t["relayUrl"] = json!(relay);
    Ok(())
}
