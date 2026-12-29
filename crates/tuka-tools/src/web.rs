//! Anonymous fetch and explicitly configured search are separate transports.
//! A model cannot supply a header, a proxy, a credential or a search endpoint.
mod extract;
mod search;
use chrono::Utc;
use ipnet::IpNet;
use reqwest::{Client, Url, header, redirect};
pub use search::WebSearch;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashSet, VecDeque},
    io::Read,
    net::IpAddr,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use tuka_runtime::{Tool, ToolContext, ToolResult, async_trait};

type Result<T> = std::result::Result<T, &'static str>;
const WIRE: usize = 10 << 20;
const DECODED: usize = 16 << 20;
const CACHE_BYTES: usize = 24 << 20;
const TIMEOUT: Duration = Duration::from_secs(30);

// Keep aligned with the reserved address ranges in tools/url_security.go.
fn public(ip: IpAddr) -> bool {
    static BLOCK: OnceLock<Vec<IpNet>> = OnceLock::new();
    !BLOCK.get_or_init(||"0.0.0.0/8 10.0.0.0/8 100.64.0.0/10 127.0.0.0/8 169.254.0.0/16 172.16.0.0/12 192.0.0.0/24 192.0.2.0/24 192.31.196.0/24 192.52.193.0/24 192.88.99.0/24 192.168.0.0/16 192.175.48.0/24 198.18.0.0/15 198.51.100.0/24 203.0.113.0/24 224.0.0.0/4 240.0.0.0/4 ::/96 ::ffff:0:0/96 64:ff9b::/96 64:ff9b:1::/48 100::/64 2001::/23 2001:db8::/32 2002::/16 3fff::/20 5f00::/16 fc00::/7 fec0::/10 fe80::/10 ff00::/8".split_ascii_whitespace().map(|s|s.parse().unwrap()).collect()).iter().any(|p|p.contains(&ip))
}

fn validate(raw: &str, base: Option<&Url>) -> Result<Url> {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > 4096 || raw.chars().any(char::is_control) || raw.contains('\\')
    {
        return Err("invalid URL");
    }
    let mut url = Url::options()
        .base_url(base)
        .parse(raw)
        .map_err(|_| "invalid URL")?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port() == Some(0)
        || url.as_str().len() > 4096
    {
        return Err("anonymous public HTTP(S) URL required");
    }
    if base.is_some_and(|b| b.scheme() == "https" && url.scheme() != "https") {
        return Err("HTTPS downgrade denied");
    }
    let host = url.host_str().ok_or("missing host")?.trim_end_matches('.');
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        if !public(ip) {
            return Err("non-public address");
        }
    } else if host.len() > 253
        || !host.contains('.')
        || host.split('.').any(|p| {
            p.is_empty()
                || p.len() > 63
                || p.starts_with('-')
                || p.ends_with('-')
                || !p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        || [
            ".localhost",
            ".local",
            ".localdomain",
            ".internal",
            ".home",
            ".lan",
        ]
        .iter()
        .any(|s| host.ends_with(s))
    {
        return Err("non-public hostname");
    }
    url.set_fragment(None);
    Ok(url)
}

/// System proxy configuration is inherited from the trusted host. Direct
/// connections use only the validated set. A proxy owns its outbound DNS.
async fn get(url: &Url, image: bool) -> Result<reqwest::Response> {
    let host = url
        .host_str()
        .ok_or("missing host")?
        .trim_matches(['[', ']']);
    let port = url.port_or_known_default().ok_or("missing port")?;
    let addresses: Vec<_> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|_| "DNS failure")?
        .collect();
    if addresses.is_empty() || addresses.iter().any(|a| !public(a.ip())) {
        return Err("DNS not exclusively public");
    }
    let client = tuka_host::proxy::configure(Client::builder())
        .await
        .redirect(redirect::Policy::none())
        .no_gzip()
        .resolve_to_addrs(host, &addresses)
        .connect_timeout(Duration::from_secs(6))
        .timeout(TIMEOUT)
        .build()
        .map_err(|_| "transport configuration")?;
    client
        .get(url.clone())
        .header(header::ACCEPT_ENCODING, "gzip")
        .header(
            header::USER_AGENT,
            if image {
                "Mozilla/5.0 (compatible; TukaImageProxy/1.0)"
            } else {
                "Tuka/1.0"
            },
        )
        .header(
            header::ACCEPT,
            if image {
                "image/webp,image/png,image/jpeg,image/gif;q=0.9,*/*;q=0.5"
            } else {
                "*/*"
            },
        )
        .send()
        .await
        .map_err(|_| "fetch failed")
}

