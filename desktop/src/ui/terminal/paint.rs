use super::*;
use crate::terminal::emulator::Emulator;
use crate::terminal::graphics::Picture;
use alacritty_terminal::{
    grid::Dimensions,
    term::{
        RenderableCursor,
        cell::{Cell, Flags},
        color::Colors,
    },
    vte::ansi::{Color, CursorShape},
};

struct CellRun {
    end: usize,
    selected: bool,
    text: String,
}

fn cell_run(row: &[(Cell, bool)], start: usize, block_cursor: Option<usize>) -> CellRun {
    let (c, selected) = &row[start];
    let mut run = CellRun {
        end: start + 1,
        selected: *selected,
        text: String::new(),
    };
    if block_cursor != Some(start) && c.c.is_ascii() && c.zerowidth().is_none() {
        while let Some((next, sel)) = row.get(run.end) {
            if block_cursor == Some(run.end)
                || next.fg != c.fg
                || next.bg != c.bg
                || next.flags != c.flags
                || sel != selected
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
        for (cell, _) in &row[start..run.end] {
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
        && let Some((next, right_selected)) = row.get(run.end)
        && next.flags.contains(Flags::WIDE_CHAR_SPACER)
    {
        run.end += 1;
        run.selected |= *right_selected;
    }
    run
}

pub(super) struct Frame {
    cols: usize,
    rows: usize,
    cells: Vec<(Cell, bool)>,
    cursor: RenderableCursor,
    offset: usize,
    history: usize,
    colors: Colors,
    picture: Option<Picture>,
}
impl Frame {
    pub fn snapshot(e: &Emulator) -> Self {
        let screen = e.term.renderable_content();
        Self {
            cols: e.size.cols.into(),
            rows: e.size.rows.into(),
            cells: screen
                .display_iter
                .map(|c| {
                    (
                        c.cell.clone(),
                        screen.selection.is_some_and(|s| s.contains(c.point)),
                    )
                })
                .collect(),
            cursor: screen.cursor,
            offset: screen.display_offset,
            history: e.term.grid().history_size(),
            colors: *screen.colors,
            picture: e.picture().filter(|_| screen.display_offset == 0).cloned(),
        }
    }
    pub fn image(&self) -> Option<&Arc<RenderImage>> {
        self.picture.as_ref().map(|p| &p.image)
    }
    pub fn offset(&self) -> usize {
        self.offset
    }
    pub fn append_label(&self, out: &mut String) {
        out.push('\n');
        for row in self.cells.chunks(self.cols) {
            let s: String = row
                .iter()
                .map(|(c, _)| {
                    if c.flags.contains(Flags::HIDDEN) {
                        ' '
                    } else {
                        c.c
                    }
                })
                .collect();
            out.push_str(s.trim_end());
            out.push('\n')
        }
    }
    fn color(&self, color: Color, fg: Hsla, bg: Hsla, dark: bool) -> Hsla {
        let index = match color {
            Color::Named(c) => c as usize,
            Color::Spec(c) => {
                return rgb((c.r as u32) << 16 | (c.g as u32) << 8 | c.b as u32).into();
            }
            Color::Indexed(i) => i as usize,
        };
        if let Some(c) = self.colors[index] {
            return rgb((c.r as u32) << 16 | (c.g as u32) << 8 | c.b as u32).into();
        }
        let palette = if dark {
            [
                0x1e2025, 0xe06c75, 0x58c287, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xd4d7dd,
                0x6b7280, 0xf4707c, 0x73d89c, 0xf0cf85, 0x7cc0ff, 0xd896f2, 0x6fd0db, 0xf4f5f7,
            ]
        } else {
            [
                0x1f2328, 0xcf222e, 0x1a7f37, 0x9a6700, 0x0969da, 0x8250df, 0x1b7c83, 0x57606a,
                0x6e7781, 0xa40e26, 0x116329, 0x7d4e00, 0x0550ae, 0x6639ba, 0x136067, 0x24292f,
            ]
        };
        rgb(match index {
            0..=15 => palette[index],
            16..=231 => {
                let v = index - 16;
                let step = |n: usize| if n == 0 { 0 } else { 55 + 40 * n as u32 };
                step(v / 36) << 16 | step(v / 6 % 6) << 8 | step(v % 6)
            }
            232..=255 => (8 + (index as u32 - 232) * 10) * 0x10101,
            257 => return bg,
            259..=266 => palette[index - 259],
            _ => return fg,
        })
        .into()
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
        dark: bool,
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
        let cursor_row = (self.cursor.point.line.0 + self.offset as i32).max(0) as usize;
        let cursor_col = self.cursor.point.column.0;
        let cursor_visible = self.cursor.shape != CursorShape::Hidden && cursor_row < self.rows;
        let cursor_block = focused
            && cursor_visible
            && !matches!(
                self.cursor.shape,
                CursorShape::Beam | CursorShape::Underline
            );
        let mut cursor = Bounds::new(origin(cursor_col, cursor_row), cell);
        let (sel_bg, sel_fg): (Hsla, Hsla) = if dark {
            (rgb(0x2d5488).into(), rgb(0xffffff).into())
        } else {
            (rgb(0xcce2ff).into(), rgb(0x1f2328).into())
        };
        let draw = |text: String,
                    pos: Point<Pixels>,
                    flags: Flags,
                    color: Hsla,
                    w: &mut Window,
                    cx: &mut App| {
            if text.trim().is_empty() {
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
            let _ = line.paint(pos, cell.height, TextAlign::Left, None, w, cx);
        };
        let paint_picture = |p: &Picture, w: &mut Window| {
            let start = origin(p.col, p.row);
            let end = origin(p.col + p.cols, p.row + p.rows);
            let bounds = Bounds::from_corners(start, end);
            let _ = w.paint_image(b, bounds, Default::default(), p.image.clone(), 0, false);
        };
        // Negative z: cell backgrounds, then the PNG, then live text. Keep
        // selection, decorations and the cursor visible over the picture.
        let underlay = self.picture.as_ref().filter(|p| p.behind_text);
        let mut overlay = Vec::new();
        // A fallback symbol can overhang even a single-width cell. Paint all
        // backgrounds in the row before any glyphs so the next cell can't erase it.
        let mut foreground = Vec::new();
        for (y, row) in self.cells.chunks(self.cols).enumerate() {
            let block_col = (cursor_block && y == cursor_row).then_some(cursor_col);
            let mut x = 0;
            while x < row.len() {
                let start = x;
                let c = &row[start].0;
                let run = cell_run(row, start, block_col);
                x = run.end;
                let pos = origin(start, y);
                let width = origin(x, y).x - pos.x;
                if y == cursor_row && start == cursor_col && c.flags.contains(Flags::WIDE_CHAR) {
                    cursor.size.width = width;
                }
                let mut front = self.color(c.fg, fg, bg, dark);
                let mut back = self.color(c.bg, fg, bg, dark);
                let f = c.flags;
                if f.contains(Flags::INVERSE) {
                    std::mem::swap(&mut front, &mut back)
                }
                if run.selected {
                    back = sel_bg;
                    front = sel_fg;
                }
                if block_col == Some(start) {
                    back = fg.opacity(0.88);
                    front = bg;
                }
                if back != bg {
                    let quad = fill(Bounds::new(pos, size(width, cell.height)), back);
                    if underlay.is_some() && (run.selected || block_col == Some(start)) {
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
            if underlay.is_none() {
                for quad in overlay.drain(..) {
                    w.paint_quad(quad);
                }
                for (text, pos, flags, front) in foreground.drain(..) {
                    draw(text, pos, flags, front, w, cx);
                }
            }
        }
        if let Some(p) = underlay {
            paint_picture(p, w);
            for quad in overlay {
                w.paint_quad(quad);
            }
            for (text, pos, flags, front) in foreground {
                draw(text, pos, flags, front, w, cx);
            }
        } else if let Some(p) = &self.picture {
            paint_picture(p, w);
        }
        if cursor_visible {
            if focused {
                match self.cursor.shape {
                    CursorShape::Beam => {
                        let r = Bounds::new(cursor.origin, size(px(2.), cursor.size.height));
                        w.paint_quad(fill(r, fg.opacity(0.9)))
                    }
                    CursorShape::Underline => {
                        let r = Bounds::new(
                            point(cursor.origin.x, cursor.bottom() - px(2.)),
                            size(cursor.size.width, px(2.)),
                        );
                        w.paint_quad(fill(r, fg.opacity(0.9)))
                    }
                    _ => (),
                }
            } else {
                // Hollow 1px outline cursor when unfocused so position remains visible
                let outline = fg.opacity(0.42);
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
            w.paint_quad(fill(
                Bounds::new(
                    cursor.origin,
                    size(cell.width * (t.chars().count() * 2) as f32, cell.height),
                ),
                bg,
            ));
            draw(t, cursor.origin, Flags::empty(), fg, w, cx)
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
            let point = Pos::new(Line(0), Column(col));
            let mut selection = Selection::new(SelectionType::Simple, point, Side::Left);
            selection.update(point, Side::Right);
            em.term.selection = Some(selection);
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
        assert!(row[2].0.flags.contains(Flags::INVERSE));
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
