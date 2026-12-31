use super::*;
use axum::{
    extract::{FromRequest, Multipart},
    http::HeaderMap,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use tuka_runtime::message::Media;
use tuka_store::media::{Object, reference};
use tuka_tools::attachments::{Upload, document_type, image_header, valid_name};

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
struct Attachment {
    name: String,
    mime_type: String,
    url: String,
    data: String,
}

impl Attachment {
    fn parse(value: Value, image: bool) -> Result<Self> {
        let mut a: Self = serde_json::from_value(value).map_err(|_| Error::Input)?;
        a.name = match a.name.trim() {
            name if valid_name(name) => name.to_owned(),
            _ if image => "image".into(),
            _ => return Err(Error::Input),
        };
        a.mime_type = a.mime_type.trim().to_owned();
        if image != a.mime_type.starts_with("image/")
            || !image && document_type(&a.name) != Some(a.mime_type.as_str())
        {
            return Err(Error::Input);
        }
        Ok(a)
    }
}

fn account_image(info: &Object, total: &mut usize) -> Result<()> {
    *total += info.size;
    if info.size > 10 << 20 || *total > 20 << 20 {
        return Err(Error::Input);
    }
    Ok(())
}

impl Host {
    pub(crate) fn save_upload(&self, upload: Upload) -> Result<Object> {
        let Upload {
            name,
            mime,
            width,
            height,
            bytes,
        } = upload;
        if mime.starts_with("image/") && bytes.len() > 10 << 20 {
            return Err(Error::Input);
        }
        self.store.save_media(
            APP,
            self.runs.queue.owner(),
            Object {
                name,
                mime,
                width,
                height,
                created_at: view::stamp(tuka_store::queue::now_ms()),
                ..Default::default()
            },
            &bytes,
        )
    }

    pub(super) async fn normalize_uploads(
        self: &Arc<Self>,
        mut input: Value,
        local: &Local,
    ) -> Result<(Value, usize)> {
        let mut count = 0;
        for (key, allowed) in [("images", local.images), ("files", local.files)] {
            if input[key].is_null() {
                continue;
            }
            let items = input[key].as_array().ok_or(Error::Input)?;
            if !items.is_empty() && !allowed && self.profiles().settings.is_none() {
                return Err(Error::Unsupported);
            }
            count += items.len()
        }
        if count == 0 {
            return if !input["message"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .is_empty()
            {
                Ok((input, 0))
            } else {
                Err(Error::Input)
            };
        }
        if count > 4 {
            return Err(Error::Input);
        }
        let slot = self
            .uploads
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::RateLimit(None))?;
        let host = self.clone();
        let max_image_dimension = local.max_image_dimension;
        tokio::task::spawn_blocking(move || {
            let _slot = slot;

            let mut total = 0;
            let mut images = 0;
            for key in ["images", "files"] {
                let image = key == "images";
                if let Some(items) = input[key].as_array_mut() {
                    for entry in items {
                        let a = Attachment::parse(entry.take(), image)?;
                        let name = a.name.as_str();
                        let mime = a.mime_type.as_str();
                        let info = if !a.data.is_empty() {
                            if !image || !a.url.is_empty() {
                                return Err(Error::Input);
                            }
                            let raw = STANDARD.decode(a.data).map_err(|_| Error::Input)?;
                            if raw.len() > 10 << 20 {
                                return Err(Error::Input);
                            }
                            let upload = Upload::parse(name, raw)?;
                            if upload.mime != mime {
                                return Err(Error::Input);
                            }
                            host.save_upload(upload)?
                        } else {
                            let id = reference(a.url.trim()).ok_or(Error::Input)?;
                            host.store.media_info(APP, host.runs.queue.owner(), id)?
                        };
                        if info.mime != mime {
                            return Err(Error::Input);
                        }
                        total += info.size;
                        if image {
                            account_image(&info, &mut images)?;
                            if max_image_dimension
                                .is_some_and(|max| info.width.max(info.height) > max)
                            {
                                return Err(Error::Input);
                            }
                        }
                        *entry = json!({"name":name,"mimeType":mime,"url":info.url});
                    }
                }
            }
            Ok((input, total))
        })
        .await
        .map_err(|_| Error::Storage)?
    }

    /// Resolve saved references before dispatch or interrupting a live run.
    pub(crate) fn resolve_attachments(
        &self,
        input: &Value,
        local: &Local,
        direct: bool,
    ) -> Result<Vec<Media>> {
        let mut media = Vec::new();
        let mut image_bytes = 0;
        for (key, enabled) in [("images", local.images), ("files", local.files)] {
            for item in input[key].as_array().into_iter().flatten() {
                if !enabled {
                    return Err(Error::Unsupported);
                }
                // Only a direct steer bypasses upload admission. Queued items
                // (including channel inputs) already passed their own limits.
                let a: Attachment = if direct {
                    let a = Attachment::parse(item.clone(), key == "images")?;
                    if media.len() >= 4 || !a.data.is_empty() {
                        return Err(Error::Input);
                    }
                    a
                } else {
                    serde_json::from_value(item.clone()).map_err(|_| Error::Input)?
                };
                let id = reference(a.url.trim()).ok_or(Error::Input)?;
                let info = self.store.media_info(APP, self.runs.queue.owner(), id)?;
                if direct && key == "images" {
                    account_image(&info, &mut image_bytes)?;
                }
                if info.mime != a.mime_type
                    || info.mime.starts_with("image/") != (key == "images")
                    || local
                        .max_image_dimension
                        .is_some_and(|max| info.width.max(info.height) > max)
                {
                    return Err(Error::Input);
                }
                media.push(Media {
                    name: a.name,
                    mime: info.mime,
                    uri: info.uri,
                    bytes: Vec::new(),
                    processing: None,
                });
            }
        }
        Ok(media)
    }
}

pub(super) async fn upload(
    State(h): App,
    Extension(c): Extension<Caller>,
    req: Request,
) -> Reply<Response> {
    let product = h.profiles().settings.is_some();
    let slot = h
        .uploads
        .clone()
        .try_acquire_owned()
        .map_err(|_| Error::RateLimit(None))?;
    let json = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.split(';').next() == Some("application/json"));
    let (path, name, bytes) = if json {
        if !product && !h.local.managed {
            return Err(Error::Denied.into());
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Import {
            path: String,
            #[serde(default)]
            name: String,
        }
        let raw = axum::body::to_bytes(req.into_body(), 16 << 10)
            .await
            .map_err(|_| Error::Input)?;
        let import: Import = serde_json::from_slice(&raw).map_err(|_| Error::Input)?;
        (Some(import.path), import.name, Vec::new())
    } else {
        let mut form = Multipart::from_request(req, &h)
            .await
            .map_err(|_| Error::Input)?;
        let field = loop {
            let next = form
                .next_field()
                .await
                .map_err(|_| Error::Input)?
                .ok_or(Error::Input)?;
            if next.name() == Some("file") && next.file_name().is_some() {
                break next;
            }
        };
        let name = field.file_name().ok_or(Error::Input)?.to_owned();
        let bytes = field.bytes().await.map_err(|_| Error::Input)?;

        (None, name, bytes.to_vec())
    };
    let info = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let upload = match path {
            // Product listeners share the original authenticated path-import
            // contract. The explicit standalone profile still uses its roots.
            Some(path) if product && c.local => Upload::host_file(&path, &name)?,
            Some(path) if product => {
                let path = std::path::Path::new(path.trim())
                    .canonicalize()
                    .map_err(|_| Error::Input)?;
                if h.live_local()
                    .sources
                    .denied
                    .iter()
                    .any(|p| path.starts_with(p))
                {
                    return Err(Error::Denied);
                }
                Upload::host_file(path.to_str().ok_or(Error::Input)?, &name)?
            }
            Some(path) => Upload::import(
                &h.live_local().sources.roots,
                &h.live_local().sources.denied,
                &path,
            )?,
            None => Upload::parse(&name, bytes)?,
        };
        h.save_upload(upload)
    })
    .await
    .map_err(|_| Error::Storage)??;
    Ok((StatusCode::CREATED, Json(json!({"media":info}))).into_response())
}

