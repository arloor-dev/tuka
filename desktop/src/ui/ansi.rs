//! ANSI SGR escape-sequence parser and GPUI styled-text renderer for tool and
//! background-task terminal outputs.
//!
//! Supports standard 16-color (light/dark contrast-calibrated palettes), 256-color
//! xterm palette, 24-bit TrueColor (both `;` and `:` sub-parameter forms), bold,
//! dim, italic, underline, strikethrough, and reverse video. Non-SGR CSI/OSC
//! control sequences are stripped cleanly, CRLF is normalized, and standalone CR
//! overwrites the current line like a terminal progress bar.

use crate::ui::selectable_text::{SelectableRichText, selectable_text};
use gpui::{
    ElementId, FontStyle, FontWeight, HighlightStyle, Hsla, StrikethroughStyle, UnderlineStyle,
    px, rgb,
};
use std::ops::Range;

// Light-mode 16-color ANSI palette calibrated for readability on #f7f6f2 / #f3f2ee / #ffffff.
const ANSI_LIGHT_16: [u32; 16] = [
    0x24292f, // 0 Black
    0xcf222e, // 1 Red
    0x116329, // 2 Green
    0x9a6700, // 3 Yellow
    0x0969da, // 4 Blue
    0x8250df, // 5 Magenta
    0x1b7c83, // 6 Cyan
    0x57606a, // 7 White (muted slate for contrast on light bg)
    0x6e7781, // 8 Bright Black (Gray)
    0xa40e26, // 9 Bright Red
    0x1a7f37, // 10 Bright Green
    0x7d4e00, // 11 Bright Yellow
    0x218bff, // 12 Bright Blue
    0xa475f9, // 13 Bright Magenta
    0x3192aa, // 14 Bright Cyan
    0x8c959f, // 15 Bright White
];

// Dark-mode 16-color ANSI palette calibrated for readability on #111215 / #17181c / #1e2026.
const ANSI_DARK_16: [u32; 16] = [
    0x484f58, // 0 Black
    0xff7b72, // 1 Red
    0x3fb950, // 2 Green
    0xd29922, // 3 Yellow
    0x58a6ff, // 4 Blue
    0xbc8cff, // 5 Magenta
    0x39c5cf, // 6 Cyan
    0xb1bac4, // 7 White
    0x6e7681, // 8 Bright Black (Gray)
    0xffa198, // 9 Bright Red
    0x56d364, // 10 Bright Green
    0xe3b341, // 11 Bright Yellow
    0x79c0ff, // 12 Bright Blue
    0xd2a8ff, // 13 Bright Magenta
    0x56d4dd, // 14 Bright Cyan
    0xf0f6fc, // 15 Bright White
];

#[derive(Debug, Clone)]
pub struct AnsiParsed {
    pub text: String,
    pub highlights: Vec<(Range<usize>, HighlightStyle)>,
}

