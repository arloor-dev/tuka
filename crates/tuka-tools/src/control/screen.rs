use super::*;
use image::{DynamicImage, GenericImageView, ImageFormat};
use std::{collections::BTreeMap, io::Cursor, sync::Mutex};
use tempfile::TempDir;
use tuka_runtime::message::{CallId, Content, Media, Message, Role};

/// Images never become journaled tool output. A prepared image is released
/// to the next model request only after a successful tool result commit.
#[derive(Clone)]
pub struct Selected {
    pub header: String,
    pub media: Media,
}

pub(crate) const BROWSER_IMAGES: usize = 3;
const BROWSER_ROUNDS: usize = 3;

#[derive(Default)]
struct Library {
    shots: BTreeMap<PathBuf, Shot>,
    // Clocked by committed model responses, not retries, tool calls or summaries.
    round: usize,
    recent: Vec<Frame>, // oldest active use first
}

struct Frame {
    path: PathBuf,
    media: Media,
    touched: usize,
    explicit: bool,
}

impl Library {
    fn remember(&mut self, path: PathBuf, media: Media, explicit: bool) {
        self.recent.retain(|f| f.path != path);
        if self.recent.len() == BROWSER_IMAGES {
            self.recent.remove(0);
        }
        self.recent.push(Frame {
            path,
            media,
            touched: self.round,
            explicit,
        });
    }
    fn advance(&mut self) {
        self.round += 1;
        self.recent
            .retain(|f| self.round - f.touched < BROWSER_ROUNDS);
    }
}

struct Shot {
    anchor: MessageId,
    call: CallId,
    committed: bool,
    delivered: bool,
    captured_at: usize,
    // Move the already encoded pixels into the bounded window on commit.
    pending: Option<Media>,
    kind: &'static str,
    digest: [u8; 32],
    header: String,
    viewport: Option<Value>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Crop {
    path: PathBuf,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    #[serde(default)]
    coordinate_space: String,
    grid: Option<bool>,
    #[serde(skip)]
    unit: String,
}
pub(super) struct Screen {
    pub directory: PathBuf,
    _temporary: Option<TempDir>,
    pub enabled: bool,
    browser: bool,
    library: Mutex<Library>,
}
fn read(path: &Path) -> Result<(DynamicImage, [u8; 32])> {
    let mut bytes = vec![];
    regular(path, 16 << 20)?
        .take(16 << 20)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Storage)?;
    let kind = image::guess_format(&bytes).map_err(|_| Error::Input)?;
    if !matches!(kind, ImageFormat::Png | ImageFormat::Jpeg) {
        return Err(Error::Unsupported);
    }
    Ok((
        crate::vision::decode(&bytes, kind).map_err(|_| Error::Input)?,
        Sha256::digest(&bytes).into(),
    ))
}

