use super::*;
use crate::terminal::emulator::Emulator;
use crate::terminal::ghostty::{Cell, Flags};
use crate::terminal::graphics::Picture;

// Only adapt text on the light canvas. Changing the VT palette itself would
// also darken white backgrounds (e.g. PSReadLine's black-on-white selection).
const LIGHT_ANSI_FG: [u32; 16] = [
    0x18181b, 0xb42332, 0x166534, 0x815000, 0x1e4db7, 0x85339d, 0x00626e, 0x384352, 0x596474,
    0xd12740, 0x167646, 0x965d00, 0x2463ce, 0x993eb0, 0x007580, 0x1f2328,
];

fn cell_colors(c: &Cell, fg: Hsla, bg: Hsla, appearance: &Appearance) -> (Hsla, Hsla) {
    let mut front = if let Some(index) = c.default_ansi_fg
        && c.bg.is_none()
        && bg.l >= 0.9
        && !appearance.palette.contains_key(&index)
    {
        rgb(LIGHT_ANSI_FG[index as usize]).into()
    } else {
        c.fg.map_or(fg, |c| rgb(c).into())
    };
    let mut back = c.bg.map_or(bg, |c| rgb(c).into());
    if c.flags.contains(Flags::INVERSE) {
        std::mem::swap(&mut front, &mut back);
    }
    if c.flags.contains(Flags::DIM) {
        front = front.opacity(0.65);
    }
    (front, back)
}

struct CellRun {
    end: usize,
    selected: bool,
    text: SharedString,
}

fn cell_run(row: &[Cell], start: usize, block_cursor: Option<usize>) -> CellRun {
    let c = &row[start];
    let mut run = CellRun {
        end: start + 1,
        selected: c.selected,
        text: SharedString::default(),
    };
    if block_cursor != Some(start) && c.c.is_ascii() && c.zerowidth().is_none() {
        while let Some(next) = row.get(run.end) {
            if block_cursor == Some(run.end)
                || next.fg != c.fg
                || next.default_ansi_fg != c.default_ansi_fg
                || next.bg != c.bg
                || next.flags != c.flags
                || next.selected != c.selected
                || !next.c.is_ascii()
                || next.zerowidth().is_some()
            {
                break;
            }
            run.end += 1;
        }
    }
    if !c
        .flags
        .intersects(Flags::HIDDEN | Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
    {
        let mut text = String::with_capacity(run.end - start);
        for cell in &row[start..run.end] {
            text.push(if cell.c.is_control() { ' ' } else { cell.c });
        }
        if let Some(extra) = c.zerowidth() {
            text.extend(extra);
        }
        run.text = text.into();
    }
    // The trailing spacer contributes width and selection, never text.
    // A leading spacer at a soft wrap belongs to its own row.
    if c.flags.contains(Flags::WIDE_CHAR)
        && let Some(next) = row.get(run.end)
        && next.flags.contains(Flags::WIDE_CHAR_SPACER)
    {
        run.end += 1;
        run.selected |= next.selected;
    }
    run
}

// Only text segmentation depends on the block cursor. Coordinates, colors,
// DPI and font shaping stay local to the window and are evaluated at paint.
struct Line {
    cells: Arc<[Cell]>,
    runs: std::cell::RefCell<Option<(Option<usize>, Vec<CellRun>)>>,
}
impl Line {
    fn runs(&self, block: Option<usize>) -> std::cell::Ref<'_, [CellRun]> {
        let mut cache = self.runs.borrow_mut();
        if cache.as_ref().is_none_or(|(at, _)| *at != block) {
            let mut runs = Vec::new();
            let mut x = 0;
            while x < self.cells.len() {
                let run = cell_run(&self.cells, x, block);
                x = run.end;
                runs.push(run);
            }
            #[cfg(feature = "timeline-bench")]
            crate::ui::chat_view::bench::TERMINAL_RUNS.with(|n| n.set(n.get() + runs.len()));
            *cache = Some((block, runs));
        }
        drop(cache);
        std::cell::Ref::map(self.runs.borrow(), |v| v.as_ref().unwrap().1.as_slice())
    }
}

