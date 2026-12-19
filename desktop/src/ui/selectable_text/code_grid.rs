use super::{VisualLine, VisualLines};
use gpui::{
    App, Bounds, GlobalElementId, HighlightStyle, LineLayout, Pixels, SharedString, Size,
    TextAlign, TextRun, Window, WrappedLine, WrappedLineLayout, point, px, size,
};
use std::{ops::Range, rc::Rc, sync::Arc};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

// Keep only the mounted element's last layout. GPUI still shapes and colors each
// line; the grid changes advances, never the original text or its byte indices.
pub(super) struct CodeGrid {
    text: SharedString,
    runs: Vec<TextRun>,
    font_size: Pixels,
    scale: f32,
    lines: Vec<WrappedLine>,
    pub(super) height: Pixels,
    pub(super) size: Size<Pixels>,
}

impl CodeGrid {
    pub(super) fn layout(
        id: &GlobalElementId,
        text: &SharedString,
        highlights: Vec<(Range<usize>, HighlightStyle)>,
        window: &mut Window,
    ) -> Rc<Self> {
        let style = window.text_style();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let height = window.pixel_snap(
            style
                .line_height
                .to_pixels(font_size.into(), window.rem_size()),
        );
        let scale = window.scale_factor();
        let mut runs = Vec::with_capacity(highlights.len() * 2 + 1);
        let mut end = 0;
        for (range, highlight) in highlights {
            if end < range.start {
                runs.push(style.to_run(range.start - end));
            }
            runs.push(style.clone().highlight(highlight).to_run(range.len()));
            end = range.end;
        }
        if end < text.len() {
            runs.push(style.to_run(text.len() - end));
        }
        window.with_element_state(id, |previous: Option<Rc<Self>>, window| {
            if let Some(grid) = previous
                && grid.text == *text
                && grid.runs == runs
                && grid.font_size == font_size
                && grid.height == height
                && grid.scale == scale
            {
                return (grid.clone(), grid);
            }
            let system = window.text_system();
            let cell = system
                .layout_line("0", font_size, &[style.to_run(1)], None)
                .width;
            // Shape tabs as spaces (same byte length), then advance to the next tab stop.
            let display = if text.contains('\t') {
                text.replace('\t', " ").into()
            } else {
                text.clone()
            };
            let mut lines = system
                .shape_text(display, font_size, &runs, None, None)
                .expect("unwrapped code")
                .into_vec();
            let mut width = px(0.);
            for (line, source) in lines.iter_mut().zip(text.split('\n')) {
                **line = Arc::new(WrappedLineLayout {
                    unwrapped_layout: snap_line(source, &line.unwrapped_layout, cell),
                    ..Default::default()
                });
                width = width.max(line.unwrapped_layout.width);
            }
            let size = size(width.ceil(), height * lines.len() as f32);
            let grid = Rc::new(Self {
                text: text.clone(),
                runs,
                font_size,
                scale,
                lines,
                height,
                size,
            });
            (grid.clone(), grid)
        })
    }

    pub(super) fn visual_lines(&self, bounds: Bounds<Pixels>) -> VisualLines {
        let mut base = 0;
        self.lines
            .iter()
            .enumerate()
            .map(|(row, line)| {
                let layout = &line.unwrapped_layout;
                let result = VisualLine {
                    layout: layout.clone(),
                    base,
                    bytes: base..base + layout.len,
                    start_x: px(0.),
                    bounds: Bounds::new(
                        point(bounds.left(), bounds.top() + self.height * row as f32),
                        size(layout.width, self.height),
                    ),
                };
                base += layout.len + 1;
                result
            })
            .collect()
    }

    pub(super) fn paint(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let mask = window.content_mask().bounds;
        for (row, line) in self.lines.iter().enumerate() {
            let y = bounds.top() + self.height * row as f32;
            if y >= mask.bottom() {
                break;
            }
            if y + self.height > mask.top() {
                let _ = line.paint(
                    point(bounds.left(), y),
                    self.height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
        }
    }
}

pub(super) fn snap_line(text: &str, shaped: &Arc<LineLayout>, cell: Pixels) -> Arc<LineLayout> {
    // Don't reorder bidirectional scripts into logical order.
    if !shaped
        .runs
        .iter()
        .flat_map(|run| run.glyphs.iter().map(|g| g.index))
        .is_sorted()
    {
        return shaped.clone();
    }
    let mut runs = shaped.runs.clone();
    let mut column = 0usize;
    let mut clusters = text
        .grapheme_indices(true)
        .map(|(index, cluster)| {
            let start = column;
            column += if cluster == "\t" {
                4 - column % 4
            } else {
                cluster.width()
            };
            (index, cell * start as f32)
        })
        .peekable();
    let mut delta = px(0.);
    for run in &mut runs {
        let mut glyphs = std::mem::take(&mut run.glyphs).into_vec();
        for glyph in &mut glyphs {
            // Move a cluster as a unit, preserving offsets for combining marks.
            while let Some((_, x)) = clusters.next_if(|(start, _)| *start <= glyph.index) {
                delta = x - glyph.position.x;
            }
            glyph.position.x += delta;
        }
        run.glyphs = gpui::ShapedGlyphs::from_vec(glyphs);
    }
    // A line can end with whitespace or controls without a corresponding glyph.
    clusters.for_each(drop);
    Arc::new(LineLayout {
        font_size: shaped.font_size,
        width: cell * column as f32,
        ascent: shaped.ascent,
        descent: shaped.descent,
        runs,
        len: shaped.len,
    })
}