impl Shot {
    fn image(&self, path: &Path) -> Result<DynamicImage> {
        if !self.committed {
            return Err(Error::Denied);
        }
        let (image, digest) = read(path)?;
        if digest != self.digest {
            return Err(Error::Conflict);
        }
        Ok(image)
    }
    fn browser_header(&self, round: usize) -> String {
        let when = match round - self.captured_at {
            0 => "just captured".to_owned(),
            1 => "historical, 1 turn ago".to_owned(),
            age => format!("historical, {age} turns ago"),
        };
        format!("[{} — {when}]{}", self.kind, self.header)
    }
    fn prepare(&self, path: &Path) -> Result<Selected> {
        let mut media = crate::vision::encoded(&self.image(path)?, 1600)
            .map_err(|_| Error::Storage)?
            .0;
        media.name = path
            .file_name()
            .ok_or(Error::Input)?
            .to_string_lossy()
            .into_owned();
        Ok(Selected {
            media,
            header: format!(
                "[Ephemeral {} — visible only on this turn]{}Note: This image is attached only for this turn to preserve prompt cache. Record key visual findings/coordinates in your response or tool arguments; call crop_screenshot to zoom into small icons/handles with a coordinate grid.",
                self.kind, self.header
            ),
        })
    }
}
impl Screen {
    pub fn new(device: Device, enabled: bool, managed: Option<PathBuf>) -> Result<Self> {
        let browser = device == Device::Browser && enabled;
        if let Some(directory) = managed {
            return Ok(Self {
                directory,
                _temporary: None,
                enabled,
                browser,
                library: Mutex::default(),
            });
        }
        let directory = tempfile::Builder::new()
            .prefix("tuka-controller-")
            .tempdir()
            .map_err(|_| Error::Storage)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))
                .map_err(|_| Error::Storage)?;
        }
        Ok(Self {
            directory: directory.path().to_path_buf(),
            _temporary: Some(directory),
            enabled,
            browser,
            library: Mutex::default(),
        })
    }
    pub fn path(&self, kind: &str) -> Result<PathBuf> {
        let i = self.library.lock().map_err(|_| Error::Storage)?.shots.len();
        if i >= 64 && self._temporary.is_some() {
            return Err(Error::Denied);
        }
        let path = self
            .directory
            .canonicalize()
            .map_err(|_| Error::Storage)?
            .join(format!("{kind}-{}.png", i + 1));
        if path.try_exists().map_err(|_| Error::Storage)? {
            return Err(Error::Conflict);
        }
        Ok(path)
    }
    pub fn record(&self, ctx: &ToolContext<'_>, path: &Path) -> Result<(u32, u32)> {
        self.save(ctx, path, None, None, "")
    }
    pub fn save(
        &self,
        ctx: &ToolContext<'_>,
        path: &Path,
        crop: Option<&Crop>,
        viewport: Option<Value>,
        label: &str,
    ) -> Result<(u32, u32)> {
        let (image, digest) = read(path)?;
        let (w, h) = image.dimensions();
        let (mut media, sw, sh) =
            crate::vision::encoded(&image, 1600).map_err(|_| Error::Storage)?;
        media.name = path
            .file_name()
            .ok_or(Error::Input)?
            .to_string_lossy()
            .into_owned();
        let header = if let Some(c) = crop {
            let (x, y, w, h) = (c.x, c.y, c.width, c.height);
            let unit = if c.unit.is_empty() {
                "source image px"
            } else {
                &c.unit
            };
            let mut text = format!(
                " (zoomed crop)\npath: {}\ncrop ({unit}): x={x}, y={y}, width={w}, height={h} (range x:[{x}..{}], y:[{y}..{}])\n",
                path.display(),
                x + w,
                y + h
            );
            if c.grid.unwrap_or(true) {
                text.push_str("grid: overlaid in the coordinate system above\n")
            }
            text
        } else {
            let mut text = String::new();
            if !label.is_empty() {
                text.push_str(&format!(" ({label})"));
            }
            text.push_str(&format!("\npath: {}\n", path.display()));
            if let Some(vp) = &viewport {
                let (vw, vh) = (&vp["width"], &vp["height"]);
                let unit = vp["coordinate_unit"].as_str().unwrap_or("CSS viewport px");
                let dpr = vp["device_pixel_ratio"].as_f64().unwrap_or(1.);
                text.push_str(&format!("viewport ({unit}): {vw}x{vh} (scroll={},{}, dpr={dpr:.2}); image pixels={w}x{h} -> sent={sw}x{sh}.",vp["scroll_x"],vp["scroll_y"]));
                if vp["coordinate_mapped"] == true {
                    text.push_str(&format!(" When clicking/dragging by coordinates, use {unit} in [0..{vw}] x [0..{vh}]."))
                }
                text.push('\n')
            } else {
                text.push_str(&format!("image pixels: {w}x{h} -> sent={sw}x{sh}.\n"))
            }
            text
        };
        let mut library = self.library.lock().map_err(|_| Error::Storage)?;
        // A fresh crop of an old page is still an observation of the old page.
        let captured_at = crop
            .and_then(|c| library.shots.get(&c.path))
            .map_or(library.round, |source| source.captured_at);
        let shot = Shot {
            anchor: ctx.anchor.clone(),
            call: ctx.call.id.clone(),
            committed: false,
            delivered: false,
            captured_at,
            pending: self.browser.then_some(media),
            kind: if crop.is_some() {
                "Zoomed Screenshot"
            } else {
                "Screenshot"
            },
            digest,
            viewport,
            header,
        };
        library.shots.insert(path.into(), shot);
        Ok(if crop.is_some() { (sw, sh) } else { (w, h) })
    }
    pub fn confirm(&self, anchor: &MessageId, output: &Output) {
        if let Ok(mut library) = self.library.lock()
            && let Some((path, shot)) = library
                .shots
                .iter_mut()
                .find(|(_, s)| &s.anchor == anchor && s.call == output.id)
        {
            let pending = shot.pending.take();
            if output.aborted {
                return;
            }
            shot.committed = true;
            if let Some(media) = pending {
                let path = path.clone();
                library.remember(path, media, false);
            }
        }
    }
    pub fn advance(&self) {
        if let Ok(mut library) = self.library.lock() {
            library.advance();
        }
    }
    pub fn inject(&self, tail: &mut Tail, used: usize) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        let mut library = self.library.lock().map_err(|_| Error::Storage)?;
        if self.browser {
            let mut blocks = vec![];
            // Vision has already supplied explicitly requested images, in user order.
            let available = BROWSER_IMAGES.saturating_sub(used);
            let auto = library
                .recent
                .iter()
                .filter(|f| !(f.explicit && f.touched == library.round));
            for frame in auto.rev().take(available) {
                let shot = &library.shots[&frame.path];
                blocks.push(Content::Text(shot.browser_header(library.round)).into());
                blocks.push(Content::Media(frame.media.clone()).into());
            }
            if !blocks.is_empty() {
                tail.push(Message {
                    role: Role::User,
                    blocks,
                })?;
            }
            return Ok(());
        }
        let limit = 2usize.saturating_sub(used);
        let shots = &mut library.shots;
        let mut fresh = vec![];
        for (path, shot) in shots.iter_mut() {
            if shot.committed && !shot.delivered {
                shot.delivered = true;
                let number = path
                    .file_stem()
                    .and_then(|v| v.to_str())
                    .and_then(|s| s.split_once('-'))
                    .and_then(|(_, n)| n.parse::<usize>().ok())
                    .unwrap_or(0);
                fresh.push((number, path, shot))
            }
        }
        fresh.sort_by_key(|(k, _, _)| *k);
        let mut blocks = vec![];
        for (_, path, shot) in fresh.into_iter().rev().take(limit) {
            let image = shot.prepare(path)?;
            blocks.push(Content::Text(image.header).into());
            blocks.push(Content::Media(image.media).into());
        }
        if !blocks.is_empty() {
            tail.push(Message {
                role: Role::User,
                blocks,
            })?
        }
        Ok(())
    }
    pub fn select(&self, names: &[String]) -> Result<Vec<Selected>> {
        let library = self.library.lock().map_err(|_| Error::Storage)?;
        let shots = &library.shots;
        let mut out = Vec::<Selected>::new();
        for name in names.iter().take(2) {
            if out.iter().any(|s| s.media.name == *name) {
                continue;
            }
            if let Some((path, shot)) = shots
                .iter()
                .find(|(p, s)| s.committed && p.file_name().and_then(|v| v.to_str()) == Some(name))
            {
                out.push(shot.prepare(path)?);
            }
        }
        Ok(out)
    }
    pub fn crop(&self, ctx: &ToolContext<'_>) -> Result<Value> {
        let mut c: Crop = serde_json::from_str(&ctx.call.arguments).map_err(|_| Error::Input)?;
        let (source, viewport) = {
            let library = self.library.lock().map_err(|_| Error::Storage)?;
            let shots = &library.shots;
            let shot = shots
                .get(&c.path)
                .filter(|s| s.committed)
                .ok_or(Error::Denied)?;
            (shot.image(&c.path)?, shot.viewport.clone())
        };
        let mapped = viewport.as_ref().filter(|v| v["coordinate_mapped"] == true);
        let space = match c.coordinate_space.as_str() {
            "pixels" => None,
            "" | "auto" => mapped,
            "viewport" => Some(mapped.ok_or(Error::Input)?),
            _ => return Err(Error::Input),
        };
        let (w, h) = if let Some(v) = space {
            c.unit = v["coordinate_unit"]
                .as_str()
                .unwrap_or("CSS viewport px")
                .to_string();
            (
                v["width"].as_u64().unwrap_or_default() as u32,
                v["height"].as_u64().unwrap_or_default() as u32,
            )
        } else {
            source.dimensions()
        };
        if c.x >= w || c.y >= h || c.width == 0 || c.height == 0 {
            return Err(Error::Input);
        }
        c.width = c.width.min(w - c.x);
        c.height = c.height.min(h - c.y);
        let px = |n: u32| (n as f64 * source.width() as f64 / w as f64).round() as u32;
        let py = |n: u32| (n as f64 * source.height() as f64 / h as f64).round() as u32;
        let (x, y) = (px(c.x), py(c.y));
        let (pw, ph) = (px(c.x + c.width) - x, py(c.y + c.height) - y);
        if pw == 0 || ph == 0 {
            return Err(Error::Input);
        }
        let mut cropped = source.crop_imm(x, y, pw, ph);
        drop(source);
        let grid = c.grid.unwrap_or(true);
        if grid {
            overlay(&mut cropped, c.x, c.y, c.width, c.height)
        }
        let path = self.path("crop")?;
        let mut bytes = vec![];
        cropped
            .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .map_err(|_| Error::Storage)?;
        if bytes.len() > 16 << 20 {
            return Err(Error::Input);
        }
        let mut file = std::fs::File::create_new(&path).map_err(|_| Error::Storage)?;
        std::io::Write::write_all(&mut file, &bytes).map_err(|_| Error::Storage)?;
        drop(file);
        let (sw, sh) = self.save(ctx, &path, Some(&c), None, "")?;
        Ok(
            json!({"crop_path":path,"coordinate_space":if space.is_some(){"viewport"}else{"pixels"},"x":c.x,"y":c.y,"width":c.width,"height":c.height,"sent_width":sw,"sent_height":sh,"grid_overlay":grid,"attached":true}),
        )
    }
}