pub(super) struct Frame {
    lines: Vec<Rc<Line>>,
    cursor: [u16; 3],
    offset: usize,
    history: usize,
    pictures: Vec<Picture>,
}
impl Frame {
    #[cfg(test)]
    fn snapshot(e: &Emulator) -> Self {
        Self::capture(e, None).unwrap()
    }
    pub fn capture(e: &Emulator, previous: Option<&Self>) -> Option<Self> {
        let screen = e.term.try_snapshot()?;
        let lines = screen
            .rows
            .into_iter()
            .enumerate()
            .map(|(y, cells)| {
                if let Some(old) = previous.and_then(|f| f.lines.get(y))
                    && Arc::ptr_eq(&old.cells, &cells)
                {
                    return old.clone();
                }
                Rc::new(Line {
                    cells,
                    runs: Default::default(),
                })
            })
            .collect();
        Some(Self {
            lines,
            cursor: screen.cursor,
            offset: e.term.display_offset(),
            history: e.term.history_size(),
            pictures: screen.pictures,
        })
    }
    pub fn images(&self) -> impl Iterator<Item = &Arc<RenderImage>> {
        let mut seen = std::collections::HashSet::new();
        self.pictures
            .iter()
            .filter(move |p| seen.insert(Arc::as_ptr(&p.image)))
            .map(|p| std::sync::LazyLock::force(p.image.as_ref()))
    }
    pub fn offset(&self) -> usize {
        self.offset
    }
    pub fn append_label(&self, out: &mut String) {
        out.push('\n');
        for line in &self.lines {
            let mut s = String::new();
            for c in line.cells.iter() {
                if c.flags.contains(Flags::HIDDEN) {
                    s.push(' ');
                } else if !c
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    s.push(c.c);
                    if let Some(extra) = c.zerowidth() {
                        s.extend(extra);
                    }
                }
            }
            out.push_str(s.trim_end());
            out.push('\n')
        }
    }
    #[allow(clippy::too_many_arguments)]
    pub fn paint(
        &self,
        b: Bounds<Pixels>,
        cell: Size<Pixels>,
        font: Font,
        fs: Pixels,
        fg: Hsla,
        bg: Hsla,
        appearance: &Appearance,
        ime: &str,
        focused: bool,
        w: &mut Window,
        cx: &mut App,
    ) -> Bounds<Pixels> {
        let scale = w.scale_factor();
        let align = |p: Pixels| px((f32::from(p) * scale).round() / scale);
        let origin = |x: usize, y: usize| {
            point(
                align(b.left() + cell.width * x as f32),
                align(b.top() + cell.height * y as f32),
            )
        };
        let [x, y, style] = self.cursor;
        let (cursor_col, cursor_row) = (x as usize, y as usize);
        let cursor_visible = style != u16::MAX && cursor_row < self.lines.len();
        let cursor_block = focused && cursor_visible && style == 1;
        let mut cursor = Bounds::new(origin(cursor_col, cursor_row), cell);
        let (sel_bg, sel_fg): (Hsla, Hsla) = if appearance.dark {
            (rgb(0x2d5488).into(), rgb(0xffffff).into())
        } else {
            (rgb(0xcce2ff).into(), rgb(0x1f2328).into())
        };
        let sel_bg = appearance.selection_bg.map_or(sel_bg, |c| rgb(c).into());
        let sel_fg = appearance.selection_fg.map_or(sel_fg, |c| rgb(c).into());
        let caret: Hsla = appearance.cursor.map_or(fg, |c| rgb(c).into());
        let caret_text = appearance.cursor_text.map_or(bg, |c| rgb(c).into());
        let draw = |text: SharedString,
                    pos: Point<Pixels>,
                    flags: Flags,
                    color: Hsla,
                    background: Option<Hsla>,
                    w: &mut Window,
                    cx: &mut App| {
            if background.is_none() && text.trim().is_empty() {
                return;
            }
            let mut font = font.clone();
            if flags.contains(Flags::BOLD) {
                font.weight = FontWeight::BOLD
            }
            if flags.contains(Flags::ITALIC) {
                font.style = FontStyle::Italic
            }
            let run = TextRun {
                len: text.len(),
                font,
                color,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let line = w.text_system().shape_line(text, fs, &[run], None);
            if let Some(background) = background {
                // IME preedit can mix narrow pinyin, wide glyphs and combining marks.
                let width = align(pos.x + line.width()) - pos.x;
                w.paint_quad(fill(Bounds::new(pos, size(width, cell.height)), background));
            }
            let _ = line.paint(pos, cell.height, TextAlign::Left, None, w, cx);
        };
        let paint_layer = |layer: i32, w: &mut Window| {
            for picture in self.pictures.iter().filter(|p| p.placement.layer == layer) {
                let p = picture.placement;
                let start = point(
                    align(b.left() + cell.width * p.col as f32 + px(p.dx as f32 / scale)),
                    align(b.top() + cell.height * p.row as f32 + px(p.dy as f32 / scale)),
                );
                let dest = size(px(p.width as f32 / scale), px(p.height as f32 / scale));
                let clip = b.intersect(&Bounds::new(start, dest));
                let sx = dest.width / p.sw as f32;
                let sy = dest.height / p.sh as f32;
                let full = Bounds::new(
                    start - point(sx * p.sx as f32, sy * p.sy as f32),
                    size(sx * picture.width as f32, sy * picture.height as f32),
                );
                let _ = w.paint_image(
                    clip,
                    full,
                    Default::default(),
                    std::sync::LazyLock::force(picture.image.as_ref()).clone(),
                    0,
                    false,
                );
            }
        };
        paint_layer(0, w);
        let underlay = self.pictures.iter().any(|p| p.placement.layer == 1);
        let mut overlay = Vec::new();
        // A fallback symbol can overhang even a single-width cell. Paint all
        // backgrounds in the row before any glyphs so the next cell can't erase it.
        let mut foreground = Vec::new();
        for (y, line) in self.lines.iter().enumerate() {
            let block_col = (cursor_block && y == cursor_row).then_some(cursor_col);
            let mut x = 0;
            for run in line.runs(block_col).iter() {
                let start = x;
                let c = &line.cells[start];
                x = run.end;
                let pos = origin(start, y);
                let width = origin(x, y).x - pos.x;
                if y == cursor_row && start == cursor_col && c.flags.contains(Flags::WIDE_CHAR) {
                    cursor.size.width = width;
                }
                let (mut front, mut back) = cell_colors(c, fg, bg, appearance);
                let f = c.flags;
                if f.contains(Flags::STRIKE) {
                    overlay.push(fill(
                        Bounds::new(point(pos.x, pos.y + cell.height * 0.5), size(width, px(1.))),
                        front,
                    ));
                }
                if run.selected {
                    back = sel_bg;
                    front = sel_fg;
                }
                if block_col == Some(start) {
                    back = if appearance.cursor.is_some() {
                        caret
                    } else {
                        caret.opacity(0.88)
                    };
                    front = caret_text;
                }
                if back != bg || c.bg.is_some() {
                    let quad = fill(Bounds::new(pos, size(width, cell.height)), back);
                    if underlay && (run.selected || block_col == Some(start)) {
                        overlay.push(quad);
                    } else {
                        w.paint_quad(quad);
                    }
                }
                if f.intersects(Flags::ALL_UNDERLINES) {
                    overlay.push(fill(
                        Bounds::new(
                            point(pos.x, pos.y + cell.height - px(2.)),
                            size(width, px(1.)),
                        ),
                        front,
                    ))
                }
                if !run.text.is_empty() {
                    foreground.push((run.text.clone(), pos, f, front));
                }
            }
            if !underlay {
                for quad in overlay.drain(..) {
                    w.paint_quad(quad);
                }
                for (text, pos, flags, front) in foreground.drain(..) {
                    draw(text, pos, flags, front, None, w, cx);
                }
            }
        }
        if underlay {
            paint_layer(1, w);
            for quad in overlay {
                w.paint_quad(quad);
            }
            for (text, pos, flags, front) in foreground {
                draw(text, pos, flags, front, None, w, cx);
            }
        }
        paint_layer(2, w);
        if cursor_visible {
            if focused {
                match style {
                    0 => {
                        let r = Bounds::new(cursor.origin, size(px(2.), cursor.size.height));
                        w.paint_quad(fill(r, caret.opacity(0.9)))
                    }
                    2 => {
                        let r = Bounds::new(
                            point(cursor.origin.x, cursor.bottom() - px(2.)),
                            size(cursor.size.width, px(2.)),
                        );
                        w.paint_quad(fill(r, caret.opacity(0.9)))
                    }
                    _ => (),
                }
            } else {
                // Hollow 1px outline cursor when unfocused so position remains visible
                let outline = caret.opacity(0.42);
                let t = px(1.);
                w.paint_quad(fill(
                    Bounds::new(cursor.origin, size(cursor.size.width, t)),
                    outline,
                ));
                w.paint_quad(fill(
                    Bounds::new(
                        point(cursor.origin.x, cursor.bottom() - t),
                        size(cursor.size.width, t),
                    ),
                    outline,
                ));
                w.paint_quad(fill(
                    Bounds::new(cursor.origin, size(t, cursor.size.height)),
                    outline,
                ));
                w.paint_quad(fill(
                    Bounds::new(
                        point(cursor.right() - t, cursor.origin.y),
                        size(t, cursor.size.height),
                    ),
                    outline,
                ));
            }
        }
        if !ime.is_empty() {
            let t = ime.replace(['\n', '\r'], " ");
            draw(t.into(), cursor.origin, Flags::empty(), fg, Some(bg), w, cx)
        }
        // Subtle scrollback thumb on right edge when viewing history
        if self.offset > 0 && self.history > 0 && !self.lines.is_empty() {
            let total = (self.history + self.lines.len()) as f32;
            let track_h = f32::from(b.size.height);
            let thumb_h = ((self.lines.len() as f32 / total) * track_h).clamp(20., track_h * 0.7);
            let frac = 1. - (self.offset as f32 / self.history as f32).clamp(0., 1.);
            let top = b.top() + px((track_h - thumb_h) * frac);
            w.paint_quad(fill(
                Bounds::new(point(b.right() - px(4.), top), size(px(3.), px(thumb_h))),
                fg.opacity(0.28),
            ));
        }
        cursor
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::emulator::{Size, TEST_SIZE};

    #[::core::prelude::v1::test]
    fn terminal_frames_reuse_runs_and_release_only_the_last_image_user() {
        let mut em = Emulator::new(TEST_SIZE);
        em.feed(b"abc\x1b[8mhidden\x1b[0m");
        let first = Frame::snapshot(&em);
        assert_eq!(first.lines[0].runs(None)[0].text, "abc");
        let second = Frame::capture(&em, Some(&first)).unwrap();
        assert!(Rc::ptr_eq(&first.lines[0], &second.lines[0]));
        assert!(second.lines[0].runs.borrow().is_some());
        assert_eq!(second.lines[0].runs(Some(1))[0].text, "a");
        assert_eq!(second.lines[0].runs(None)[0].text, "abc");
        em.feed(b"\x1b[2;1HB");
        let other_view = Frame::snapshot(&em); // consumes the SDK dirty state
        em.feed(b"\x1b[3;1HC");
        let third = Frame::capture(&em, Some(&second)).unwrap();
        // The SDK may also invalidate the row the cursor left.
        assert!(Rc::ptr_eq(&first.lines[10], &third.lines[10]));
        assert!(!Rc::ptr_eq(&first.lines[1], &third.lines[1]));
        assert_eq!(other_view.lines[1].cells, third.lines[1].cells);
        let mut label = String::new();
        third.append_label(&mut label);
        assert_eq!(label.trim(), "abc\nB\nC");
        em.term.release_viewport();
        let mut full = String::new();
        Frame::snapshot(&em).append_label(&mut full);
        assert_eq!(label, full);

        let pixels = crate::terminal::graphics::copy_pixels(1, 1, &[1, 2, 3, 4]).unwrap();
        let image = std::sync::LazyLock::force(pixels.as_ref());
        let mut users = VisibleImages::default();
        users.add(image);
        users.add(image);
        assert!(!users.remove(image));
        assert!(users.remove(image));
        assert!(users.0.is_empty());
    }

    #[::core::prelude::v1::test]
    fn yazi_virtual_preview_paints_only_pixels_not_placeholder_glyphs() {
        use base64::{Engine as _, engine::general_purpose::STANDARD};

        let mut em = Emulator::new(TEST_SIZE);
        // As in Yazi, the foreground RGB encodes the image ID, and the two
        // combining marks encode the row and column within the image.
        let pixels = STANDARD.encode([255; 16 * 16 * 4]);
        em.feed(format!("\x1b_Gq=2,a=T,C=1,U=1,f=32,s=16,v=16,i=80351;{pixels}\x1b\\").as_bytes());
        let row = "\u{e60d}\x1b[38;2;1;57;223m\u{10eeee}\u{305}\u{305}\u{10eeee}\u{305}\u{30d}\x1b[0me\u{301}";
        for chunk in row.as_bytes().chunks(3) {
            em.feed(chunk);
        }
        let frame = Frame::snapshot(&em);
        assert_eq!(frame.pictures.len(), 1);
        let p = frame.pictures[0].placement;
        assert_eq!(
            (p.id, p.col, p.row, p.width, p.height),
            (80351, 1, 0, 16, 16)
        );
        assert_eq!(cell_run(&frame.lines[0].cells, 1, None).text.trim(), "");
        let mut label = String::new();
        frame.append_label(&mut label);
        assert_eq!(label.trim(), "\u{e60d}  e\u{301}");
        em.feed(b"\x1b[1;2H\x1b[0mOK");
        let frame = Frame::snapshot(&em);
        assert!(frame.pictures.is_empty());
        assert_eq!(cell_run(&frame.lines[0].cells, 1, None).text, "OK");
    }

    #[::core::prelude::v1::test]
    fn powershell_commands_arguments_and_predictions_on_white() {
        let mut em = Emulator::new(TEST_SIZE);
        em.set_appearance(&Arc::new(Appearance::defaults(false)));
        em.feed(b"\x1b[93mping \x1b[37mbaidu.com\x1b[0m\r\n\x1b[93mcodex \x1b[97;2;3mupdate");
        let frame = Frame::snapshot(&em);
        let on_white = |cell| {
            let (front, back) = cell_colors(cell, black(), white(), &em.appearance);
            back.blend(front).to_rgb()
        };
        let contrast = |rgb: Rgba| {
            let linear = |v: f32| {
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            let y = 0.2126 * linear(rgb.r) + 0.7152 * linear(rgb.g) + 0.0722 * linear(rgb.b);
            1.05 / (y + 0.05)
        };
        let command = on_white(&frame.lines[0].cells[0]);
        let argument = on_white(&frame.lines[0].cells[5]);
        let suggestion = &frame.lines[1].cells[6];
        assert!(suggestion.flags.contains(Flags::DIM | Flags::ITALIC));
        let prediction = on_white(suggestion);
        assert_ne!(command, argument);
        assert!(contrast(argument) > contrast(prediction));
        for color in [command, argument, prediction] {
            assert!(contrast(color) >= 4.5, "{color:?}");
        }
        for color in LIGHT_ANSI_FG {
            assert!(contrast(rgb(color)) >= 4.5, "{color:06x}");
        }
    }

    #[::core::prelude::v1::test]
    fn light_ansi_preserves_explicit_colors_and_dark_mode() {
        let mut em = Emulator::new(TEST_SIZE);
        em.feed(b"\x1b[37mA\x1b[37;40mB\x1b[0;38;5;255mC");
        let stock = em.term.snapshot().rows[0][0].fg.unwrap();
        // Identical RGB from a different source must start a separate text run.
        let [_, r, g, b] = stock.to_be_bytes();
        em.feed(format!("\x1b[37mD\x1b[38;2;{r};{g};{b}mE").as_bytes());
        let cells = &em.term.snapshot().rows[0];
        let light = Appearance::defaults(false);
        assert_eq!(cell_run(cells, 3, None).text, "D");
        for i in [1, 2, 4] {
            assert_eq!(
                cell_colors(&cells[i], black(), white(), &light).0,
                rgb(cells[i].fg.unwrap()).into()
            );
        }
        assert_eq!(
            cell_colors(&cells[0], white(), black(), &em.appearance).0,
            rgb(stock).into()
        );

        let mut custom = light;
        custom.palette.insert(7, stock);
        em.set_appearance(&Arc::new(custom));
        let cell = &em.term.snapshot().rows[0][0];
        assert_eq!(
            cell_colors(cell, black(), white(), &em.appearance).0,
            rgb(stock).into()
        );
        em.set_appearance(&Arc::new(Appearance::defaults(false)));
        em.feed(b"\x1b]4;7;rgb:12/34/56\x07");
        let cell = &em.term.snapshot().rows[0][0];
        assert_eq!(
            cell_colors(cell, black(), white(), &em.appearance).0,
            rgb(0x123456).into()
        );
    }

    #[::core::prelude::v1::test]
    fn selecting_either_half_highlights_the_whole_glyph() {
        let mut em = Emulator::new(TEST_SIZE);
        em.feed("ab你好cd".as_bytes());
        for col in [2, 3] {
            em.term.select(1, col, col);
            let frame = Frame::snapshot(&em);
            let row = &frame.lines[0].cells;
            let run = cell_run(row, 2, None);
            assert!(run.selected);
            assert_eq!((run.end, run.text.as_str()), (4, "你"));
            assert!(!cell_run(row, 4, None).selected);
            assert_eq!(em.term.selection_to_string().as_deref(), Some("你"));
        }
    }

    #[::core::prelude::v1::test]
    fn wide_runs_preserve_styles_combining_marks_and_cursor_boundaries() {
        let mut em = Emulator::new(TEST_SIZE);
        em.feed("\x1b[37;40m中\u{301}\x1b[7m。🚀\x1b[0mabc\x1b[31m!".as_bytes());
        let frame = Frame::snapshot(&em);
        let row = &frame.lines[0].cells;
        assert!(row[2].flags.contains(Flags::INVERSE));
        for (start, text) in [(0, "中\u{301}"), (2, "。"), (4, "🚀")] {
            let run = cell_run(row, start, Some(2));
            assert_eq!((run.end, run.text.as_str()), (start + 2, text));
        }
        assert_eq!(cell_run(row, 6, None).text, "abc");
        assert_eq!(cell_run(row, 6, Some(7)).text, "a");
        assert_eq!(cell_run(row, 7, Some(7)).text, "b");
    }

    #[::core::prelude::v1::test]
    fn wrapped_wide_char_starts_on_the_next_row() {
        let mut em = Emulator::new(Size {
            cols: 4,
            ..TEST_SIZE
        });
        em.feed("abc界".as_bytes());
        let frame = Frame::snapshot(&em);
        let mut rows = frame.lines.iter().map(|line| line.cells.as_ref());
        let spacer = cell_run(rows.next().unwrap(), 3, None);
        assert_eq!((spacer.end, spacer.text.as_str()), (4, ""));
        let glyph = cell_run(rows.next().unwrap(), 0, None);
        assert_eq!((glyph.end, glyph.text.as_str()), (2, "界"));
    }
}
