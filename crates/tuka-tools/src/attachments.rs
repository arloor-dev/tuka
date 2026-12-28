//! User-provided uploads. Unlike inspect_image, originals can be addressed
//! by subsequent turns. File imports use the authority of the calling endpoint.
use crate::fs::Workspace;
use image::{ImageDecoder, ImageFormat, ImageReader, Limits};
use std::{
    io::Cursor,
    path::{Path, PathBuf},
};
use tuka_runtime::{Error, Result};

const MAX: usize = 50 << 20;
pub fn document_type(name: &str) -> Option<&'static str> {
    if !valid_name(name) {
        return None;
    }
    Some(
        match Path::new(name)
            .extension()?
            .to_str()?
            .to_ascii_lowercase()
            .as_str()
        {
            "pdf" => "application/pdf",
            "md" | "markdown" => "text/markdown",
            "csv" => "text/csv",
            "tsv" => "text/tsv",
            "json" => "application/json",
            "xml" => "text/xml",
            "html" | "htm" => "text/html",
            "yaml" | "yml" => "application/yaml",
            "txt" | "text" | "log" | "conf" | "ini" | "toml" | "c" | "cc" | "cpp" | "cxx" | "h"
            | "hpp" | "java" | "kt" | "kts" | "go" | "rs" | "py" | "rb" | "php" | "swift"
            | "dart" | "lua" | "r" | "js" | "mjs" | "jsx" | "ts" | "tsx" | "css" | "sql" | "sh"
            | "bash" | "zsh" | "ps1" | "tex" => "text/plain",
            _ => return None,
        },
    )
}
pub fn valid_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.len() <= 200
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
        && !matches!(name, "." | "..")
}

/// Read the encoded header only. JPEG source dimensions describe the
/// displayed orientation, matching the Desktop media index and previews.
pub fn image_header(bytes: &[u8]) -> Option<(&'static str, u32, u32)> {
    let format = image::guess_format(bytes).ok()?;
    let (w, h) = if format == ImageFormat::Jpeg {
        let mut decoder = ImageReader::with_format(Cursor::new(bytes), format)
            .into_decoder()
            .ok()?;
        let (w, h) = decoder.dimensions();
        if decoder
            .orientation()
            .ok()
            .is_some_and(|o| (5..=8).contains(&o.to_exif()))
        {
            (h, w)
        } else {
            (w, h)
        }
    } else {
        ImageReader::with_format(Cursor::new(bytes), format)
            .into_dimensions()
            .ok()?
    };
    (w != 0 && h != 0).then_some((format.to_mime_type(), w, h))
}