/// Place small numeric axis labels in original screenshot coordinates.
fn overlay(img: &mut DynamicImage, left: u32, top: u32, logical_w: u32, logical_h: u32) {
    use image::{GenericImage, Rgba};
    let (w, h) = img.dimensions();
    let spacing = match w.max(h) {
        0..=400 => 50,
        401..=1200 => 100,
        _ => 200,
    };
    for (offset, limit, span, vertical) in [(left, logical_w, h, true), (top, logical_h, w, false)]
    {
        for pos in ((spacing - offset % spacing) % spacing..limit).step_by(spacing as usize) {
            let label = offset + pos;
            let pos = (pos as u64 * if vertical { w } else { h } as u64 / limit as u64) as u32;
            for i in 0..span {
                let (x, y) = if vertical { (pos, i) } else { (i, pos) };
                let mut c = img.get_pixel(x, y);
                for (v, tint) in c.0.iter_mut().zip([230u8, 38, 53]) {
                    *v = v.midpoint(tint)
                }
                img.put_pixel(x, y, c);
            }
            let (x0, y0) = if vertical { (pos + 2, 2) } else { (2, pos + 2) };
            for (i, d) in label.to_string().bytes().enumerate() {
                let bits = [
                    0x7b6f_u16, 0x2492, 0x73e7, 0x73cf, 0x5bc9, 0x79cf, 0x79ef, 0x7249, 0x7bef,
                    0x7bcf,
                ][(d - b'0') as usize];
                for y in 0..10 {
                    for x in 0..8 {
                        let px = x0 + x + i as u32 * 8;
                        let py = y0 + y;
                        if px < w && py < h {
                            let on = x < 6 && bits & (1 << (14 - y / 2 * 3 - x / 2)) != 0;
                            img.put_pixel(
                                px,
                                py,
                                if on {
                                    Rgba([255, 255, 255, 255])
                                } else {
                                    Rgba([173, 12, 27, 255])
                                },
                            );
                        }
                    }
                }
            }
        }
    }
}
impl Controller {
    pub(crate) fn browser_memory(&self) -> bool {
        self.screen.browser
    }
    // An explicit read refreshes retention, but never the original capture date.
    pub(crate) fn recall(&self, path: &Path, media: &Media) -> Result<String> {
        let mut library = self.screen.library.lock().map_err(|_| Error::Storage)?;
        let shot = library
            .shots
            .get(path)
            .filter(|s| s.committed)
            .ok_or(Error::Denied)?;
        let header = shot.browser_header(library.round);
        library.remember(path.to_owned(), media.clone(), true);
        Ok(header)
    }
    pub(crate) fn captured(&self, raw: &str) -> Option<Vec<u8>> {
        let path = Path::new(raw);
        let digest = {
            let s = self.screen.library.lock().ok()?;
            s.shots.get(path).filter(|s| s.committed)?.digest
        };
        let mut data = vec![];
        regular(path, 16 << 20)
            .ok()?
            .take(16 << 20)
            .read_to_end(&mut data)
            .ok()?;
        (<[u8; 32]>::from(Sha256::digest(&data)) == digest).then_some(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tuka_runtime::{Change, Entry, Purpose, Route, Signal, message::Call, user_message};

    #[test]
    fn browser_evicts_least_recent_capture_or_recall() {
        let mut library = Library::default();
        let pixel = crate::vision::encoded(&DynamicImage::new_rgb8(1, 1), 1600)
            .unwrap()
            .0;
        for name in ["a", "b", "c"] {
            library.remember(name.into(), pixel.clone(), false);
        }
        library.advance();
        library.remember("a".into(), pixel.clone(), true);
        library.remember("d".into(), pixel, false);
        let names = |l: &Library| l.recent.iter().map(|f| f.path.clone()).collect::<Vec<_>>();
        assert_eq!(names(&library), ["c", "a", "d"].map(PathBuf::from));
        library.advance();
        library.advance();
        assert_eq!(names(&library), ["a", "d"].map(PathBuf::from));
        library.advance();
        assert!(library.recent.is_empty());
    }

    #[test]
    fn only_browser_reuses_committed_pixels_across_projections_and_summary() {
        for device in [Device::Browser, Device::Computer] {
            let scope = Scope {
                app: device.agent().into(),
                agent: device.agent().into(),
                user: "user".into(),
                session: "session".into(),
            };
            let controller = Controller::open(&scope, device, Arc::default(), true).unwrap();
            let run = RunContext {
                scope: &scope,
                run: &"run".into(),
                origin: Default::default(),
                cancel: &Default::default(),
                turn_cancel: None,
            };
            let ctx = ToolContext {
                run: &run,
                anchor: &"model".into(),
                input: &"user".into(),
                call: &Call {
                    id: "shot".into(),
                    name: device.cli().into(),
                    arguments: "{}".into(),
                },
            };
            let path = controller.screen.path("shot").unwrap();
            DynamicImage::new_rgb8(1, 1).save(&path).unwrap();
            controller.screen.record(&ctx, &path).unwrap();
            let count = || {
                let mut tail = Tail::default();
                controller.screen.inject(&mut tail, 0).unwrap();
                Request {
                    route: &Route {
                        provider: "fixture".into(),
                        model: "test".into(),
                        signed_parts: false,
                    },
                    prefix: &Default::default(),
                    cache_key: "test",
                    history: vec![],
                    tail,
                    purpose: Purpose::Generate,
                    max_output_tokens: None,
                }
                .temporary_images()
            };
            assert_eq!(count(), 0);
            let raw = path.to_str().unwrap();
            assert!(controller.captured(raw).is_none());
            controller.committed(
                &run,
                ctx.anchor,
                &Output {
                    id: ctx.call.id.clone(),
                    name: device.cli().into(),
                    body: "{}".into(),
                    media: vec![],
                    aborted: false,
                },
            );
            assert!(controller.captured(raw).is_some());
            assert_eq!(count(), 1);
            // The cached observation survives a modified file; an explicit re-read must not.
            std::fs::write(&path, b"changed").unwrap();
            assert!(controller.captured(raw).is_none());
            let summary = Entry {
                scope: scope.clone(),
                run: run.run.clone(),
                id: "summary".into(),
                revision: 1,
                time_ms: 0,
                inherited_from: None,
                change: Change::Summary {
                    through: 1,
                    idle: None,
                    event_count: 1,
                    budget_before: None,
                    budget_after: None,
                    live_head: None,
                    message: user_message("summary"),
                    usage: Default::default(),
                },
            };
            controller.observe(&run, &Signal::Committed(&summary));
            for _ in 0..3 {
                assert_eq!(count(), usize::from(device == Device::Browser));
            }
            assert_eq!(controller.screen.library.lock().unwrap().round, 0);
        }
    }
}
