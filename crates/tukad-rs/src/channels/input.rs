use super::*;
use tuka_channels::{field, id, weixin::Bot};
use tuka_store::queue::channels::Route;
use tuka_tools::attachments::{Upload, inbound_file};
const FAILED: &str = "附件读取失败，未发送本条消息。请重新发送。";
fn with_media(item: &Value) -> bool {
    let key = match item["type"].as_i64() {
        Some(2) => "image_item",
        Some(3) => "voice_item",
        Some(4) => "file_item",
        Some(5) => "video_item",
        _ => return false,
    };
    let media = &item[key]["media"];
    !field(media, "full_url").is_empty() || !field(media, "encrypt_query_param").is_empty()
}
fn quote_key(r: &Route, id: &str) -> String {
    format!("{}\0{}\0{id}", r.account, r.peer)
}
impl Host {
    fn quote(&self, route: &Route, items: &[Value]) -> Option<String> {
        for item in items {
            let r = &item["ref_msg"];
            if !r.is_object() {
                continue;
            }
            let m = &r["message_item"];
            let mut parts: Vec<_> = [
                field(r, "title"),
                field(&m["text_item"], "text"),
                field(&m["voice_item"], "text"),
            ]
            .into_iter()
            .filter(|x| !x.is_empty())
            .map(str::to_owned)
            .collect();
            if parts.is_empty()
                && let Some((_, v)) = self
                    .channels
                    .quotes
                    .lock()
                    .ok()?
                    .iter()
                    .rev()
                    .find(|(k, _)| k == &quote_key(route, &id(r, "svr_id")))
            {
                parts.push(v.clone())
            }
            if !parts.is_empty() {
                return Some(format!("[引用消息：{}]", parts.join(" | ")));
            }
        }
        None
    }
    pub(super) fn channel_local(&self, sid: &str) -> Result<Local> {
        if sid.is_empty() {
            Ok(self.live_local())
        } else {
            self.for_session(sid, self.live_local())
        }
    }
    pub(super) async fn channel_image(
        self: &Arc<Self>,
        name: &'static str,
        bytes: Vec<u8>,
    ) -> Result<Value> {
        if bytes.len() > 10 << 20 {
            return Err(Error::Input);
        }
        let _guard = self.uploads.acquire().await.map_err(|_| Error::Cancelled)?;
        let host = self.clone();
        tokio::task::spawn_blocking(move || {
            let upload = Upload::parse(name, bytes)?;
            if !upload.mime.starts_with("image/") {
                return Err(Error::Input);
            }
            let object = host.save_upload(upload)?;
            Ok(json!({"name":object.name,"mimeType":object.mime,"url":object.url}))
        })
        .await
        .map_err(|_| Error::Storage)?
    }
    pub(super) async fn weixin_input(
        self: &Arc<Self>,
        bot: &Bot,
        route: &mut Route,
        sid: &str,
        items: &[Value],
        body: &str,
    ) -> std::result::Result<Value, &'static str> {
        let mut parts: Vec<_> = self.quote(route, items).into_iter().collect();
        let mut media_note = String::new();
        let mut images = Vec::new();
        let direct = [2, 5, 4, 3].into_iter().find_map(|kind| {
            items.iter().find(|i| {
                i["type"] == kind
                    && (kind != 3 || field(&i["voice_item"], "text").is_empty())
                    && with_media(i)
            })
        });
        let reference = items
            .iter()
            .filter(|i| i["type"] == 1)
            .map(|i| &i["ref_msg"]["message_item"])
            .find(|i| with_media(i));
        if let Some(item) = direct.or(reference) {
            let label = if direct.is_some() {
                "附件"
            } else {
                "引用附件"
            };
            let kind = item["type"].as_u64().ok_or(FAILED)?;
            let info = &item[match kind {
                2 => "image_item",
                3 => "voice_item",
                4 => "file_item",
                _ => "video_item",
            }];
            if kind == 2 {
                let data = bot
                    .download(&info["media"], field(info, "aeskey"), 10 << 20)
                    .await
                    .map_err(|_| FAILED)?;
                images.push(
                    self.channel_image("weixin-image", data)
                        .await
                        .map_err(|_| FAILED)?,
                );
                media_note = "[图片]".into();
            } else if kind != 3 || field(info, "text").is_empty() {
                let data = bot
                    .download(&info["media"], "", 25 << 20)
                    .await
                    .map_err(|_| FAILED)?;
                let name = match kind {
                    3 => "weixin-voice.silk",
                    4 => field(info, "file_name"),
                    _ => "weixin-video.mp4",
                };
                let base = std::path::Path::new(name)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("attachment.bin")
                    .replace(['\\', '/', '\0'], "_");
                let key = Sha256::digest(format!("{}\0{}", route.account, route.source_id));
                let prefix: String = key[..16].iter().map(|x| format!("{x:02x}")).collect();
                let path = format!("media/weixin-inbound/{prefix}-{base}");
                let digest = format!("{:x}", Sha256::digest(&data));
                let local = self.channel_local(sid).map_err(|_| FAILED)?;
                let (file, hash) = (path.clone(), digest.clone());
                tokio::task::spawn_blocking(move || {
                    inbound_file(
                        &local.sources.roots,
                        &local.sources.denied,
                        &file,
                        Some(&data),
                        &hash,
                        25 << 20,
                    )
                })
                .await
                .map_err(|_| FAILED)?
                .map_err(|_| FAILED)?;
                route.workspace_file = path.clone();
                route.file_digest = digest;
                let name = if name.is_empty() {
                    path.rsplit('/').next().unwrap_or_default()
                } else {
                    name
                };
                media_note = match kind {
                    3 => "[语音]".into(),
                    4 => format!("[文件: {name}]"),
                    _ => "[视频]".into(),
                };
                parts.push(match kind{
                    3=>format!("用户发送了一段语音（未附带转写文本），原始文件已保存至 `{path}`。"),
                    4=>format!("用户发送了{label}「{name}」，已保存至工作区 `{path}`，如有需要请用文件工具查看。"),
                    _=>format!("用户发送了{label}视频文件，已保存至 `{path}`。")
                });
            }
        }
        if !body.is_empty() {
            parts.push(body.to_owned())
        }
        let prompt = parts.join("\n\n");
        if prompt.is_empty() && images.is_empty() {
            return Err("暂时无法识别这条消息，请发送文本、图片或文件。");
        }
        if prompt.len() > 64 << 10 {
            return Err("消息过长，请缩短到 64 KiB 以内后重试。");
        }
        if let Ok(mut cache) = self.channels.quotes.lock() {
            if cache.len() >= 500 {
                cache.pop_front();
            }
            cache.push_back((
                quote_key(route, &route.source_id),
                if body.is_empty() {
                    media_note
                } else {
                    body.to_owned()
                },
            ));
        }
        Ok(json!({"message":prompt,"images":images}))
    }
}
impl Host {
    /// A Markdown image can refer to an attachment, a remote URL or a file.
    /// The public image endpoint never accepts arbitrary local file paths.
    pub(super) async fn outgoing_image(&self, sid: &str, raw: &str) -> Result<Vec<u8>> {
        let raw = raw.trim();
        let lower = raw.to_ascii_lowercase();
        if tuka_store::media::reference(raw).is_some()
            || lower.starts_with("https://")
            || lower.starts_with("http://")
        {
            return self.image(raw, 0).await.map(|img| img.bytes);
        }
        if raw.is_empty() || raw.starts_with("/api/chat/media/") || raw.contains('\0') {
            return Err(Error::Input);
        }
        let path = if lower.starts_with("file://") {
            let u = url::Url::parse(raw).map_err(|_| Error::Input)?;
            if u.host_str()
                .is_some_and(|host| !host.eq_ignore_ascii_case("localhost"))
                || !u.username().is_empty()
                || u.password().is_some()
            {
                return Err(Error::Denied);
            }
            u.to_file_path().map_err(|_| Error::Input)?
        } else {
            std::path::PathBuf::from(raw)
        };
        let raw = path.to_str().ok_or(Error::Input)?;
        if raw.starts_with("//")
            || raw.starts_with(r"\\")
            || (!path.is_absolute() && url::Url::parse(raw).is_ok())
        {
            return Err(Error::Denied);
        }
        let shot = self.local.controllers.evidence(raw);
        let scope = self.runs.queue.scope(sid);
        let local = self.channel_local(sid)?;
        tokio::task::spawn_blocking(move || {
            if let Some(shot) = shot {
                if !shot.belongs_to(&scope) {
                    return Err(Error::Denied);
                }
                let (_, data) = shot.read()?;
                return Ok(data);
            }
            Upload::channel_image(&local.sources, path.to_str().ok_or(Error::Input)?)
        })
        .await
        .map_err(|_| Error::Storage)?
    }
}
