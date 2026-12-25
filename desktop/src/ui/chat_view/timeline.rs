use super::*;
use gpui_base::ElementExt as _;
use crate::ui::selectable_text::TimelineSelection;
type CopyRows = Rc<dyn Fn(std::ops::Range<usize>, &App) -> String>;
use crate::markdown::incremental::MdBlock;
use crate::ui::markdown_view::{self, BlockSlice};
use gpui::{
    AppContext as _, Context, FollowMode, ListAlignment, ListState, Pixels, Render, Window,
};
use std::sync::OnceLock;

pub fn virtual_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("TUKA_TIMELINE_RENDERER").as_deref() != Ok("legacy"))
}

type Renderer = Rc<dyn Fn(usize, &mut App) -> AnyElement>;
pub struct ChatTimelineView {
    state: ListState,
    row: Renderer,
    selection: TimelineSelection,
    copy: CopyRows,
}

impl ChatTimelineView {
    pub fn element<T: 'static>(
        state: ListState,
        selection: TimelineSelection,
        copy: CopyRows,
        window: &mut Window,
        cx: &mut Context<T>,
        render: impl Fn(usize, &mut App) -> AnyElement + 'static,
    ) -> AnyElement {
        let owner = cx.entity();
        let row: Renderer = Rc::new(render);
        // Keep a window-owned view without subscribing the app shell to every
        // ListState scroll notification (use_keyed_state installs that observer).
        window.with_global_id("timeline-view".into(), |id, window| {
            type Mounted = (
                gpui::Entity<ChatTimelineView>,
                gpui::Subscription,
                gpui::ListOffset,
                bool,
            );
            window.with_element_state(id, |prior: Option<Mounted>, _| {
                let anchor = state.logical_scroll_top();
                let tail = state.is_following_tail();
                let current = Self {
                    state,
                    row,
                    selection,
                    copy,
                };
                let (view, watch, moved) = if let Some((view, watch, old, following)) = prior {
                    view.update(cx, |this, _| *this = current);
                    (view, watch, (!tail && old != anchor) || following != tail)
                } else {
                    let view = cx.new(|_| current);
                    let watch = view.update(cx, |_, cx| cx.observe(&owner, |_, _, cx| cx.notify()));
                    (view, watch, false)
                };
                // A thumb drag or jump can move ListState without notifying the
                // view. Drop its old prepaint range for this layout only.
                let element = if moved {
                    view.clone().into_any_element()
                } else {
                    view.clone()
                        .cached(gpui::StyleRefinement::default().size_full())
                        .into_any_element()
                };
                (element, (view, watch, anchor, tail))
            })
        })
    }
}
impl Render for ChatTimelineView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        #[cfg(feature = "timeline-bench")]
        super::bench::TIMELINE_RENDERS.set(super::bench::TIMELINE_RENDERS.get() + 1);
        let row = self.row.clone();
        let state = self.state.clone();
        let selection = self.selection.clone();
        let copy = self.copy.clone();
        let width = state.viewport_bounds().size.width;
        let list = div()
            .id("chat-turns-list")
            .accessibility_id("tuka.chat.turns")
            .role(Role::List)
            .aria_label("任务消息记录")
            .size_full()
            .child(
                gpui::list(self.state.clone(), move |i, _, cx| {
                    // Each item is a layout root. Auto margins need a full-width parent.
                    div().w_full().child(row(i, cx)).into_any_element()
                })
                .size_full(),
            )
            // GPUI 0.3.0 clears *all* size hints in the first prepaint and
            // on width changes. Seed missing hints after layout, once per resize.
            .child(
                gpui::canvas(
                    move |_, window, cx| {
                        selection.finish(&state, window, cx, &copy);
                        if state.viewport_bounds().size.width != width {
                            state.with_uniform_item_height(px(96.));
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute(),
            );
        // Keep the selection boundary inside the cached view with its text registrations.
        list.contain_text_selection("timeline-selection")
    }
}

#[derive(Debug, PartialEq, Eq, Clone)]
enum Part {
    Item,
    Activity(ActivityPart),
    // A changing hidden count must not splice away adjacent interactive cards.
    FoldedPrefix,
    Header,
    Block(usize, usize),
    Footer,
}
#[derive(Debug, PartialEq, Eq, Clone)]
struct TimelineRowKey {
    turn: Rc<str>,
    segment: usize,
    kind: std::mem::Discriminant<TimelineItem>,
    part: Part,
}
struct TimelineRow {
    key: TimelineRowKey,
    item: usize,
    slice: Option<BlockSlice>,
    // Only mutable rows are invalidated on streaming updates.
    version: u64,
}
#[derive(Default)]
pub struct TimelineRowPlan {
    session: String,
    touched: Option<(String, u64, usize)>,
    pub selection: TimelineSelection,
    revision: Option<(u64, usize, bool, bool, ConversationStepsMode)>,
    rows: Vec<TimelineRow>,
    // Cursor into the last assistant document at the preceding layout.
    tail: Option<TailCursor>,
    pub state: Option<ListState>,
    metrics: Option<(Pixels, f32)>,
}

fn identity(item: &TimelineItem) -> (usize, usize) {
    match item {
        TimelineItem::Activity(v) | TimelineItem::Thinking(v) => (v[0].turn_idx, v[0].seg_idx),
        TimelineItem::UserTurn(i) | TimelineItem::Compaction(i) | TimelineItem::RequestUsage(i) => {
            (*i, 0)
        }
        TimelineItem::AssistantBody {
            turn_idx, seg_idx, ..
        } => (*turn_idx, *seg_idx),
        TimelineItem::AssistantError { turn_idx, .. } | TimelineItem::Artifact { turn_idx, .. } => {
            (*turn_idx, 0)
        }
        TimelineItem::ReplyUsageFooter(r) => (r.start, 0),
    }
}

#[derive(Clone, Copy)]
struct TailCursor {
    item: usize,
    body_index: usize,
    first_block: usize,
    fence_start: Option<usize>,
    first_row: usize,
}

impl TimelineRowPlan {
    /// Prove the entire mutable suffix (including padding on the preceding row)
    /// is below the viewport. Unknown measurements are not evidence of invisibility.
    pub fn tail_below_viewport(&self, vm: &SessionViewModel, cx: &App) -> bool {
        let (Some(state), Some(tail), Some((rev, len, running, false, _))) =
            (&self.state, self.tail, self.revision)
        else {
            return false;
        };
        if self.session != vm.session_id
            || len != vm.turns.len()
            || running != vm.running
            || !vm.only_tail_text_since(rev)
            || state.is_following_tail()
            || state.is_scrollbar_dragging()
            || self.selection.has_selection(cx)
        {
            return false;
        }
        let viewport = state.viewport_bounds();
        if viewport.size.height <= px(0.) {
            return false;
        }
        for i in state.logical_scroll_top().item_ix..tail.first_row.saturating_sub(1) {
            let Some(bounds) = state.bounds_for_item(i) else {
                return false;
            };
            if bounds.bottom() >= viewport.bottom() {
                return true;
            }
        }
        false
    }

    fn tail_cursor(&self, items: &[TimelineItem], vm: &SessionViewModel) -> Option<TailCursor> {
        let row = self.rows.last()?;
        if row.item + 1 != items.len() || !matches!(row.key.part, Part::Block(..)) {
            return None;
        }
        let TimelineItem::AssistantBody {
            turn_idx, seg_idx, ..
        } = items[row.item]
        else {
            return None;
        };
        let turn = &vm.turns[turn_idx];
        if !turn.partial || turn_idx + 1 != vm.turns.len() || seg_idx + 1 != turn.segments.len() {
            return None;
        }
        let TurnSegment::Text(doc) = &turn.segments[seg_idx] else {
            return None;
        };
        let first_block = doc.committed_blocks().len();
        // All rows before this boundary are frozen, including headers.
        let first_row = self.rows.partition_point(|r| {
            r.item < row.item
                || match r.key.part {
                    Part::Block(b, _) => b < first_block,
                    _ => true,
                }
        });
        Some(TailCursor {
            item: row.item,
            body_index: row.key.segment,
            first_block,
            fence_start: doc.literal_fence_start(),
            first_row,
        })
    }
}

fn build_rows(
    plan: &TimelinePlanCache,
    vm: &SessionViewModel,
    running: bool,
    overrides: &ActivityOverrides,
    steps_mode: ConversationStepsMode,
    resume: Option<TailCursor>,
) -> Vec<TimelineRow> {
    let mut rows = Vec::new();
    let mut last_body_turn = None;
    let mut body_index = 0;
    for (i, item) in plan
        .items
        .iter()
        .enumerate()
        .skip(resume.map_or(0, |r| r.item))
    {
        if matches!(item, TimelineItem::ReplyUsageFooter(_))
            && i > 0
            && matches!(
                plan.items[i - 1],
                TimelineItem::AssistantBody { .. } | TimelineItem::AssistantError { .. }
            )
        {
            continue;
        }
        let (t, segment) = identity(item);
        let turn = &vm.turns[t];
        // The VM replaces partial:<response> with event:<id> in place. A
        // different row key would make ListState splice away the entire reply,
        // including the user's scroll anchor inside it.
        let turn_key: Rc<str> = match item {
            TimelineItem::Artifact { key, .. } => Rc::from(format!("{}:{key}", turn.key)),
            _ if !turn.response_id.is_empty() && !turn.is_user() => Rc::from(format!(
                "response:{}:{}",
                turn.invocation_id, turn.response_id
            )),
            _ if turn.partial && !turn.event_id.is_empty() => {
                Rc::from(format!("event:{}", turn.event_id))
            }
            _ => Rc::from(turn.key.as_str()),
        };
        // Thinking/tool segments can differ in the stored snapshot. Number
        // visible text segments independently; render via the actual seg_idx.
        let key_segment = if matches!(item, TimelineItem::AssistantBody { .. }) {
            if last_body_turn.replace(t) == Some(t) {
                body_index += 1;
            } else {
                body_index = 0;
            }
            resume.map_or(body_index, |r| r.body_index)
        } else {
            segment
        };
        let mut add = |part, slice, version| {
            rows.push(TimelineRow {
                key: TimelineRowKey {
                    turn: turn_key.clone(),
                    segment: key_segment,
                    kind: std::mem::discriminant(item),
                    part,
                },
                item: i,
                slice,
                version,
            })
        };
        if let TimelineItem::Activity(segments) = item {
            let (_, tail) = activity_segments_running(
                segments,
                Some(i) == plan.tail_item_idx,
                plan.last_user_idx,
                running,
            );
            let version = if tail { vm.revision() } else { 0 };
            let expansion = if overrides.is_empty() {
                default_activity_expansion(tail, steps_mode)
            } else {
                let key = activity_group_key(&vm.session_id, segments[0], turn);
                resolve_activity_expansion(overrides, &key, tail, steps_mode)
            };
            let expanded = expansion != ActivityExpansion::Collapsed;
            let header = if expanded {
                ActivityPart::Header
            } else {
                ActivityPart::Collapsed
            };
            let todo_sources = plan
                .activity_todo_sources
                .get(i)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let last_activity = Some(i) == plan.last_activity_idx;
            let has_todos = !todo_sources.is_empty() && (last_activity || expanded);
            let todo_version = if has_todos {
                use std::hash::{Hash, Hasher};
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                todo_sources.hash(&mut hasher);
                hasher.finish().max(1)
            } else {
                0
            };
            if last_activity && has_todos && !slice_has_visible_activity(&vm.turns, segments) {
                add(Part::Activity(ActivityPart::Todos), None, todo_version);
                continue;
            }
            // The expanded header is a single truncated line. Its text is
            // redrawn on notification without invalidating its measured height.
            let header_version = if expanded { u64::from(tail) } else { version };
            add(Part::Activity(header), None, header_version);
            // A request slice belongs to exactly one response. A new thinking
            // delta must not discard measurements for unrelated tool cards.
            // Frozen historical turns never bump activity_revision; a late
            // background subagent update in an earlier turn bumps only that turn.
            let request_version = |start: usize| vm.turns[segments[start].turn_idx].activity_revision;
            match expansion {
                ActivityExpansion::Collapsed => {
                    for (turn_idx, tool_idx, tc) in activity_tools(&vm.turns, segments) {
                        if activity_tool_visible_when_collapsed(tc) {
                            // Keep even parallel calls independently virtualized. Completed cards
                            // don't change height when new thinking deltas arrive at the tail.
                            let row_version = if tc.active_background_subagent_task_id().is_some() {
                                vm.revision().max(1)
                            } else if tc.completed {
                                vm.turns[turn_idx].activity_revision
                            } else {
                                version
                            };
                            add(
                                Part::Activity(ActivityPart::Interactive { turn_idx, tool_idx }),
                                None,
                                row_version,
                            );
                        }
                    }
                }
                ActivityExpansion::Recent => {
                    let RecentActivity {
                        hidden_count,
                        ranges,
                    } = activity_recent_window(&vm.turns, segments);
                    if hidden_count > 0 {
                        let hidden_segment_end = ranges.first().map_or(segments.len(), |r| r.0);
                        add(Part::FoldedPrefix, None, hidden_count as u64);
                        for (turn_idx, tool_idx, tc) in
                            activity_tools(&vm.turns, &segments[..hidden_segment_end])
                        {
                            if activity_tool_visible_when_collapsed(tc) {
                                let row_version = if tc.active_background_subagent_task_id().is_some() {
                                    vm.revision().max(1)
                                } else if tc.completed {
                                    vm.turns[turn_idx].activity_revision
                                } else {
                                    version
                                };
                                add(
                                    Part::Activity(ActivityPart::Interactive {
                                        turn_idx,
                                        tool_idx,
                                    }),
                                    None,
                                    row_version,
                                );
                            }
                        }
                    }
                    for (start, end) in ranges {
                        add(
                            Part::Activity(ActivityPart::Request(start, end)),
                            None,
                            request_version(start),
                        );
                    }
                }
                ActivityExpansion::Expanded => {
                    for (start, end) in visible_activity_request_ranges(&vm.turns, segments) {
                        add(
                            Part::Activity(ActivityPart::Request(start, end)),
                            None,
                            request_version(start),
                        );
                    }
                }
            }
            if has_todos {
                add(Part::Activity(ActivityPart::Todos), None, todo_version);
            }
        } else if let TimelineItem::AssistantBody {
            is_last_text_in_turn,
            attach_error,
            attach_usage,
            ..
        } = item
            && let TurnSegment::Text(doc) = &turn.segments[segment]
        {
            if resume.is_none() && plan.show_headers[i] {
                add(Part::Header, None, 0);
            }
            for (b, block) in doc
                .committed_blocks()
                .iter()
                .chain(doc.tail_blocks())
                .enumerate()
                .skip(resume.map_or(0, |r| r.first_block))
            {
                let version = if turn.partial && b >= doc.committed_blocks().len() {
                    vm.revision()
                } else {
                    0
                };
                let pieces = match block {
                    MdBlock::Table { rows, .. } if rows.len() > 40 => rows.len().div_ceil(20),
                    MdBlock::CodeBlock {
                        language,
                        line_count,
                        ..
                    } if *line_count > 100 && !language.eq_ignore_ascii_case("mermaid") => {
                        line_count.div_ceil(50)
                    }
                    _ => 1,
                };
                // Keep one horizontal scroll handle, including newly appended slices.
                let prior = resume
                    .and_then(|r| plan.rows.rows.get(r.first_row))
                    .filter(|row| matches!(row.key.part, Part::Block(block, _) if block == b))
                    .and_then(|row| row.slice.as_ref())
                    .filter(|s| {
                        pieces > 1
                            && s.index < pieces
                            && s.code_range.is_some() == matches!(block, MdBlock::CodeBlock { .. })
                    });
                let scroll =
                    (pieces > 1).then(|| prior.map(|s| s.scroll.clone()).unwrap_or_default());
                let mut offset = prior
                    .and_then(|s| s.code_range.as_ref())
                    .map_or(0, |r| r.start);
                for k in prior.map_or(0, |s| s.index)..pieces {
                    let code_range = if pieces > 1
                        && let MdBlock::CodeBlock { code, .. } = block
                    {
                        let start = offset;
                        let end = if k + 1 == pieces {
                            code.len()
                        } else {
                            code[start..]
                                .match_indices('\n')
                                .nth(49)
                                .map_or(code.len(), |(n, _)| start + n)
                        };
                        offset = (end + 1).min(code.len());
                        Some(start..end)
                    } else {
                        None
                    };
                    add(
                        Part::Block(b, k),
                        scroll.clone().map(|scroll| BlockSlice {
                            index: k,
                            code_range,
                            scroll,
                        }),
                        version,
                    );
                }
            }
            if (*is_last_text_in_turn && !turn.partial)
                || *attach_error
                || *attach_usage
                || matches!(
                    plan.items.get(i + 1),
                    Some(TimelineItem::ReplyUsageFooter(_))
                )
            {
                add(Part::Footer, None, turn.partial as u64);
            }
        } else {
            add(
                Part::Item,
                None,
                if turn.partial || Some(i) == plan.tail_item_idx {
                    vm.revision()
                } else {
                    0
                },
            );
        }
    }
    #[cfg(feature = "timeline-bench")]
    super::bench::PLANNED_ROWS.set(super::bench::PLANNED_ROWS.get() + rows.len());
    rows
}

impl TimelinePlanCache {
    pub fn prepare_list(
        &mut self,
        vm: &SessionViewModel,
        running: bool,
        notice: bool,
        overrides: &ActivityOverrides,
        steps_mode: ConversationStepsMode,
        window: &Window,
    ) -> ListState {
        let state = self.update_rows(
            vm,
            running,
            notice,
            overrides,
            steps_mode,
            window.viewport_size().height,
        );
        let metrics = (window.rem_size(), window.scale_factor());
        if self
            .rows
            .metrics
            .replace(metrics)
            .is_some_and(|old| old != metrics)
        {
            state.remeasure();
        }
        state
    }
    fn update_rows(
        &mut self,
        vm: &SessionViewModel,
        running: bool,
        notice: bool,
        overrides: &ActivityOverrides,
        steps_mode: ConversationStepsMode,
        height: Pixels,
    ) -> ListState {
        self.sync(vm, running);
        let key = (vm.revision(), vm.turns.len(), running, notice, steps_mode);
        let same = self.rows.session == vm.session_id && self.rows.state.is_some();
        if !same || self.rows.revision != Some(key) {
            let mut resume = self.rows.tail.filter(|_| {
                same && self
                    .rows
                    .revision
                    .is_some_and(|(rev, len, run, old_notice, mode)| {
                        vm.only_tail_text_since(rev)
                            && len == vm.turns.len()
                            && run == running
                            && !notice
                            && !old_notice
                            && mode == steps_mode
                    })
            });
            // For a continuing literal fence, only the last 50-line slice can grow.
            // Any parser fallback, closing fence or table width change revisits the block.
            if let Some(cursor) = &mut resume
                && let Some(start) = cursor.fence_start
                && let Some(TurnSegment::Text(doc)) =
                    vm.turns.last().and_then(|t| t.segments.last())
                && doc.literal_fence_start() == Some(start)
                && self.rows.rows.last().is_some_and(|r| r.slice.is_some())
            {
                cursor.first_row = self.rows.rows.len() - 1;
            }
            let base = resume.map_or(0, |r| r.first_row);
            let mut next = build_rows(self, vm, running, overrides, steps_mode, resume);
            let count = base + next.len() + usize::from(notice);
            if !same {
                self.rows.selection = Default::default();
                let overdraw = (height * 0.75).clamp(px(400.), px(1200.));
                let state = ListState::new(count, ListAlignment::Top, overdraw)
                    .with_uniform_item_height(px(96.));
                state.set_follow_mode(FollowMode::Tail);
                self.rows.state = Some(state);
                self.rows.session.clone_from(&vm.session_id);
            } else {
                let state = self.rows.state.as_ref().unwrap();
                let old = &self.rows.rows[base..];
                // A newly appended block moves bottom padding off the frozen last row.
                if base > 0 && old.is_empty() != next.is_empty() {
                    state.remeasure_items(base - 1..base);
                    #[cfg(feature = "timeline-bench")]
                    super::bench::INVALIDATED.set(super::bench::INVALIDATED.get() + 1);
                }
                let prefix = old
                    .iter()
                    .zip(&next)
                    .take_while(|(a, b)| a.key == b.key)
                    .count();
                let suffix = old[prefix..]
                    .iter()
                    .rev()
                    .zip(next[prefix..].iter().rev())
                    .take_while(|(a, b)| a.key == b.key)
                    .count();
                if old.len() != prefix + suffix || next.len() != prefix + suffix {
                    let changed = base + prefix..base + old.len() - suffix;
                    self.rows
                        .selection
                        .splice(changed.clone(), next.len() - prefix - suffix);
                    let anchor = state.logical_scroll_top();
                    let inside = changed.contains(&anchor.item_ix);
                    let restore = if inside && !state.is_following_tail() {
                        next.iter()
                            .position(|r| r.key == old[anchor.item_ix - base].key)
                    } else {
                        None
                    };
                    state.splice(changed, next.len() - prefix - suffix);
                    if let Some(item_ix) = restore {
                        state.scroll_to(gpui::ListOffset {
                            item_ix: base + item_ix,
                            ..anchor
                        });
                    }
                }
                let len = state.item_count();
                if len != count {
                    state.splice(len.min(count)..len, count.saturating_sub(len));
                }
                let end = next.len();
                // Restore the handle once per block; newly inserted slices must
                // inherit the same offset even if their own key has no match.
                let mut shared_scroll: Option<gpui::ScrollHandle> = None;
                for (idx, row) in next.iter_mut().enumerate() {
                    let prev_idx = if idx < prefix {
                        Some(idx)
                    } else if idx >= end - suffix {
                        Some(old.len() - (end - idx))
                    } else {
                        None
                    };
                    if let Some(slice) = &mut row.slice {
                        if slice.index == 0 || idx == 0 {
                            if let Some(prev) = prev_idx.and_then(|i| old[i].slice.as_ref())
                                && slice.code_range.is_some() == prev.code_range.is_some()
                            {
                                slice.scroll = prev.scroll.clone();
                            }
                            shared_scroll = Some(slice.scroll.clone());
                        } else if let Some(scroll) = &shared_scroll {
                            slice.scroll = scroll.clone();
                        }
                    }
                    let Some(prev_idx) = prev_idx else { continue };
                    let prev = &old[prev_idx];
                    // The bottom padding moves from the last block to the
                    // footer even when the committed block itself is unchanged.
                    if row.version != prev.version
                        || (idx + 1 == end) != (prev_idx + 1 == old.len())
                    {
                        state.remeasure_items(base + idx..base + idx + 1);
                        #[cfg(feature = "timeline-bench")]
                        super::bench::INVALIDATED.set(super::bench::INVALIDATED.get() + 1);
                    }
                }
            }
            self.rows.revision = Some(key);
            if base == 0 {
                self.rows.rows = next;
            } else {
                self.rows.rows.truncate(base);
                self.rows.rows.extend(next);
            }
            self.rows.tail = self.rows.tail_cursor(&self.items, vm);
        }
        self.rows.state.clone().unwrap()
    }

    pub fn touched_count(&mut self, vm: &SessionViewModel) -> usize {
        if let Some((sid, rev, count)) = &self.rows.touched
            && sid == &vm.session_id
            && (*rev == vm.revision() || vm.only_tail_text_since(*rev))
        {
            return *count;
        }
        let count = vm.touched_files().len();
        self.rows.touched = Some((vm.session_id.clone(), vm.revision(), count));
        count
    }
    pub fn invalidate_replay(&mut self) {
        self.rows.touched = None;
        self.key = None;
        self.rows.revision = None;
        self.rows.selection = Default::default();
        if let Some(state) = &self.rows.state {
            // A session reload is not a zoom: keep the absolute pixel offset
            // in the anchored row rather than scaling it with the new height.
            state.remeasure_items(0..state.item_count());
        }
    }
    // Activity expansion changes the row keys. update_rows splices only the
    // affected range, preserving the measurements of unrelated disclosures.
    pub fn invalidate_activity_rows(&mut self) {
        self.rows.revision = None;
    }

    pub fn invalidate_disclosures(&mut self) {
        self.rows.revision = None;
        if let Some(state) = &self.rows.state {
            for (i, row) in self.rows.rows.iter().enumerate() {
                if matches!(
                    self.items[row.item],
                    TimelineItem::Activity(_)
                        | TimelineItem::Thinking(_)
                        | TimelineItem::Compaction(_)
                ) {
                    state.remeasure_items(i..i + 1);
                }
            }
        }
    }
    pub fn artifact_key(&self, index: usize) -> Option<&str> {
        match &self.items[self.rows.rows.get(index)?.item] {
            TimelineItem::Artifact { key, .. } => Some(key),
            _ => None,
        }
    }
    pub fn is_notice(&self, index: usize) -> bool {
        index == self.rows.rows.len()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render_row(
        &self,
        index: usize,
        vm: &SessionViewModel,
        api: &ApiClient,
        empty: &ChatEmptyStateContext,
        thinking: &HashSet<String>,
        tools: &HashSet<String>,
        overrides: &ActivityOverrides,
        callbacks: &ChatTimelineCallbacks,
        artifacts: &mut HashMap<String, AnyElement>,
        cx: &App,
    ) -> AnyElement {
        let Some(row) = self.rows.rows.get(index) else {
            return div().into_any_element();
        };
        let item = row.item;
        let (t, seg) = identity(&self.items[item]);
        let turn = &vm.turns[t];
        let id = turn.segment_element_id(t, seg);
        let mut wrapper = chat_content_column()
            .v_flex()
            .id(named_id(format!("{}:{:?}", self.rows.session, row.key)));
        wrapper = if index == 0 {
            wrapper.pt_5()
        } else if self.rows.rows[index - 1].item != item {
            wrapper.pt_3()
        } else {
            match row.key.part {
                Part::Block(_, k) if k > 0 => wrapper,
                Part::Block(..)
                    if matches!(self.rows.rows[index - 1].key.part, Part::Block(..)) =>
                {
                    wrapper.pt(px(10.5))
                }
                _ => wrapper.pt_2(),
            }
        };
        if matches!(row.key.part, Part::Block(0, 0)) {
            wrapper = wrapper.child(div().h_0p5());
        }
        if matches!(row.key.part, Part::Block(..))
            && !self
                .rows
                .rows
                .get(index + 1)
                .is_some_and(|r| matches!(r.key.part, Part::Block(..)) && r.item == item)
        {
            wrapper = wrapper.pb_0p5();
        }
        if index + 1 == self.rows.rows.len() {
            wrapper = wrapper.pb_8();
        }
        #[cfg(feature = "timeline-bench")]
        if matches!(row.key.part, Part::Header | Part::Block(..)) {
            super::bench::ROWS.set(super::bench::ROWS.get() + 1);
        }
        crate::ui::selectable_text::with_row_order(index, &self.rows.selection, || {
            match row.key.part {
                Part::Header => wrapper
                    .child(render_assistant_header(format!("{id}:heading"), cx))
                    .into_any_element(),
                Part::Block(b, k) => {
                    let TurnSegment::Text(doc) = &turn.segments[seg] else {
                        unreachable!()
                    };
                    let mut ax = format!("tuka.chat.turn.{t}");
                    if seg > 0 {
                        ax.push_str(&format!(".seg{seg}"));
                    }
                    if b + k > 0 {
                        ax.push_str(&format!(".block{b}.{k}"));
                    }
                    let root = vm.workspace_roots.first().unwrap_or(&empty.primary_root);
                    wrapper
                        .accessibility_id(ax)
                        .role(Role::Article)
                        .aria_position_in_set(t)
                        .aria_size_of_set(vm.turns.len())
                        .aria_label(format!("第 {} 条，Tuka 执行记录", t + 1))
                        .child(
                            div()
                                .id("markdown")
                                .role(Role::Document)
                                .aria_label("回复内容")
                                .w_full()
                                .child(markdown_view::render_document_block(
                                    crate::ui::terminal::Reply::new(turn, seg, callbacks),
                                    &id,
                                    doc,
                                    b,
                                    row.slice.clone(),
                                    root,
                                    api,
                                    &callbacks.on_preview_image,
                                    cx,
                                )),
                        )
                        .into_any_element()
                }
                _ => render_items(
                    vm,
                    self,
                    api,
                    empty,
                    thinking,
                    tools,
                    overrides,
                    callbacks,
                    artifacts,
                    wrapper,
                    item..item + 1,
                    row.key.part == Part::Footer,
                    match row.key.part {
                        Part::Activity(part) => part,
                        Part::FoldedPrefix => ActivityPart::FoldedPrefix(row.version as usize),
                        _ => ActivityPart::Whole,
                    },
                    cx,
                ),
            }
        })
    }
}
fn block_text(block: &MdBlock, chunk: Option<usize>, out: &mut Vec<String>) {
    use markdown_view::inline_spans_plain_text as plain;
    match block {
        MdBlock::Heading { spans, .. } | MdBlock::Paragraph { spans } => out.push(plain(spans)),
        MdBlock::BlockQuote { blocks } => {
            for b in blocks {
                block_text(b, None, out)
            }
        }
        MdBlock::List { items, .. } => {
            for b in items.iter().flatten() {
                block_text(b, None, out)
            }
        }
        MdBlock::ThematicBreak => {}
        MdBlock::CodeBlock { code, .. } => out.push(code.to_string()),
        MdBlock::Table { headers, rows, .. } => {
            let mut emit = |row: &[Vec<_>]| {
                out.push(row.iter().map(|s| plain(s)).collect::<Vec<_>>().join("\t"))
            };
            if chunk.unwrap_or_default() == 0 {
                emit(headers);
            }
            for row in rows
                .iter()
                .skip(chunk.unwrap_or_default() * 20)
                .take(chunk.map_or(usize::MAX, |_| 20))
            {
                emit(row);
            }
        }
    }
}
impl TimelinePlanCache {
    #[cfg(any(test, feature = "timeline-bench"))]
    pub fn selection_text(&self, vm: &SessionViewModel, range: std::ops::Range<usize>) -> String {
        self.copy_range(vm, range, &Default::default(), &Default::default())
    }

    pub fn copy_range(
        &self,
        vm: &SessionViewModel,
        range: std::ops::Range<usize>,
        thinking: &HashSet<String>,
        tools: &HashSet<String>,
    ) -> String {
        let mut out = vec![];
        for row in self.rows.rows.iter().take(range.end).skip(range.start) {
            let item = &self.items[row.item];
            let (t, seg) = identity(item);
            let turn = &vm.turns[t];
            match (&row.key.part, item) {
                (Part::Block(b, k), _) => {
                    if let TurnSegment::Text(doc) = &turn.segments[seg]
                        && let Some(block) = doc.committed_blocks().get(*b).or_else(|| {
                            doc.tail_blocks()
                                .get(b.saturating_sub(doc.committed_blocks().len()))
                        })
                    {
                        if let MdBlock::CodeBlock { code, .. } = block
                            && let Some(range) =
                                row.slice.as_ref().and_then(|s| s.code_range.as_ref())
                        {
                            out.push(
                                code[range.clone()]
                                    .strip_suffix('\n')
                                    .unwrap_or(&code[range.clone()])
                                    .to_string(),
                            );
                        } else {
                            block_text(block, row.slice.as_ref().map(|_| *k), &mut out);
                        }
                    }
                }
                (Part::Activity(ActivityPart::Request(..)), TimelineItem::Activity(segments))
                | (_, TimelineItem::Thinking(segments)) => {
                    let slice = match row.key.part {
                        Part::Activity(ActivityPart::Request(a, b)) => &segments[a..b],
                        _ => &segments[..],
                    };
                    for part in slice {
                        let src = &vm.turns[part.turn_idx];
                        match &src.segments[part.seg_idx] {
                            TurnSegment::Thinking(doc)
                                if thinking.contains(
                                    &src.segment_thinking_key(part.turn_idx, part.seg_idx),
                                ) =>
                            {
                                for block in doc.committed_blocks().iter().chain(doc.tail_blocks())
                                {
                                    block_text(block, None, &mut out);
                                }
                            }
                            TurnSegment::ToolCalls(range) => {
                                for idx in range.clone() {
                                    let call = &src.tool_calls[idx];
                                    if TodoSnapshot::from_call(call).is_some() {
                                        continue;
                                    }
                                    let key = timeline_tool_key(call, part.turn_idx, idx);
                                    out.push(call.name.clone());
                                    if !tools.contains(&key) {
                                        continue;
                                    }
                                    match call.name.as_str() {
                                        "Read" => out.push(read_tool_text(call)),
                                        "shell" | "bash" | "bash_session" => {
                                            out.push(arg_str(call, "command").to_string());
                                            let cwd = arg_str(call, "working_directory");
                                            if !cwd.is_empty() {
                                                out.push(format!(
                                                    "工作目录　{}",
                                                    abbreviate_home(cwd)
                                                ));
                                            }
                                            let full =
                                                tools.contains(&format!("{key}:full-output"));
                                            for name in ["stdout", "stderr"] {
                                                let value = res_str(call, name);
                                                if !value.is_empty() {
                                                    let shown = if full {
                                                        value.to_string()
                                                    } else {
                                                        truncate_text(value, 4500)
                                                    };
                                                    out.push(crate::ui::ansi::strip_ansi(&shown));
                                                }
                                            }
                                        }
                                        "task_output" => {
                                            let value = res_str(call, "text");
                                            if !value.is_empty() {
                                                let full =
                                                    tools.contains(&format!("{key}:full-output"));
                                                let shown = if full {
                                                    value.to_string()
                                                } else {
                                                    truncate_text(value, 4500)
                                                };
                                                out.push(crate::ui::ansi::strip_ansi(&shown));
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                (_, TimelineItem::UserTurn(_)) => out.push(turn.user_text.to_string()),
                (_, TimelineItem::AssistantError { .. })
                | (
                    Part::Footer,
                    TimelineItem::AssistantBody {
                        attach_error: true, ..
                    },
                ) => {
                    if let Some(err) = &turn.error {
                        out.push(err.message.clone());
                    }
                }
                _ => {}
            }
        }
        out.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn model(events: serde_json::Value) -> SessionViewModel {
        let events: Vec<crate::api::types::EventView> = serde_json::from_value(events).unwrap();
        SessionViewModel::from_replay(
            "fixture".into(),
            String::new(),
            String::new(),
            String::new(),
            false,
            &events,
        )
    }
    fn sync(plan: &mut TimelinePlanCache, vm: &SessionViewModel) -> ListState {
        plan.update_rows(
            vm,
            false,
            false,
            &Default::default(),
            ConversationStepsMode::Default,
            px(800.),
        )
    }

    #[test]
    fn incremental_rows_match_cold_plan_across_slice_and_segment_boundaries() {
        let mut vm = model(json!([
            {"author":"user", "parts":[{"type":"text","text":"任务"}]},
            {"author":"assistant","partial":true,"responseId":"r","parts":[
                {"type":"text","text":"前言"},{"type":"thinking","text":"思考"},
                {"type":"tool_call","callId":"x","name":"Read"},
                {"type":"text","text":"后文\n\n"}]}
        ]));
        let mut plan = TimelinePlanCache::default();
        let state = sync(&mut plan, &vm);
        let delta = |text: &str| {
            serde_json::from_value(json!({
                "author":"assistant","partial":true,"responseId":"r",
                "parts":[{"type":"text","text":text}]
            }))
            .unwrap()
        };
        let check = |plan: &mut TimelinePlanCache, vm: &SessionViewModel| {
            let mut cold = TimelinePlanCache::default();
            assert_eq!(
                sync(plan, vm).item_count(),
                sync(&mut cold, vm).item_count()
            );
            for (a, b) in plan.rows.rows.iter().zip(&cold.rows.rows) {
                assert_eq!(a.key, b.key);
                assert_eq!(a.item, b.item);
                assert_eq!(
                    a.slice.as_ref().map(|s| (s.index, &s.code_range)),
                    b.slice.as_ref().map(|s| (s.index, &s.code_range))
                );
            }
            assert_eq!(
                plan.selection_text(vm, 0..usize::MAX),
                cold.selection_text(vm, 0..usize::MAX)
            );
        };
        let anchor = gpui::ListOffset {
            item_ix: 1,
            offset_in_item: px(3.),
        };
        state.scroll_to(anchor);
        vm.apply_event(&delta("正文"));
        vm.apply_event(&delta("。\n\n```rust\n"));
        check(&mut plan, &vm);
        let mut stable = None;
        for i in 1..=151 {
            vm.apply_event(&delta(&format!("let 值 = {i};\n")));
            check(&mut plan, &vm);
            if i == 101 {
                let first = plan.rows.rows.len() - 3;
                stable = Some((first, plan.rows.rows[first].version));
                plan.rows.rows[first]
                    .slice
                    .as_ref()
                    .unwrap()
                    .scroll
                    .set_offset(gpui::point(px(-17.), px(0.)));
            }
        }
        let (first, version) = stable.unwrap();
        assert_eq!(plan.rows.rows[first].version, version);
        assert_eq!(
            plan.selection_text(&vm, first..first + 4).lines().count(),
            151
        );
        vm.apply_event(&delta("```\n\n|列|值|\n|---|---|\n"));
        check(&mut plan, &vm);
        for i in 0..62 {
            vm.apply_event(&delta(&format!("|数据|{i}|\n")));
            if i == 60 {
                plan.invalidate_activity_rows();
            }
            check(&mut plan, &vm);
            let last = plan.rows.rows.last().unwrap();
            if i == 59 {
                last.slice
                    .as_ref()
                    .unwrap()
                    .scroll
                    .set_offset(gpui::point(px(-8.), px(0.)));
            } else if i >= 60 {
                assert_eq!(last.slice.as_ref().unwrap().scroll.offset().x, px(-8.));
            }
        }
        for row in &plan.rows.rows[first..first + 4] {
            assert_eq!(row.slice.as_ref().unwrap().scroll.offset().x, px(-17.));
        }
        vm.apply_event(&delta("\n结尾"));
        check(&mut plan, &vm);
        assert_eq!(state.logical_scroll_top(), anchor);
    }

    /// CPU-only probe: no window, network, drawing, or sleep in the measured loop.
    #[test]
    #[ignore = "release-mode streaming benchmark"]
    fn streaming_cpu_probe() {
        for (history, code, count) in [(10, false, 400), (2000, false, 400), (0, true, 2000)] {
            let events: Vec<_> = (0..history)
                .map(|i| {
                    json!({
                        "id":format!("e{i}"), "author":if i % 3 == 0 {"user"} else {"assistant"},
                        "parts":[{"type":"text","text":"第一段。\n\n第二段。"}]
                    })
                })
                .collect();
            let mut delta: crate::api::types::EventView = serde_json::from_value(json!({
                "author":"assistant", "responseId":"live", "partial":true,
                "parts":[{"type":"text","text":""}]
            }))
            .unwrap();
            let mut samples = Vec::new();
            for _ in 0..5 {
                let mut vm = model(serde_json::Value::Array(events.clone()));
                let mut plan = TimelinePlanCache::default();
                delta.parts[0].text = if code { "```rust\n" } else { "开始\n\n" }.into();
                vm.apply_event(&delta);
                sync(&mut plan, &vm);
                delta.parts[0].text = if code {
                    "let value = records.iter().map(|v| v + 1).sum::<i32>();\n"
                } else {
                    "正文。\n\n"
                }
                .into();
                let start = std::time::Instant::now();
                for _ in 0..count {
                    vm.apply_event(&delta);
                    std::hint::black_box(sync(&mut plan, &vm));
                }
                samples.push(start.elapsed());
            }
            samples.sort();
            println!(
                "history={history}, code={code}, pushes={count}: {:?}",
                samples[2]
            );
        }
    }

    #[test]
    fn final_and_replay_keep_the_block_being_read_in_the_current_response() {
        let text = (0..80).map(|i| format!("正文 {i}\n\n")).collect::<String>();
        let mut preview = json!({
            "id":"delta","invocationId":"i","responseId":"r","author":"assistant",
            "partial":true,"parts":[{"type":"text","text":text}]
        });
        let mut vm = model(json!([preview]));
        let mut plan = TimelinePlanCache::default();
        let state = plan.update_rows(
            &vm,
            true,
            false,
            &Default::default(),
            ConversationStepsMode::Default,
            px(800.),
        );
        let anchor = gpui::ListOffset {
            item_ix: 32,
            offset_in_item: px(7.5),
        };
        state.scroll_to(anchor);
        let check = |plan: &TimelinePlanCache, vm: &SessionViewModel| {
            let top = state.logical_scroll_top();
            assert_eq!(
                plan.selection_text(vm, top.item_ix..top.item_ix + 1),
                "正文 31"
            );
            assert_eq!(top.offset_in_item, anchor.offset_in_item);
            assert!(!state.is_following_tail());
        };
        check(&plan, &vm);

        preview["partial"] = json!(false);
        preview["id"] = json!("final");
        preview["parts"][0]["text"] = json!(format!("{text}最终补充"));
        preview["usage"] = json!({"totalTokens":42});
        vm.apply_event(&serde_json::from_value(preview.clone()).unwrap());
        plan.update_rows(
            &vm,
            true,
            false,
            &Default::default(),
            ConversationStepsMode::Default,
            px(800.),
        );
        check(&plan, &vm);
        sync(&mut plan, &vm);
        check(&plan, &vm);

        plan.invalidate_replay();
        let replay = model(json!([preview]));
        sync(&mut plan, &replay);
        check(&plan, &replay);
        assert!(
            plan.selection_text(&replay, 0..usize::MAX)
                .ends_with("最终补充")
        );
    }

    #[test]
    fn final_keeps_the_right_text_segment_when_thinking_is_omitted() {
        let mut event = json!({
            "id":"e","invocationId":"i","responseId":"r","author":"assistant",
            "partial":true,"parts":[
                {"type":"thinking","text":"分析"},
                {"type":"text","text":"前文"},
                {"type":"tool_call","name":"Read","callId":"c"},
                {"type":"text","text":"后文\n\n正在阅读\n\n末段"}
            ]
        });
        let mut vm = model(json!([event]));
        let mut plan = TimelinePlanCache::default();
        let state = sync(&mut plan, &vm);
        state.scroll_to(gpui::ListOffset {
            item_ix: state.item_count() - 2,
            offset_in_item: px(9.),
        });
        event["partial"] = json!(false);
        event["parts"].as_array_mut().unwrap().remove(0);
        vm.apply_event(&serde_json::from_value(event).unwrap());
        sync(&mut plan, &vm);
        let top = state.logical_scroll_top();
        assert_eq!(
            plan.selection_text(&vm, top.item_ix..top.item_ix + 1),
            "正在阅读"
        );
        assert_eq!(top.offset_in_item, px(9.));
    }

    #[test]
    fn stream_append_and_rollback_preserve_history_anchor() {
        let mut vm = model(
            json!([{"id":"h","author":"assistant","parts":[{"type":"text","text":"# 标题\n\n历史正文"}]}]),
        );
        let mut plan = TimelinePlanCache::default();
        let state = sync(&mut plan, &vm);
        assert!(state.is_following_tail());
        state.pause_following_tail();
        state.scroll_to(gpui::ListOffset {
            item_ix: 1,
            offset_in_item: px(7.),
        });
        let size = state.item_count();
        let before = plan.rows.rows[1].key.clone();
        let history = vm.clone();
        for delta in ["新", "内容"] {
            vm.apply_event(&serde_json::from_value(json!({"responseId":"s","author":"assistant","partial":true,"parts":[{"type":"text","text":delta}]})).unwrap());
            sync(&mut plan, &vm);
            assert_eq!(plan.rows.rows[1].key, before);
            assert_eq!(plan.rows.rows[1].version, 0);
            assert_eq!(state.logical_scroll_top().offset_in_item, px(7.));
            assert!(!state.is_following_tail());
            assert!(state.item_count() > size);
        }
        assert!(plan.selection_text(&vm, 0..usize::MAX).ends_with("新内容"));
        sync(&mut plan, &history);
        assert_eq!(state.item_count(), size);
        assert_eq!(
            plan.selection_text(&history, 0..usize::MAX),
            "标题\n历史正文"
        );
        assert_eq!(state.logical_scroll_top().item_ix, 1);
    }

    #[test]
    fn chunks_cover_entire_code_and_table_once() {
        let code = (0..101).map(|i| format!("value{i}\n")).collect::<String>();
        let table = (0..41).map(|i| format!("|行{i}|是|\n")).collect::<String>();
        let vm = model(
            json!([{"id":"big","author":"assistant","parts":[{"type":"text","text":format!("```rust\n{code}```\n\n|序号|结果|\n|---|---|\n{table}")}]}]),
        );
        let mut plan = TimelinePlanCache::default();
        sync(&mut plan, &vm);
        assert_eq!(
            plan.rows.rows.iter().filter(|r| r.slice.is_some()).count(),
            6
        );
        let all = plan.selection_text(&vm, 0..usize::MAX);
        assert!(all.starts_with(&code));
        assert_eq!(all.matches("序号").count(), 1);
        assert!(all.ends_with("行40\t是"));
        assert_eq!(all.lines().count(), 143);
    }

    #[test]
    fn expand_inserts_requests_between_prose_and_collapses_cleanly() {
        let vm = model(
            json!([{"id":"e","author":"assistant","parts":[{"type":"text","text":"before"},{"type":"tool_call","callId":"x","name":"read_file"},{"type":"text","text":"after"}]}]),
        );
        let mut plan = TimelinePlanCache::default();
        let state = sync(&mut plan, &vm);
        let size = state.item_count();
        let anchor = size - 2;
        let stable = plan.rows.rows[anchor].key.clone();
        state.pause_following_tail();
        state.scroll_to(gpui::ListOffset {
            item_ix: anchor,
            offset_in_item: px(5.),
        });
        let key = activity_group_key(
            &vm.session_id,
            ActivitySegmentRef {
                turn_idx: 0,
                seg_idx: 1,
            },
            &vm.turns[0],
        );
        plan.invalidate_activity_rows();
        plan.update_rows(
            &vm,
            false,
            false,
            &ActivityOverrides::from([(key, ActivityExpansion::Expanded)]),
            ConversationStepsMode::Default,
            px(800.),
        );
        assert_eq!(state.item_count(), size + 1);
        let top = state.logical_scroll_top();
        assert_eq!(plan.rows.rows[top.item_ix].key, stable);
        assert_eq!(top.offset_in_item, px(5.));
        assert_eq!(
            plan.selection_text(&vm, 0..usize::MAX),
            "before\nread_file\nafter"
        );
        plan.invalidate_activity_rows();
        sync(&mut plan, &vm);
        assert_eq!(state.item_count(), size);
    }

    #[test]
    fn hidden_thinking_is_not_copied() {
        let vm = model(json!([{
            "id":"reason","author":"assistant",
            "parts":[{"type":"thinking","text":"**分析**"},{"type":"text","text":"正文"}]
        }]));
        let mut plan = TimelinePlanCache::default();
        sync(&mut plan, &vm);
        assert_eq!(plan.selection_text(&vm, 0..usize::MAX), "正文");
        let expanded = HashSet::from([vm.turns[0].segment_thinking_key(0, 0)]);
        assert_eq!(
            plan.copy_range(&vm, 0..usize::MAX, &expanded, &Default::default()),
            "分析\n正文"
        );
    }

    #[test]
    fn expanded_command_preserves_order_in_offscreen_copy() {
        let vm = model(json!([{
            "id":"m","invocationId":"i","author":"assistant",
            "parts":[{"type":"text","text":"前"},
                     {"type":"tool_call","callId":"x","name":"shell","args":{"command":"echo ok"}},
                     {"type":"text","text":"后"}]
        }]));
        let mut plan = TimelinePlanCache::default();
        let key = activity_group_key(
            &vm.session_id,
            ActivitySegmentRef {
                turn_idx: 0,
                seg_idx: 1,
            },
            &vm.turns[0],
        );
        plan.update_rows(
            &vm,
            false,
            false,
            &ActivityOverrides::from([(key, ActivityExpansion::Expanded)]),
            ConversationStepsMode::Default,
            px(800.),
        );
        let tools = HashSet::from(["tool:i:x".to_string()]);
        assert_eq!(
            plan.copy_range(&vm, 0..usize::MAX, &Default::default(), &tools),
            "前\nshell\necho ok\n后"
        );
    }

    #[test]
    fn session_scope_and_notice() {
        let mut vm = model(json!([{"author":"user","parts":[{"type":"text","text":"hello"}]}]));
        let mut plan = TimelinePlanCache::default();
        let old = sync(&mut plan, &vm);
        old.pause_following_tail();
        vm.session_id = "other".into();
        let state = plan.update_rows(
            &vm,
            false,
            true,
            &Default::default(),
            ConversationStepsMode::Default,
            px(600.),
        );
        assert!(state.is_following_tail());
        assert!(!old.is_following_tail());
        assert_eq!(state.item_count(), 2);
        assert!(plan.is_notice(1));
        sync(&mut plan, &vm);
        assert_eq!(state.item_count(), 1);
    }

    #[test]
    fn collapsed_interactive_calls_have_independent_rows_and_stable_completed_heights() {
        let mut vm = model(json!([
            {"id":"a","author":"assistant","invocationId":"i","parts":[
                {"type":"tool_call","name":"Read","callId":"file"},
                {"type":"tool_call","name":"browser_agent","callId":"b"},
                {"type":"tool_call","name":"computer_agent","callId":"bad"},
                {"type":"tool_call","name":"ask_user","callId":"q"}
            ]},
            {"id":"r","invocationId":"i","parts":[
                {"type":"tool_result","callId":"b","result":{"ok":true}},
                {"type":"tool_result","callId":"bad","result":{"error":"failed"}}
            ]},
            {"id":"next","author":"assistant","invocationId":"i","parts":[
                {"type":"tool_call","name":"computer_agent","callId":"c"}
            ]}
        ]));
        let mut plan = TimelinePlanCache::default();
        let key = activity_group_key(
            &vm.session_id,
            ActivitySegmentRef {
                turn_idx: 0,
                seg_idx: 0,
            },
            &vm.turns[0],
        );
        let collapsed_override = ActivityOverrides::from([(key, ActivityExpansion::Collapsed)]);
        let update = |plan: &mut TimelinePlanCache,
                      vm: &SessionViewModel,
                      overrides: &ActivityOverrides,
                      mode| {
            plan.invalidate_activity_rows();
            plan.update_rows(vm, true, false, overrides, mode, px(800.))
        };
        let state = update(&mut plan, &vm, &collapsed_override, ConversationStepsMode::Default);
        let parts = |plan: &TimelinePlanCache| {
            plan.rows
                .rows
                .iter()
                .map(|r| r.key.part.clone())
                .collect::<Vec<_>>()
        };
        let compact = vec![
            Part::Activity(ActivityPart::Collapsed),
            Part::Activity(ActivityPart::Interactive {
                turn_idx: 0,
                tool_idx: 1,
            }),
            Part::Activity(ActivityPart::Interactive {
                turn_idx: 0,
                tool_idx: 3,
            }),
            Part::Activity(ActivityPart::Interactive {
                turn_idx: 1,
                tool_idx: 0,
            }),
        ];
        assert_eq!(parts(&plan), compact);
        let completed = plan.rows.rows[1].key.clone();
        let old_version = plan.rows.rows[1].version;
        let pending_version = plan.rows.rows[3].version;
        vm.apply_event(
            &serde_json::from_value(json!({
                "id":"delta","responseId":"stream","author":"assistant","partial":true,
                "parts":[{"type":"thinking","text":"检查结果"}]
            }))
            .unwrap(),
        );
        plan.update_rows(
            &vm,
            true,
            false,
            &collapsed_override,
            ConversationStepsMode::Default,
            px(800.),
        );
        assert_eq!(plan.rows.rows[1].key, completed);
        assert_eq!(plan.rows.rows[1].version, old_version);
        assert_ne!(plan.rows.rows[3].version, pending_version);
        update(&mut plan, &vm, &Default::default(), ConversationStepsMode::Verbose);
        assert_eq!(
            parts(&plan),
            vec![
                Part::Activity(ActivityPart::Header),
                Part::Activity(ActivityPart::Request(0, 1)),
                Part::Activity(ActivityPart::Request(1, 2)),
                Part::Activity(ActivityPart::Request(2, 3)),
            ]
        );
        update(
            &mut plan,
            &vm,
            &collapsed_override,
            ConversationStepsMode::Default,
        );
        assert_eq!(state.item_count(), compact.len());
        assert_eq!(parts(&plan), compact);
    }

    #[test]
    fn collapsed_todos_appear_once_after_interactive_tools_or_in_place_of_header() {
        let mut vm = model(json!([{
            "id":"t","author":"assistant","parts":[
                {"type":"tool_call","name":"update_todos","callId":"t",
                 "args":{"todos":[{"id":"1","content":"test","status":"pending"}]}},
                {"type":"tool_result","callId":"t","result":{"work_id":"w","revision":1}}
            ]
        }]));
        let mut plan = TimelinePlanCache::default();
        let state = sync(&mut plan, &vm);
        assert_eq!(state.item_count(), 1);
        vm.apply_event(&serde_json::from_value(json!({
            "id":"a","author":"assistant","parts":[{"type":"tool_call","name":"ask_user","callId":"q"}]
        })).unwrap());
        sync(&mut plan, &vm);
        assert_eq!(state.item_count(), 3);
        assert_eq!(
            plan.rows.rows[2].key.part,
            Part::Activity(ActivityPart::Todos)
        );
    }

    #[test]
    fn historical_todos_stay_inside_their_activity_after_a_new_turn() {
        let vm = model(json!([
            {"id":"u1","author":"user","parts":[{"type":"text","text":"开始"}]},
            {"id":"a1","invocationId":"i","responseId":"r1","author":"assistant","parts":[
                {"type":"tool_call","name":"update_todos","callId":"t",
                 "args":{"todos":[{"id":"1","content":"检查","status":"in_progress"}]}},
                {"type":"tool_result","name":"update_todos","callId":"t",
                 "result":{"work_id":"w","revision":1}}
            ]},
            {"id":"body","invocationId":"i","responseId":"r1","author":"assistant","parts":[
                {"type":"text","text":"继续"}
            ]},
            {"id":"a2","invocationId":"i","responseId":"r2","author":"assistant","parts":[
                {"type":"tool_call","name":"Read","callId":"read","args":{"path":"a.rs"}},
                {"type":"tool_result","name":"Read","callId":"read","result":{"ok":true}}
            ]},
            {"id":"u2","author":"user","parts":[{"type":"text","text":"新任务"}]},
            {"id":"a3","invocationId":"i","responseId":"r3","author":"assistant","parts":[
                {"type":"tool_call","name":"Read","callId":"read2","args":{"path":"b.rs"}},
                {"type":"tool_result","name":"Read","callId":"read2","result":{"ok":true}}
            ]},
        ]));
        let mut plan = TimelinePlanCache::default();
        sync(&mut plan, &vm);
        let todo_rows = plan
            .rows
            .rows
            .iter()
            .filter(|row| row.key.part == Part::Activity(ActivityPart::Todos))
            .count();
        assert_eq!(todo_rows, 0);
        let activities = plan
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| matches!(item, TimelineItem::Activity(_)))
            .map(|(index, _)| plan.activity_todo_sources[index].len())
            .collect::<Vec<_>>();
        assert_eq!(activities, [1, 1, 0]);

        let overrides = plan.items.iter().filter_map(|item| {
            let TimelineItem::Activity(segments) = item else {
                return None;
            };
            let turn = &vm.turns[identity(item).0];
            Some((
                activity_group_key(&vm.session_id, segments[0], turn),
                ActivityExpansion::Expanded,
            ))
        }).collect();
        plan.invalidate_activity_rows();
        plan.update_rows(
            &vm, false, false, &overrides, ConversationStepsMode::Default, px(800.),
        );
        let visible = plan.rows.rows.iter()
            .filter(|row| row.key.part == Part::Activity(ActivityPart::Todos))
            .count();
        assert_eq!(visible, 2);
    }

    #[test]
    fn request_measurements_follow_only_their_own_deltas_and_tool_results() {
        let mut vm = model(json!([
            {"id":"a","author":"assistant","invocationId":"i","responseId":"one",
             "parts":[{"type":"tool_call","name":"Read","callId":"c1"}]},
            {"id":"r","invocationId":"i","parts":[{"type":"tool_result","callId":"c1","result":{}}]},
            {"id":"b","author":"assistant","invocationId":"i","responseId":"two",
             "parts":[{"type":"tool_call","name":"Edit","callId":"c2"}]},
            {"id":"c","author":"assistant","invocationId":"i","responseId":"three","partial":true,
             "parts":[{"type":"thinking","text":"检查"}]}
        ]));
        let mut plan = TimelinePlanCache::default();
        let mut versions = |vm: &SessionViewModel| {
            plan.update_rows(
                vm,
                true,
                false,
                &Default::default(),
                ConversationStepsMode::Verbose,
                px(800.),
            );
            let requests: Vec<_> = plan
                .rows
                .rows
                .iter()
                .filter(|row| matches!(row.key.part, Part::Activity(ActivityPart::Request(..))))
                .map(|row| row.version)
                .collect();
            assert_eq!(requests.len(), 3);
            requests
        };
        let before = versions(&vm);
        vm.apply_event(&serde_json::from_value(json!({
            "id":"c","author":"assistant","invocationId":"i","responseId":"three","partial":true,
            "parts":[{"type":"thinking","text":"结果"}]
        })).unwrap());
        let delta = versions(&vm);
        assert_eq!(delta[..2], before[..2]);
        assert_ne!(delta[2], before[2]);

        assert!(vm.apply_early_tool_result("i", "c2", Some(json!({"ok":true}))));
        let early = versions(&vm);
        assert_eq!((early[0], early[2]), (delta[0], delta[2]));
        assert_ne!(early[1], delta[1]);
        vm.apply_event(
            &serde_json::from_value(json!({
                "id":"late","invocationId":"i",
                "parts":[{"type":"tool_result","callId":"c2","result":{"error":"failed"}}]
            }))
            .unwrap(),
        );
        let late = versions(&vm);
        assert_eq!((late[0], late[2]), (early[0], early[2]));
        assert_ne!(late[1], early[1]);

        vm.apply_event(
            &serde_json::from_value(json!({
                "id":"c","author":"assistant","invocationId":"i","responseId":"three",
                "parts":[{"type":"thinking","text":"检查完成"}]
            }))
            .unwrap(),
        );
        let final_versions = versions(&vm);
        assert_eq!(final_versions[..2], late[..2]);
        assert_ne!(final_versions[2], late[2]);
    }

    #[test]
    fn running_tail_activity_switches_row_count_with_steps_mode() {
        let vm = model(json!([
            {"id":"u","author":"user","parts":[{"type":"text","text":"查一下"}]},
            {"id":"a1","invocationId":"i","responseId":"r1","author":"assistant","parts":[
                {"type":"tool_call","callId":"c1","name":"browser_agent","args":{"task":"打开页面"}}
            ]},
            {"id":"r1","invocationId":"i","parts":[{"type":"tool_result","callId":"c1","result":{"ok":true}}]},
            {"id":"a2","invocationId":"i","responseId":"r2","author":"assistant","parts":[
                {"type":"tool_call","callId":"c2","name":"Read","args":{"path":"a.rs"}}
            ]},
            {"id":"r2","invocationId":"i","parts":[{"type":"tool_result","callId":"c2","result":{"ok":true}}]},
            {"id":"a3","invocationId":"i","responseId":"r3","author":"assistant","parts":[
                {"type":"tool_call","callId":"c3","name":"Read","args":{"path":"b.rs"}}
            ]},
            {"id":"r3","invocationId":"i","parts":[{"type":"tool_result","callId":"c3","result":{"ok":true}}]},
            {"id":"a4","invocationId":"i","responseId":"r4","author":"assistant","parts":[
                {"type":"tool_call","callId":"c4","name":"Edit","args":{"path":"b.rs"}}
            ]},
            {"id":"r4","invocationId":"i","parts":[{"type":"tool_result","callId":"c4","result":{"ok":true}}]},
            {"id":"a5","invocationId":"i","responseId":"r5","author":"assistant","parts":[
                {"type":"thinking","text":"运行测试验证改动"},
                {"type":"tool_call","callId":"c5","name":"shell","args":{"command":"cargo test"}}
            ]}
        ]));
        let mut plan = TimelinePlanCache::default();
        let parts = |plan: &TimelinePlanCache| {
            plan.rows
                .rows
                .iter()
                .map(|r| r.key.part.clone())
                .collect::<Vec<_>>()
        };

        let state = plan.update_rows(
            &vm,
            true,
            false,
            &Default::default(),
            ConversationStepsMode::Default,
            px(800.),
        );
        // Even the running tail is collapsed. The interactive card stays reachable.
        assert_eq!(
            parts(&plan),
            vec![
                Part::Item,
                Part::Activity(ActivityPart::Collapsed),
                Part::Activity(ActivityPart::Interactive {
                    turn_idx: 1,
                    tool_idx: 0,
                }),
            ]
        );
        assert_eq!(state.item_count(), 3);

        let key = activity_group_key(
            &vm.session_id,
            ActivitySegmentRef { turn_idx: 1, seg_idx: 0 },
            &vm.turns[1],
        );
        plan.invalidate_activity_rows();
        plan.update_rows(
            &vm,
            true,
            false,
            &ActivityOverrides::from([(key, ActivityExpansion::Recent)]),
            ConversationStepsMode::Default,
            px(800.),
        );
        // The final event's thinking and tool call occupy a single request row.
        assert_eq!(
            parts(&plan),
            vec![
                Part::Item,
                Part::Activity(ActivityPart::Header),
                Part::FoldedPrefix,
                Part::Activity(ActivityPart::Interactive {
                    turn_idx: 1,
                    tool_idx: 0,
                }),
                Part::Activity(ActivityPart::Request(2, 3)),
                Part::Activity(ActivityPart::Request(3, 4)),
                Part::Activity(ActivityPart::Request(4, 6)),
            ]
        );
        assert_eq!(plan.rows.rows[2].version, 2);
        assert_eq!(state.item_count(), 7);

        let state = plan.update_rows(
            &vm,
            true,
            false,
            &Default::default(),
            ConversationStepsMode::Verbose,
            px(800.),
        );
        // Verbose mode while running: UserTurn + Activity Header + all 5 Request slices.
        assert_eq!(
            parts(&plan),
            vec![
                Part::Item,
                Part::Activity(ActivityPart::Header),
                Part::Activity(ActivityPart::Request(0, 1)),
                Part::Activity(ActivityPart::Request(1, 2)),
                Part::Activity(ActivityPart::Request(2, 3)),
                Part::Activity(ActivityPart::Request(3, 4)),
                Part::Activity(ActivityPart::Request(4, 6)),
            ]
        );
        assert_eq!(state.item_count(), 7);

        // Once the run finishes, Default mode auto-collapses to Header(Collapsed) + interactive card.
        let state = plan.update_rows(
            &vm,
            false,
            false,
            &Default::default(),
            ConversationStepsMode::Default,
            px(800.),
        );
        assert_eq!(
            parts(&plan),
            vec![
                Part::Item,
                Part::Activity(ActivityPart::Collapsed),
                Part::Activity(ActivityPart::Interactive {
                    turn_idx: 1,
                    tool_idx: 0,
                }),
            ]
        );
        assert_eq!(state.item_count(), 3);
    }

    #[test]
    fn compact_activity_keeps_three_recent_events_as_new_events_arrive() {
        let mut vm = model(json!([
            {"id":"u","author":"user","parts":[{"type":"text","text":"查一下"}]},
            {"id":"a1","invocationId":"i","responseId":"r1","author":"assistant","parts":[
                {"type":"tool_call","callId":"c1","name":"Read","args":{"path":"a.rs"}}
            ]},
            {"id":"r1","invocationId":"i","parts":[{"type":"tool_result","callId":"c1","result":{"ok":true}}]}
        ]));
        let mut plan = TimelinePlanCache::default();
        let key = activity_group_key(
            &vm.session_id,
            ActivitySegmentRef { turn_idx: 1, seg_idx: 0 },
            &vm.turns[1],
        );
        let overrides = ActivityOverrides::from([(key, ActivityExpansion::Recent)]);
        let mut parts = |vm: &SessionViewModel| {
            plan.update_rows(
                vm,
                true,
                false,
                &overrides,
                ConversationStepsMode::Default,
                px(800.),
            );
            plan.rows
                .rows
                .iter()
                .map(|r| r.key.part.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            parts(&vm),
            vec![
                Part::Item,
                Part::Activity(ActivityPart::Header),
                Part::Activity(ActivityPart::Request(0, 1)),
            ]
        );
        for n in 2..=4 {
            vm.apply_event(
                &serde_json::from_value(json!({
                    "id":format!("a{n}"),"invocationId":"i","responseId":format!("r{n}"),
                    "author":"assistant","parts":[
                        {"type":"tool_call","callId":format!("c{n}"),"name":"shell"}
                    ]
                }))
                .unwrap(),
            );
            if n == 3 {
                let rows = parts(&vm);
                assert_eq!(rows.len(), 5);
                assert!(!rows.contains(&Part::FoldedPrefix));
            }
        }
        assert_eq!(
            parts(&vm),
            vec![
                Part::Item,
                Part::Activity(ActivityPart::Header),
                Part::FoldedPrefix,
                Part::Activity(ActivityPart::Request(1, 2)),
                Part::Activity(ActivityPart::Request(2, 3)),
                Part::Activity(ActivityPart::Request(3, 4)),
            ]
        );
    }
}