pub struct Upload {
    pub name: String,
    pub mime: String,
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
}
impl Upload {
    /// Outgoing channel images have the same path policy as inspect_image,
    /// including the explicit parent-path form on Desktop.
    pub fn channel_image(src: &crate::skills::Sources, raw: &str) -> Result<Vec<u8>> {
        let ws =
            Workspace::coding(&src.roots, &src.denied, src.desktop).map_err(|_| Error::Denied)?;
        let joined;
        let path = if src.desktop && Path::new(raw).starts_with("..") {
            joined = src.roots.first().ok_or(Error::Denied)?.join(raw);
            joined.to_str().ok_or(Error::Input)?
        } else {
            raw
        };
        let key = ws.key(path).map_err(|_| Error::Denied)?;
        let bytes = ws.read(&key, 10 << 20).map_err(|_| Error::Denied)?;
        let upload = Self::parse("image", bytes)?;
        if !upload.mime.starts_with("image/") {
            return Err(Error::Input);
        }
        Ok(upload.bytes)
    }
    /// JSON path import by an authenticated product client. Relative paths
    /// use the daemon working directory. Never expose this as a model tool.
    pub fn host_file(raw: &str, name: &str) -> Result<Self> {
        use std::io::Read;
        let path = Path::new(raw.trim());
        if !path.is_file() {
            return Err(Error::Input);
        }
        let f = std::fs::File::open(path).map_err(|_| Error::Input)?;
        let meta = f.metadata().map_err(|_| Error::Input)?;
        if !meta.is_file() || meta.len() > MAX as u64 {
            return Err(Error::Input);
        }
        let name = if name.trim().is_empty() {
            path.file_name()
                .and_then(|s| s.to_str())
                .ok_or(Error::Input)?
        } else {
            name.trim()
        };
        let mut data = Vec::with_capacity(meta.len() as usize);
        f.take(MAX as u64 + 1)
            .read_to_end(&mut data)
            .map_err(|_| Error::Input)?;
        Self::parse(name, data)
    }
    pub fn import(roots: &[PathBuf], denied: &[PathBuf], raw: &str) -> Result<Self> {
        let workspace = Workspace::new(roots, denied).map_err(|_| Error::Denied)?;
        let key = workspace.key(raw).map_err(|_| Error::Denied)?;
        let name = Path::new(raw)
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or(Error::Input)?;
        Self::parse(name, workspace.read(&key, MAX).map_err(|_| Error::Denied)?)
    }
    pub fn parse(name: &str, mut bytes: Vec<u8>) -> Result<Self> {
        if !valid_name(name) || !(1..=MAX).contains(&bytes.len()) {
            return Err(Error::Input);
        }
        let mut name = name.to_owned();
        if let Ok(mut format) = image::guess_format(&bytes) {
            if !matches!(
                format,
                ImageFormat::Png
                    | ImageFormat::Jpeg
                    | ImageFormat::Gif
                    | ImageFormat::WebP
                    | ImageFormat::Bmp
                    | ImageFormat::Tiff
            ) {
                return Err(Error::Unsupported);
            }
            let (_, width, height) = image_header(&bytes).ok_or(Error::Input)?;
            if matches!(format, ImageFormat::Bmp | ImageFormat::Tiff) {
                if width.max(height) > 16384 || u64::from(width) * u64::from(height) > 64_000_000 {
                    return Err(Error::Input);
                }
                let mut reader = ImageReader::with_format(Cursor::new(&bytes), format);
                let mut limits = Limits::default();
                limits.max_alloc = Some(256 << 20);
                reader.limits(limits);
                let decoded = reader.decode().map_err(|_| Error::Input)?;
                bytes.clear();
                format = ImageFormat::Png;
                decoded
                    .write_to(&mut Cursor::new(&mut bytes), format)
                    .map_err(|_| Error::Input)?;
                name = Path::new(&name)
                    .with_extension("png")
                    .to_string_lossy()
                    .into_owned();
                if !valid_name(&name) || bytes.len() > MAX {
                    return Err(Error::Input);
                }
            }
            return Ok(Self {
                name,
                bytes,
                width,
                height,
                mime: format.to_mime_type().into(),
            });
        }
        let mime = document_type(&name).ok_or(Error::Unsupported)?;
        if mime == "application/pdf" {
            if !bytes.starts_with(b"%PDF-") {
                return Err(Error::Input);
            }
        } else if bytes.contains(&0) || std::str::from_utf8(&bytes).is_err() {
            return Err(Error::Input);
        }
        Ok(Self {
            name,
            mime: mime.into(),
            width: 0,
            height: 0,
            bytes,
        })
    }
}
/// A preview can return the original (including animated images). The UI
/// needs the oriented dimensions of the original, even for a thumbnail.
pub struct Preview {
    pub bytes: Vec<u8>,
    pub mime: String,
    pub width: u32,
    pub height: u32,
    pub scaled: bool,
}
impl Preview {
    pub fn bucket(requested: u32) -> u32 {
        match requested {
            0 => 0,
            1..=360 => 320,
            361..=760 => 640,
            _ => 1024,
        }
    }
    pub fn open(name: &str, bytes: Vec<u8>, requested: u32) -> Self {
        let format = image::guess_format(&bytes).ok();
        let mime = match format {
            Some(
                f @ (ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif),
            ) => f.to_mime_type(),
            _ if bytes.starts_with(b"%PDF-") => "application/pdf",
            _ if !bytes.contains(&0) && std::str::from_utf8(&bytes).is_ok() => document_type(name)
                .filter(|t| *t != "application/pdf")
                .unwrap_or("text/plain"),
            _ => "application/octet-stream",
        };
        let mut preview = Self {
            bytes,
            mime: mime.to_owned(),
            width: 0,
            height: 0,
            scaled: false,
        };
        if let Some(format) = format
            && preview.mime.starts_with("image/")
        {
            let bucket = if requested == 0 {
                u32::MAX
            } else {
                Self::bucket(requested)
            };
            // Falling back to a bounded original is safe. Never tag an
            // invalid, unsupported or animated file as a scaled variant.
            preview.thumbnail(format, bucket);
        }
        preview
    }

