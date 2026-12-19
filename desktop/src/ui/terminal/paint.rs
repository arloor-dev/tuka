use super::*;
use crate::terminal::emulator::Emulator;
use alacritty_terminal::{
    grid::Dimensions,
    term::{
        RenderableCursor,
        cell::{Cell, Flags},
        color::Colors,
    },
    vte::ansi::{Color, CursorShape},
};
pub(super) struct Frame {
    cols: usize,
    rows: usize,
    cells: Vec<(Cell, bool)>,
    cursor: RenderableCursor,
    offset: usize,
    history: usize,
    colors: Colors,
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
        }
    }
    pub fn offset(&self) -> usize {
        self.offset
    }
    pub fn label(&self) -> String {
        let mut out = String::from("本机终端\n");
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
        out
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
            && !matches!(self.cursor.shape, CursorShape::Beam | CursorShape::Underline);
        let cursor = Bounds::new(origin(cursor_col, cursor_row), cell);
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
        for (y, row) in self.cells.chunks(self.cols).enumerate() {
            let mut x = 0;
            while x < row.len() {
                let start = x;
                let (c, selected) = &row[x];
                let is_cursor_cell = cursor_block && y == cursor_row && x == cursor_col;
                let mut front = self.color(c.fg, fg, bg, dark);
                let mut back = self.color(c.bg, fg, bg, dark);
                let f = c.flags;
                if f.contains(Flags::INVERSE) {
                    std::mem::swap(&mut front, &mut back)
                }
                if *selected {
                    back = sel_bg;
                    front = sel_fg;
                }
                if is_cursor_cell {
                    back = fg.opacity(0.88);
                    front = bg;
                }
                let mut text = String::new();
                while x < row.len() {
                    let (next, sel) = &row[x];
                    let next_cursor = cursor_block && y == cursor_row && x == cursor_col;
                    if x > start
                        && (next_cursor != is_cursor_cell
                            || next.fg != c.fg
                            || next.bg != c.bg
                            || next.flags != f
                            || selected != sel
                            || !next.c.is_ascii()
                            || !c.c.is_ascii()
                            || next.zerowidth().is_some()
                            || c.zerowidth().is_some())
                    {
                        break;
                    }
                    if !f.intersects(
                        Flags::HIDDEN | Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER,
                    ) {
                        text.push(if next.c.is_control() { ' ' } else { next.c });
                        if let Some(extra) = next.zerowidth() {
                            text.extend(extra)
                        }
                    }
                    x += 1;
                }
                let pos = origin(start, y);
                let width = origin(x, y).x - pos.x;
                if back != bg {
                    w.paint_quad(fill(Bounds::new(pos, size(width, cell.height)), back))
                }
                if f.intersects(Flags::ALL_UNDERLINES) {
                    w.paint_quad(fill(
                        Bounds::new(
                            point(pos.x, pos.y + cell.height - px(2.)),
                            size(width, px(1.)),
                        ),
                        front,
                    ))
                }
                draw(text, pos, f, front, w, cx);
            }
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
