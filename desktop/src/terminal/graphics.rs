//! Ghostty owns the Kitty transaction and placement state. Supply only a
//! bounded PNG decoder and a conversion to the pixel format used by GPUI.
#[cfg(any(test, feature = "timeline-bench"))]
use base64::{Engine as _, engine::general_purpose::STANDARD};
use gpui::RenderImage;
use image::{DynamicImage, ImageDecoder, Limits, codecs::png::PngDecoder};
use std::{ffi::c_void, io::Cursor, sync::Arc};

#[repr(C)]
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    pub generation: u64,
    pub id: u32,
    pub layer: i32,
    pub z: i32,
    pub col: i32,
    pub row: i32,
    pub dx: u32,
    pub dy: u32,
    pub width: u32,
    pub height: u32,
    pub sx: u32,
    pub sy: u32,
    pub sw: u32,
    pub sh: u32,
}
// Copy borrowed SDK bytes once under the terminal lock. Convert to GPUI's
// pixel format once, only when a frame actually needs the image, after unlock.
pub type Pixels =
    std::sync::LazyLock<Arc<RenderImage>, Box<dyn FnOnce() -> Arc<RenderImage> + Send + Sync>>;
pub struct Picture {
    pub placement: Placement,
    pub image: Arc<Pixels>,
    pub width: u32,
    pub height: u32,
}
#[repr(C)]
struct Decoded {
    width: u32,
    height: u32,
    data: *mut u8,
    len: usize,
}
unsafe extern "C" {
    fn ghostty_alloc(allocator: *const c_void, len: usize) -> *mut u8;
}
fn valid(w: u32, h: u32) -> bool {
    w > 0 && h > 0 && w <= 4096 && h <= 4096 && u64::from(w) * u64::from(h) <= 2_097_152
}
fn decode(bytes: &[u8]) -> Option<image::RgbaImage> {
    let mut limits = Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(16 << 20);
    let decoder = PngDecoder::with_limits(Cursor::new(bytes), limits).ok()?;
    let (w, h) = decoder.dimensions();
    if !valid(w, h) {
        return None;
    }
    Some(DynamicImage::from_decoder(decoder).ok()?.into_rgba8())
}
// Ghostty transfers ownership of the result to its allocator. Never return a
// Rust allocation to the DLL or let a decoder panic unwind through C.
#[unsafe(no_mangle)]
unsafe extern "C" fn tuka_decode_png(
    _: *mut c_void,
    a: *const c_void,
    p: *const u8,
    n: usize,
    out: *mut Decoded,
) -> bool {
    if p.is_null() || out.is_null() || n > 4 << 20 {
        return false;
    }
    let Ok(Some(img)) =
        std::panic::catch_unwind(|| decode(unsafe { std::slice::from_raw_parts(p, n) }))
    else {
        return false;
    };
    unsafe {
        let data = ghostty_alloc(a, img.len());
        if data.is_null() {
            return false;
        }
        data.copy_from_nonoverlapping(img.as_ptr(), img.len());
        *out = Decoded {
            width: img.width(),
            height: img.height(),
            data,
            len: img.len(),
        };
    }
    true
}
pub fn copy_pixels(w: u32, h: u32, bytes: &[u8]) -> Option<Arc<Pixels>> {
    if !valid(w, h) {
        return None;
    }
    let n = (w * h) as usize;
    if bytes.len() != n * 4 && bytes.len() != n * 3 {
        return None;
    }
    let bytes = bytes.to_vec();
    Some(Arc::new(Pixels::new(Box::new(move || {
        // The dimensions and exact buffer length were validated above.
        let mut pixels = if bytes.len() == n * 4 {
            image::RgbaImage::from_raw(w, h, bytes).unwrap()
        } else {
            DynamicImage::ImageRgb8(image::RgbImage::from_raw(w, h, bytes).unwrap()).into_rgba8()
        };
        for p in pixels.pixels_mut() {
            p.0.swap(0, 2)
        }
        Arc::new(RenderImage::new([image::Frame::new(pixels)]))
    }))))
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
            assert_eq!(
                (
                    p.placement.col,
                    p.placement.row,
                    p.placement.width,
                    p.placement.height
                ),
                (1, 1, 288, 128)
            );
            assert_eq!(p.placement.layer, 1);
            let pixels = p.image.as_bytes(0).unwrap();
            assert_eq!(pixels.len(), 640 * 320 * 4);
            assert_eq!(&pixels[..4], &[156, 20, 4, 255]);
            let grid: String = e.term.snapshot().cells().map(|cell| cell.c).collect();
            assert_eq!(
                grid.split_whitespace().collect::<Vec<_>>(),
                ["Pixel", "test", "640", "x", "320", "PNG"]
            );
            let old = Arc::downgrade(&p.image);
            drop(p);
            let (next, end) = frame.split_at(frame.len() - 8);
            e.feed(next);
            assert!(e.awaiting_captions());
            assert!(old.upgrade().is_some());
            e.feed(end);
            assert!(e.picture().is_some());
            assert!(old.upgrade().is_none());
            e.feed(b"\x1b_Ga=d,d=I,i=2,q=2;\x1b\\");
            assert!(e.picture().is_some());
            e.feed(b"\x1b_Ga=d,d=I,i=49376,q=2;\x1b\\");
            assert!(e.picture().is_none());
        }
    }

    #[test]
    fn multiple_placements_crop_layers_and_delete() {
        let mut e = Emulator::new(TEST_SIZE);
        e.feed(&test_frame());
        e.feed(b"\x1b[3;4H\x1b_Ga=p,i=49376,p=2,x=10,y=20,w=100,h=80,c=3,r=2,C=1,z=2,q=2;\x1b\\");
        e.feed(b"\x1b_Ga=T,i=42,f=32,s=1,v=1,c=1,r=1,C=1,z=3,q=2;/wAA/w==\x1b\\");
        let screen = e.term.snapshot();
        assert_eq!(screen.pictures.len(), 3);
        let images = &screen.pictures;
        assert!(Arc::ptr_eq(&images[0].image, &images[1].image));
        let p = images[1].placement;
        assert_eq!((p.sx, p.sy, p.sw, p.sh, p.layer), (10, 20, 100, 80, 2));
        assert_eq!(images[2].placement.id, 42);
        e.feed(b"\x1b_Ga=d,d=i,i=49376,p=2,q=2;\x1b\\");
        assert_eq!(e.term.snapshot().pictures.len(), 2);
        e.feed(b"\x1b_Ga=d,d=A,q=2;\x1b\\");
        assert!(e.term.snapshot().pictures.is_empty());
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
        assert_eq!(e.term.snapshot().cells().next().unwrap().c, 'o');
    }
}
