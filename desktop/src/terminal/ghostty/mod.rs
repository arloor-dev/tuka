//! The only owner of the native terminal. Borrowed SDK strings, cell runs and
//! pixels are copied before another call can invalidate them.
use super::{
    Size,
    graphics::{Picture, Pixels, Placement},
};
use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::{CString, c_void},
    ptr::{self, NonNull},
    sync::{Arc, OnceLock},
};

type Handle = *mut c_void;
#[repr(C)]
#[derive(Clone, Copy)]
struct RawCell {
    fg: u32,
    bg: u32,
    flags: u16,
    wide: u8,
    selected: u8,
    len: u8,
    text: [u8; 64],
    default_ansi_fg: u8,
}
const _: () = assert!(size_of::<RawCell>() == 80 && size_of::<Placement>() == 64);

unsafe extern "C" {
    fn vt_init() -> bool;
    fn vt_new(x: u16, y: u16, w: u16, h: u16) -> Handle;
    fn vt_free(v: Handle);
    fn vt_resize(v: Handle, x: u16, y: u16, w: u16, h: u16) -> bool;
    fn vt_theme(v: Handle, fg: u32, bg: u32, cursor: u32, palette: *const u32);
    fn vt_write(v: Handle, p: *const u8, n: usize) -> usize;
    fn vt_end_sync(v: Handle);
    fn vt_mute_partial(v: Handle);
    fn vt_modes(v: Handle) -> u32;
    fn vt_replies(v: Handle, p: *mut *const u8) -> usize;
    fn vt_title(v: Handle, p: *mut *const u8) -> usize;
    fn vt_scrollbar(v: Handle, total: *mut u64, offset: *mut u64);
    fn vt_scroll(v: Handle, row: usize);
    fn vt_snapshot(
        v: Handle,
        cells: *mut RawCell,
        n: usize,
        cursor: *mut u16,
        dirty: *mut u8,
        rows: usize,
        full: bool,
    ) -> bool;
    fn vt_images(v: Handle) -> bool;
    fn vt_next_image(v: Handle, p: *mut Placement) -> bool;
    fn vt_pixels(v: Handle, id: u32, w: *mut u32, h: *mut u32, p: *mut *const u8) -> usize;
    fn vt_select(v: Handle, kind: i32, x: u16, y: u32, end_x: u16, end_y: u32) -> bool;
    fn vt_has_selection(v: Handle) -> bool;
    fn vt_selection(v: Handle, out: *mut *mut u8) -> usize;
    fn ghostty_free(a: Handle, p: *mut u8, n: usize);
    fn vt_key(
        v: Handle,
        key: *const std::ffi::c_char,
        mods: u16,
        action: i32,
        dst: *mut u8,
        cap: usize,
    ) -> usize;
    fn vt_mouse(v: Handle, col: f32, row: f32, code: i32, dst: *mut u8, cap: usize) -> usize;
    #[cfg(all(target_os = "macos", feature = "timeline-bench"))]
    fn vt_first_char(v: Handle, row: u32) -> u32;
}
bitflags::bitflags! {
 #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
 pub struct TermMode:u32 {
 const BRACKETED_PASTE=1;
 const ALT_SCREEN=2;
 const APP_CURSOR=4;
 const MOUSE_DRAG=16;
 const MOUSE_MOTION=32;
 const MOUSE_MODE=8|16|32;
 const FOCUS=64;
 const SYNC=128;
 const KITTY_EVENTS=2<<8;
 const KITTY_ALL=8<<8;
 }
 #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
 pub struct Flags:u16 {
 const BOLD=1;
 const ITALIC=2;
 const DIM=4;
 const INVERSE=16;
 const HIDDEN=32;
 const STRIKE=64;
 const ALL_UNDERLINES=0x700;
 const WIDE_CHAR=0x1000;
 const WIDE_CHAR_SPACER=0x2000;
 const LEADING_WIDE_CHAR_SPACER=0x4000;
 }
}
pub enum Scroll {
    Delta(i32),
    Top,
    Bottom,
    PageUp,
    PageDown,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Cell {
    pub c: char,
    pub fg: Option<u32>,
    pub bg: Option<u32>,
    pub default_ansi_fg: Option<u8>,
    pub flags: Flags,
    pub selected: bool,
    extra: Option<Box<[char]>>,
}
impl Cell {
    pub fn zerowidth(&self) -> Option<&[char]> {
        self.extra.as_deref()
    }
}
impl From<&RawCell> for Cell {
    fn from(r: &RawCell) -> Self {
        let grapheme = std::str::from_utf8(&r.text[..r.len as usize]).unwrap_or("�");
        // Ghostty already resolves Kitty virtual placements in the image
        // iterator. Neither the placeholder nor its coordinate marks are text.
        let mut text = if grapheme.starts_with('\u{10eeee}') {
            ""
        } else {
            grapheme
        }
        .chars();
        let mut flags = Flags::from_bits_truncate(r.flags);
        flags |= match r.wide {
            1 => Flags::WIDE_CHAR,
            2 => Flags::WIDE_CHAR_SPACER,
            3 => Flags::LEADING_WIDE_CHAR_SPACER,
            _ => Flags::empty(),
        };
        let c = text.next().unwrap_or(' ');
        Self {
            c,
            fg: (r.fg != u32::MAX).then_some(r.fg),
            bg: (r.bg != u32::MAX).then_some(r.bg),
            default_ansi_fg: (r.default_ansi_fg < 16).then_some(r.default_ansi_fg),
            flags,
            selected: r.selected != 0,
            extra: (!text.as_str().is_empty()).then(|| text.collect()),
        }
    }
}
pub struct Screen {
    pub rows: Vec<Arc<[Cell]>>,
    #[cfg(test)]
    pub converted: usize,
    pub cursor: [u16; 3],
    pub pictures: Vec<Picture>,
}
#[cfg(any(test, feature = "timeline-bench"))]
impl Screen {
    pub fn cells(&self) -> impl Iterator<Item = &Cell> {
        self.rows.iter().flat_map(|row| row.iter())
    }
}
// The SDK dirty iterator is consumptive. All views share the last successfully
// converted rows, not a delta that only the first reader can apply.
#[derive(Default)]
struct Viewport {
    raw: Vec<RawCell>,
    dirty: Vec<u8>,
    rows: Vec<Arc<[Cell]>>,
}
type ImageCache = HashMap<(u32, u64), (Arc<Pixels>, u32, u32)>;
pub struct Terminal {
    handle: NonNull<c_void>,
    size: Size,
    viewport: RefCell<Viewport>,
    cache: RefCell<ImageCache>,
    anchor: Option<usize>,
}
// SAFETY: all SDK state, including callback userdata, moves with this handle.
// Access is serialized by Session::grid. Terminal is deliberately !Sync.
unsafe impl Send for Terminal {}
impl Drop for Terminal {
    fn drop(&mut self) {
        unsafe { vt_free(self.ptr()) }
    }
}
impl Terminal {
    pub fn new(s: Size) -> Result<Self, super::Error> {
        static INIT: OnceLock<bool> = OnceLock::new();
        if !*INIT.get_or_init(|| unsafe { vt_init() }) {
            return Err("Ghostty 版本不匹配或初始化失败，请修复终端组件");
        }
        let handle = NonNull::new(unsafe { vt_new(s.cols, s.rows, s.width, s.height) })
            .ok_or("无法初始化 Ghostty 终端")?;
        Ok(Self {
            handle,
            size: s,
            viewport: RefCell::default(),
            cache: RefCell::default(),
            anchor: None,
        })
    }
    fn ptr(&self) -> Handle {
        self.handle.as_ptr()
    }
    pub fn resize(&mut self, s: Size) -> bool {
        if unsafe { vt_resize(self.ptr(), s.cols, s.rows, s.width, s.height) } {
            self.viewport.get_mut().rows.clear();
            self.size = s;
            self.anchor = None;
            return true;
        }
        false
    }
    pub fn mode(&self) -> TermMode {
        TermMode::from_bits_retain(unsafe { vt_modes(self.ptr()) })
    }
    pub fn mute_partial(&mut self) {
        unsafe { vt_mute_partial(self.ptr()) }
    }
    pub fn end_sync(&mut self) {
        unsafe { vt_end_sync(self.ptr()) }
    }
    pub fn apply_appearance(&mut self, style: &super::appearance::Appearance) {
        self.viewport.get_mut().rows.clear();
        let mut palette = [u32::MAX; 256];
        for (&index, &value) in &style.palette {
            palette[index as usize] = value;
        }
        let (fg, bg) = if style.dark {
            (0xe4e4e7, 0x18181b)
        } else {
            (0x18181b, 0xffffff)
        };
        // SAFETY: vt_theme reads exactly 256 entries and copies all colors.
        unsafe {
            vt_theme(
                self.ptr(),
                style.foreground.unwrap_or(fg),
                style.background.unwrap_or(bg),
                style.cursor.unwrap_or(u32::MAX),
                palette.as_ptr(),
            );
        }
    }
    pub fn write(&mut self, bytes: &[u8], epoch: &mut u64, title: &mut String) -> Vec<u8> {
        unsafe {
            *epoch += vt_write(self.ptr(), bytes.as_ptr(), bytes.len()) as u64;
            let (n, y) = self.scrollbar();
            if n.saturating_sub(y) > 5000 {
                vt_scroll(self.ptr(), n - 5000)
            }
            let mut p = ptr::null();
            let n = vt_title(self.ptr(), &mut p);
            title.clear();
            if n != 0 {
                title.extend(
                    String::from_utf8_lossy(std::slice::from_raw_parts(p, n.min(256)))
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(64),
                )
            }
            let n = vt_replies(self.ptr(), &mut p);
            std::slice::from_raw_parts(p, n).to_vec()
        }
    }
    fn scrollbar(&self) -> (usize, usize) {
        let (mut total, mut offset) = (0, 0);
        unsafe { vt_scrollbar(self.ptr(), &mut total, &mut offset) }
        (total as usize, offset as usize)
    }
    pub fn history_size(&self) -> usize {
        self.scrollbar().0.min(5000)
    }
    pub fn display_offset(&self) -> usize {
        let (n, y) = self.scrollbar();
        n.saturating_sub(y).min(5000)
    }
    pub fn scroll_display(&mut self, s: Scroll) {
        let (n, y) = self.scrollbar();
        let page = self.size.rows as usize;
        let row = match s {
            Scroll::Top => 0,
            Scroll::Bottom => n,
            Scroll::Delta(d) => y.saturating_add_signed(-(d as isize)),
            Scroll::PageUp => y.saturating_sub(page),
            Scroll::PageDown => y + page,
        };
        unsafe { vt_scroll(self.ptr(), row.clamp(n.saturating_sub(5000), n)) }
    }
    pub fn select(&mut self, kind: i32, start: usize, end: usize) {
        let cols = self.size.cols as usize;
        let history = self.scrollbar().0;
        let (kind, start, end) = if kind == 4 && history > 5000 {
            (
                1,
                (history - 5000) * cols,
                (history + self.size.rows as usize) * cols - 1,
            )
        } else {
            (kind, start, end)
        };
        unsafe {
            vt_select(
                self.ptr(),
                kind,
                (start % cols) as u16,
                (start / cols) as u32,
                (end % cols) as u16,
                (end / cols) as u32,
            );
        }
    }
    pub fn mouse_selection(&mut self, col: f32, row: usize, press: bool, clicks: usize) {
        let line = self.scrollbar().1 + row;
        let pos = line * self.size.cols as usize;
        let edge = pos + col.round() as usize;
        if press {
            self.anchor = Some(edge);
            self.select(
                if clicks >= 2 { clicks.min(3) as i32 } else { 0 },
                pos + col as usize,
                pos + col as usize,
            );
        } else if let Some(start) = self.anchor {
            if start != edge {
                self.select(1, start.min(edge), start.max(edge) - 1)
            }
        }
    }
    pub fn has_selection(&self) -> bool {
        unsafe { vt_has_selection(self.ptr()) }
    }
    pub fn selection_to_string(&self) -> Option<String> {
        unsafe {
            let mut p = ptr::null_mut();
            let n = vt_selection(self.ptr(), &mut p);
            if p.is_null() {
                return None;
            }
            let s = String::from_utf8_lossy(std::slice::from_raw_parts(p, n)).into_owned();
            ghostty_free(ptr::null_mut(), p, n);
            Some(s)
        }
    }
    pub fn key(&mut self, key: &str, mods: u16, action: i32) -> Vec<u8> {
        let Ok(k) = CString::new(key.to_ascii_lowercase()) else {
            return vec![];
        };
        let mut buf = [0; 256];
        let n = unsafe {
            vt_key(
                self.ptr(),
                k.as_ptr(),
                mods,
                action,
                buf.as_mut_ptr(),
                buf.len(),
            )
        };
        buf[..n].to_vec()
    }
    pub fn mouse(&mut self, col: f32, row: f32, code: u8) -> Vec<u8> {
        let mut buf = [0; 128];
        let n = unsafe {
            vt_mouse(
                self.ptr(),
                col,
                row,
                code.into(),
                buf.as_mut_ptr(),
                buf.len(),
            )
        };
        buf[..n].to_vec()
    }
    pub fn release_viewport(&mut self) {
        *self.viewport.get_mut() = Viewport::default();
        *self.cache.get_mut() = ImageCache::default();
    }
    #[cfg(any(test, feature = "timeline-bench"))]
    pub fn snapshot(&self) -> Screen {
        self.try_snapshot().expect("invalid terminal snapshot")
    }
    pub fn try_snapshot(&self) -> Option<Screen> {
        let mut viewport = self.viewport.borrow_mut();
        let Viewport { raw, dirty, rows } = &mut *viewport;
        let cols = usize::from(self.size.cols);
        let height = usize::from(self.size.rows);
        let n = cols * height;
        raw.resize_with(n, || unsafe { std::mem::zeroed() });
        dirty.resize(height, 0);
        let mut cursor = [0, 0, u16::MAX];
        let full = rows.is_empty();
        // SAFETY: both buffers match the exact viewport dimensions checked in C.
        if !unsafe {
            vt_snapshot(
                self.ptr(),
                raw.as_mut_ptr(),
                n,
                cursor.as_mut_ptr(),
                dirty.as_mut_ptr(),
                height,
                full,
            )
        } {
            rows.clear();
            return None;
        }
        for (y, &changed) in dirty.iter().enumerate() {
            if changed == 0 {
                continue;
            }
            let row = raw[y * cols..(y + 1) * cols]
                .iter()
                .map(Cell::from)
                .collect();
            if full {
                rows.push(row);
            } else {
                rows[y] = row;
            }
        }
        let mut pictures = Vec::new();
        let mut cache = self.cache.borrow_mut();
        if unsafe { vt_images(self.ptr()) } {
            for _ in 0..1024 {
                let mut p = Placement::default();
                if !unsafe { vt_next_image(self.ptr(), &mut p) } {
                    break;
                }
                if p.sw == 0 || p.sh == 0 || p.width == 0 || p.height == 0 {
                    continue;
                }
                let key = (p.id, p.generation);
                if let std::collections::hash_map::Entry::Vacant(entry) = cache.entry(key) {
                    let (mut w, mut h, mut data) = (0, 0, ptr::null());
                    let len = unsafe { vt_pixels(self.ptr(), p.id, &mut w, &mut h, &mut data) };
                    if len == 0 || len > 16 << 20 || data.is_null() {
                        continue;
                    }
                    let bytes = unsafe { std::slice::from_raw_parts(data, len) };
                    let Some(image) = super::graphics::copy_pixels(w, h, bytes) else {
                        continue;
                    };
                    entry.insert((image, w, h));
                }
                let (image, w, h) = &cache[&key];
                pictures.push(Picture {
                    placement: p,
                    image: image.clone(),
                    width: *w,
                    height: *h,
                });
            }
        }
        if !cache.is_empty() {
            let visible: std::collections::HashSet<_> = pictures
                .iter()
                .map(|p| (p.placement.id, p.placement.generation))
                .collect();
            cache.retain(|key, _| visible.contains(key));
        }
        pictures.sort_by_key(|p| (p.placement.layer, p.placement.z));
        Some(Screen {
            rows: rows.clone(),
            #[cfg(test)]
            converted: dirty.iter().filter(|&&d| d != 0).count() * cols,
            cursor,
            pictures,
        })
    }
    #[cfg(all(target_os = "macos", feature = "timeline-bench"))]
    pub fn find_history(&self, c: char) -> Option<usize> {
        (0..self.scrollbar().0)
            .find(|row| unsafe { vt_first_char(self.ptr(), *row as u32) } == c as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::emulator::{Emulator, TEST_SIZE};

    #[test]
    fn incremental_matches_fresh_full_viewport() {
        let mut fast = Emulator::new(TEST_SIZE);
        let mut slow = Emulator::new(TEST_SIZE);
        let check = |a: &Emulator, b: &mut Emulator| {
            b.term.release_viewport();
            let expected = b.term.snapshot();
            let actual = a.term.snapshot();
            assert_eq!(actual.cursor, expected.cursor);
            assert_eq!(actual.rows.len(), expected.rows.len());
            for (i, (row, reference)) in actual.rows.iter().zip(&expected.rows).enumerate() {
                assert_eq!(row, reference, "row {i}");
            }
            assert_eq!(actual.pictures.len(), expected.pictures.len());
            for (l, r) in actual.pictures.iter().zip(&expected.pictures) {
                // Generation is unique to an upload, not comparable across SDK instances.
                assert_eq!(
                    l.placement,
                    Placement {
                        generation: l.placement.generation,
                        ..r.placement
                    }
                );
                assert_eq!(l.image.as_bytes(0), r.image.as_bytes(0));
            }
            let second = a.term.snapshot();
            assert_eq!(second.converted, 0);
            assert!(
                second
                    .rows
                    .iter()
                    .zip(&actual.rows)
                    .all(|(x, y)| Arc::ptr_eq(x, y))
            );
        };
        for data in [
            "你好 👩‍💻 a\u{301}\x1b[31m red\x1b[0m".as_bytes(),
            b"\x1b[?1049hALT",
            b"\x1b[?1049l",
            b"\x1b]4;1;#abcdef\x07",
            b"\x1b[2J\x1b[H",
            &b"abc\r\n".repeat(36),
        ] {
            for bytes in data.chunks(5) {
                fast.feed(bytes);
                slow.feed(bytes);
                check(&fast, &mut slow);
            }
        }
        for kind in [1, 0, 4, 0] {
            for e in [&mut fast, &mut slow] {
                e.term.select(kind, 96 * 18, 96 * 20);
            }
            check(&fast, &mut slow);
        }
        for e in [&mut fast, &mut slow] {
            e.term.scroll_display(Scroll::Delta(4));
        }
        check(&fast, &mut slow);
        let image = crate::terminal::graphics::test_frame();
        for e in [&mut fast, &mut slow] {
            e.resize(Size {
                cols: 80,
                rows: 24,
                ..TEST_SIZE
            });
            e.term.scroll_display(Scroll::Bottom);
            e.feed(&image);
        }
        check(&fast, &mut slow);
        for e in [&mut fast, &mut slow] {
            e.feed(b"\x1b_Ga=d,d=A,q=2;\x1b\\");
        }
        check(&fast, &mut slow);
        fast.term.release_viewport();
        check(&fast, &mut slow);
    }
    #[test]
    fn invalid_dimensions_retry_in_full_without_changing_the_last_frame() {
        let mut em = Emulator::new(TEST_SIZE);
        let first = em.term.snapshot();
        em.feed(b"latest");
        em.term.size.rows -= 1;
        assert!(em.term.try_snapshot().is_none());
        em.term.size = TEST_SIZE;
        let next = em.term.snapshot();
        assert_eq!(first.rows[0][0].c, ' ');
        assert_eq!(next.rows[0][0].c, 'l');
        assert_eq!(
            next.converted,
            usize::from(TEST_SIZE.rows) * usize::from(TEST_SIZE.cols)
        );
    }
    #[test]
    fn single_edit_reuses_clean_rows() {
        let mut em = Emulator::new(Size {
            cols: 200,
            rows: 60,
            ..TEST_SIZE
        });
        let a = em.term.snapshot();
        em.feed(b"\x1b[2;4HA");
        let b = em.term.snapshot();
        assert!((200..=400).contains(&b.converted));
        assert_eq!(b.rows[1][3].c, 'A');
        assert_eq!(a.rows[1][3].c, ' ');
        assert!(Arc::ptr_eq(&a.rows[59], &b.rows[59]));
    }
}