    fn thumbnail(&mut self, format: ImageFormat, bucket: u32) -> Option<()> {
        use image::DynamicImage;
        let mut limits = Limits::default();
        limits.max_alloc = Some(256 << 20);
        let mut reader = ImageReader::with_format(Cursor::new(&self.bytes), format);
        reader.limits(limits);
        let mut decoder = reader.into_decoder().ok()?;
        let (w, h) = decoder.dimensions();
        if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 40_000_000 {
            return None;
        }
        let orientation = decoder.orientation().ok()?;
        (self.width, self.height) = if (5..=8).contains(&orientation.to_exif()) {
            (h, w)
        } else {
            (w, h)
        };
        if w.max(h) <= bucket
            || format == ImageFormat::Gif
            || format == ImageFormat::WebP
                && self.bytes.get(12..16) == Some(b"VP8X")
                && self.bytes.get(20).is_some_and(|v| v & 2 != 0)
        {
            return None;
        }
        let decoded = DynamicImage::from_decoder(decoder).ok()?;
        let mut small = decoded.thumbnail(bucket, bucket);
        small.apply_orientation(orientation);
        let out = if format == ImageFormat::Png || small.color().has_alpha() {
            ImageFormat::Png
        } else {
            ImageFormat::Jpeg
        };
        let mut bytes = Vec::new();
        if out == ImageFormat::Jpeg {
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 82)
                .encode_image(&small)
                .ok()?;
        } else {
            small.write_to(&mut Cursor::new(&mut bytes), out).ok()?;
        }
        self.bytes = bytes;
        self.mime = out.to_mime_type().to_owned();
        self.scaled = true;
        Some(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_reports_source_size_and_preserves_original_when_small() {
        let mut png = vec![];
        image::DynamicImage::new_rgba8(480, 720)
            .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .unwrap();
        let original = Preview::open("test.png", png.clone(), 1000);
        assert!(!original.scaled);
        assert_eq!(original.bytes, png);
        let preview = Preview::open("test.png", png, 320);
        assert!(preview.scaled);
        assert_eq!((preview.width, preview.height), (480, 720));
        let scaled = image::load_from_memory(&preview.bytes).unwrap();
        assert_eq!(scaled.height(), 320);
    }
}
/// Create a channel download exactly once. On redelivery a pre-existing
/// name is acceptable only if it still contains the originally sent bytes.
pub fn inbound_file(
    roots: &[PathBuf],
    denied: &[PathBuf],
    relative: &str,
    source: Option<&[u8]>,
    expected: &str,
    limit: usize,
) -> Result<()> {
    use sha2::{Digest, Sha256};
    let workspace =
        Workspace::new(roots.get(..1).ok_or(Error::Denied)?, denied).map_err(|_| Error::Denied)?;
    let key = workspace.key(relative).map_err(|_| Error::Denied)?;
    if let Some(bytes) = source
        && workspace.install(&key, bytes, None, limit).is_ok()
    {
        return Ok(());
    }
    let actual = workspace.read(&key, limit).map_err(|_| Error::Denied)?;
    if format!("{:x}", Sha256::digest(&actual)) != expected {
        return Err(Error::Conflict);
    }
    Ok(())
}
