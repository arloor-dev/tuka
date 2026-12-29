//! Anonymous raster fetch with the same address checks as web_fetch.
//! Local content references never reach the public network.
use super::*;
use axum::http::{HeaderMap, HeaderValue};
use tokio::sync::{Mutex as AsyncMutex, Semaphore};
use tuka_store::media::{RemoteImage, reference};
use tuka_tools::attachments::Preview;

static SLOTS: Semaphore = Semaphore::const_new(4);
static FLIGHTS: [AsyncMutex<()>; 128] = [const { AsyncMutex::const_new(()) }; 128];

#[derive(Deserialize)]
pub(super) struct Target {
    #[serde(default)]
    url: String,
    w: Option<String>,
}
pub(super) async fn proxy(
    State(h): App,
    Query(target): Query<Target>,
    headers: HeaderMap,
) -> Reply<Response> {
    let raw = target.url.trim();
    if raw.is_empty() || raw.len() > 4096 {
        return Err(Failure(StatusCode::BAD_REQUEST, "invalid_argument"));
    }
    let width = target
        .w
        .as_deref()
        .and_then(|w| w.parse().ok())
        .unwrap_or_default();
    let img = h
        .image(raw, width)
        .await
        .map_err(|_| Failure(StatusCode::BAD_GATEWAY, "unavailable"))?;
    let etag = format!("\"{:.16}-w{}\"", img.sha, img.bucket);
    let preview = Preview {
        bytes: img.bytes,
        mime: img.mime,
        width: img.width,
        height: img.height,
        scaled: img.bucket != 0,
    };
    let mut response = media::response(headers, "image", preview, false, etag);
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=604800"),
    );
    Ok(response)
}

impl Host {
    pub(crate) async fn image(&self, raw: &str, width: u32) -> Result<RemoteImage> {
        let bucket = Preview::bucket(width);
        let slot = usize::from(Sha256::digest(raw)[0]) % FLIGHTS.len();
        let guard = FLIGHTS[slot].lock().await;
        let permit = SLOTS.acquire().await.map_err(|_| Error::Storage)?;
        let store = self.store.clone();
        let owner = self.runs.queue.owner().to_owned();
        let url = raw.to_owned();
        let local = reference(raw).map(str::to_owned);
        let cached = tokio::task::spawn_blocking(move || -> Result<_> {
            if let Some(id) = local {
                let obj = store.media_info(APP, &owner, &id)?;
                let bytes = store.media_bytes(APP, &owner, &obj)?;
                return Ok(Some(RemoteImage {
                    bytes,
                    mime: obj.mime,
                    width: obj.width,
                    height: obj.height,
                    sha: id,
                    stale: false,
                    bucket: 0,
                }));
            }
            store.cached_image(&url, bucket)
        })
        .await
        .map_err(|_| Error::Storage)??;
        let fresh = if cached.as_ref().is_none_or(|v| v.stale) {
            self.local.web.image(raw).await.ok()
        } else {
            None
        };
        let store = self.store.clone();
        let url = raw.to_owned();
        let result = tokio::task::spawn_blocking(move || -> Result<RemoteImage> {
            let cached = if let Some(data) = fresh {
                let img = Preview::open("", data, 0);
                if !img.mime.starts_with("image/") {
                    return Err(Error::Input);
                }
                let original = RemoteImage {
                    sha: format!("{:x}", Sha256::digest(&img.bytes)),
                    bytes: img.bytes,
                    mime: img.mime,
                    width: img.width,
                    height: img.height,
                    stale: false,
                    bucket: 0,
                };
                let _ = store.cache_image(&url, &original);
                original
            } else {
                cached.ok_or(Error::Transport)?
            };
            if cached.bucket > 0 {
                return Ok(cached);
            }
            let preview = Preview::open("", cached.bytes, width);
            if !preview.mime.starts_with("image/") {
                return Err(Error::Input);
            }
            let result = RemoteImage {
                bytes: preview.bytes,
                mime: preview.mime,
                width: preview.width,
                height: preview.height,
                sha: cached.sha,
                stale: cached.stale,
                bucket: if preview.scaled { bucket } else { 0 },
            };
            if result.bucket > 0 && reference(&url).is_none() {
                let _ = store.cache_image(&url, &result);
            }
            Ok(result)
        })
        .await
        .map_err(|_| Error::Storage)?;
        drop((guard, permit));
        result
    }
}
/// Dimension hints are transport data. Populate only the selected page
/// and leave the journal, model input and historic attachment URIs intact.
pub(super) fn local_dimensions(store: &Store, events: &mut [Value]) {
    let mut seen = std::collections::HashMap::new();
    for part in events.iter_mut().flat_map(|e| {
        e.get_mut("parts")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
    }) {
        if part["type"] != "image" {
            continue;
        }
        let Some(id) = part["url"].as_str().and_then(reference) else {
            continue;
        };
        let size = seen.entry(id.to_owned()).or_insert_with(|| {
            let info = store.media_info(APP, "local", id).ok()?;
            if info.width > 0 && info.height > 0 {
                return Some((info.width, info.height));
            }
            let bytes = store.media_header(id).ok()?;
            let (_, width, height) = tuka_tools::attachments::image_header(&bytes)?;
            let _ = store.save_media_dimensions(id, width, height);
            Some((width, height))
        });
        if let Some((width, height)) = *size {
            part["width"] = json!(width);
            part["height"] = json!(height);
        }
    }
}

