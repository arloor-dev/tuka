use super::*;
pub(super) fn arrow(c: char, m: Mode, modifier: u8) -> Vec<u8> {
    if modifier > 1 {
        format!("\x1b[1;{modifier}{c}")
    } else if m.contains(Mode::APP_CURSOR) {
        format!("\x1bO{c}")
    } else {
        format!("\x1b[{c}")
    }
    .into_bytes()
}
fn encode(key: &str, m: Mode, mods: Modifiers) -> Option<Vec<u8>> {
    let modifier = 1 + mods.shift as u8 + 2 * mods.alt as u8 + 4 * mods.control as u8;
    if mods.control && !mods.alt && key.len() == 1 {
        let b = key.as_bytes()[0].to_ascii_uppercase();
        if (64..=95).contains(&b) || b == 32 {
            return Some(vec![b & 31]);
        }
        if b == b'/' {
            return Some(vec![0x1f]);
        }
    }
    let bytes: &[u8] = match key {
        "escape" => b"\x1b",
        "enter" | "return" => b"\r",
        "backspace" if mods.alt && !mods.control => b"\x1b\x7f",
        "backspace" if mods.control && !mods.alt => b"\x17",
        "backspace" => b"\x7f",
        "tab" if mods.shift => b"\x1b[Z",
        "tab" => b"\t",
        // macOS standard word navigation (matches Terminal.app / iTerm2 / Ghostty / VS Code)
        "left" if cfg!(target_os = "macos") && mods.alt && !mods.control && !mods.shift => b"\x1bb",
        "right" if cfg!(target_os = "macos") && mods.alt && !mods.control && !mods.shift => {
            b"\x1bf"
        }
        _ => {
            if let Some(i) = ["up", "down", "right", "left", "home", "end"]
                .iter()
                .position(|k| *k == key)
            {
                return Some(arrow(['A', 'B', 'C', 'D', 'H', 'F'][i], m, modifier));
            }
            if let Some(i) = ["f1", "f2", "f3", "f4"].iter().position(|k| *k == key) {
                return Some(arrow((b'P' + i as u8) as char, Mode::APP_CURSOR, modifier));
            }
            if let Some(i) = [
                "insert", "delete", "pageup", "pagedown", "f5", "f6", "f7", "f8", "f9", "f10",
                "f11", "f12",
            ]
            .iter()
            .position(|k| *k == key)
            {
                let n = [2, 3, 5, 6, 15, 17, 18, 19, 20, 21, 23, 24][i];
                return Some(
                    if modifier == 1 {
                        format!("\x1b[{n}~")
                    } else {
                        format!("\x1b[{n};{modifier}~")
                    }
                    .into_bytes(),
                );
            }
            if mods.alt && !cfg!(target_os = "macos") && !mods.control && key.len() == 1 {
                return Some(vec![27, key.as_bytes()[0]]);
            }
            return None;
        }
    };
    Some(bytes.to_vec())
}
impl View {
    pub(super) fn key(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        if !(self.valid)(cx) || w.has_active_dialog(cx) || !self.focus.is_focused(w) {
            return;
        }
        let k = &e.keystroke;
        let mods = k.modifiers;
        let key = k.key.as_str();
        if self.composing() {
            return;
        }
        // Workbench new-terminal shortcut. Shift+backquote may be normalized to "~".
        if mods.control
            && !mods.platform
            && !mods.alt
            && matches!(key, "`" | "~" | "backquote")
            && (mods.shift || key == "~")
        {
            return;
        }
        // Let the panel toggle shortcut bubble up to TukaApp::terminal_shortcut (Cmd+J on macOS, Ctrl+J on Windows).
        if (!cfg!(target_os = "macos")
            && mods.control
            && !mods.platform
            && !mods.alt
            && !mods.shift
            && key.eq_ignore_ascii_case("j"))
            || (cfg!(target_os = "macos")
                && mods.platform
                && !mods.control
                && !mods.alt
                && !mods.shift
                && key.eq_ignore_ascii_case("j"))
        {
            return;
        }
        let mode = self.session.mode().unwrap_or_default().0;
        // Cross-platform Ctrl+Tab / Ctrl+Shift+Tab switches terminal tabs
        if mods.control && !mods.platform && !mods.alt && key == "tab" {
            (self.dispatch)(Command::SwitchTab(if mods.shift { -1 } else { 1 }), w, cx);
            cx.stop_propagation();
            return;
        }
        // Shift + PageUp/PageDown/Home/End scrolls scrollback history outside alt-screen
        if mods.shift
            && !mods.control
            && !mods.alt
            && !mods.platform
            && !mode.contains(Mode::ALT_SCREEN)
        {
            let scroll = match key {
                "pageup" => Some(Scroll::PageUp),
                "pagedown" => Some(Scroll::PageDown),
                "home" => Some(Scroll::Top),
                "end" => Some(Scroll::Bottom),
                _ => None,
            };
            if let Some(scroll) = scroll {
                self.session.scroll_display(scroll);
                cx.notify();
                cx.stop_propagation();
                return;
            }
        }
        if cfg!(target_os = "macos") && mods.platform && !mods.control && !mods.alt {
            if mods.shift || matches!(key, "{" | "}") {
                match key {
                    "[" | "{" => {
                        (self.dispatch)(Command::SwitchTab(-1), w, cx);
                        cx.stop_propagation();
                        return;
                    }
                    "]" | "}" => {
                        (self.dispatch)(Command::SwitchTab(1), w, cx);
                        cx.stop_propagation();
                        return;
                    }
                    "l" => {
                        (self.dispatch)(Command::Quote, w, cx);
                        cx.stop_propagation();
                        return;
                    }
                    _ => return,
                }
            }
            match key {
                "c" => self.copy(cx),
                "v" => {
                    if let Some(s) = cx.read_from_clipboard().and_then(|c| c.text()) {
                        (self.dispatch)(Command::Paste(s), w, cx)
                    }
                }
                "w" => (self.dispatch)(Command::Close, w, cx),
                "k" => (self.dispatch)(Command::Clear, w, cx),
                "a" => {
                    self.session.select_all();
                    (self.dispatch)(Command::Changed, w, cx);
                    cx.notify();
                }
                "left" => self.session.input(vec![0x01]),
                "right" => self.session.input(vec![0x05]),
                "backspace" => self.session.input(vec![0x15]),
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" => {
                    let idx = (key.as_bytes()[0] - b'1') as usize;
                    (self.dispatch)(Command::SelectTab(idx), w, cx);
                }
                "9" => (self.dispatch)(Command::SelectTab(usize::MAX), w, cx),
                _ => return,
            }
            cx.stop_propagation();
            return;
        }
        if !cfg!(target_os = "macos") && mods.control && mods.shift && !mods.alt && !mods.platform {
            match key {
                "c" => self.copy(cx),
                "v" => {
                    if let Some(s) = cx.read_from_clipboard().and_then(|c| c.text()) {
                        (self.dispatch)(Command::Paste(s), w, cx)
                    }
                }
                "w" => (self.dispatch)(Command::Close, w, cx),
                "k" => (self.dispatch)(Command::Clear, w, cx),
                "a" => {
                    self.session.select_all();
                    (self.dispatch)(Command::Changed, w, cx);
                    cx.notify();
                }
                "l" => (self.dispatch)(Command::Quote, w, cx),
                _ => return,
            }
            cx.stop_propagation();
            return;
        }
        if mods.platform {
            return;
        }
        let legacy = encode(key, mode, mods);
        let word_navigation = cfg!(target_os = "macos")
            && mods.alt
            && !mods.control
            && !mods.shift
            && matches!(key, "left" | "right");
        if word_navigation || (mods.control && key == "backspace" && mode.bits() >> 8 == 0) {
            if let Some(bytes) = legacy {
                self.session.input(bytes);
                cx.stop_propagation()
            }
            return;
        }
        // Ordinary text stays on GPUI's IME path unless the application explicitly
        // requests Kitty report-all-keys mode.
        if legacy.is_none() && !mode.contains(Mode::KITTY_ALL) && !mods.control {
            return;
        }
        let bytes = self.encode_key(key, mods, if e.is_held { 2 } else { 1 });
        if !bytes.is_empty() {
            if mode.contains(Mode::KITTY_EVENTS) {
                self.pressed.insert(key.to_owned());
            }
            self.session.input(bytes);
            cx.stop_propagation()
        } else if let Some(bytes) = legacy {
            self.session.input(bytes);
            cx.stop_propagation()
        }
    }
    fn encode_key(&self, key: &str, mods: Modifiers, action: i32) -> Vec<u8> {
        let bits = mods.shift as u16 | ((mods.control as u16) << 1) | ((mods.alt as u16) << 2);
        self.session
            .grid
            .lock()
            .unwrap()
            .as_mut()
            .map(|e| e.term.key(key, bits, action))
            .unwrap_or_default()
    }
    pub(super) fn key_up(&mut self, e: &KeyUpEvent, w: &mut Window, cx: &mut Context<Self>) {
        let key = e.keystroke.key.as_str();
        if self.pressed.remove(key)
            && (self.valid)(cx)
            && self.focus.is_focused(w)
            && !w.has_active_dialog(cx)
        {
            let bytes = self.encode_key(key, e.keystroke.modifiers, 0);
            if !bytes.is_empty() {
                self.session.input(bytes);
                cx.stop_propagation()
            }
        }
    }
}
impl EntityInputHandler for View {
    fn text_for_range(
        &mut self,
        r: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let text: Vec<_> = self.marked.encode_utf16().collect();
        let s = String::from_utf16(text.get(r.clone())?).ok()?;
        *adjusted = Some(r);
        Some(s)
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.selection.clone(),
            reversed: false,
        })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.composing()
            .then(|| 0..self.marked.encode_utf16().count())
    }
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked.clear();
        self.selection = 0..0;
        cx.notify()
    }
    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        s: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.unmark_text(w, cx);
        if !(self.valid)(cx) || !self.focus.is_focused(w) || w.has_active_dialog(cx) || s.is_empty()
        {
            return;
        }
        if s.chars().any(char::is_control) {
            (self.dispatch)(Command::Paste(s.into()), w, cx)
        } else {
            self.session.input(s.as_bytes().to_vec())
        }
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        r: Option<Range<usize>>,
        s: &str,
        sel: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut text: Vec<_> = self.marked.encode_utf16().collect();
        let r = r
            .filter(|r| r.start <= r.end && r.end <= text.len())
            .unwrap_or(0..text.len());
        text.splice(r, s.encode_utf16());
        self.marked = String::from_utf16_lossy(&text);
        self.selection = sel
            .filter(|r| r.end <= text.len())
            .unwrap_or(text.len()..text.len());
        cx.notify()
    }
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(self.cursor)
    }
    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.selection.end)
    }
}
#[::core::prelude::v1::test]
fn keys() {
    for (k, b) in [
        ("b", 2),
        ("c", 3),
        ("n", 14),
        ("s", 19),
        ("/", 0x1f),
        ("escape", 27),
    ] {
        assert_eq!(
            encode(
                k,
                Mode::empty(),
                Modifiers {
                    control: true,
                    ..Default::default()
                }
            ),
            Some(vec![b])
        )
    }
    assert_eq!(
        encode(
            "backspace",
            Mode::empty(),
            Modifiers {
                alt: true,
                ..Default::default()
            }
        ),
        Some(b"\x1b\x7f".to_vec())
    );
    assert_eq!(
        encode(
            "backspace",
            Mode::empty(),
            Modifiers {
                control: true,
                ..Default::default()
            }
        ),
        Some(vec![0x17])
    );
    #[cfg(target_os = "macos")]
    {
        assert_eq!(
            encode(
                "left",
                Mode::empty(),
                Modifiers {
                    alt: true,
                    ..Default::default()
                }
            ),
            Some(b"\x1bb".to_vec())
        );
        assert_eq!(
            encode(
                "right",
                Mode::empty(),
                Modifiers {
                    alt: true,
                    ..Default::default()
                }
            ),
            Some(b"\x1bf".to_vec())
        );
    }
    assert_eq!(
        encode("up", Mode::APP_CURSOR, Modifiers::default()).unwrap(),
        b"\x1bOA"
    );
    assert!(encode("中", Mode::empty(), Modifiers::default()).is_none())
}