/// Fast check for whether `input` contains an ANSI escape initiator (ESC or C1 CSI).
pub fn has_ansi(input: &str) -> bool {
    input.as_bytes().contains(&0x1b) || input.contains('\u{009b}')
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AnsiSgrState {
    fg: Option<Hsla>,
    bg: Option<Hsla>,
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    strikethrough: bool,
    inverse: bool,
}

impl AnsiSgrState {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn is_plain(&self) -> bool {
        self.fg.is_none()
            && self.bg.is_none()
            && !self.bold
            && !self.dim
            && !self.italic
            && !self.underline
            && !self.strikethrough
            && !self.inverse
    }

    fn to_highlight(&self, default_fg: Hsla, default_bg: Hsla) -> Option<HighlightStyle> {
        if self.is_plain() {
            return None;
        }
        let (mut fg, bg) = if self.inverse {
            (Some(self.bg.unwrap_or(default_bg)), Some(self.fg.unwrap_or(default_fg)))
        } else {
            (self.fg, self.bg)
        };
        if self.dim {
            fg = Some(fg.unwrap_or(default_fg).opacity(0.6));
        }
        let line_color = fg.or(Some(default_fg));
        Some(HighlightStyle {
            color: fg,
            background_color: bg,
            font_weight: self.bold.then_some(FontWeight::BOLD),
            font_style: self.italic.then_some(FontStyle::Italic),
            underline: self.underline.then_some(UnderlineStyle {
                thickness: px(1.),
                color: line_color,
                wavy: false,
            }),
            strikethrough: self.strikethrough.then_some(StrikethroughStyle {
                thickness: px(1.),
                color: line_color,
            }),
            ..Default::default()
        })
    }

    fn apply_sgr(&mut self, params: &str, is_dark: bool) {
        if params.is_empty() {
            self.reset();
            return;
        }
        // Reject private-mode prefixes like `?` or `>` which are not SGR.
        if params.bytes().any(|b| !b.is_ascii_digit() && b != b';' && b != b':') {
            return;
        }

        let tokens: Vec<&str> = params.split(';').collect();
        let mut i = 0;
        while i < tokens.len() {
            let tok = tokens[i];
            // Handle colon-separated extended color forms: `38:5:N`, `38:2:R:G:B`, `38:2::R:G:B`.
            if tok.contains(':') {
                let subs: Vec<Option<u16>> = tok
                    .split(':')
                    .map(|p| if p.is_empty() { None } else { p.parse::<u16>().ok() })
                    .collect();
                match subs.first().copied().flatten() {
                    Some(38) => {
                        if let Some(color) = parse_colon_color(&subs[1..], is_dark) {
                            self.fg = Some(color);
                        }
                    }
                    Some(48) => {
                        if let Some(color) = parse_colon_color(&subs[1..], is_dark) {
                            self.bg = Some(color);
                        }
                    }
                    Some(code) => self.apply_single_code(code, is_dark),
                    None => self.reset(),
                }
                i += 1;
                continue;
            }

            let code = if tok.is_empty() {
                0
            } else {
                match tok.parse::<u16>() {
                    Ok(v) => v,
                    Err(_) => {
                        i += 1;
                        continue;
                    }
                }
            };

            match code {
                38 | 48 => {
                    let is_fg = code == 38;
                    if let Some(mode) = tokens.get(i + 1).and_then(|s| s.parse::<u16>().ok()) {
                        match mode {
                            5 => {
                                if let Some(idx) =
                                    tokens.get(i + 2).and_then(|s| s.parse::<u8>().ok())
                                {
                                    let c = xterm_256_color(idx, is_dark);
                                    if is_fg {
                                        self.fg = Some(c);
                                    } else {
                                        self.bg = Some(c);
                                    }
                                    i += 3;
                                    continue;
                                }
                            }
                            2 => {
                                if let (Some(r), Some(g), Some(b)) = (
                                    tokens.get(i + 2).and_then(|s| s.parse::<u8>().ok()),
                                    tokens.get(i + 3).and_then(|s| s.parse::<u8>().ok()),
                                    tokens.get(i + 4).and_then(|s| s.parse::<u8>().ok()),
                                ) {
                                    let c = rgb_u8(r, g, b);
                                    if is_fg {
                                        self.fg = Some(c);
                                    } else {
                                        self.bg = Some(c);
                                    }
                                    i += 5;
                                    continue;
                                }
                            }
                            _ => {}
                        }
                    }
                    i += 1;
                }
                _ => {
                    self.apply_single_code(code, is_dark);
                    i += 1;
                }
            }
        }
    }

    fn apply_single_code(&mut self, code: u16, is_dark: bool) {
        match code {
            0 => self.reset(),
            1 => self.bold = true,
            2 => self.dim = true,
            3 => self.italic = true,
            4 => self.underline = true,
            7 => self.inverse = true,
            9 => self.strikethrough = true,
            21 | 22 => {
                self.bold = false;
                self.dim = false;
            }
            23 => self.italic = false,
            24 => self.underline = false,
            27 => self.inverse = false,
            29 => self.strikethrough = false,
            30..=37 => self.fg = Some(ansi_16_color((code - 30) as usize, is_dark)),
            39 => self.fg = None,
            40..=47 => self.bg = Some(ansi_16_color((code - 40) as usize, is_dark)),
            49 => self.bg = None,
            90..=97 => self.fg = Some(ansi_16_color((code - 90 + 8) as usize, is_dark)),
            100..=107 => self.bg = Some(ansi_16_color((code - 100 + 8) as usize, is_dark)),
            _ => {}
        }
    }
}

fn parse_colon_color(subs: &[Option<u16>], is_dark: bool) -> Option<Hsla> {
    match subs.first().copied().flatten()? {
        5 => {
            let idx = u8::try_from(subs.get(1).copied().flatten()?).ok()?;
            Some(xterm_256_color(idx, is_dark))
        }
        2 => {
            // Supports both `38:2:R:G:B` (4 parts) and ITU `38:2:<cs>:R:G:B` (5+ parts).
            let offset = if subs.len() >= 5 { 2 } else { 1 };
            let r = u8::try_from(subs.get(offset).copied().flatten()?).ok()?;
            let g = u8::try_from(subs.get(offset + 1).copied().flatten()?).ok()?;
            let b = u8::try_from(subs.get(offset + 2).copied().flatten()?).ok()?;
            Some(rgb_u8(r, g, b))
        }
        _ => None,
    }
}

fn rgb_u8(r: u8, g: u8, b: u8) -> Hsla {
    rgb(((r as u32) << 16) | ((g as u32) << 8) | (b as u32)).into()
}

fn ansi_16_color(index: usize, is_dark: bool) -> Hsla {
    let palette = if is_dark {
        &ANSI_DARK_16
    } else {
        &ANSI_LIGHT_16
    };
    rgb(palette[index.min(15)]).into()
}

fn xterm_256_color(index: u8, is_dark: bool) -> Hsla {
    match index {
        0..=15 => ansi_16_color(index as usize, is_dark),
        16..=231 => {
            const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];
            let n = (index - 16) as usize;
            let r = CUBE[n / 36];
            let g = CUBE[(n / 6) % 6];
            let b = CUBE[n % 6];
            rgb_u8(r, g, b)
        }
        232..=255 => {
            let level = 8 + (index - 232) * 10;
            rgb_u8(level, level, level)
        }
    }
}

