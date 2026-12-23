//! Single, cursor-anchored Kitty PNG frame. No files, shared memory or virtual placements.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use gpui::RenderImage;
use image::{DynamicImage, ImageDecoder, Limits, codecs::png::PngDecoder};
use std::{io::Cursor, sync::Arc};

const MAX_PACKET: usize = 4096 + 256; // base64 chunk + control fields
const MAX_PNG: usize = 4 << 20;
const MAX_PIXELS: u64 = 2_097_152;

#[derive(Clone)]
pub(crate) struct Picture {
    pub image: Arc<RenderImage>,
    id: u32,
    pub col: usize,
    pub row: usize,
    pub cols: usize,
    pub rows: usize,
    pub behind_text: bool,
}

#[derive(Default)]
struct Transfer {
    id: u32,
    cols: u16,
    rows: u16,
    behind_text: bool,
    png: Vec<u8>,
}

impl Transfer {
    fn finish(self) -> Option<Picture> {
        let mut limits = Limits::default();
        limits.max_image_width = Some(4096);
        limits.max_image_height = Some(4096);
        limits.max_alloc = Some(16 << 20);
        let decoder = PngDecoder::with_limits(Cursor::new(self.png), limits).ok()?;
        let (width, height) = decoder.dimensions();
        if u64::from(width) * u64::from(height) > MAX_PIXELS {
            return None;
        }
        let mut pixels = DynamicImage::from_decoder(decoder).ok()?.into_rgba8();
        for pixel in pixels.pixels_mut() {
            pixel.0.swap(0, 2); // GPUI expects BGRA
        }
        Some(Picture {
            image: Arc::new(RenderImage::new([image::Frame::new(pixels)])),
            id: self.id,
            col: 0,
            row: 0,
            cols: self.cols.into(),
            rows: self.rows.into(),
            behind_text: self.behind_text,
        })
    }
}

pub(super) enum Change {
    Erase,
    Place(Picture),
}

#[derive(Default)]
enum State {
    #[default]
    Text,
    Escape,
    Apc,
    Csi,
    Csi2,
    Payload,
    End,
}

#[derive(Default)]
pub(super) struct Graphics {
    state: State,
    packet: Vec<u8>,
    transfer: Option<Transfer>,
    pub picture: Option<Picture>,
    pub pending: Option<Change>,
}

impl Graphics {
    pub fn commit(&mut self) {
        match self.pending.take() {
            Some(Change::Place(picture)) => self.picture = Some(picture),
            Some(Change::Erase) => self.picture = None,
            None => (),
        }
    }

    pub fn clear(&mut self) {
        self.picture = None;
        self.pending = None;
        self.transfer = None;
    }

    // Observe the same stream as VTE. Leave APC delimiters in place, but skip
    // base64 in the ANSI parser (especially its synchronized output buffer).
    pub fn scan(&mut self, bytes: &[u8]) -> (usize, bool, Option<Change>) {
        use State::*;
        if matches!(self.state, Text) && !bytes.contains(&0x1b) {
            return (bytes.len(), false, None);
        }
        if matches!(self.state, Payload) {
            let n = bytes
                .iter()
                .position(|b| matches!(b, 0x1b | 0x18 | 0x1a))
                .unwrap_or(bytes.len());
            if n > 0 {
                if self.packet.len() + n <= MAX_PACKET {
                    self.packet.extend_from_slice(&bytes[..n]);
                } else {
                    self.packet.resize(MAX_PACKET + 1, 0);
                    self.transfer = None;
                }
                return (n, true, None);
            }
        }
        let mut change = None;
        let mut n = 0;
        for &b in bytes {
            n += 1;
            self.state = match (&self.state, b) {
                (Payload, 0x1b) => End,
                (End, b'\\') => {
                    if self.packet.len() <= MAX_PACKET {
                        change = self.command();
                    }
                    Text
                }
                (End, b'_' | b'[') => {
                    self.transfer = None;
                    if b == b'_' { Apc } else { Csi }
                }
                (Payload | End, _) => {
                    self.transfer = None;
                    if b == 0x1b { Escape } else { Text }
                }
                (_, 0x1b) => Escape,
                (Escape, b'_') => Apc,
                (Escape, b'[') => Csi,
                (Csi, b'2') => Csi2,
                (Csi2, b'J') | (Escape, b'c') => {
                    self.transfer = None;
                    change = Some(Change::Erase);
                    Text
                }
                (Apc, b'G') => {
                    self.packet.clear();
                    Payload
                }
                _ => Text,
            };
            if change.is_some() || matches!(self.state, Payload) {
                break;
            }
        }
        (n, false, change)
    }

    fn command(&mut self) -> Option<Change> {
        let previous = self.transfer.take();
        let packet = std::str::from_utf8(&self.packet).ok()?;
        let (header, data) = packet.split_once(';').unwrap_or((packet, ""));
        if header.len() > 256 || data.len() > 4096 {
            return None;
        }
        let mut action = "";
        let mut delete = "a";
        let mut more = false;
        let mut png = false;
        let mut stationary = false;
        let mut frame = Transfer::default();
        for field in header.split(',') {
            match field.split_once('=')? {
                ("a", value) => action = value,
                ("m", "1") => more = true,
                ("m", "0") | ("t", "d") | ("q", "2") => (),
                ("f", "100") => png = true,
                ("C", "1") => stationary = true,
                ("c", value) => frame.cols = value.parse().ok()?,
                ("r", value) => frame.rows = value.parse().ok()?,
                ("i", value) => frame.id = value.parse().ok()?,
                ("z", value) => frame.behind_text = value.parse::<i32>().ok()? < 0,
                ("d", value) => delete = value,
                _ => return None,
            }
        }
        match action {
            "d" => {
                let all = matches!(delete, "a" | "A");
                let current = match &self.pending {
                    Some(Change::Place(p)) => Some(p),
                    Some(Change::Erase) => None,
                    None => self.picture.as_ref(),
                };
                let matched =
                    matches!(delete, "i" | "I") && current.is_some_and(|p| p.id == frame.id);
                return (all || matched).then_some(Change::Erase);
            }
            "T" if png && stationary && frame.cols > 0 && frame.rows > 0 => (),
            "" => frame = previous?,
            _ => return None,
        }
        STANDARD.decode_vec(data, &mut frame.png).ok()?;
        if frame.png.len() > MAX_PNG {
            return None;
        }
        if more {
            self.transfer = Some(frame);
            None
        } else {
            frame.finish().map(Change::Place)
        }
    }
}

