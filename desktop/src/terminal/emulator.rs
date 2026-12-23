use super::graphics::{Change, Graphics, Picture};
use alacritty_terminal::{
    Term,
    event::{Event, EventListener, WindowSize},
    grid::Dimensions,
    term::{Config, Osc52, TermMode},
    vte::ansi::{Processor, Rgb},
};
use std::sync::{Arc, Mutex};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
    pub width: u16,
    pub height: u16,
}
impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }
    fn screen_lines(&self) -> usize {
        self.rows as usize
    }
    fn columns(&self) -> usize {
        self.cols as usize
    }
}
#[derive(Default, Clone)]
pub struct Events(Arc<Mutex<Vec<Event>>>);
impl EventListener for Events {
    fn send_event(&self, e: Event) {
        match e {
            Event::PtyWrite(_)
            | Event::ColorRequest(..)
            | Event::TextAreaSizeRequest(_)
            | Event::Title(_)
            | Event::ResetTitle => self.0.lock().unwrap().push(e),
            _ => (),
        }
    }
}
pub struct Emulator {
    pub term: Term<Events>,
    parser: Processor,
    pub(super) graphics: Graphics,
    events: Events,
    pub size: Size,
    pub epoch: u64,
    pub paste_unconfirmed: bool,
    pub title: String,
    pub dark: bool,
}
impl Emulator {
    pub fn sync_due(&self) -> bool {
        self.parser
            .sync_timeout()
            .sync_timeout()
            .is_some_and(|t| t <= std::time::Instant::now())
    }
    pub fn new(size: Size) -> Self {
        let events = Events::default();
        let term = Term::new(
            Config {
                osc52: Osc52::Disabled,
                scrolling_history: 5000,
                ..Default::default()
            },
            &size,
            events.clone(),
        );
        Self {
            term,
            events,
            size,
            parser: Processor::default(),
            graphics: Graphics::default(),
            epoch: 0,
            paste_unconfirmed: false,
            title: String::new(),
            dark: true,
        }
    }
    pub fn resize(&mut self, s: Size) {
        if (self.size.cols, self.size.rows) != (s.cols, s.rows) {
            self.graphics.clear();
        }
        self.term.resize(s);
        self.size = s;
    }
    pub fn picture(&self) -> Option<&Picture> {
        self.graphics.picture.as_ref()
    }
    pub fn awaiting_captions(&self) -> bool {
        matches!(self.graphics.pending, Some(Change::Place(_)))
    }
    fn observe_modes(&mut self, old: TermMode) {
        let new = self.paste_mode();
        if old != new {
            self.epoch += 1;
            if (old ^ new).contains(TermMode::ALT_SCREEN) {
                self.graphics.clear();
            }
        }
    }
    fn advance(&mut self, bytes: &[u8]) {
        // Observe reset+set even if the reader coalesced both sequences into a single read.
        for chunk in bytes.split_inclusive(|b| matches!(b, b'h' | b'l' | b'c')) {
            let old = self.paste_mode();
            self.parser.advance(&mut self.term, chunk);
            self.observe_modes(old);
            if self.parser.sync_timeout().sync_timeout().is_none() {
                self.graphics.commit();
            }
        }
    }
    pub fn feed(&mut self, mut bytes: &[u8]) -> Vec<u8> {
        if self.sync_due() {
            let old = self.paste_mode();
            self.parser.stop_sync(&mut self.term);
            self.observe_modes(old);
            self.graphics.commit();
        }
        while !bytes.is_empty() {
            let (n, payload, change) = self.graphics.scan(bytes);
            if !payload {
                self.advance(&bytes[..n]);
            }
            bytes = &bytes[n..];
            let Some(mut change) = change else { continue };
            let synced = self.parser.sync_timeout().sync_timeout().is_some();
            if let Change::Place(picture) = &mut change {
                // VTE buffers cursor motion inside DEC 2026. Materialize the
                // anchor before the following captions move the cursor again.
                if synced {
                    let old = self.paste_mode();
                    self.parser.stop_sync(&mut self.term);
                    self.observe_modes(old);
                    self.parser.advance(&mut self.term, b"\x1b[?2026h");
                }
                let anchor = self.term.grid().cursor.point;
                picture.col = anchor.column.0;
                picture.row = anchor.line.0.max(0) as usize;
            }
            self.graphics.pending = Some(change);
            if !synced {
                self.graphics.commit();
            }
        }
        if self.term.mode().contains(TermMode::BRACKETED_PASTE) {
            self.paste_unconfirmed = false;
        }
        let mut replies = Vec::new();
        let s = self.size;
        for event in self.events.0.lock().unwrap().drain(..) {
            match event {
                Event::PtyWrite(x) => replies.extend(x.as_bytes()),
                Event::TextAreaSizeRequest(f) => replies.extend(
                    f(WindowSize {
                        num_lines: s.rows,
                        num_cols: s.cols,
                        cell_width: s.width,
                        cell_height: s.height,
                    })
                    .as_bytes(),
                ),
                Event::ColorRequest(i, f) => {
                    let default = if i == 257 {
                        if self.dark {
                            Rgb { r: 24, g: 24, b: 27 }
                        } else {
                            Rgb {
                                r: 255,
                                g: 255,
                                b: 255,
                            }
                        }
                    } else if self.dark {
                        Rgb {
                            r: 228,
                            g: 228,
                            b: 231,
                        }
                    } else {
                        Rgb { r: 24, g: 24, b: 27 }
                    };
                    replies.extend(f(self.term.colors()[i].unwrap_or(default)).as_bytes())
                }
                Event::Title(t) => {
                    self.title = t.chars().filter(|c| !c.is_control()).take(64).collect()
                }
                Event::ResetTitle => self.title.clear(),
                _ => (),
            }
        }
        replies
    }
    pub fn paste_mode(&self) -> TermMode {
        *self.term.mode() & (TermMode::BRACKETED_PASTE | TermMode::ALT_SCREEN)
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
    assert_eq!(
        e.term.renderable_content().display_iter.next().unwrap().c,
        '中'
    );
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
    use alacritty_terminal::{grid::Scroll, term::cell::Flags, vte::ansi::Color};
    let mut em = Emulator::new(TEST_SIZE);
    let reply = em.feed(b"\x1b]52;c;QVBQ\x07\x1b]52;c;?\x07\x1b[?2004h\x1b[?2004l\x1b[?2004h");
    assert!(reply.is_empty());
    assert_eq!(em.epoch, 3);
    assert!(!em.feed(b"\x1b]10;?\x07").is_empty());
    let dark_bg = String::from_utf8(em.feed(b"\x1b]11;?\x07")).unwrap();
    assert!(dark_bg.contains("1818/1818/1b1b"), "dark bg: {dark_bg}");
    em.dark = false;
    let light_bg = String::from_utf8(em.feed(b"\x1b]11;?\x07")).unwrap();
    assert!(light_bg.contains("ffff/ffff/ffff"), "light bg: {light_bg}");
    em.dark = true;
    assert!(!em.feed(b"\x1b[14t").is_empty());
    em.feed("\x1b[38;5;120m中\x1b[38;2;11;22;33ma\u{301}".as_bytes());
    {
        let mut cells = em.term.renderable_content().display_iter;
        let first = cells.next().unwrap();
        assert_eq!(first.fg, Color::Indexed(120));
        assert!(
            cells
                .next()
                .unwrap()
                .flags
                .contains(Flags::WIDE_CHAR_SPACER)
        );
        let a = cells.next().unwrap();
        assert_eq!(a.zerowidth().unwrap(), &['\u{301}']);
        assert_eq!(
            a.fg,
            Color::Spec(Rgb {
                r: 11,
                g: 22,
                b: 33
            })
        );
    }
    em.feed(b"\x1b[?1049h");
    assert!(em.paste_mode().contains(TermMode::ALT_SCREEN));
    em.feed(b"\x1b[?1049l");
    assert_eq!(
        em.term.renderable_content().display_iter.next().unwrap().c,
        '中'
    );
    em.feed(&b"x\r\n".repeat(5100));
    assert_eq!(em.term.grid().history_size(), 5000);
    em.term.scroll_display(Scroll::Delta(50));
    em.feed(b"x\r\n");
    assert_eq!(em.term.grid().display_offset(), 51);
}