/// Parses `input` into plain UTF-8 text and sorted, non-overlapping GPUI
/// `HighlightStyle` byte ranges.
pub fn parse_ansi(input: &str, is_dark: bool, default_fg: Hsla, default_bg: Hsla) -> AnsiParsed {
    parse_ansi_with_state(
        input,
        AnsiSgrState::default(),
        is_dark,
        default_fg,
        default_bg,
    )
    .0
}

pub fn parse_ansi_with_state(
    input: &str,
    initial_state: AnsiSgrState,
    is_dark: bool,
    default_fg: Hsla,
    default_bg: Hsla,
) -> (AnsiParsed, AnsiSgrState) {
    let bytes = input.as_bytes();
    let mut text = String::with_capacity(input.len());
    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    let mut state = initial_state;
    let mut line_start = 0usize;
    let mut pending_cr = false;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if b == 0x1b {
            if let Some((next_i, sgr_params)) = consume_esc_sequence(input, i) {
                if let Some(params) = sgr_params {
                    state.apply_sgr(params, is_dark);
                }
                i = next_i;
                continue;
            }
            // Incomplete trailing ESC sequence: drop cleanly.
            break;
        }
        // C1 8-bit CSI (`U+009B`, UTF-8 bytes `0xC2 0x9B`).
        if b == 0xc2 && i + 1 < bytes.len() && bytes[i + 1] == 0x9b {
            if let Some((next_i, sgr_params)) = consume_csi(input, i + 2) {
                if let Some(params) = sgr_params {
                    state.apply_sgr(params, is_dark);
                }
                i = next_i;
                continue;
            }
            break;
        }
        if b == b'\r' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                text.push('\n');
                line_start = text.len();
                pending_cr = false;
                i += 2;
            } else {
                pending_cr = true;
                i += 1;
            }
            continue;
        }
        if b == b'\n' {
            text.push('\n');
            line_start = text.len();
            pending_cr = false;
            i += 1;
            continue;
        }

        // Plain text run up to the next ESC / C1 CSI / CR / LF.
        let run_start = i;
        while i < bytes.len() {
            let cur = bytes[i];
            if cur == 0x1b || cur == b'\r' || cur == b'\n' {
                break;
            }
            if cur == 0xc2 && i + 1 < bytes.len() && bytes[i + 1] == 0x9b {
                break;
            }
            i += 1;
        }
        let chunk = &input[run_start..i];
        if chunk.is_empty() {
            continue;
        }
        if pending_cr {
            truncate_to_line_start(&mut text, &mut highlights, line_start);
            pending_cr = false;
        }
        let out_start = text.len();
        text.push_str(chunk);
        let out_end = text.len();
        if let Some(style) = state.to_highlight(default_fg, default_bg) {
            if let Some((prev_range, prev_style)) = highlights.last_mut()
                && prev_range.end == out_start
                && *prev_style == style
            {
                prev_range.end = out_end;
            } else {
                highlights.push((out_start..out_end, style));
            }
        }
    }

    (AnsiParsed { text, highlights }, state)
}

/// Returns clean plain text with all ANSI escape sequences removed and line
/// endings / carriage-return overwrites normalized.
pub fn strip_ansi(input: &str) -> String {
    if !has_ansi(input) && !input.contains('\r') {
        return input.to_owned();
    }
    let transparent = Hsla::default();
    parse_ansi(input, false, transparent, transparent).text
}