// Exercise the same screen erase, 4096-byte chunks and live caption ordering
// in both the emulator tests and the offline desktop terminal replay.
#[cfg(any(test, feature = "timeline-bench"))]
pub(crate) fn test_frame() -> Vec<u8> {
    use image::{ExtendedColorType, ImageEncoder, Rgb, RgbImage, codecs::png::PngEncoder};
    let image = RgbImage::from_fn(640, 320, |x, y| {
        let radius = (x as f32 - 480.).hypot(y as f32 - 160.);
        if (radius - 100.).abs() < 2. || (radius < 84. && radius as u32 % 12 < 3) {
            Rgb([255, 223, 142])
        } else {
            Rgb([4, (20 + x / 6) as u8, (50 + (320 - y) / 3) as u8])
        }
    });
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(&image, 640, 320, ExtendedColorType::Rgb8)
        .unwrap();
    let payload = STANDARD.encode(png);
    let chunks = payload.as_bytes().chunks(4096);
    let count = chunks.len();
    assert!(count > 1);
    let mut out = b"\x1b[?2026h\x1b[?7l\x1b[48;2;3;10;24m\x1b[2J\x1b[2;2H".to_vec();
    for (i, bytes) in chunks.enumerate() {
        let more = usize::from(i + 1 < count);
        let control = if i == 0 {
            format!("a=T,z=-1,t=d,f=100,c=36,r=8,q=2,i=49376,m={more},C=1")
        } else {
            format!("m={more},q=2")
        };
        out.extend_from_slice(format!("\x1b_G{control};").as_bytes());
        out.extend_from_slice(bytes);
        out.extend_from_slice(b"\x1b\\");
    }
    out.extend_from_slice(b"\x1b[5;4H\x1b[1;38;2;255;223;142;48;2;3;10;24mPixel test\x1b[7;4H\x1b[0;97;48;2;3;10;24m640 x 320 PNG\x1b[0m\x1b[?7h\x1b[?2026l");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::emulator::{Emulator, TEST_SIZE};

    #[test]
    fn fragmented_synchronized_png_keeps_pixels_and_caption() {
        let frame = test_frame();
        for len in [1, 4095, 8192, frame.len()] {
            let mut e = Emulator::new(TEST_SIZE);
            e.feed(b"\x1b[?1049h");
            for part in frame.chunks(len) {
                assert!(e.feed(part).is_empty());
            }
            assert!(!e.awaiting_captions());
            let p = e.picture().unwrap();
            assert_eq!((p.col, p.row, p.cols, p.rows), (1, 1, 36, 8));
            assert!(p.behind_text);
            let pixels = p.image.as_bytes(0).unwrap();
            assert_eq!(pixels.len(), 640 * 320 * 4);
            assert_eq!(&pixels[..4], &[156, 20, 4, 255]);
            let grid: String = e
                .term
                .renderable_content()
                .display_iter
                .map(|cell| cell.c)
                .collect();
            assert_eq!(
                grid.split_whitespace().collect::<Vec<_>>(),
                ["Pixel", "test", "640", "x", "320", "PNG"]
            );
            let old = Arc::downgrade(&p.image);
            let (next, end) = frame.split_at(frame.len() - 8);
            e.feed(next);
            assert!(e.awaiting_captions());
            assert!(old.upgrade().is_some());
            e.feed(end);
            assert!(old.upgrade().is_none());
            assert!(e.picture().is_some());
            e.feed(b"\x1b_Ga=d,d=I,i=2,q=2;\x1b\\");
            assert!(e.picture().is_some());
            e.feed(b"\x1b_Ga=d,d=I,i=49376,q=2;\x1b\\");
            assert!(e.picture().is_none());
        }
    }

    #[test]
    fn screen_lifecycle_and_invalid_packets() {
        let frame = test_frame();
        for clear in [b"\x1b[2J".as_slice(), b"\x1bc", b"\x1b[?1049l"] {
            let mut e = Emulator::new(TEST_SIZE);
            e.feed(b"\x1b[?1049h");
            e.feed(&frame);
            assert!(e.picture().is_some());
            for byte in clear {
                e.feed(&[*byte]);
            }
            assert!(e.picture().is_none());
        }
        let mut e = Emulator::new(TEST_SIZE);
        for packet in [
            "a=T,t=f,f=100,c=1,r=1,C=1;AAAA",
            "a=T,f=100,c=1,r=1,C=1;!!!!",
            "m=0;AAAA",
            &"A".repeat(10000),
        ] {
            e.feed(format!("\x1b_G{packet}\x1b\\").as_bytes());
            assert!(e.picture().is_none());
        }
        e.feed(b"\x1b_Gbroken\x18ok\x1b[?2004h");
        assert_eq!(e.epoch, 1);
        assert_eq!(
            e.term.renderable_content().display_iter.next().unwrap().c,
            'o'
        );
    }
}
