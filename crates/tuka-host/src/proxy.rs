//! Proxy choice belongs to the host. Keep pools while the proxy settings
//! match and let in-flight responses finish on their original connections.
mod system;
use super::*;
use reqwest::{Client, ClientBuilder, Proxy, Url};
use std::{
    net::IpAddr,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

#[derive(Default, Clone, PartialEq)]
struct Settings {
    http: Option<Url>,
    https: Option<Url>,
    bypass: Vec<String>,
}

fn address(raw: &str, scheme: &str) -> Option<Url> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let url = if raw.contains("://") {
        Url::parse(raw)
    } else {
        Url::parse(&format!("{scheme}://{raw}"))
    }
    .ok()?;
    (url.host().is_some()
        && matches!(
            url.scheme(),
            "http" | "https" | "socks5" | "socks5h" | "socks4" | "socks4a"
        ))
    .then_some(url)
}

fn bypass(host: &str, port: Option<u16>, entry: &str) -> bool {
    let entry = entry.trim();
    if entry == "*" {
        return true;
    }
    let mut key = entry;
    if let Some((left, right)) = entry.rsplit_once(':')
        && (!left.contains(':') || left.ends_with(']'))
        && let Ok(n) = right.parse::<u16>()
    {
        if Some(n) != port {
            return false;
        }
        key = left;
    }
    let key = key.trim_matches(['[', ']']);
    if key.is_empty() {
        return false;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if let Ok(range) = key.parse::<ipnet::IpNet>() {
            return range.contains(&ip);
        }
        if let Ok(addr) = key.parse::<IpAddr>() {
            return ip == addr;
        }
        let mut prefix = key;
        let bits = if let Some((s, bits)) = key.split_once('/') {
            prefix = s;
            bits.parse::<u8>().ok()
        } else if key.ends_with(".*") {
            prefix = key.trim_end_matches(".*");
            Some((prefix.split('.').count() * 8) as u8)
        } else {
            None
        };
        if let (Some(bits), IpAddr::V4(ip)) = (bits, ip) {
            let mut octets = [0u8; 4];
            for (i, part) in prefix.split('.').enumerate() {
                let (Some(o), Ok(n)) = (octets.get_mut(i), part.parse()) else {
                    return false;
                };
                *o = n;
            }
            return ipnet::Ipv4Net::new(octets.into(), bits).is_ok_and(|range| range.contains(&ip));
        }
        return false;
    }
    let key = key.to_ascii_lowercase();
    let suffix = key.strip_prefix("*.").or_else(|| key.strip_prefix('.'));
    let domain = suffix.unwrap_or(&key);
    (suffix.is_none() && host == domain)
        || host.strip_suffix(domain).is_some_and(|p| p.ends_with('.'))
}

impl Settings {
    fn route(&self, url: &Url) -> Option<Url> {
        let host = url.host_str()?.trim_matches(['[', ']']);
        if host.eq_ignore_ascii_case("localhost")
            || host
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.to_canonical().is_loopback())
            || self
                .bypass
                .iter()
                .any(|entry| bypass(host, url.port_or_known_default(), entry))
        {
            return None;
        }
        match url.scheme() {
            "http" => self.http.clone(),
            "https" => self.https.clone(),
            _ => None,
        }
    }
    fn any(&self) -> bool {
        self.http.is_some() || self.https.is_some()
    }
    fn apply(self, builder: ClientBuilder) -> ClientBuilder {
        let builder = builder.no_proxy();
        if !self.any() {
            return builder;
        }
        builder.proxy(Proxy::custom(move |url| self.route(url)))
    }
    async fn current() -> Self {
        static CACHE: Mutex<Option<(Instant, Settings)>> = Mutex::const_new(None);
        ready().await;
        let vars = local();
        let get = |name: &str| {
            [name.to_owned(), name.to_ascii_lowercase()]
                .into_iter()
                .find_map(|key| {
                    lookup(&vars, &key)
                        .and_then(|s| s.to_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
        };
        let all = get("ALL_PROXY");
        let http = get("HTTP_PROXY").or(all);
        let https = get("HTTPS_PROXY").or(all);
        let mut settings = if http.is_some() || https.is_some() {
            Self {
                http: http.and_then(|v| address(v, "http")),
                https: https.and_then(|v| address(v, "http")),
                bypass: vec![],
            }
        } else if LOCAL.get().is_some() {
            let mut cache = CACHE.lock().await;
            if let Some((at, prev)) = &*cache
                && at.elapsed() < Duration::from_secs(5)
            {
                prev.clone()
            } else {
                let settings = system::read().await.unwrap_or_default();
                *cache = Some((Instant::now(), settings.clone()));
                settings
            }
        } else {
            Self::default()
        };
        if let Some(extra) = get("NO_PROXY") {
            settings.bypass.extend(extra.split(',').map(str::to_string));
        }
        settings
    }
}

/// Short-lived clients with per-request TLS, DNS or upgrade settings.
pub async fn configure(builder: ClientBuilder) -> ClientBuilder {
    Settings::current().await.apply(builder)
}

#[derive(Clone)]
pub struct Pool(Arc<Inner>);
struct Inner {
    build: Box<dyn Fn() -> ClientBuilder + Send + Sync>,
    active: Mutex<Option<(Settings, Client)>>,
    direct: bool,
}
impl Pool {
    pub fn new(direct: bool, build: impl Fn() -> ClientBuilder + Send + Sync + 'static) -> Self {
        Self(Arc::new(Inner {
            build: Box::new(build),
            active: Mutex::new(None),
            direct,
        }))
    }
    pub async fn client(&self) -> reqwest::Result<Client> {
        let settings = if self.0.direct {
            Settings::default()
        } else {
            Settings::current().await
        };
        let mut slot = self.0.active.lock().await;
        if let Some((s, client)) = &*slot
            && *s == settings
        {
            return Ok(client.clone());
        }
        let client = settings.clone().apply((self.0.build)()).build()?;
        *slot = Some((settings, client.clone()));
        Ok(client)
    }
}

#[test]
fn proxy_exceptions_keep_loopback_and_ports_local() {
    let settings = Settings {
        http: address("proxy.invalid:3128", "http"),
        https: None,
        bypass: [
            "*.example.org",
            "192.168.*",
            "169.254/16",
            "internal.test:88",
            "[fd00::1]:8080",
        ]
        .map(String::from)
        .into(),
    };
    for host in [
        "127.0.0.3",
        "[::1]",
        "localhost:9876",
        "[fd00::1]:8080",
        "a.example.org",
        "192.168.15.1",
        "169.254.0.4",
        "internal.test:88",
    ] {
        assert!(
            settings
                .route(&Url::parse(&format!("http://{host}/")).unwrap())
                .is_none(),
            "{host}"
        );
    }
    for host in [
        "elsewhere",
        "example.org",
        "192.170.0.1",
        "internal.test:89",
    ] {
        assert!(
            settings
                .route(&Url::parse(&format!("http://{host}/")).unwrap())
                .is_some(),
            "{host}"
        );
    }
}