/// Builds a `SelectableRichText` element with ANSI colors and attributes applied.
pub fn selectable_ansi_text(
    id: impl Into<ElementId>,
    raw: &str,
    is_dark: bool,
    default_fg: Hsla,
    default_bg: Hsla,
) -> SelectableRichText {
    let parsed = parse_ansi(raw, is_dark, default_fg, default_bg);
    if parsed.highlights.is_empty() {
        selectable_text(id, parsed.text)
    } else {
        selectable_text(id, parsed.text).with_highlights(parsed.highlights)
    }
}

fn truncate_to_line_start(
    text: &mut String,
    highlights: &mut Vec<(Range<usize>, HighlightStyle)>,
    line_start: usize,
) {
    text.truncate(line_start);
    while let Some((range, _)) = highlights.last_mut() {
        if range.start >= line_start {
            highlights.pop();
        } else if range.end > line_start {
            range.end = line_start;
            break;
        } else {
            break;
        }
    }
}

/// Consumes an escape sequence starting at `esc_idx` (where `input.as_bytes()[esc_idx] == 0x1b`).
/// Returns `Some((next_index, Some(sgr_params)))` for CSI SGR (`m`),
/// `Some((next_index, None))` for other complete escape sequences to strip,
/// or `None` if the sequence is incomplete at the end of `input`.
fn consume_esc_sequence(input: &str, esc_idx: usize) -> Option<(usize, Option<&str>)> {
    let bytes = input.as_bytes();
    let next = *bytes.get(esc_idx + 1)?;
    match next {
        b'[' => consume_csi(input, esc_idx + 2),
        // OSC: `ESC ] ... (BEL | ST)`
        b']' => {
            let mut j = esc_idx + 2;
            while j < bytes.len() {
                if bytes[j] == 0x07 {
                    return Some((j + 1, None));
                }
                if bytes[j] == 0x1b && j + 1 < bytes.len() && bytes[j + 1] == b'\\' {
                    return Some((j + 2, None));
                }
                j += 1;
            }
            None
        }
        // DCS / SOS / PM / APC strings terminated by ST (`ESC \`).
        b'P' | b'X' | b'^' | b'_' => {
            let mut j = esc_idx + 2;
            while j < bytes.len() {
                if bytes[j] == 0x1b && j + 1 < bytes.len() && bytes[j + 1] == b'\\' {
                    return Some((j + 2, None));
                }
                j += 1;
            }
            None
        }
        // Intermediate bytes (`0x20..=0x2F`) followed by one final byte (`0x30..=0x7E`), e.g. `ESC ( B`.
        0x20..=0x2f => {
            let mut j = esc_idx + 2;
            while j < bytes.len() && (0x20..=0x2f).contains(&bytes[j]) {
                j += 1;
            }
            if j < bytes.len() && (0x30..=0x7e).contains(&bytes[j]) {
                Some((j + 1, None))
            } else {
                None
            }
        }
        // Single-character Fe/Fp/Fs escape (e.g. `ESC =`, `ESC >`, `ESC 7`, `ESC 8`).
        0x30..=0x7e => Some((esc_idx + 2, None)),
        // Unrecognized byte after ESC: skip just the ESC byte so following text isn't lost.
        _ => Some((esc_idx + 1, None)),
    }
}