fn header_text(h: &header::HeaderMap, key: header::HeaderName) -> &str {
    h.get(key).and_then(|v| v.to_str().ok()).unwrap_or_default()
}
fn ttl(h: &header::HeaderMap) -> Duration {
    let mut secs = 900u64;
    for raw in h.get_all(header::CACHE_CONTROL) {
        for item in raw.to_str().unwrap_or("no-store").split(',') {
            let (name, v) = item.split_once('=').unwrap_or((item, ""));
            match name.trim().to_ascii_lowercase().as_str() {
                "no-store" | "no-cache" | "private" => return Duration::ZERO,
                "max-age" => secs = secs.min(v.trim_matches([' ', '"']).parse().unwrap_or(0)),
                _ => (),
            }
        }
    }
    Duration::from_secs(secs.saturating_sub(header_text(h, header::AGE).parse().unwrap_or(0)))
}

async fn bounded(mut r: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    if r.content_length().is_some_and(|l| l > limit as u64) {
        return Err("response exceeds byte limit");
    }
    while let Some(chunk) = r.chunk().await.map_err(|_| "incomplete response")? {
        if data.len() + chunk.len() > limit {
            return Err("response exceeds byte limit");
        }
        data.extend_from_slice(&chunk)
    }
    Ok(data)
}
fn decode(data: Vec<u8>, encoding: &str) -> Result<Vec<u8>> {
    match encoding.trim().to_ascii_lowercase().as_str() {
        "" | "identity" => Ok(data),
        "gzip" => {
            let mut out = vec![];
            flate2::read::MultiGzDecoder::new(data.as_slice())
                .take(DECODED as u64 + 1)
                .read_to_end(&mut out)
                .map_err(|_| "gzip decode failed")?;
            if out.len() > DECODED {
                return Err("decoded content exceeds byte limit");
            }
            Ok(out)
        }
        _ => Err("unsupported content encoding"),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    url: String,
    #[serde(default)]
    offset: usize,
    #[serde(default)]
    refresh: bool,
    #[serde(default)]
    extract_mode: String,
    max_chars: Option<usize>,
}
struct Page {
    requested: Url,
    mode: bool,
    expiry: Instant,
    text: String,
    meta: Value,
}
impl Page {
    fn slice(&self, offset: usize, max: usize, cache: bool) -> Result<Value> {
        let total = self.text.chars().count();
        if offset > total {
            return Err("offset exceeds extracted text length");
        }
        let content: String = self.text.chars().skip(offset).take(max).collect();
        let mut out = self.meta.clone();
        out["total_chars"] = json!(total);
        out["offset"] = json!(offset);
        out["truncated"] = json!(offset + max < total);
        if offset + max < total {
            out["truncation_reason"] = json!("max_chars");
            out["next_offset"] = json!(offset + max);
        }
        if cache {
            out["from_cache"] = json!(true)
        }
        out["content_sha256"] = json!(format!("{:x}", Sha256::digest(content.as_bytes())));
        out["content"] = Value::String(content);
        Ok(out)
    }
}

/// Exact origins granted by the operator. Empty by default, including for
/// model-supplied inspect_image URLs. Every redirect obtains a fresh grant.
#[derive(Clone, Default)]
pub struct Web {
    origins: HashSet<String>,
    desktop: bool,
    cache: Arc<Mutex<VecDeque<Arc<Page>>>>,
}
impl Web {
    /// Desktop policy allows anonymous public URLs. Validate each redirect
    /// and resolve only public addresses, including when using a system proxy.
    pub fn desktop() -> Self {
        Self {
            desktop: true,
            ..Default::default()
        }
    }
    pub fn new(origins: &[String]) -> tuka_runtime::Result<Self> {
        let mut web = Self::default();
        for raw in origins {
            let url = validate(raw, None).map_err(|_| tuka_runtime::Error::Config)?;
            if url.path() != "/" || url.query().is_some() || raw.contains('#') {
                return Err(tuka_runtime::Error::Config);
            }
            web.origins.insert(url.origin().ascii_serialization());
        }
        Ok(web)
    }
    async fn download(
        &self,
        requested: &Url,
        mode: bool,
        image: bool,
    ) -> Result<(Option<Page>, Vec<u8>)> {
        let mut url = requested.clone();
        let mut visited = HashSet::new();
        let mut redirects = vec![];
        let mut lifetime = Duration::from_secs(900);
        for _ in 0..=10 {
            if !self.desktop && !self.origins.contains(&url.origin().ascii_serialization()) {
                return Err("origin not granted");
            }
            if !visited.insert(url.clone()) {
                return Err("redirect loop");
            }
            let response = get(&url, image).await?;
            let status = response.status();
            let h = response.headers();
            lifetime = lifetime.min(ttl(h));
            if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
                let next = validate(header_text(h, header::LOCATION), Some(&url))?;
                redirects.push(json!({"kind":"http","from":url.as_str(),"to":next.as_str(),"status_code":status.as_u16()}));
                url = next;
                continue;
            }
            if !status.is_success() {
                return Err("origin denied access or unavailable");
            }
            let ty = header_text(h, header::CONTENT_TYPE).to_owned();
            let encoding = header_text(h, header::CONTENT_ENCODING).to_owned();
            let data = bounded(response, WIRE).await?;
            let data = decode(data, &encoding)?;
            if image {
                if data.len() > WIRE {
                    return Err("image exceeds byte limit");
                }
                return Ok((None, data));
            }
            let base = url.clone();
            let extracted =
                tokio::task::spawn_blocking(move || extract::page(data, &ty, &base, mode))
                    .await
                    .map_err(|_| "extraction failed")??;
            if let Some(target) = extracted.redirect {
                let next = validate(&target, Some(&url))?;
                redirects
                    .push(json!({"kind":"meta_refresh","from":url.as_str(),"to":next.as_str()}));
                url = next;
                continue;
            }
            if extracted.body.is_empty() {
                return Err("page contains no extractable text");
            }
            let mut meta = json!({"requested_url":requested.as_str(),"url":url.as_str(),"status_code":status.as_u16(),"media_type":extracted.mime,
                "retrieved_at":Utc::now().to_rfc3339_opts(chrono::SecondsFormat::AutoSi,true)});
            if !extracted.title.is_empty() {
                meta["title"] = json!(extracted.title)
            }
            if !redirects.is_empty() {
                meta["redirects"] = json!(redirects)
            }
            return Ok((
                Some(Page {
                    requested: requested.clone(),
                    mode,
                    expiry: Instant::now() + lifetime,
                    text: extracted.body,
                    meta,
                }),
                vec![],
            ));
        }
        Err("redirect limit exceeded")
    }
    pub async fn image(&self, raw: &str) -> Result<Vec<u8>> {
        let url = validate(raw, None)?;
        Ok(
            tokio::time::timeout(TIMEOUT, self.download(&url, false, true))
                .await
                .map_err(|_| "image timeout")??
                .1,
        )
    }
    async fn fetch(&self, input: Input) -> Result<Value> {
        let url = validate(&input.url, None)?;
        let mode = match input.extract_mode.trim().to_ascii_lowercase().as_str() {
            "" | "markdown" => true,
            "text" => false,
            _ => return Err("invalid extract_mode"),
        };
        let max = input.max_chars.unwrap_or(50000);
        if !(1..=200000).contains(&max) {
            return Err("invalid max_chars");
        }
        let found = {
            let mut cache = self.cache.lock().map_err(|_| "cache unavailable")?;
            cache.retain(|p| p.expiry > Instant::now() && (!input.refresh || p.requested != url));
            cache
                .iter()
                .rev()
                .find(|p| p.requested == url && p.mode == mode)
                .cloned()
        };
        if let Some(page) = found {
            return page.slice(input.offset, max, true);
        }
        let page = self
            .download(&url, mode, false)
            .await?
            .0
            .ok_or("missing page")?;
        let out = page.slice(input.offset, max, false)?;
        if page.expiry > Instant::now() && page.text.len() <= CACHE_BYTES {
            let mut cache = self.cache.lock().map_err(|_| "cache unavailable")?;
            cache.retain(|p| p.requested != url || p.mode != mode);
            let mut bytes = cache.iter().map(|p| p.text.len()).sum::<usize>() + page.text.len();
            while cache.len() >= 128 || bytes > CACHE_BYTES {
                if let Some(p) = cache.pop_front() {
                    bytes -= p.text.len()
                } else {
                    break;
                }
            }
            cache.push_back(Arc::new(page))
        }
        Ok(out)
    }
}
#[async_trait]
impl Tool for Web {
    async fn invoke(&self, ctx: &ToolContext<'_>) -> ToolResult {
        let Ok(input) = serde_json::from_str(&ctx.call.arguments) else {
            return ToolResult::error("invalid web_fetch input");
        };
        let r = tokio::select! {biased;_=ctx.run.cancel.cancelled()=>Err("cancelled"),r=tokio::time::timeout(TIMEOUT,self.fetch(input))=>r.unwrap_or(Err("fetch timeout"))};
        r.map_or_else(ToolResult::error, ToolResult::json)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn anonymous_origin_and_unicode_paging() {
        for raw in [
            "https://user:pass@host.test/",
            "http://127.1",
            "http://[::ffff:7f00:1]",
            "http://machine.local",
            "file:///etc/passwd",
        ] {
            assert!(validate(raw, None).is_err());
        }
        let url = validate("https://docs.example/a/index#top", None).unwrap();
        assert!(validate("http://docs.example", Some(&url)).is_err());
        let html = "<html><title>title</title><body><p>中文<a href='next'>link</a><img alt='a' src='/a.jpg'></p><script>private</script></body></html>";
        let data = extract::page(html.as_bytes().to_vec(), "text/html", &url, true).unwrap();
        assert_eq!(data.title, "title");
        assert_eq!(
            data.body,
            "中文[link](https://docs.example/a/next)![a](https://docs.example/a.jpg)"
        );
        let page = Page {
            requested: url,
            mode: true,
            expiry: Instant::now(),
            text: data.body,
            meta: json!({}),
        };
        let receipt = page.slice(1, 1, true).unwrap();
        assert_eq!(receipt["content"], "文");
        assert_eq!(receipt["next_offset"], 2);
        assert_eq!(receipt["from_cache"], true);
    }
}