use tuka_tools::attachments::Preview;
// Keep peak decoder memory bounded even if a client requests an entire
// gallery at once. The permit belongs to the blocking task through decode.
static PREVIEW: Semaphore = Semaphore::const_new(1);

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Download {
    w: String,
    download: u8,
}

pub(super) fn response(
    headers: HeaderMap,
    name: &str,
    preview: Preview,
    download: bool,
    etag: String,
) -> Response {
    use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
    let unchanged = headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|s| s.to_str().ok())
        .flat_map(|s| s.split(','))
        .map(str::trim)
        .any(|tag| tag == "*" || tag.strip_prefix("W/").unwrap_or(tag) == etag);
    let inline = matches!(
        preview.mime.as_str(),
        "image/jpeg" | "image/png" | "image/webp" | "image/gif" | "application/pdf"
    );
    let disposition = if !download && inline {
        "inline".into()
    } else {
        format!(
            "attachment; filename*=UTF-8''{}",
            utf8_percent_encode(name, NON_ALPHANUMERIC)
        )
    };
    let mut res = (
        [
            ("content-type", preview.mime),
            ("content-disposition", disposition),
            ("content-length", preview.bytes.len().to_string()),
            ("etag", etag),
            (
                "content-security-policy",
                "default-src 'none'; sandbox".into(),
            ),
            ("x-content-type-options", "nosniff".into()),
            (
                "x-image-variant",
                if preview.scaled {
                    "thumbnail"
                } else {
                    "original"
                }
                .into(),
            ),
        ],
        preview.bytes,
    )
        .into_response();
    if preview.width > 0 && preview.height > 0 {
        res.headers_mut()
            .insert("x-image-width", preview.width.into());
        res.headers_mut()
            .insert("x-image-height", preview.height.into());
    }
    if unchanged {
        *res.status_mut() = StatusCode::NOT_MODIFIED;
        res.headers_mut().remove(header::CONTENT_LENGTH);
        *res.body_mut() = axum::body::Body::empty();
    }
    res
}

