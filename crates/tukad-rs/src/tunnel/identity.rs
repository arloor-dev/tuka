//! The long-lived ML-DSA-65 identity also signs the inner TLS leaf. Keep pairing
//! URLs and registrations tied to that public key, independently of the host UUID.
use super::*;
use aws_lc_rs::{
    encoding::{AsDer, PublicKeyX509Der},
    signature::{
        ECDSA_P256_SHA256_ASN1_SIGNING as P256, EcdsaKeyPair, KeyPair, ML_DSA_65_SIGNING as ML65,
        PqdsaKeyPair,
    },
};
use base64::{Engine, engine::general_purpose::STANDARD};
use rcgen::{
    CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, KeyUsagePurpose,
};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use time::{Duration as Span, OffsetDateTime};
use tokio_rustls::TlsAcceptor;

pub(super) struct Identity {
    pub(super) pin: String,
    key: PqdsaKeyPair,
}

impl Identity {
    fn from_key(key: PqdsaKeyPair) -> Result<Self> {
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
        if t["identityVersion"] != 3 {
            return Err(Error::Config);
        }
        let key = PqdsaKeyPair::from_pkcs8(&ML65, &bytes).map_err(|_| Error::Config)?;
        Self::from_key(key)
    }
    pub(super) fn tls(&self) -> Result<TlsAcceptor> {
        let der = self.key.to_pkcs8v1().map_err(|_| Error::Config)?;
        let secret = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(der.as_ref().to_vec()));
        let signer = rcgen::KeyPair::from_der_and_sign_algo(&secret, &rcgen::PKCS_ML_DSA_65)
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
        use rustls::crypto::aws_lc_rs::{self, cipher_suite, kx_group};
        let mut provider = aws_lc_rs::default_provider();
        // Native clients use 768. Go's TLS implementation offers only 1024 for pure ML-KEM.
        provider.kx_groups = vec![kx_group::MLKEM768, kx_group::MLKEM1024];
        provider.cipher_suites = vec![cipher_suite::TLS13_AES_256_GCM_SHA384];
        let mut tls = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|_| Error::Config)?
            .with_no_client_auth()
            .with_single_cert(vec![leaf.der().clone()], secret)
            .map_err(|_| Error::Config)?;
        tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Ok(TlsAcceptor::from(Arc::new(tls)))
    }
    pub(super) fn registration(&self, authority: &str, nonce: &[u8; 32]) -> Result<Vec<u8>> {
        let mut challenge = format!("tuka-relay-auth-v3\0{authority}\0").into_bytes();
        challenge.extend_from_slice(nonce);
        let mut answer = u16::from(rustls::SignatureScheme::ML_DSA_65)
            .to_be_bytes()
            .to_vec();
        answer.extend_from_slice(self.key.public_key().as_ref());
        let start = answer.len();
        answer.resize(start + ML65.signature_len(), 0);
        self.key
            .sign(&challenge, &mut answer[start..])
            .map_err(|_| Error::Storage)?;
        Ok(answer)
    }
}

pub(crate) fn provision(config: &mut Value) -> Result<()> {
    let c = &config["remoteAccess"];
    let t = &c["tunnel"];
    if (!c.is_null() && !c.is_object()) || (!t.is_null() && !t.is_object()) {
        return Err(Error::Config);
    }
    if t.get("identityVersion").is_some() {
        return Ok(());
    }
    let pristine = t["enabled"] != true
        && t["headlessEnabled"] != true
        && ["relayUrl", "identity", "instanceId", "publicBaseUrl"]
            .iter()
            .all(|k| t.get(k).is_none_or(|v| v == ""));
    // Only rotate verifiable V2 identities. Never silently repair damaged state.
    if !pristine && !valid_legacy_identity(t) {
        return Ok(());
    }
    let id = Identity::from_key(PqdsaKeyPair::generate(&ML65).map_err(|_| Error::Storage)?)?;
    let der = id.key.to_pkcs8v1().map_err(|_| Error::Storage)?;
    let t = &mut config["remoteAccess"]["tunnel"];
    if !pristine {
        let relay = super::relay_url(t);
        if !relay.is_empty() {
            t["publicBaseUrl"] = json!(public(&relay, &id.pin));
        }
    }
    t["identityVersion"] = json!(3);
    t["identity"] = json!(STANDARD.encode(der.as_ref()));
    t["instanceId"] = json!(id.pin);
    Ok(())
}

