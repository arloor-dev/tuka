//! Color-only enrichment. The original lexer, document and selection remain authoritative.
use crate::markdown::incremental::CodeText;
use gpui::{
    App, AppContext, Context, Entity, EntityId, Global, HighlightStyle, Hsla, SharedString,
    WeakEntity, Window, WindowId,
};
use gpui_component::{
    ActiveTheme, Rope,
    highlighter::{HighlightTheme, LanguageRegistry, SyntaxHighlighter},
};
use std::{
    collections::{HashMap, VecDeque},
    ops::Range,
    time::Duration,
};

const BUDGET: usize = 8 * 1024 * 1024;
const PARSE: Duration = Duration::from_millis(100);
type Colors = Vec<(Range<usize>, Hsla)>;

#[derive(Default)]
struct Parsed {
    colors: Colors,
    #[cfg(feature = "timeline-bench")]
    styles_us: u128,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    lang: &'static str,
    digest: [u8; 32],
    dark: bool,
}
fn language(raw: &str) -> Option<&'static str> {
    Some(match raw.trim().to_ascii_lowercase().as_str() {
        "rust" | "rs" => "rust",
        "python" | "py" => "python",
        "javascript" | "js" => "javascript",
        "typescript" | "ts" => "typescript",
        "go" | "golang" => "go",
        "bash" | "sh" | "shell" => "bash",
        "json" => "json",
        _ => return None,
    })
}
fn parse(lang: &str, text: &str, dark: bool, timeout: Duration) -> Option<Parsed> {
    if timeout.is_zero() || !LanguageRegistry::singleton().language(lang)?.has_grammar() {
        return None;
    }
    let mut parser = SyntaxHighlighter::new(lang);
    let rope = Rope::from_str(text);
    if !parser.update(None, &rope, Some(timeout)) {
        return None;
    }
    let theme = if dark {
        HighlightTheme::default_dark()
    } else {
        HighlightTheme::default_light()
    };
    #[cfg(feature = "timeline-bench")]
    let started = std::time::Instant::now();
    let mut colors = vec![];
    let mut end = 0;
    for (range, style) in parser.styles(&(0..text.len()), &*theme) {
        let Some(color) = style.color else { continue };
        if range.is_empty() {
            continue;
        }
        if range.start < end || text.get(range.clone()).is_none() {
            return None;
        }
        end = range.end;
        if colors.len() == BUDGET / 2 / size_of::<(Range<usize>, Hsla)>() {
            return None;
        }
        colors.push((range, color));
    }
    (!colors.is_empty()).then_some(Parsed {
        colors,
        #[cfg(feature = "timeline-bench")]
        styles_us: started.elapsed().as_micros(),
    })
}
fn slice(colors: &Colors, part: Range<usize>) -> Vec<(Range<usize>, HighlightStyle)> {
    let start = colors.partition_point(|(r, _)| r.end <= part.start);
    colors[start..]
        .iter()
        .take_while(|(r, _)| r.start < part.end)
        .map(|(r, color)| {
            (
                r.start.saturating_sub(part.start)..r.end.min(part.end) - part.start,
                HighlightStyle {
                    color: Some(*color),
                    ..Default::default()
                },
            )
        })
        .collect()
}
#[derive(Default)]
struct Windows(HashMap<WindowId, Entity<Cache>>);
impl Global for Windows {}

#[cfg(feature = "timeline-bench")]
#[derive(Clone, Copy, Default)]
pub(crate) struct Stats {
    pub runs: usize,
    pub hits: usize,
    pub elapsed_ms: u128,
    pub styles_us: u128,
}

