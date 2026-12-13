//! A reqwest connection pool belongs to one proxy snapshot. Re-evaluate before
//! each external request, not just on connect (keep-alive can skip connect).
use reqwest::{Client, ClientBuilder, NoProxy, Proxy};
use std::sync::Mutex;

#[derive(Default, PartialEq)]
struct Settings {
    http: Option<String>,
    https: Option<String>,
    bypass: Vec<String>,
}

#[derive(PartialEq)]
enum Route {
    Direct,
    Environment,
    System(Settings),
}

// reqwest expects full CIDRs, not Windows "192.168.*" or macOS "169.254/16".
fn ipv4_bypass(entry: &str) -> Option<String> {
    let (prefix, mask) = if let Some((prefix, mask)) = entry.split_once('/') {
        (prefix, Some(mask.parse::<u8>().ok()?))
    } else {
        (entry.strip_suffix(".*")?.trim_end_matches(".*"), None)
    };
    let mut octets = [0u8; 4];
    let mut bits = 0;
    for (i, part) in prefix.split('.').enumerate() {
        *octets.get_mut(i)? = part.parse().ok()?;
        bits += 8;
    }
    let ip = std::net::Ipv4Addr::from(octets);
    Some(format!("{ip}/{}", mask.unwrap_or(bits)))
}

impl Route {
    fn current(host: &str) -> Self {
        let mut settings = read_system().unwrap_or_default();
        if settings.http.is_none() && settings.https.is_none() {
            return Self::Environment;
        }
        if !host.contains(['.', ':'])
            && settings
                .bypass
                .iter()
                .any(|v| v.eq_ignore_ascii_case("<local>"))
        {
            return Self::Direct;
        }
        if let Ok(no) = std::env::var("NO_PROXY").or_else(|_| std::env::var("no_proxy")) {
            settings.bypass.push(no);
        }
        Self::System(settings)
    }

    fn apply(&self, mut builder: ClientBuilder) -> reqwest::Result<ClientBuilder> {
        match self {
            Self::Direct => Ok(builder.no_proxy()),
            Self::Environment => Ok(builder),
            Self::System(settings) => {
                let mut bypass = String::from("localhost,127.0.0.0/8,::1");
                for entry in &settings.bypass {
                    bypass.push(',');
                    if let Some(cidr) = ipv4_bypass(entry) {
                        bypass.push_str(&cidr);
                    } else {
                        bypass.push_str(entry.trim_start_matches("*."));
                    }
                }
                builder = builder.no_proxy();
                if let Some(url) = &settings.http {
                    builder =
                        builder.proxy(Proxy::http(url)?.no_proxy(NoProxy::from_string(&bypass)));
                }
                if let Some(url) = &settings.https {
                    builder =
                        builder.proxy(Proxy::https(url)?.no_proxy(NoProxy::from_string(&bypass)));
                }
                Ok(builder)
            }
        }
    }
}

/// Use one instance per fixed client policy (timeouts, user agent, redirects).
#[derive(Default)]
pub(crate) struct DynamicClient(Mutex<Option<(Route, Client)>>);

impl DynamicClient {
    pub(crate) async fn get(
        &self,
        uri: &str,
        build: impl FnOnce() -> ClientBuilder,
    ) -> anyhow::Result<Client> {
        let route = if crate::http::is_loopback_uri(uri) {
            Route::Direct
        } else {
            let host = reqwest::Url::parse(uri)?
                .host_str()
                .unwrap_or_default()
                .to_owned();
            tokio::task::spawn_blocking(move || Route::current(&host)).await?
        };
        self.for_route(route, build)
    }

    fn for_route(
        &self,
        route: Route,
        build: impl FnOnce() -> ClientBuilder,
    ) -> anyhow::Result<Client> {
        let mut pool = self.0.lock().unwrap();
        if let Some((previous, client)) = pool.as_ref()
            && previous == &route
        {
            return Ok(client.clone());
        }
        let client = route.apply(build())?.build()?;
        *pool = Some((route, client.clone()));
        Ok(client)
    }
}

#[cfg(target_os = "macos")]
fn read_system() -> Option<Settings> {
    use system_configuration::core_foundation::{
        array::CFArray,
        base::{CFType, TCFType},
        number::CFNumber,
        string::CFString,
    };
    use system_configuration::dynamic_store::SCDynamicStoreBuilder;
    let map = SCDynamicStoreBuilder::new("Tuka").build()?.get_proxies()?;
    let number = |key: &str| {
        map.find(&CFString::new(key))?
            .downcast::<CFNumber>()?
            .to_i32()
    };
    let endpoint = |scheme: &str| {
        if number(&format!("{scheme}Enable")) != Some(1) {
            return None;
        }
        let host = map
            .find(&CFString::new(&format!("{scheme}Proxy")))?
            .downcast::<CFString>()?
            .to_string();
        let port = u16::try_from(number(&format!("{scheme}Port"))?).ok()?;
        if host.is_empty() || port == 0 {
            return None;
        }
        Some(if host.parse::<std::net::Ipv6Addr>().is_ok() {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        })
    };
    let mut bypass = Vec::new();
    if number("ExcludeSimpleHostnames") == Some(1) {
        bypass.push("<local>".into());
    }
    if let Some(list) = map
        .find(&CFString::new("ExceptionsList"))
        .and_then(|v| v.downcast::<CFArray>())
    {
        for item in list.get_all_values() {
            // The returned property-list array owns its CFType elements.
            if let Some(name) = unsafe { CFType::wrap_under_get_rule(item) }.downcast::<CFString>()
            {
                bypass.push(name.to_string());
            }
        }
    }
    Some(Settings {
        http: endpoint("HTTP"),
        https: endpoint("HTTPS"),
        bypass,
    })
}