pub(super) fn dimensions(store: &Store, events: &[Value]) -> Option<Value> {
    use regex::Regex;
    use std::sync::LazyLock;
    static BEGIN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"!\[(?:\\.|[^\[\]\\]|\[[^\[\]]*\])*\]\(\s*").unwrap());
    static END: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^(?:\s+(?:"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|\([^()]*\)))?\s*\)"#).unwrap()
    });
    let mut urls = std::collections::BTreeSet::new();
    'scan: for part in events
        .iter()
        .flat_map(|e| e["parts"].as_array().into_iter().flatten())
    {
        if !matches!(part["type"].as_str(), Some("text" | "thinking")) {
            continue;
        }
        let text = part["text"].as_str().unwrap_or("");
        for start in BEGIN.find_iter(text) {
            if text.as_bytes()[..start.start()]
                .iter()
                .rev()
                .take_while(|c| **c == b'\\')
                .count()
                % 2
                != 0
            {
                continue;
            }
            let tail = &text[start.end()..];
            let (url, suffix) = if let Some(quoted) = tail.strip_prefix('<') {
                let Some((dest, suffix)) = quoted.split_once('>') else {
                    continue;
                };
                if dest.contains(['\n', '\r', '<']) {
                    continue;
                }
                (dest, suffix)
            } else {
                let mut depth = 0;
                let mut chars = tail.char_indices();
                let mut end = 0;
                while let Some((n, ch)) = chars.next() {
                    if n > 4096 {
                        break;
                    }
                    match ch {
                        '(' => depth += 1,
                        ')' if depth > 0 => depth -= 1,
                        ')' | ' ' | '\t' | '\r' | '\n' => {
                            end = n;
                            break;
                        }
                        '\\' => {
                            chars.next();
                        }
                        _ => (),
                    }
                }
                if depth != 0 || end == 0 {
                    continue;
                }
                tail.split_at(end)
            };
            if url.len() <= 4096
                && url.split_once("://").is_some_and(|(s, _)| {
                    s.eq_ignore_ascii_case("https") || s.eq_ignore_ascii_case("http")
                })
                && END.is_match(suffix)
            {
                urls.insert(url.to_string());
                if urls.len() == 256 {
                    break 'scan;
                }
            }
        }
    }
    if urls.is_empty() {
        return None;
    }
    let dims = store
        .image_dimensions(&urls.into_iter().collect::<Vec<_>>())
        .ok()?;
    dims.as_object()
        .is_some_and(|d| !d.is_empty())
        .then_some(dims)
}
