use super::appearance::Appearance;
use super::ghostty::{TermMode, Terminal};
use std::sync::Arc;
use std::time::{Duration, Instant};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
    pub width: u16,
    pub height: u16,
}

pub struct Emulator {
    pub term: Terminal,
    pub size: Size,
    pub epoch: u64,
    pub paste_unconfirmed: bool,
    pub title: String,
    pub appearance: Arc<Appearance>,
    sync_deadline: Option<Instant>,
}
impl Emulator {
    #[cfg(any(test, feature = "timeline-bench"))]
    pub fn new(size: Size) -> Self {
        Self::try_new(size).expect("terminal fixture")
    }
    pub fn try_new(size: Size) -> Result<Self, Error> {
        let appearance = Arc::new(Appearance::defaults(true));
        let mut term = Terminal::new(size)?;
        term.apply_appearance(&appearance);
        Ok(Self {
            term,
            size,
            epoch: 0,
            paste_unconfirmed: false,
            title: String::new(),
            appearance,
            sync_deadline: None,
        })
    }
    pub fn set_appearance(&mut self, appearance: &Arc<Appearance>) {
        if !Arc::ptr_eq(&self.appearance, appearance) {
            self.term.apply_appearance(appearance);
            self.appearance = appearance.clone();
        }
    }
    pub fn resize(&mut self, s: Size) {
        if self.term.resize(s) {
            self.size = s;
        }
    }
    pub fn awaiting_captions(&self) -> bool {
        self.sync_deadline.is_some()
    }
    pub fn sync_due(&self) -> bool {
        self.sync_deadline.is_some_and(|t| Instant::now() >= t)
    }
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        if self.sync_due() {
            self.term.end_sync();
            self.sync_deadline = None
        }
        let replies = self.term.write(bytes, &mut self.epoch, &mut self.title);
        let modes = self.term.mode();
        if modes.contains(TermMode::BRACKETED_PASTE) {
            self.paste_unconfirmed = false
        }
        if modes.contains(TermMode::SYNC) {
            self.sync_deadline
                .get_or_insert_with(|| Instant::now() + Duration::from_millis(150));
        } else {
            self.sync_deadline = None
        }
        replies
    }
    #[cfg(test)]
    pub fn paste_mode(&self) -> TermMode {
        self.term.mode() & (TermMode::BRACKETED_PASTE | TermMode::ALT_SCREEN)
    }
    #[cfg(any(test, feature = "timeline-bench"))]
    pub fn picture(&self) -> Option<super::graphics::Picture> {
        self.term.snapshot().pictures.into_iter().next()
    }
}
#[cfg(test)]
pub const TEST_SIZE: Size = Size {
    cols: 96,
    rows: 20,
    width: 8,
    height: 16,
};
#[test]
fn fragmented() {
    let mut e = Emulator::new(TEST_SIZE);
    for b in "中\x1b[?2004h\x1b]52;c;?\x07".as_bytes() {
        assert!(e.feed(&[*b]).is_empty())
    }
    assert!(e.paste_mode().contains(TermMode::BRACKETED_PASTE));
    assert_eq!(e.term.snapshot().cells().next().unwrap().c, '中');
    assert!(!e.feed(b"\x1b[6n").is_empty());
}

pub type Error = &'static str;
pub fn paste(text: &str, mode: TermMode, staged: bool) -> Result<(Vec<u8>, bool), Error> {
    if text.len() > 65536 {
        return Err("粘贴上限 64 KiB，请缩短内容");
    }
    if staged && mode.contains(TermMode::ALT_SCREEN) {
        return Err("备用屏幕中不能粘入待输入命令");
    }
    let bracket = mode.contains(TermMode::BRACKETED_PASTE);
    let text = text
        .trim_end_matches(['\r', '\n'])
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    if text.is_empty() {
        return Err("没有可粘入内容");
    }
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\n'))
    {
        return Err("含控制字符，请检查输入");
    }
    let multi = text.contains('\n');
    if !bracket && (multi || text.contains('\t')) {
        return Err("当前程序未启用括号粘贴，不能粘入多行或 Tab");
    }
    Ok((
        if bracket {
            format!("\x1b[200~{text}\x1b[201~")
        } else {
            text
        }
        .into_bytes(),
        multi,
    ))
}
#[test]
fn paste_bytes() {
    let b = TermMode::BRACKETED_PASTE;
    let n = TermMode::empty();
    for t in ["\0", "\x1b[201~", "\u{9b}201~", "\x7f"] {
        assert!(paste(t, b, false).is_err())
    }
    for t in ["a\rb", "a\tb", "a\nb"] {
        assert!(paste(t, n, true).is_err())
    }
    assert_eq!(
        paste("a\r\nb\r\n", b, true).unwrap(),
        (b"\x1b[200~a\nb\x1b[201~".to_vec(), true)
    );
    assert_eq!(paste("abc\n", n, true).unwrap().0, b"abc");
    assert!(paste("x", b | TermMode::ALT_SCREEN, true).is_err());
    assert!(paste(&"x".repeat(65537), b, true).is_err())
}