pub(super) async fn workspace_file(
    sources: tuka_tools::skills::Sources,
    path: String,
    external_markdown: bool,
    w: u32,
    download: bool,
    headers: HeaderMap,
    evidence: Option<tuka_tools::control::Evidence>,
) -> Reply<Response> {
    if path.is_empty() {
        return Err(Error::Input.into());
    }
    let permit = PREVIEW.acquire().await.map_err(|_| Error::Storage)?;
    let res = tokio::task::spawn_blocking(move || -> Result<_> {
        let _permit = permit;
        let (path, bytes) = match evidence {
            Some(shot) => shot.read()?,
            None => sources.preview_file(&path, external_markdown)?,
        };
        let name = path
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or(Error::Input)?;
        let preview = Preview::open(name, bytes, if download { 0 } else { w });
        let etag = format!("\"ws-{:x}\"", Sha256::digest(&preview.bytes));
        Ok(response(headers, name, preview, download, etag))
    })
    .await
    .map_err(|_| Error::Storage)??;
    Ok(res)
}

fn local_preview(store: &Store, info: &Object, bucket: u32) -> Result<Preview> {
    let can_resize = bucket > 0
        && matches!(
            info.mime.as_str(),
            "image/jpeg" | "image/png" | "image/webp"
        )
        && (info.width == 0 || info.height == 0 || info.width.max(info.height) > bucket);
    if can_resize
        && info.width > 0
        && info.height > 0
        && let Some(bytes) = store.cached_thumbnail(info, bucket)
        && let Some((mime, w, h)) = image_header(&bytes)
        && matches!(mime, "image/jpeg" | "image/png")
        && w.max(h) == bucket
    {
        return Ok(Preview {
            bytes,
            mime: mime.into(),
            width: info.width,
            height: info.height,
            scaled: true,
        });
    }
    let bytes = store.media_bytes(APP, "local", info)?;
    let mut preview = Preview::open(&info.name, bytes, if can_resize { bucket } else { 0 });
    if preview.width != 0
        && preview.height != 0
        && (info.width, info.height) != (preview.width, preview.height)
    {
        let _ = store.save_media_dimensions(&info.id, preview.width, preview.height);
    }
    if preview.scaled {
        let _ = store.save_thumbnail(&info.id, bucket, &preview.mime, &preview.bytes);
    } else {
        preview.mime = info.mime.clone();
        if preview.width == 0 {
            (preview.width, preview.height) = (info.width, info.height)
        }
    }
    Ok(preview)
}
pub(super) async fn serve(
    State(h): App,
    Path(id): Path<String>,
    Query(query): Query<Download>,
    headers: HeaderMap,
) -> Reply<Response> {
    let info = h
        .store
        .media_info(APP, "local", &id)
        .map_err(|_| Failure::missing())?;
    let permit = PREVIEW.acquire().await.map_err(|_| Error::Storage)?;
    let response = tokio::task::spawn_blocking(move || -> Result<_> {
        let _permit = permit;
        let download = query.download == 1;
        let requested = query.w.trim().parse::<u32>().unwrap_or_default();
        let bucket = Preview::bucket(requested);
        let mut preview = local_preview(&h.store, &info, bucket)?;
        let etag = if preview.scaled {
            format!("\"{}-v2-w{bucket}\"", info.id)
        } else {
            // Old JPEG records may contain encoded dimensions. Let clients
            // use the original's EXIF when no scaling was performed.
            if bucket > 0 && info.mime == "image/jpeg" {
                (preview.width, preview.height) = (0, 0);
            }
            format!("\"{}\"", info.id)
        };
        let mut res = response(headers, &info.name, preview, download, etag);
        if bucket == 0 {
            for k in ["x-image-variant", "x-image-width", "x-image-height"] {
                res.headers_mut().remove(k);
            }
        }
        res.headers_mut().insert(
            header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("private, max-age=31536000, immutable"),
        );
        Ok(res)
    })
    .await
    .map_err(|_| Error::Storage)??;
    Ok(response)
}
fn sign_ticket(key: &[u8; 32], salt: &[u8; 32], exp: i64) -> String {
    use aws_lc_rs::hmac;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let mut scoped = [0; 64];
    scoped[..32].copy_from_slice(key);
    scoped[32..].copy_from_slice(salt);
    let secret = hmac::Key::new(hmac::HMAC_SHA256, &scoped);
    let tag = hmac::sign(&secret, format!("tuka-media-ticket:v1:{exp}").as_bytes());
    format!("{exp}.{}", URL_SAFE_NO_PAD.encode(tag.as_ref()))
}
pub(super) fn valid_ticket(key: &[u8; 32], salt: &[u8; 32], ticket: &str) -> bool {
    let Some(exp) = ticket
        .split_once('.')
        .and_then(|(s, _)| s.parse::<i64>().ok())
    else {
        return false;
    };
    exp >= chrono::Utc::now().timestamp()
        && bool::from(
            ticket
                .as_bytes()
                .ct_eq(sign_ticket(key, salt, exp).as_bytes()),
        )
}
pub(super) async fn ticket(State(h): App, Extension(c): Extension<Caller>) -> Reply {
    if c.paired {
        return Err(Error::Denied.into());
    }
    let key = if !c.lan {
        h.secret
    } else {
        let (key, current) = h.remote.credential().ok_or(Error::Denied)?;
        if c.lease
            .as_ref()
            .is_none_or(|l| l.cancel.is_cancelled() || l.id != current.id)
        {
            return Err(Error::Denied.into());
        }
        key
    };
    let exp = chrono::Utc::now() + chrono::Duration::minutes(15);
    Ok(Json(
        json!({"ticket":sign_ticket(&key,&h.ticket_salt,exp.timestamp()),"expiresAt":exp.to_rfc3339_opts(chrono::SecondsFormat::Secs,true)}),
    ))
}
