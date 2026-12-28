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

struct Shot {
    anchor: MessageId,
    call: CallId,
    committed: bool,
    delivered: bool,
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
    shots: Mutex<BTreeMap<PathBuf, Shot>>,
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
            header: self.header.clone(),
        })
    }
}
impl Screen {
    pub fn new(enabled: bool, managed: Option<PathBuf>) -> Result<Self> {
        if let Some(directory) = managed {
            return Ok(Self {
                directory,
                _temporary: None,
                enabled,
                shots: Mutex::default(),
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
            shots: Mutex::default(),
        })
    }
    pub fn path(&self, kind: &str) -> Result<PathBuf> {
        let i = self.shots.lock().map_err(|_| Error::Storage)?.len();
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
        let (_, sw, sh) = crate::vision::encoded(&image, 1600).map_err(|_| Error::Storage)?;
        // Verbatim formatImageHeader from the host's subagentvision module.
        let mut header = if let Some(c) = crop {
            let (x, y, w, h) = (c.x, c.y, c.width, c.height);
            let unit = if c.unit.is_empty() {
                "source image px"
            } else {
                &c.unit
            };
            let mut text = format!(
                "[Ephemeral Zoomed Screenshot — visible only on this turn] (zoomed crop)\npath: {}\ncrop ({unit}): x={x}, y={y}, width={w}, height={h} (range x:[{x}..{}], y:[{y}..{}])\n",
                path.display(),
                x + w,
                y + h
            );
            if c.grid.unwrap_or(true) {
                text.push_str("grid: overlaid in the coordinate system above\n")
            }
            text
        } else {
            let mut text = "[Ephemeral Screenshot — visible only on this turn]".to_string();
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
        header.push_str("Note: This image is attached only for this turn to preserve prompt cache. Record key visual findings/coordinates in your response or tool arguments; call crop_screenshot to zoom into small icons/handles with a coordinate grid.");
        let shot = Shot {
            anchor: ctx.anchor.clone(),
            call: ctx.call.id.clone(),
            committed: false,
            delivered: false,
            digest,
            viewport,
            header,
        };
        self.shots
            .lock()
            .map_err(|_| Error::Storage)?
            .insert(path.into(), shot);
        Ok(if crop.is_some() { (sw, sh) } else { (w, h) })
    }
    pub fn confirm(&self, anchor: &MessageId, output: &Output) {
        if let Ok(mut shots) = self.shots.lock() {
            for shot in shots.values_mut() {
                if &shot.anchor == anchor && shot.call == output.id && !output.aborted {
                    shot.committed = true
                }
            }
        }
    }
    pub fn inject(&self, tail: &mut Tail, limit: usize) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        let mut shots = self.shots.lock().map_err(|_| Error::Storage)?;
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
        let shots = self.shots.lock().map_err(|_| Error::Storage)?;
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
            let shots = self.shots.lock().map_err(|_| Error::Storage)?;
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
    pub(crate) fn captured(&self, raw: &str) -> Option<Vec<u8>> {
        let path = Path::new(raw);
        let digest = {
            let s = self.screen.shots.lock().ok()?;
            s.get(path).filter(|s| s.committed)?.digest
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