#[test]
fn paste_utf8_boundaries_and_normalization() {
    for staged in [false, true] {
        for bracket in [false, true] {
            let mode = if bracket {
                TermMode::BRACKETED_PASTE
            } else {
                TermMode::empty()
            };
            for len in [65535usize, 65536, 65537] {
                let raw = format!("中{}\r\n", "x".repeat(len - 5));
                assert_eq!(raw.len(), len);
                let result = paste(&raw, mode, staged);
                if len > 65536 {
                    assert!(result.is_err());
                } else {
                    let body = &raw[..len - 2];
                    let expected = if bracket {
                        format!("\x1b[200~{body}\x1b[201~")
                    } else {
                        body.into()
                    };
                    assert_eq!(result.unwrap(), (expected.into_bytes(), false));
                }
            }
            for invalid in [
                "",
                "\r\n\n",
                "\0",
                "\x1b",
                "\x7f",
                "\u{80}",
                "\u{9f}",
                "\x1b[201~",
            ] {
                assert!(paste(invalid, mode, staged).is_err());
            }
            let result = paste("a\tb\r\nc\n\r\n", mode, staged);
            if bracket {
                assert_eq!(
                    result.unwrap(),
                    (b"\x1b[200~a\tb\nc\x1b[201~".to_vec(), true)
                );
            } else {
                assert!(result.is_err());
            }
        }
    }
}

#[test]
fn terminal_modes_history_and_queries() {
    use super::ghostty::{Flags, Scroll};
    let mut em = Emulator::new(TEST_SIZE);
    let reply = em.feed(b"\x1b]52;c;QVBQ\x07\x1b]52;c;?\x07\x1b[?2004h\x1b[?2004l\x1b[?2004h");
    assert!(reply.is_empty());
    assert_eq!(em.epoch, 3);
    assert!(!em.feed(b"\x1b]10;?\x07").is_empty());
    let dark_bg = String::from_utf8(em.feed(b"\x1b]11;?\x07")).unwrap();
    assert!(dark_bg.contains("1818/1818/1b1b"), "dark bg: {dark_bg}");
    em.set_appearance(&Arc::new(Appearance::defaults(false)));
    let light_bg = String::from_utf8(em.feed(b"\x1b]11;?\x07")).unwrap();
    assert!(light_bg.contains("ffff/ffff/ffff"), "light bg: {light_bg}");
    em.set_appearance(&Arc::new(Appearance::defaults(true)));
    assert!(!em.feed(b"\x1b[14t").is_empty());
    em.feed("\x1b[38;5;120m中\x1b[38;2;11;22;33ma\u{301}".as_bytes());
    {
        let screen = em.term.snapshot();
        let mut cells = screen.cells();
        let first = cells.next().unwrap();
        assert_eq!(first.fg, Some(0x87ff87));
        assert!(
            cells
                .next()
                .unwrap()
                .flags
                .contains(Flags::WIDE_CHAR_SPACER)
        );
        let a = cells.next().unwrap();
        assert_eq!(a.zerowidth().unwrap(), &['\u{301}']);
        assert_eq!(a.fg, Some(0x0b1621));
    }
    em.feed(b"\x1b[?1049h");
    assert!(em.paste_mode().contains(TermMode::ALT_SCREEN));
    em.feed(b"\x1b[?1049l");
    assert_eq!(em.term.snapshot().cells().next().unwrap().c, '中');
    em.feed(&b"x\r\n".repeat(5100));
    assert_eq!(em.term.history_size(), 5000);
    em.term.scroll_display(Scroll::Delta(50));
    em.feed(b"x\r\n");
    assert_eq!(em.term.display_offset(), 51);
    em.term.scroll_display(Scroll::Bottom);
    em.feed(&b"line\r\n".repeat(10000));
    em.feed(b"FOLLOW");
    assert_eq!(em.term.display_offset(), 0);
    let screen: String = em.term.snapshot().cells().map(|c| c.c).collect();
    assert!(screen.contains("FOLLOW"));
}

#[test]
fn kitty_keyboard_and_mouse_follow_live_modes() {
    let mut e = Emulator::new(TEST_SIZE);
    assert_eq!(e.term.key("c", 2, 1), b"\x03");
    e.feed(b"\x1b[>3u");
    assert_eq!(e.term.key("c", 2, 1), b"\x1b[99;5u");
    assert_eq!(e.term.key("c", 2, 0), b"\x1b[99;5:3u");
    e.feed(b"\x1b[<u\x1b[?1002h\x1b[?1006h");
    assert_eq!(e.term.mouse(2., 3., 0), b"\x1b[<0;3;4M");
    assert_eq!(e.term.mouse(2., 3., 3), b"\x1b[<0;3;4m");
}

#[test]
fn reloading_recolors_existing_cells_and_answers_osc_queries() {
    let mut em = Emulator::new(TEST_SIZE);
    let original = em.appearance.clone();
    em.feed(b"\x1b[31;48;5;255mA\x1b[38;2;1;2;3mB");
    let before = em.term.snapshot().rows[0][0].fg;
    let mut style = Appearance::defaults(true);
    style.palette.insert(1, 0x123456);
    style.palette.insert(255, 0xabcdef);
    style.foreground = Some(0x112233);
    style.background = Some(0x445566);
    let style = Arc::new(style);
    em.set_appearance(&style);
    let screen = em.term.snapshot();
    assert_eq!(screen.rows[0][0].fg, Some(0x123456));
    assert_eq!(screen.rows[0][0].bg, Some(0xabcdef));
    assert_eq!(screen.rows[0][1].fg, Some(0x010203));
    let replies = String::from_utf8(em.feed(b"\x1b]10;?\x07\x1b]11;?\x07\x1b]4;1;?\x07")).unwrap();
    for rgb in ["1111/2222/3333", "4444/5555/6666", "1212/3434/5656"] {
        assert!(replies.contains(rgb), "{replies:?}");
    }
    em.feed(b"\x1b]4;1;rgb:ff/00/00\x07");
    em.set_appearance(&style);
    assert_eq!(em.term.snapshot().rows[0][0].fg, Some(0xff0000));
    em.feed(b"\x1b]104;1\x07");
    assert_eq!(em.term.snapshot().rows[0][0].fg, Some(0x123456));
    em.set_appearance(&original);
    assert_eq!(em.term.snapshot().rows[0][0].fg, before);
}