fn valid_legacy_identity(t: &Value) -> bool {
    let Ok(bytes) = STANDARD
        .decode(field(t, "identity"))
        .map(zeroize::Zeroizing::new)
    else {
        return false;
    };
    let Ok(key) = EcdsaKeyPair::from_private_key_der(&P256, &bytes) else {
        return false;
    };
    let Ok(public_key): std::result::Result<PublicKeyX509Der<'_>, _> = key.public_key().as_der()
    else {
        return false;
    };
    let pin = format!("{:x}", Sha256::digest(public_key.as_ref()));
    if pin != field(t, "instanceId") {
        return false;
    }
    let relay = field(t, "relayUrl");
    if relay.is_empty() {
        return field(t, "publicBaseUrl").is_empty()
            && t["enabled"] != true
            && t["headlessEnabled"] != true;
    }
    normalize(relay).is_ok_and(|url| public(&url, &pin) == field(t, "publicBaseUrl"))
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
pub(crate) fn public(relay: &str, pin: &str) -> String {
    format!("{}/i/{pin}", relay.replacen("wss://", "https://", 1))
}

pub(crate) fn update(t: &mut Value, p: &Value) -> Result<()> {
    if !p.is_object() || (!t.is_null() && !t.is_object()) {
        return Err(Error::Input);
    }
    if (!p["clearAccessToken"].is_null() && !p["clearAccessToken"].is_boolean())
        || (p["clearAccessToken"] == true && !field(p, "accessToken").is_empty())
    {
        return Err(Error::Input);
    }
    let old_token = field(t, "accessToken").to_owned();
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
    let raw = if p["relayUrl"].is_null() {
        field(t, "relayUrl")
    } else {
        field(p, "relayUrl")
    };
    if raw.is_empty() && t["enabled"] != true && field(t, "relayUrl").is_empty() {
        return Ok(());
    }
    let relay = normalize(raw)?;
    if !old_token.is_empty()
        && field(t, "accessToken") == old_token
        && public(&relay, "") != public(&normalize(field(t, "relayUrl")).unwrap_or_default(), "")
    {
        return Err(Error::Input);
    }
    let identity = Identity::read(t)?;
    if field(t, "instanceId") != identity.pin {
        return Err(Error::Config);
    }
    t["publicBaseUrl"] = json!(public(&relay, field(t, "instanceId")));
    t["relayUrl"] = json!(relay);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rotate_only_valid_v2_once_and_preserve_remote_settings() {
        use aws_lc_rs::encoding::EcPrivateKeyRfc5915Der;
        let key = EcdsaKeyPair::generate(&P256).unwrap();
        let sec1: EcPrivateKeyRfc5915Der = key.private_key().as_der().unwrap();
        let spki: PublicKeyX509Der = key.public_key().as_der().unwrap();
        let old_pin = format!("{:x}", Sha256::digest(spki.as_ref()));
        let relay = "wss://relay.example";
        let mut config = json!({"remoteAccess":{"token":"x".repeat(40),"tunnel":{
            "enabled":true, "headlessEnabled":true, "relayUrl":relay,"accessToken":"fixture",
            "identity":STANDARD.encode(sec1.as_ref()), "instanceId":old_pin,
            "publicBaseUrl":public(relay,&old_pin)
        }}});
        for field in ["identity", "instanceId", "publicBaseUrl"] {
            let mut damaged = config.clone();
            damaged["remoteAccess"]["tunnel"][field] = json!("broken");
            let original = damaged.clone();
            provision(&mut damaged).unwrap();
            assert!(damaged == original);
            assert!(Config::read(&damaged["remoteAccess"]).is_err());
        }
        provision(&mut config).unwrap();
        let migrated = Config::read(&config["remoteAccess"]).unwrap();
        assert_ne!(&*migrated.pin, old_pin);
        let tls = migrated.identity.tls().unwrap();
        let provider = tls.config().crypto_provider();
        assert_eq!(
            provider
                .kx_groups
                .iter()
                .map(|g| g.name())
                .collect::<Vec<_>>(),
            [rustls::NamedGroup::MLKEM768, rustls::NamedGroup::MLKEM1024]
        );
        assert_eq!(
            provider
                .cipher_suites
                .iter()
                .map(|s| s.suite())
                .collect::<Vec<_>>(),
            [rustls::CipherSuite::TLS13_AES_256_GCM_SHA384]
        );
        assert!(migrated.token.as_str() == "fixture");
        let t = &config["remoteAccess"]["tunnel"];
        assert!(t["enabled"] == true && t["headlessEnabled"] == true);
        assert!(t["identityVersion"] == 3 && t["relayUrl"] == relay);
        let saved = config.clone();
        provision(&mut config).unwrap();
        assert!(config == saved);
        config["remoteAccess"]["tunnel"]["identity"] = json!("broken");
        provision(&mut config).unwrap();
        assert!(Config::read(&config["remoteAccess"]).is_err());
    }

    #[test]
    fn relay_token_is_bound_to_its_authority_and_identity_is_not_repaired() {
        let mut c = json!({});
        provision(&mut c).unwrap();
        let t = &mut c["remoteAccess"]["tunnel"];
        update(t, &json!({"enabled":false,"relayUrl":""})).unwrap();
        update(
            t,
            &json!({"enabled":true,"relayUrl":"https://localhost:8080","accessToken":"synthetic"}),
        )
        .unwrap();
        update(t, &json!({"relayUrl":"wss://localhost:8080"})).unwrap();
        for other in ["https://localhost:8081", "https://127.0.0.1:8080"] {
            assert!(update(&mut t.clone(), &json!({"relayUrl":other})).is_err());
        }
        update(
            t,
            &json!({"relayUrl":"https://localhost:8081","accessToken":"replacement"}),
        )
        .unwrap();
        update(
            t,
            &json!({"relayUrl":"https://localhost:8082","clearAccessToken":true}),
        )
        .unwrap();
        assert!(field(t, "accessToken").is_empty());
        t["identity"] = json!("broken");
        assert!(update(t, &json!({"enabled":true})).is_err());
        assert!(t["identity"] == "broken");
    }
}