#[cfg(windows)]
fn read_system() -> Option<Settings> {
    let key = windows_registry::CURRENT_USER
        .open(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")
        .ok()?;
    if key.get_u32("ProxyEnable").ok()? == 0 {
        return None;
    }
    Some(windows_settings(
        &key.get_string("ProxyServer").ok()?,
        &key.get_string("ProxyOverride").unwrap_or_default(),
    ))
}

#[cfg(any(windows, test))]
fn windows_settings(server: &str, exceptions: &str) -> Settings {
    let mut settings = Settings::default();
    for part in server.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        if let Some((scheme, address)) = part.split_once('=') {
            let address = address.trim();
            if address.is_empty() {
                continue;
            }
            match scheme.trim().to_ascii_lowercase().as_str() {
                "http" => settings.http = Some(address.into()),
                "https" => settings.https = Some(address.into()),
                _ => {}
            }
        } else {
            settings.http = Some(part.into());
            settings.https = Some(part.into());
        }
    }
    settings.bypass = exceptions
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    settings
}

#[cfg(not(any(windows, target_os = "macos")))]
fn read_system() -> Option<Settings> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn system_bypass_networks() {
        assert_eq!(
            ipv4_bypass("192.168.*.*").as_deref(),
            Some("192.168.0.0/16")
        );
        assert_eq!(ipv4_bypass("10.*").as_deref(), Some("10.0.0.0/8"));
        assert_eq!(ipv4_bypass("169.254/16").as_deref(), Some("169.254.0.0/16"));
        assert_eq!(ipv4_bypass("*.example.org"), None);
    }

    #[test]
    fn windows_shared_and_per_protocol_settings() {
        let shared = windows_settings("127.0.0.1:8080", "*.example.org; <local>;");
        assert_eq!(shared.http.as_deref(), Some("127.0.0.1:8080"));
        assert_eq!(shared.https, shared.http);
        assert_eq!(shared.bypass, ["*.example.org", "<local>"]);
        let split = windows_settings("http=a:80; HTTPS=b:81;socks=c:82", "");
        assert_eq!(split.http.as_deref(), Some("a:80"));
        assert_eq!(split.https.as_deref(), Some("b:81"));
        assert!(windows_settings("http=a:80", "").https.is_none());
    }

    #[tokio::test]
    async fn same_destination_tracks_proxy_switch_bypass_and_disable() {
        let pool = DynamicClient::default();
        let direct = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let a = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let b = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = direct.local_addr().unwrap();
        let url = format!("http://test.invalid:{}/image", origin.port());
        let proxy = |listener: &TcpListener, bypass: &str| {
            Route::System(windows_settings(
                &listener.local_addr().unwrap().to_string(),
                bypass,
            ))
        };
        for (route, expected) in [
            (Route::Direct, &direct),
            (proxy(&a, ""), &a),
            (proxy(&b, ""), &b),
            (proxy(&b, "test.invalid"), &direct),
            (proxy(&a, ""), &a),
            (Route::Direct, &direct),
        ] {
            let client = pool
                .for_route(route, || {
                    Client::builder()
                        .resolve("test.invalid", origin)
                        .timeout(std::time::Duration::from_secs(2))
                })
                .unwrap();
            let serve = async {
                let (mut socket, _) = expected.accept().await.unwrap();
                let mut buf = [0; 1024];
                let n = socket.read(&mut buf).await.unwrap();
                let prefix = if expected.local_addr().unwrap() == origin {
                    "GET /image "
                } else {
                    "GET http://test.invalid:"
                };
                assert!(buf[..n].starts_with(prefix.as_bytes()));
                socket
                    .write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
                    .await
                    .unwrap();
                socket
            };
            let (resp, _socket) = tokio::time::timeout(std::time::Duration::from_secs(3), async {
                tokio::join!(client.get(&url).send(), serve)
            })
            .await
            .unwrap();
            assert_eq!(resp.unwrap().status(), 204);
        }
        pool.for_route(Route::Direct, || {
            panic!("unchanged route rebuilt the client")
        })
        .unwrap();
    }
}