/// Consumes CSI parameters + intermediates + final byte starting right after `ESC [` or C1 CSI.
fn consume_csi(input: &str, start: usize) -> Option<(usize, Option<&str>)> {
    let bytes = input.as_bytes();
    let mut j = start;
    // Parameter bytes: `0x30..=0x3F` (`0-9:;<=>?`).
    while j < bytes.len() && (0x30..=0x3f).contains(&bytes[j]) {
        j += 1;
    }
    let param_end = j;
    // Intermediate bytes: `0x20..=0x2F`.
    while j < bytes.len() && (0x20..=0x2f).contains(&bytes[j]) {
        j += 1;
    }
    if j >= bytes.len() {
        return None;
    }
    let final_byte = bytes[j];
    if (0x40..=0x7e).contains(&final_byte) {
        let sgr = if final_byte == b'm' && param_end == j {
            Some(&input[start..param_end])
        } else {
            None
        };
        Some((j + 1, sgr))
    } else {
        // Malformed CSI: skip the initiator to avoid an infinite loop.
        Some((start, None))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn sgr_continues_across_blocks_until_reset() {
        let c = Hsla::default();
        let (_, red) = parse_ansi_with_state("\x1b[31;1mhello\n", Default::default(), true, c, c);
        let (next, end) = parse_ansi_with_state("世界\x1b[0m!", red, true, c, c);
        assert_ne!(red, end);
        assert_eq!(end, AnsiSgrState::default());
        assert_eq!(next.highlights.len(), 1);
        assert_eq!(next.highlights[0].0, 0..6);
        assert_eq!(next.text, "世界!");
    }

    use super::*;

    #[test]
    fn parses_rustc_bold_red_and_reset() {
        let fg: Hsla = rgb(0x1b1a17).into();
        let bg: Hsla = rgb(0xffffff).into();
        let raw = "\x1b[31;1merror[E0308]\x1b[0m: mismatched types\r\n\x1b[34;1m  --> \x1b[0msrc/main.rs:10:5\r\n";
        let parsed = parse_ansi(raw, false, fg, bg);
        assert_eq!(
            parsed.text,
            "error[E0308]: mismatched types\n  --> src/main.rs:10:5\n"
        );
        assert_eq!(parsed.highlights.len(), 2);
        assert_eq!(parsed.highlights[0].0, 0.."error[E0308]".len());
        assert_eq!(parsed.highlights[0].1.color, Some(ansi_16_color(1, false)));
        assert_eq!(parsed.highlights[0].1.font_weight, Some(FontWeight::BOLD));

        let arrow_start = "error[E0308]: mismatched types\n".len();
        assert_eq!(parsed.highlights[1].0, arrow_start..arrow_start + "  --> ".len());
        assert_eq!(parsed.highlights[1].1.color, Some(ansi_16_color(4, false)));
    }

    #[test]
    fn parses_256_and_truecolor_and_attributes() {
        let fg: Hsla = rgb(0xeeeff3).into();
        let bg: Hsla = rgb(0x17181c).into();
        let raw = "\x1b[38;5;208morange\x1b[38;2;10;20;30;48:2:40:50:60;3;4;9mstyled\x1b[23;24;29;0mplain";
        let parsed = parse_ansi(raw, true, fg, bg);
        assert_eq!(parsed.text, "orangestyledplain");
        assert_eq!(parsed.highlights.len(), 2);
        assert_eq!(parsed.highlights[0].0, 0..6);
        assert_eq!(parsed.highlights[0].1.color, Some(xterm_256_color(208, true)));

        assert_eq!(parsed.highlights[1].0, 6..12);
        assert_eq!(parsed.highlights[1].1.color, Some(rgb_u8(10, 20, 30)));
        assert_eq!(parsed.highlights[1].1.background_color, Some(rgb_u8(40, 50, 60)));
        assert_eq!(parsed.highlights[1].1.font_style, Some(FontStyle::Italic));
        assert!(parsed.highlights[1].1.underline.is_some());
        assert!(parsed.highlights[1].1.strikethrough.is_some());
    }

    #[test]
    fn handles_carriage_return_overwrite_and_strips_osc_csi() {
        let fg: Hsla = rgb(0x1b1a17).into();
        let bg: Hsla = rgb(0xffffff).into();
        let raw = "\x1b]0;Window Title\x07\x1b[32mStep 1\r\x1b[34mStep 2\x1b[2K\nDone\x1b[31";
        let parsed = parse_ansi(raw, false, fg, bg);
        assert_eq!(parsed.text, "Step 2\nDone");
        // First line's green highlight was overwritten by the blue "Step 2" highlight,
        // and the newline separates the two spans cleanly.
        assert_eq!(parsed.highlights.len(), 2);
        assert_eq!(parsed.highlights[0].0, 0.."Step 2".len());
        assert_eq!(parsed.highlights[0].1.color, Some(ansi_16_color(4, false)));
        assert_eq!(parsed.highlights[1].0, "Step 2\n".len().."Step 2\nDone".len());
        assert_eq!(parsed.highlights[1].1.color, Some(ansi_16_color(4, false)));
    }

    #[test]
    fn strip_ansi_produces_clean_utf8_text() {
        let raw = "\x1b[1;32mCompiling\x1b[0m tuka v0.1.46\r\n\x1b[1;33mwarning\x1b[0m: unused\n";
        assert_eq!(strip_ansi(raw), "Compiling tuka v0.1.46\nwarning: unused\n");
    }

    #[test]
    fn inverse_and_dim_apply_default_colors() {
        let fg: Hsla = rgb(0xeeeff3).into();
        let bg: Hsla = rgb(0x17181c).into();
        let raw = "\x1b[7minv\x1b[27;2mdim\x1b[0m";
        let parsed = parse_ansi(raw, true, fg, bg);
        assert_eq!(parsed.text, "invdim");
        assert_eq!(parsed.highlights.len(), 2);
        assert_eq!(parsed.highlights[0].1.color, Some(bg));
        assert_eq!(parsed.highlights[0].1.background_color, Some(fg));
        assert_eq!(parsed.highlights[1].1.color, Some(fg.opacity(0.6)));
    }
}