#[derive(Default)]
struct Cache {
    session: String,
    dark: bool,
    epoch: u64,
    active: usize,
    pending: VecDeque<(Key, SharedString)>,
    // Keyed state expires when a slice is unmounted, even in a cached timeline.
    waiting: HashMap<Key, HashMap<EntityId, Vec<WeakEntity<Key>>>>,
    ready: VecDeque<(Key, Colors)>,
    bytes: usize,
    #[cfg(feature = "timeline-bench")]
    stats: Stats,
}
fn cache(window: &Window, cx: &mut App) -> Entity<Cache> {
    let id = window.window_handle().window_id();
    if !cx.has_global::<Windows>() {
        cx.set_global(Windows::default());
        cx.on_window_closed(|cx, id| {
            cx.global_mut::<Windows>().0.remove(&id);
        })
        .detach();
    }
    if let Some(c) = cx.global::<Windows>().0.get(&id) {
        return c.clone();
    }
    let c = cx.new(|_| Cache::default());
    cx.global_mut::<Windows>().0.insert(id, c.clone());
    c
}
pub(super) fn scope(session: &str, window: &Window, cx: &mut App) {
    let c = cache(window, cx);
    let dark = cx.theme().mode.is_dark();
    if c.read(cx).session != session || c.read(cx).dark != dark {
        c.update(cx, |c, _| {
            c.session = session.to_owned();
            c.dark = dark;
            c.epoch += 1;
            c.bytes -= c.pending.iter().map(|(_, t)| t.len()).sum::<usize>();
            c.pending.clear();
            c.waiting.clear();
        });
    }
}
impl Cache {
    fn trim(&mut self) {
        while self.bytes > BUDGET || self.ready.len() > 64 {
            let Some((_, old)) = self.ready.pop_front() else {
                break;
            };
            self.bytes -= old.capacity() * size_of::<(Range<usize>, Hsla)>();
        }
    }
    fn run(&mut self, cx: &mut Context<Self>) {
        while self.active < 2 {
            let Some((key, text)) = self.pending.pop_front() else {
                break;
            };
            let len = text.len();
            if !self.waiting[&key]
                .values()
                .flatten()
                .any(|w| w.upgrade().is_some())
            {
                self.waiting.remove(&key);
                self.bytes -= len;
                continue;
            }
            let epoch = self.epoch;
            self.active += 1;
            #[cfg(feature = "timeline-bench")]
            {
                self.stats.runs += 1;
            }
            cx.spawn(async move |this, cx| {
                #[cfg(feature = "timeline-bench")]
                let start = std::time::Instant::now();
                let parsed = cx
                    .background_executor()
                    .spawn(
                        async move { parse(key.lang, &text, key.dark, PARSE).unwrap_or_default() },
                    )
                    .await;
                let _ = this.update(cx, |c, cx| {
                    c.active -= 1;
                    c.bytes -= len;
                    if c.epoch == epoch {
                        #[cfg(feature = "timeline-bench")]
                        {
                            c.stats.elapsed_ms = start.elapsed().as_millis();
                            c.stats.styles_us = parsed.styles_us;
                        }
                        let colors = parsed.colors;
                        let consumers = c.waiting.remove(&key).unwrap_or_default();
                        let visible = key.dark == cx.theme().mode.is_dark() && !colors.is_empty();
                        c.bytes += colors.capacity() * size_of::<(Range<usize>, Hsla)>();
                        c.ready.push_back((key, colors));
                        c.trim();
                        if visible {
                            for (view, weak) in consumers {
                                if weak.iter().any(|w| {
                                    w.upgrade().is_some_and(|state| *state.read(cx) == key)
                                }) {
                                    App::notify(cx, view);
                                }
                            }
                        }
                    }
                    c.run(cx);
                });
            })
            .detach();
        }
    }
}
pub(super) fn request(
    id: &str,
    raw: &str,
    code: &CodeText,
    lines: usize,
    part: Option<Range<usize>>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Vec<(Range<usize>, HighlightStyle)>> {
    if code.is_empty() || code.len() > 256 * 1024 || lines > 5000 {
        return None;
    }
    let key = Key {
        lang: language(raw)?,
        digest: code.stable_digest()?,
        dark: cx.theme().mode.is_dark(),
    };
    let view = window.current_view();
    let cache = cache(window, cx);
    cache.update(cx, |c, cx| {
        if let Some((_, colors)) = c.ready.iter().find(|(k, _)| *k == key) {
            if colors.is_empty() {
                return None;
            }
            #[cfg(feature = "timeline-bench")]
            {
                c.stats.hits += 1;
            }
            return Some(slice(colors, part.unwrap_or(0..code.len())));
        }
        if !c.waiting.contains_key(&key) {
            if c.pending.len() >= 16 {
                return None;
            }
            c.bytes += code.len();
            c.trim();
            c.pending.push_back((key, code.shared()));
        }
        let marker = window.use_keyed_state(
            SharedString::from(format!(
                "{id}:syntax:{}",
                part.as_ref().map_or(0, |r| r.start)
            )),
            cx,
            |_, _| key,
        );
        marker.update(cx, |v, _| *v = key);
        let slices = c.waiting.entry(key).or_default().entry(view).or_default();
        slices.retain(|s| s.upgrade().is_some() && s.entity_id() != marker.entity_id());
        slices.push(marker.downgrade());
        c.run(cx);
        None
    })
}
#[cfg(feature = "timeline-bench")]
pub(crate) fn stats(window: &Window, cx: &mut App) -> Stats {
    cache(window, cx).read(cx).stats
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn eviction_and_failed_entries_are_bounded() {
        let mut c = Cache::default();
        for i in 0..80 {
            c.ready.push_back((
                Key {
                    lang: "rust",
                    digest: [i; 32],
                    dark: false,
                },
                vec![],
            ));
        }
        c.trim();
        assert_eq!(c.ready.len(), 64);
        assert_eq!(c.ready.front().unwrap().0.digest, [16; 32]);
        let colors = vec![(0..1, gpui::black())];
        let size = colors.capacity() * size_of::<(Range<usize>, Hsla)>();
        c.ready.push_front((
            Key {
                lang: "go",
                digest: [0; 32],
                dark: true,
            },
            colors,
        ));
        c.bytes = BUDGET + size;
        c.trim();
        assert_eq!(c.bytes, BUDGET);
    }
    #[test]
    fn stable_identity_is_shared_by_slices_but_not_deltas() {
        use crate::markdown::incremental::{IncrementalMarkdownDoc, MdBlock};
        let mut doc = IncrementalMarkdownDoc::new();
        doc.push_delta("```rs\nlet x = 1;\n");
        assert!(doc.has_open_fence());
        doc.push_delta("```\n");
        doc.finalize();
        let MdBlock::CodeBlock { code, .. } = doc.all_blocks().next().unwrap() else {
            panic!()
        };
        assert!(code.stable_digest().is_some());
        assert_eq!(code.stable_digest(), code.clone().stable_digest());
        assert!(
            CodeText::Streaming(std::sync::Arc::new("abc".into()))
                .stable_digest()
                .is_none()
        );
    }
    #[test]
    fn grammar_and_utf8() {
        for (alias, src) in [
            ("rs", "fn main(){ /* 🎨\r\n中文 */ let x=42; }"),
            ("go", "package main\nfunc main() {}"),
            ("py", "def foo(): return '中'"),
            ("js", "const x = 1;"),
            ("ts", "let x: number = 1;"),
            ("sh", "echo \"$HOME\""),
            ("json", r#"{"key": true}"#),
        ] {
            let lang = language(alias).unwrap();
            let light = parse(lang, src, false, PARSE)
                .unwrap_or_else(|| panic!("{lang}"))
                .colors;
            let dark = parse(lang, src, true, PARSE).unwrap().colors;
            assert_ne!(light, dark, "{lang}");
            for (r, _) in light {
                assert!(src.get(r).is_some());
            }
        }
        assert!(language("diff").is_none() && language("mermaid").is_none());
        assert!(parse("rust", "42", true, Duration::ZERO).is_none());
        assert_eq!(slice(&vec![(1..13, gpui::black())], 4..10)[0].0, 0..6);
    }
}
