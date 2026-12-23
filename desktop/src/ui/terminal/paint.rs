use super::*;
use crate::terminal::emulator::Emulator;
use crate::terminal::ghostty::{Cell, Flags};
use crate::terminal::graphics::Picture;
struct CellRun {
    end: usize,
    selected: bool,
    text: String,
}

fn cell_run(row: &[Cell], start: usize, block_cursor: Option<usize>) -> CellRun {
    let c = &row[start];
    let mut run = CellRun {
        end: start + 1,
        selected: c.selected,
        text: String::new(),
    };
    if block_cursor != Some(start) && c.c.is_ascii() && c.zerowidth().is_none() {
        while let Some(next) = row.get(run.end) {
            if block_cursor == Some(run.end)
                || next.fg != c.fg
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
        for cell in &row[start..run.end] {
            run.text
                .push(if cell.c.is_control() { ' ' } else { cell.c });
        }
        if let Some(extra) = c.zerowidth() {
            run.text.extend(extra);
        }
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

pub(super) struct Frame {
    cols: usize,
    rows: usize,
    cells: Vec<Cell>,
    cursor: [u16; 3],
    offset: usize,
    history: usize,
    pictures: Vec<Picture>,
}
impl Frame {
    pub fn snapshot(e: &Emulator) -> Self {
        let screen = e.term.snapshot();
        Self {
            cols: e.size.cols.into(),
            rows: e.size.rows.into(),
            cells: screen.cells,
            cursor: screen.cursor,
            offset: e.term.display_offset(),
            history: e.term.history_size(),
            pictures: screen.pictures,
        }
    }
    pub fn images(&self) -> impl Iterator<Item = &Arc<RenderImage>> {
        let mut seen = std::collections::HashSet::new();
        self.pictures
            .iter()
            .filter(move |p| seen.insert(Arc::as_ptr(&p.image)))
            .map(|p| &p.image)
    }
    pub fn offset(&self) -> usize {
        self.offset
    }
    pub fn append_label(&self, out: &mut String) {
        out.push('\n');
        for row in self.cells.chunks(self.cols) {
            let mut s = String::new();
            for c in row {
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
        let cursor_visible = style != u16::MAX && cursor_row < self.rows;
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
        let draw = |text: String,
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
            let line = w.text_system().shape_line(text.into(), fs, &[run], None);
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
                    picture.image.clone(),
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
        for (y, row) in self.cells.chunks(self.cols).enumerate() {
            let block_col = (cursor_block && y == cursor_row).then_some(cursor_col);
            let mut x = 0;
            while x < row.len() {
                let start = x;
                let c = &row[start];
                let run = cell_run(row, start, block_col);
                x = run.end;
                let pos = origin(start, y);
                let width = origin(x, y).x - pos.x;
                if y == cursor_row && start == cursor_col && c.flags.contains(Flags::WIDE_CHAR) {
                    cursor.size.width = width;
                }
                let mut front = c.fg.map_or(fg, |c| rgb(c).into());
                let mut back = c.bg.map_or(bg, |c| rgb(c).into());
                let f = c.flags;
                if f.contains(Flags::INVERSE) {
                    std::mem::swap(&mut front, &mut back)
                }
                if f.contains(Flags::DIM) {
                    front = front.opacity(0.65)
                }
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
                    foreground.push((run.text, pos, f, front));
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
            draw(t, cursor.origin, Flags::empty(), fg, Some(bg), w, cx)
        }
        // Subtle scrollback thumb on right edge when viewing history
        if self.offset > 0 && self.history > 0 && self.rows > 0 {
            let total = (self.history + self.rows) as f32;
            let track_h = f32::from(b.size.height);
            let thumb_h = ((self.rows as f32 / total) * track_h).clamp(20., track_h * 0.7);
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
    fn selecting_either_half_highlights_the_whole_glyph() {
        let mut em = Emulator::new(TEST_SIZE);
        em.feed("ab你好cd".as_bytes());
        for col in [2, 3] {
            em.term.select(1, col, col);
            let frame = Frame::snapshot(&em);
            let row = &frame.cells[..frame.cols];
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
        let row = &frame.cells[..frame.cols];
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
        let mut rows = frame.cells.chunks(frame.cols);
        let spacer = cell_run(rows.next().unwrap(), 3, None);
        assert_eq!((spacer.end, spacer.text.as_str()), (4, ""));
        let glyph = cell_run(rows.next().unwrap(), 0, None);
        assert_eq!((glyph.end, glyph.text.as_str()), (2, "界"));
    }
}
