//! Memory-bounded GPUI [`ImageCache`] for Tuka Desktop.
//!
//! By default, GPUI's `img(path_or_uri)` routes through a global asset map that decodes images
//! at full resolution and retains both the CPU pixel buffer and GPU atlas texture until explicit
//! removal. For high-resolution browser/desktop screenshots (`1920x1080` at ~8 MB each, or Retina
//! `3824x1836` at ~27 MB each) that exceed GPUI's default `1024x1024` atlas tile and each allocate
//! their own Metal texture, leaving images unmanaged pushes GUI footprint past 500–700 MB.
//!
//! [`TukaImageCache`] replaces the global asset path for session/subagent/lightbox images:
//! - Inline thumbnails are decoded and downscaled to [`INLINE_THUMBNAIL_MAX_EDGE`] (960 px max
//!   edge, adaptively stepping down on mega-sessions above the byte budget) for both raster
//!   images and SVGs so they fit inside GPUI's shared `1024x1024` atlas and shrink CPU+GPU memory
//!   by ~8–16x.
//! - Concurrency limits wrap both byte reads and decoding (with separate permits for remote HTTP
//!   vs local/loopback sources) so opening screenshot-heavy sessions cannot spike raw byte buffers.
//! - A bounded compressed-byte LRU cache (`RawBytesCache`, capped at 24 MiB and cleared on session
//!   switch) lets the full-resolution lightbox reuse bytes already fetched for thumbnails without
//!   re-downloading when opening or navigating back/forth.
//! - Unmounted entries (e.g. collapsed thinking/tool blocks or removed attachments) are evicted
//!   automatically via per-frame generation tracking without thrashing mounted timeline images.
//! - Evicting or clearing entries always invokes `cx.drop_image` so both CPU buffers and GPU
//!   sprite-atlas textures are reclaimed.

use anyhow::Context as _;
use futures_util::AsyncReadExt as _;
use gpui::{
    App, AppContext as _, Context, DevicePixels, Entity, EntityId, ImageCache, ImageCacheError,
    ImgResourceLoader, RenderImage, Resource, SharedUri, Size, SvgRenderer, SvgSize, Task, Window,
    http_client::HttpClient,
};
use image::codecs::{gif::GifDecoder, webp::WebPDecoder};
use image::imageops::FilterType;
use image::{DynamicImage, Frame, ImageBuffer, ImageFormat, Rgba};
use smallvec::SmallVec;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Cursor;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::Semaphore;

/// Maximum pixel dimension (longest edge) for inline chat, attachment, subagent, and filmstrip
/// thumbnails under normal load. Kept under GPUI's default `1024x1024` atlas size so thumbnails
/// pack into shared textures instead of allocating dedicated per-image GPU textures, while staying
/// crisp at 2x Retina scale for `max_h(180..=400)` inline previews.
pub const INLINE_THUMBNAIL_MAX_EDGE: u32 = 960;

/// Adaptive downscale tier once active thumbnails in a single session exceed the soft budget.
const ADAPTIVE_MEDIUM_MAX_EDGE: u32 = 480;

/// Adaptive downscale tier once active thumbnails in a single session exceed the hard budget.
const ADAPTIVE_COMPACT_MAX_EDGE: u32 = 320;

/// Soft decoded CPU-byte threshold (48 MiB, ~24–27 1080p thumbnails) before stepping down new
/// thumbnails in the same session to [`ADAPTIVE_MEDIUM_MAX_EDGE`].
const THUMBNAIL_SOFT_BUDGET_BYTES: usize = 48 * 1024 * 1024;

/// Hard decoded CPU-byte budget (96 MiB) for a single thumbnail cache scope. Unmounted entries
/// are evicted first; if mounted entries alone exceed this budget, new thumbnails step down to
/// [`ADAPTIVE_COMPACT_MAX_EDGE`] rather than thrashing currently-mounted timeline images.
pub const THUMBNAIL_BUDGET_BYTES: usize = 96 * 1024 * 1024;

/// Per-image decoded byte cap for animated GIF/WebP thumbnails so a single long animation cannot
/// consume the entire session budget.
const MAX_ANIMATED_THUMBNAIL_BYTES: usize = 16 * 1024 * 1024;

/// Bounded compressed-byte cache shared between thumbnail caches and the full-resolution lightbox
/// so opening or flipping back to an image avoids redundant HTTP downloads and works offline.
pub const RAW_URI_BYTES_BUDGET: usize = 24 * 1024 * 1024;

/// Skip caching individual compressed URI payloads larger than 8 MiB to keep the raw cache
/// effective for many screenshots instead of a single oversized file.
const MAX_SINGLE_RAW_URI_BYTES: usize = 8 * 1024 * 1024;

/// Maximum concurrent local/loopback read + decode tasks.
const MAX_CONCURRENT_LOCAL_LOADS: usize = 4;

/// Maximum concurrent remote HTTP fetches so slow external URLs neither buffer unbounded bytes
/// nor starve local/loopback screenshots.
const MAX_CONCURRENT_REMOTE_FETCHES: usize = 4;

/// Maximum mounted entries compacted in-place per frame when a mega-session still exceeds
/// [`THUMBNAIL_BUDGET_BYTES`] after evicting stale entries.
const MAX_COMPACTIONS_PER_FRAME: usize = 2;

/// Number of unrendered frames before an unmounted entry becomes eligible for stale eviction.
const STALE_FRAME_GRACE: u64 = 2;

/// GPUI multiplies `SvgSize::ScaleFactor` by 2.0 internally (`SMOOTH_SVG_SCALE_FACTOR`).
const GPUI_SVG_SMOOTH_SCALE: f64 = 2.0;

fn local_load_semaphore() -> &'static Arc<Semaphore> {
    static SEM: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SEM.get_or_init(|| Arc::new(Semaphore::new(MAX_CONCURRENT_LOCAL_LOADS)))
}

fn remote_fetch_semaphore() -> &'static Arc<Semaphore> {
    static SEM: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SEM.get_or_init(|| Arc::new(Semaphore::new(MAX_CONCURRENT_REMOTE_FETCHES)))
}

/// Bounded LRU store of compressed image bytes keyed by URI, shared between inline thumbnail
/// caches and the full-resolution lightbox.
#[derive(Clone)]
pub struct RawBytesCache {
    inner: Arc<Mutex<RawBytesCacheInner>>,
}

struct RawBytesCacheInner {
    max_bytes: usize,
    total_bytes: usize,
    entries: HashMap<SharedUri, Arc<[u8]>>,
    order: VecDeque<SharedUri>,
}

impl RawBytesCache {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(RawBytesCacheInner {
                max_bytes,
                total_bytes: 0,
                entries: HashMap::new(),
                order: VecDeque::new(),
            })),
        }
    }

    pub fn get(&self, uri: &SharedUri) -> Option<Arc<[u8]>> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = inner.entries.get(uri)?.clone();
        if let Some(pos) = inner.order.iter().position(|u| u == uri) {
            inner.order.remove(pos);
        }
        inner.order.push_back(uri.clone());
        Some(bytes)
    }

    pub fn insert(&self, uri: SharedUri, bytes: Arc<[u8]>) {
        let len = bytes.len();
        if len == 0 || len > MAX_SINGLE_RAW_URI_BYTES {
            return;
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if len > inner.max_bytes {
            return;
        }
        if let Some(old) = inner.entries.insert(uri.clone(), bytes) {
            inner.total_bytes = inner.total_bytes.saturating_sub(old.len());
            if let Some(pos) = inner.order.iter().position(|u| u == &uri) {
                inner.order.remove(pos);
            }
        }
        inner.total_bytes += len;
        inner.order.push_back(uri);
        while inner.total_bytes > inner.max_bytes {
            let Some(oldest) = inner.order.pop_front() else {
                break;
            };
            if let Some(removed) = inner.entries.remove(&oldest) {
                inner.total_bytes = inner.total_bytes.saturating_sub(removed.len());
            }
        }
    }

    pub fn clear(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.entries.clear();
        inner.order.clear();
        inner.total_bytes = 0;
    }

    #[cfg(test)]
    pub fn total_bytes(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .total_bytes
    }
}

struct CacheEntry {
    state: Rc<RefCell<EntryState>>,
    last_used_gen: u64,
    // Dropping `_task` cancels any in-flight HTTP fetch / disk read / decode.
    _task: Task<()>,
}

enum EntryState {
    Loading {
        views: HashSet<EntityId>,
        estimated_bytes: usize,
    },
    Loaded {
        result: Result<Arc<RenderImage>, ImageCacheError>,
        decoded_bytes: usize,
    },
}

impl CacheEntry {
    fn loaded_image(&self) -> Option<Arc<RenderImage>> {
        match &*self.state.borrow() {
            EntryState::Loaded {
                result: Ok(image), ..
            } => Some(image.clone()),
            _ => None,
        }
    }

    fn decoded_bytes(&self) -> usize {
        match &*self.state.borrow() {
            EntryState::Loaded { decoded_bytes, .. } => *decoded_bytes,
            EntryState::Loading { .. } => 0,
        }
    }

    fn committed_bytes(&self) -> usize {
        match &*self.state.borrow() {
            EntryState::Loaded { decoded_bytes, .. } => *decoded_bytes,
            EntryState::Loading {
                estimated_bytes, ..
            } => *estimated_bytes,
        }
    }

    fn replace_loaded_image(&self, next: Arc<RenderImage>) -> Option<(Arc<RenderImage>, usize)> {
        let next_bytes = render_image_decoded_bytes(&next);
        let mut state = self.state.borrow_mut();
        match &mut *state {
            EntryState::Loaded {
                result: Ok(image),
                decoded_bytes,
            } => {
                let prev_bytes = *decoded_bytes;
                let prev = std::mem::replace(image, next);
                *decoded_bytes = next_bytes;
                Some((prev, prev_bytes.saturating_sub(next_bytes)))
            }
            _ => None,
        }
    }

    fn peek_result(&self) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        match &*self.state.borrow() {
            EntryState::Loading { .. } => None,
            EntryState::Loaded { result, .. } => Some(result.clone()),
        }
    }

    fn use_by(&self, view: EntityId) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        match &mut *self.state.borrow_mut() {
            EntryState::Loading { views, .. } => {
                views.insert(view);
                None
            }
            EntryState::Loaded { result, .. } => Some(result.clone()),
        }
    }
}

/// Scoped GPUI [`ImageCache`] with optional downscaling, byte-budgeted stale eviction, optional
/// single-entry retention, shared URI raw-byte reuse, and explicit GPU texture reclamation via
/// `cx.drop_image`.
pub struct TukaImageCache {
    max_edge: Option<u32>,
    max_bytes: Option<usize>,
    single_active: bool,
    frame_gen: u64,
    raw_bytes: RawBytesCache,
    entries: HashMap<Resource, CacheEntry>,
    pending_drops: Vec<Arc<RenderImage>>,
}

impl TukaImageCache {
    /// Creates an inline thumbnail cache that downscales images to [`INLINE_THUMBNAIL_MAX_EDGE`]
    /// and enforces [`THUMBNAIL_BUDGET_BYTES`].
    pub fn new_thumbnail(raw_bytes: RawBytesCache, cx: &mut App) -> Entity<Self> {
        Self::new_with_options(
            Some(INLINE_THUMBNAIL_MAX_EDGE),
            Some(THUMBNAIL_BUDGET_BYTES),
            false,
            raw_bytes,
            cx,
        )
    }

    /// Creates a full-resolution cache retaining at most one active image (for the lightbox).
    pub fn new_single_full_res(raw_bytes: RawBytesCache, cx: &mut App) -> Entity<Self> {
        Self::new_with_options(None, None, true, raw_bytes, cx)
    }

    fn new_with_options(
        max_edge: Option<u32>,
        max_bytes: Option<usize>,
        single_active: bool,
        raw_bytes: RawBytesCache,
        cx: &mut App,
    ) -> Entity<Self> {
        let entity = cx.new(|_| Self {
            max_edge,
            max_bytes,
            single_active,
            frame_gen: 0,
            raw_bytes,
            entries: HashMap::new(),
            pending_drops: Vec::new(),
        });
        cx.observe_release(&entity, |cache, cx| {
            for image in cache.pending_drops.drain(..) {
                cx.drop_image(image, None);
            }
            for (_, entry) in std::mem::take(&mut cache.entries) {
                if let Some(image) = entry.loaded_image() {
                    cx.drop_image(image, None);
                }
            }
        })
        .detach();
        entity
    }

    /// Whether the cache currently has no entries and no pending GPU drops.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.pending_drops.is_empty()
    }

    /// Returns an already-loaded [`RenderImage`] without starting a load or touching LRU state.
    pub fn peek_loaded(&self, resource: &Resource) -> Option<Arc<RenderImage>> {
        self.entries.get(resource)?.loaded_image()
    }

    /// Returns the cached load outcome (`Some(Ok(_))` / `Some(Err(_))`) if already finished,
    /// or `None` if uncached or still loading.
    pub fn peek_result(
        &self,
        resource: &Resource,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        self.entries.get(resource)?.peek_result()
    }

    /// Total decoded CPU pixel bytes currently held by loaded entries in this cache.
    pub fn total_decoded_bytes(&self) -> usize {
        self.entries.values().map(CacheEntry::decoded_bytes).sum()
    }

    /// Total decoded bytes plus conservative reservations for in-flight `Loading` entries.
    pub fn total_committed_bytes(&self) -> usize {
        self.entries.values().map(CacheEntry::committed_bytes).sum()
    }

    /// Advances the frame generation counter and enforces the configured byte budget by evicting
    /// stale (unmounted) entries first and compacting oversized mounted entries if still over.
    pub fn begin_frame(&mut self, window: &mut Window, cx: &mut App) {
        self.flush_pending_drops(window, cx);
        self.frame_gen = self.frame_gen.saturating_add(1);
        self.enforce_budget(true, window, cx);
    }

    /// Flushes any images queued by [`Self::clear_deferred`] against all windows, including the
    /// active `window`.
    pub fn flush_pending_drops(&mut self, window: &mut Window, cx: &mut App) {
        for image in self.pending_drops.drain(..) {
            cx.drop_image(image, Some(window));
        }
    }

    /// Immediately clears all cached entries, cancels in-flight loads, and drops GPU atlas
    /// textures from all windows including `window`.
    pub fn clear(&mut self, window: &mut Window, cx: &mut App) {
        self.flush_pending_drops(window, cx);
        for (_, entry) in std::mem::take(&mut self.entries) {
            if let Some(image) = entry.loaded_image() {
                cx.drop_image(image, Some(window));
            }
        }
    }

    /// Clears all entries when no `&mut Window` is in scope (e.g. from async session transitions).
    ///
    /// Because GPUI temporarily removes the active window from `App.windows` during window
    /// callbacks, loaded images are queued in `pending_drops` and flushed either on the next
    /// `render` via [`Self::flush_pending_drops`] or by a foreground task outside `update_window`.
    pub fn clear_deferred(&mut self, cx: &mut Context<Self>) {
        let mut newly_queued = false;
        for (_, entry) in std::mem::take(&mut self.entries) {
            if let Some(image) = entry.loaded_image() {
                self.pending_drops.push(image);
                newly_queued = true;
            }
        }
        if newly_queued {
            cx.spawn(async move |this, cx| {
                let _ = this.update(cx, |this, cx| {
                    for image in this.pending_drops.drain(..) {
                        cx.drop_image(image, None);
                    }
                });
            })
            .detach();
        }
    }

    /// Enforces `max_bytes`:
    /// 1. Evicts stale entries untouched for more than [`STALE_FRAME_GRACE`] frames in oldest-first
    ///    order (reclaiming collapsed blocks / removed attachments without thrashing).
    /// 2. If mounted entries alone still exceed `max_bytes`, compacts the largest oversized
    ///    mounted entries in-place down to [`ADAPTIVE_COMPACT_MAX_EDGE`] and drops their previous
    ///    GPU textures, keeping CPU+GPU memory bounded without re-fetching or thrashing.
    fn enforce_budget(&mut self, allow_compaction: bool, window: &mut Window, cx: &mut App) {
        let Some(budget) = self.max_bytes else {
            return;
        };
        let mut total = self.total_decoded_bytes();
        if total <= budget {
            return;
        }
        let cutoff = self.frame_gen.saturating_sub(STALE_FRAME_GRACE);
        let mut stale: Vec<(u64, Resource)> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.last_used_gen < cutoff)
            .map(|(res, entry)| (entry.last_used_gen, res.clone()))
            .collect();
        stale.sort_by_key(|(used_gen, _)| *used_gen);
        for (_, res) in stale {
            if total <= budget {
                break;
            }
            if let Some(entry) = self.entries.remove(&res) {
                total = total.saturating_sub(entry.decoded_bytes());
                if let Some(image) = entry.loaded_image() {
                    cx.drop_image(image, Some(window));
                }
            }
        }
        if !allow_compaction || total <= budget {
            return;
        }

        let compact_edge = self
            .max_edge
            .map(|e| e.min(ADAPTIVE_COMPACT_MAX_EDGE))
            .unwrap_or(ADAPTIVE_COMPACT_MAX_EDGE);
        let mut candidates: Vec<(usize, u64, Resource)> = self
            .entries
            .iter()
            .filter_map(|(res, entry)| {
                let image = entry.loaded_image()?;
                let max_dim = render_image_max_edge(&image);
                if max_dim > compact_edge {
                    Some((entry.decoded_bytes(), entry.last_used_gen, res.clone()))
                } else {
                    None
                }
            })
            .collect();
        // Compact largest (and on tie, oldest-touched) mounted thumbnails first.
        candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

        let mut compacted = 0usize;
        for (_, _, res) in candidates {
            if total <= budget || compacted >= MAX_COMPACTIONS_PER_FRAME {
                break;
            }
            let Some(entry) = self.entries.get(&res) else {
                continue;
            };
            let Some(image) = entry.loaded_image() else {
                continue;
            };
            if let Some(smaller) = downscale_render_image(&image, compact_edge)
                && let Some((old_image, saved)) = entry.replace_loaded_image(smaller)
            {
                cx.drop_image(old_image, Some(window));
                total = total.saturating_sub(saved);
                compacted += 1;
            }
        }
    }

    /// Computes the effective max edge for a new entry using both already-decoded bytes and
    /// in-flight `Loading` reservations so a single-frame burst of 100+ mounted images steps down
    /// immediately rather than locking every task to 960 px.
    fn effective_max_edge(&self) -> Option<u32> {
        let base = self.max_edge?;
        let Some(budget) = self.max_bytes else {
            return Some(base);
        };
        Some(adaptive_thumbnail_max_edge(
            base,
            self.total_committed_bytes(),
            budget,
        ))
    }

    /// Loads `resource` from this cache (or starts an async load on miss).
    pub fn load(
        &mut self,
        resource: &Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        self.flush_pending_drops(window, cx);

        // Keep static embedded app assets (e.g. `tuka/logo.svg`) in GPUI's permanent asset cache
        // so clearing a session cache never flickers chrome icons.
        if matches!(resource, Resource::Embedded(_)) {
            return window.use_asset::<ImgResourceLoader>(resource, cx);
        }

        let current_view = window.current_view();
        if let Some(entry) = self.entries.get_mut(resource) {
            entry.last_used_gen = self.frame_gen;
            return entry.use_by(current_view);
        }

        if self.single_active {
            for (_, entry) in std::mem::take(&mut self.entries) {
                if let Some(image) = entry.loaded_image() {
                    cx.drop_image(image, Some(window));
                }
            }
        } else {
            // Only evict stale unmounted entries on cache misses; mounted compaction is strictly
            // bounded to `MAX_COMPACTIONS_PER_FRAME` once per frame inside `begin_frame`.
            self.enforce_budget(false, window, cx);
        }

        let max_edge = self.effective_max_edge();
        let entry = spawn_cache_entry(
            resource.clone(),
            max_edge,
            self.raw_bytes.clone(),
            self.frame_gen,
            current_view,
            cx,
        );
        let result = entry.use_by(current_view);
        self.entries.insert(resource.clone(), entry);
        result
    }
}

impl ImageCache for TukaImageCache {
    fn load(
        &mut self,
        resource: &Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        TukaImageCache::load(self, resource, window, cx)
    }
}

pub(crate) fn adaptive_thumbnail_max_edge(
    base_max_edge: u32,
    committed_bytes: usize,
    budget_bytes: usize,
) -> u32 {
    let soft_threshold = THUMBNAIL_SOFT_BUDGET_BYTES.min(budget_bytes / 2);
    if committed_bytes >= budget_bytes {
        base_max_edge.min(ADAPTIVE_COMPACT_MAX_EDGE)
    } else if committed_bytes >= soft_threshold {
        base_max_edge.min(ADAPTIVE_MEDIUM_MAX_EDGE)
    } else {
        base_max_edge
    }
}

/// Conservative decoded-byte estimate reserved while a thumbnail load is still in flight
/// (approximating a 4:3 BGRA image at `max_edge`, i.e. `edge * (edge * 3/4) * 4`).
pub(crate) fn estimated_thumbnail_bytes(max_edge: Option<u32>) -> usize {
    match max_edge {
        Some(edge) => (edge as usize)
            .saturating_mul(edge as usize)
            .saturating_mul(3),
        None => 0,
    }
}

fn render_image_max_edge(image: &RenderImage) -> u32 {
    let mut max_dim = 0u32;
    for idx in 0..image.frame_count() {
        let sz = image.size(idx);
        let w = sz.width.0.max(0) as u32;
        let h = sz.height.0.max(0) as u32;
        max_dim = max_dim.max(w).max(h);
    }
    max_dim
}

/// Downscales an already-decoded BGRA [`RenderImage`] in-place to fit within `max_edge`,
/// preserving frame delays without re-reading or re-decoding the source asset.
pub(crate) fn downscale_render_image(
    image: &RenderImage,
    max_edge: u32,
) -> Option<Arc<RenderImage>> {
    if image.frame_count() == 0 || render_image_max_edge(image) <= max_edge {
        return None;
    }
    let mut frames = SmallVec::with_capacity(image.frame_count());
    for idx in 0..image.frame_count() {
        let sz = image.size(idx);
        let w = sz.width.0.max(0) as u32;
        let h = sz.height.0.max(0) as u32;
        let raw = image.as_bytes(idx)?;
        let buf = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(w, h, raw.to_vec())?;
        let out = if w > max_edge || h > max_edge {
            let (target_w, target_h) = fit_within_max_edge(w, h, max_edge);
            // Channel-independent triangle filter works directly on BGRA buffers.
            image::imageops::resize(&buf, target_w, target_h, FilterType::Triangle)
        } else {
            buf
        };
        frames.push(Frame::from_parts(out, 0, 0, image.delay(idx)));
    }
    Some(Arc::new(RenderImage::new(frames)))
}

fn render_image_decoded_bytes(image: &RenderImage) -> usize {
    let mut total = 0usize;
    for idx in 0..image.frame_count() {
        let sz = image.size(idx);
        let w = sz.width.0.max(0) as usize;
        let h = sz.height.0.max(0) as usize;
        total = total.saturating_add(w.saturating_mul(h).saturating_mul(4));
    }
    total
}

fn is_loopback_uri(uri: &str) -> bool {
    let rest = uri
        .strip_prefix("http://")
        .or_else(|| uri.strip_prefix("https://"))
        .unwrap_or("");
    let host_port = rest.split('/').next().unwrap_or("");
    let host = if let Some(after) = host_port.strip_prefix('[') {
        after.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

fn spawn_cache_entry(
    resource: Resource,
    max_edge: Option<u32>,
    raw_bytes: RawBytesCache,
    frame_gen: u64,
    initial_view: EntityId,
    cx: &mut App,
) -> CacheEntry {
    let mut views = HashSet::with_capacity(1);
    views.insert(initial_view);
    let estimated_bytes = estimated_thumbnail_bytes(max_edge);
    let state = Rc::new(RefCell::new(EntryState::Loading {
        views,
        estimated_bytes,
    }));
    let http_client = cx.http_client();
    let svg_renderer = cx.svg_renderer();

    let bg_task = cx.background_executor().spawn(async move {
        load_and_decode_resource(resource, http_client, svg_renderer, raw_bytes, max_edge).await
    });

    let fg_task = cx.spawn({
        let state = Rc::downgrade(&state);
        async move |cx| {
            let result = bg_task.await;
            let Some(state) = state.upgrade() else {
                // Entry was cleared/evicted before completion; drop decoded buffer directly.
                return;
            };
            let decoded_bytes = result
                .as_ref()
                .map(|img| render_image_decoded_bytes(img))
                .unwrap_or(0);
            let prev = std::mem::replace(
                &mut *state.borrow_mut(),
                EntryState::Loaded {
                    result,
                    decoded_bytes,
                },
            );
            let EntryState::Loading { views, .. } = prev else {
                unreachable!("image cache entry completes only once");
            };
            let _ = cx.update(|cx| {
                for view in views {
                    cx.notify(view);
                }
            });
        }
    });

    CacheEntry {
        state,
        last_used_gen: frame_gen,
        _task: fg_task,
    }
}

async fn load_and_decode_resource(
    resource: Resource,
    http_client: Arc<dyn HttpClient>,
    svg_renderer: SvgRenderer,
    raw_bytes: RawBytesCache,
    max_edge: Option<u32>,
) -> Result<Arc<RenderImage>, ImageCacheError> {
    match resource {
        Resource::Path(path) => {
            let _permit = local_load_semaphore()
                .clone()
                .acquire_owned()
                .await
                .map_err(|err| anyhow::anyhow!("image decode semaphore closed: {err}"))?;
            let bytes = std::fs::read(path.as_ref())?;
            decode_bytes_to_render_image(&bytes, &svg_renderer, max_edge)
        }
        Resource::Uri(uri) => {
            if let Some(cached) = raw_bytes.get(&uri) {
                let _permit = local_load_semaphore()
                    .clone()
                    .acquire_owned()
                    .await
                    .map_err(|err| anyhow::anyhow!("image decode semaphore closed: {err}"))?;
                return decode_bytes_to_render_image(&cached, &svg_renderer, max_edge);
            }

            if is_loopback_uri(uri.as_ref()) {
                // Local daemon loopback reads are fast; bound read + decode together so opening a
                // screenshot-heavy session never buffers dozens of raw payloads simultaneously.
                let _permit = local_load_semaphore()
                    .clone()
                    .acquire_owned()
                    .await
                    .map_err(|err| anyhow::anyhow!("image decode semaphore closed: {err}"))?;
                let bytes = fetch_uri_bytes(&http_client, &uri).await?;
                let shared: Arc<[u8]> = Arc::from(bytes);
                raw_bytes.insert(uri, shared.clone());
                decode_bytes_to_render_image(&shared, &svg_renderer, max_edge)
            } else {
                // Hold the remote permit from HTTP download all the way through decode completion
                // so responses cannot pile up in memory waiting for the decode semaphore, while
                // keeping local/loopback loads unblocked during slow remote network I/O.
                // Lock order is strictly remote -> local, never reversed.
                let _fetch_permit = remote_fetch_semaphore()
                    .clone()
                    .acquire_owned()
                    .await
                    .map_err(|err| anyhow::anyhow!("remote fetch semaphore closed: {err}"))?;
                let bytes = fetch_uri_bytes(&http_client, &uri).await?;
                let shared: Arc<[u8]> = Arc::from(bytes);
                raw_bytes.insert(uri, shared.clone());
                let _decode_permit = local_load_semaphore()
                    .clone()
                    .acquire_owned()
                    .await
                    .map_err(|err| anyhow::anyhow!("image decode semaphore closed: {err}"))?;
                decode_bytes_to_render_image(&shared, &svg_renderer, max_edge)
            }
        }
        Resource::Embedded(path) => Err(ImageCacheError::Asset(
            format!("Embedded resource not handled by TukaImageCache: {path}").into(),
        )),
    }
}

async fn fetch_uri_bytes(
    http_client: &Arc<dyn HttpClient>,
    uri: &SharedUri,
) -> Result<Vec<u8>, ImageCacheError> {
    let mut response = http_client
        .get(uri.as_ref(), ().into(), true)
        .await
        .with_context(|| format!("loading image asset from {uri:?}"))?;
    let mut body = Vec::new();
    response.body_mut().read_to_end(&mut body).await?;
    if !response.status().is_success() {
        let mut body_text = String::from_utf8_lossy(&body).into_owned();
        let first_line = body_text.lines().next().unwrap_or("").trim_end();
        body_text.truncate(first_line.len());
        return Err(ImageCacheError::BadStatus {
            uri: uri.clone(),
            status: response.status(),
            body: body_text,
        });
    }
    Ok(body)
}

fn decode_bytes_to_render_image(
    bytes: &[u8],
    svg_renderer: &SvgRenderer,
    max_edge: Option<u32>,
) -> Result<Arc<RenderImage>, ImageCacheError> {
    if let Ok(format) = image::guess_format(bytes) {
        let frames = decode_raster_with_format(bytes, format, max_edge)?;
        Ok(Arc::new(RenderImage::new(frames)))
    } else {
        decode_svg_with_limit(bytes, svg_renderer, max_edge)
    }
}

fn decode_svg_with_limit(
    bytes: &[u8],
    svg_renderer: &SvgRenderer,
    max_edge: Option<u32>,
) -> Result<Arc<RenderImage>, ImageCacheError> {
    let parsed = svg_renderer.parse_svg(bytes)?;
    if let Some(limit) = max_edge
        && let Some((svg_w, svg_h)) = svg_tree_intrinsic_size(bytes)
    {
        let smooth_w = (svg_w as f64 * GPUI_SVG_SMOOTH_SCALE).round().max(1.0) as u32;
        let smooth_h = (svg_h as f64 * GPUI_SVG_SMOOTH_SCALE).round().max(1.0) as u32;
        if smooth_w > limit || smooth_h > limit {
            let (target_w, target_h) = fit_within_max_edge(smooth_w, smooth_h, limit);
            return svg_renderer
                .render_parsed(
                    &parsed,
                    SvgSize::ExactSize(Size::new(
                        DevicePixels(target_w as i32),
                        DevicePixels(target_h as i32),
                    )),
                )
                .map_err(Into::into);
        }
    }

    let rendered = svg_renderer.render_parsed(&parsed, 1.0)?;
    if let Some(limit) = max_edge
        && let Some(smaller) = downscale_render_image(&rendered, limit)
    {
        return Ok(smaller);
    }
    Ok(rendered)
}

/// Resolves an SVG's exact viewport size using `usvg` (supporting physical units like `cm`/`in`,
/// `viewBox`, and `svgz`) so thumbnail rasterization allocates directly at bounded dimensions with
/// the true aspect ratio.
pub(crate) fn svg_tree_intrinsic_size(bytes: &[u8]) -> Option<(f32, f32)> {
    let tree = usvg::Tree::from_data(bytes, &usvg::Options::default()).ok()?;
    let size = tree.size();
    let (w, h) = (size.width(), size.height());
    (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0).then_some((w, h))
}

/// Computes target `(width, height)` fitted within `max_edge` while preserving aspect ratio.
/// Images already within `max_edge` on both axes are returned unchanged.
pub(crate) fn fit_within_max_edge(width: u32, height: u32, max_edge: u32) -> (u32, u32) {
    if width == 0 || height == 0 || max_edge == 0 || (width <= max_edge && height <= max_edge) {
        return (width, height);
    }
    let scale = (max_edge as f64) / (width.max(height) as f64);
    let new_w = ((width as f64) * scale).round().max(1.0) as u32;
    let new_h = ((height as f64) * scale).round().max(1.0) as u32;
    (new_w.min(max_edge), new_h.min(max_edge))
}

fn decode_raster_with_format(
    bytes: &[u8],
    format: ImageFormat,
    max_edge: Option<u32>,
) -> Result<SmallVec<[Frame; 1]>, ImageCacheError> {
    match format {
        ImageFormat::Gif => decode_gif_frames(bytes, max_edge),
        ImageFormat::WebP => decode_webp_frames(bytes, max_edge),
        _ => decode_static_bytes(bytes, format, max_edge),
    }
}

fn decode_static_bytes(
    bytes: &[u8],
    format: ImageFormat,
    max_edge: Option<u32>,
) -> Result<SmallVec<[Frame; 1]>, ImageCacheError> {
    let decoder = image::ImageReader::with_format(Cursor::new(bytes), format)
        .into_decoder()
        .context("creating image decoder")?;
    decode_static_from_decoder(decoder, max_edge)
}

fn decode_static_from_decoder(
    mut decoder: impl image::ImageDecoder,
    max_edge: Option<u32>,
) -> Result<SmallVec<[Frame; 1]>, ImageCacheError> {
    let orientation = decoder
        .orientation()
        .context("reading image EXIF orientation")?;
    let mut img = DynamicImage::from_decoder(decoder).context("decoding image")?;
    img.apply_orientation(orientation);

    if let Some(limit) = max_edge
        && (img.width() > limit || img.height() > limit)
    {
        let (target_w, target_h) = fit_within_max_edge(img.width(), img.height(), limit);
        img = img.resize_exact(target_w, target_h, FilterType::Triangle);
    }

    let mut bgra = img.into_rgba8();
    rgba_to_bgra_in_place(&mut bgra);
    Ok(SmallVec::from_elem(Frame::new(bgra), 1))
}

fn decode_animated_frames<'a>(
    decoder: impl image::AnimationDecoder<'a>,
    format_name: &str,
    max_edge: Option<u32>,
) -> Result<SmallVec<[Frame; 1]>, ImageCacheError> {
    let mut frames = SmallVec::new();
    let mut accumulated_bytes = 0usize;

    for frame in decoder.into_frames() {
        match frame {
            Ok(frame) => {
                let delay = frame.delay();
                let mut rgba = frame.into_buffer();
                if let Some(limit) = max_edge
                    && (rgba.width() > limit || rgba.height() > limit)
                {
                    let (target_w, target_h) =
                        fit_within_max_edge(rgba.width(), rgba.height(), limit);
                    rgba = image::imageops::resize(&rgba, target_w, target_h, FilterType::Triangle);
                }
                let frame_bytes = (rgba.width() as usize)
                    .saturating_mul(rgba.height() as usize)
                    .saturating_mul(4);
                if max_edge.is_some()
                    && !frames.is_empty()
                    && accumulated_bytes.saturating_add(frame_bytes) > MAX_ANIMATED_THUMBNAIL_BYTES
                {
                    break;
                }
                accumulated_bytes = accumulated_bytes.saturating_add(frame_bytes);
                rgba_to_bgra_in_place(&mut rgba);
                frames.push(Frame::from_parts(rgba, 0, 0, delay));
            }
            Err(err) => {
                tracing::debug!("Skipping {format_name} frame due to decode error: {err}");
            }
        }
    }

    if frames.is_empty() {
        return Err(
            anyhow::anyhow!("{format_name} could not be decoded: all frames failed").into(),
        );
    }
    Ok(frames)
}

fn decode_gif_frames(
    bytes: &[u8],
    max_edge: Option<u32>,
) -> Result<SmallVec<[Frame; 1]>, ImageCacheError> {
    let decoder = GifDecoder::new(Cursor::new(bytes))?;
    decode_animated_frames(decoder, "GIF", max_edge)
}

fn decode_webp_frames(
    bytes: &[u8],
    max_edge: Option<u32>,
) -> Result<SmallVec<[Frame; 1]>, ImageCacheError> {
    let mut decoder = WebPDecoder::new(Cursor::new(bytes))?;
    if decoder.has_animation() {
        let _ = decoder.set_background_color(Rgba([0, 0, 0, 0]));
        decode_animated_frames(decoder, "WebP", max_edge)
    } else {
        decode_static_from_decoder(decoder, max_edge)
    }
}

#[inline]
fn rgba_to_bgra_in_place(buf: &mut image::RgbaImage) {
    for pixel in buf.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Delay;

    fn encode_solid_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
        let img = ImageBuffer::from_pixel(width, height, Rgba(rgba));
        let mut out = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(img)
            .write_to(&mut out, ImageFormat::Png)
            .expect("encode test png");
        out.into_inner()
    }

    #[test]
    fn fit_within_max_edge_scales_and_clamps_correctly() {
        assert_eq!(fit_within_max_edge(1920, 1080, 960), (960, 540));
        assert_eq!(fit_within_max_edge(3824, 1836, 960), (960, 461));
        assert_eq!(fit_within_max_edge(1080, 2400, 960), (432, 960));
        assert_eq!(fit_within_max_edge(640, 480, 960), (640, 480));
        assert_eq!(fit_within_max_edge(960, 960, 960), (960, 960));
        assert_eq!(fit_within_max_edge(4000, 10, 960), (960, 2));
        assert_eq!(fit_within_max_edge(10, 4000, 960), (2, 960));
        assert_eq!(fit_within_max_edge(10000, 1, 960), (960, 1));
    }

    #[test]
    fn adaptive_thumbnail_max_edge_steps_down_at_budget_tiers() {
        let budget = THUMBNAIL_BUDGET_BYTES;
        assert_eq!(
            adaptive_thumbnail_max_edge(INLINE_THUMBNAIL_MAX_EDGE, 0, budget),
            960
        );
        assert_eq!(
            adaptive_thumbnail_max_edge(
                INLINE_THUMBNAIL_MAX_EDGE,
                THUMBNAIL_SOFT_BUDGET_BYTES,
                budget
            ),
            480
        );
        assert_eq!(
            adaptive_thumbnail_max_edge(INLINE_THUMBNAIL_MAX_EDGE, budget, budget),
            320
        );
    }

    #[test]
    fn raw_bytes_cache_evicts_lru_within_budget() {
        let cache = RawBytesCache::new(10);
        let a: SharedUri = "http://127.0.0.1/a.png".into();
        let b: SharedUri = "http://127.0.0.1/b.png".into();
        let c: SharedUri = "http://127.0.0.1/c.png".into();

        cache.insert(a.clone(), Arc::from([1u8; 6]));
        cache.insert(b.clone(), Arc::from([2u8; 4]));
        assert_eq!(cache.total_bytes(), 10);
        // Touch `a` so `b` becomes least recently used.
        assert_eq!(cache.get(&a).as_deref(), Some(&[1u8; 6][..]));

        cache.insert(c.clone(), Arc::from([3u8; 4]));
        assert!(cache.get(&b).is_none());
        assert!(cache.get(&a).is_some());
        assert!(cache.get(&c).is_some());
        assert_eq!(cache.total_bytes(), 10);

        cache.clear();
        assert_eq!(cache.total_bytes(), 0);
        assert!(cache.get(&a).is_none());
    }

    #[test]
    fn in_flight_budget_reservation_steps_down_single_frame_burst() {
        let mut committed = 0usize;
        let mut edges = Vec::new();
        for _ in 0..120 {
            let edge = adaptive_thumbnail_max_edge(
                INLINE_THUMBNAIL_MAX_EDGE,
                committed,
                THUMBNAIL_BUDGET_BYTES,
            );
            edges.push(edge);
            committed += estimated_thumbnail_bytes(Some(edge));
        }
        let count_960 = edges.iter().filter(|&&e| e == 960).count();
        let count_480 = edges.iter().filter(|&&e| e == 480).count();
        let count_320 = edges.iter().filter(|&&e| e == 320).count();
        assert!(count_960 > 0 && count_960 <= 20, "got {count_960} at 960px");
        assert!(count_480 > 0, "expected medium tier entries");
        assert!(count_320 > 0, "expected compact tier entries");
        // Worst-case 120 16:9 screenshots should stay well under ~100 MiB instead of ~237 MiB.
        let actual_16_9_bytes: usize = edges
            .iter()
            .map(|&e| {
                let (w, h) = fit_within_max_edge(1920, 1080, e);
                (w as usize) * (h as usize) * 4
            })
            .sum();
        assert!(
            actual_16_9_bytes < THUMBNAIL_BUDGET_BYTES,
            "120 16:9 screenshots used {actual_16_9_bytes} bytes >= {THUMBNAIL_BUDGET_BYTES}"
        );
    }

    #[test]
    fn downscale_render_image_compacts_bgra_frames_in_place() {
        let frame = Frame::from_parts(
            ImageBuffer::from_pixel(960, 540, Rgba([0x56, 0x34, 0x12, 0xFF])),
            0,
            0,
            Delay::from_numer_denom_ms(150, 1),
        );
        let original = RenderImage::new(SmallVec::from_elem(frame, 1));
        let compacted =
            downscale_render_image(&original, ADAPTIVE_COMPACT_MAX_EDGE).expect("should compact");
        assert_eq!(
            (compacted.size(0).width.0, compacted.size(0).height.0),
            (320, 180)
        );
        assert_eq!(compacted.delay(0), Delay::from_numer_denom_ms(150, 1));
        let raw = compacted.as_bytes(0).expect("bgra bytes");
        assert_eq!(&raw[0..4], &[0x56, 0x34, 0x12, 0xFF]);
        assert!(downscale_render_image(&compacted, ADAPTIVE_COMPACT_MAX_EDGE).is_none());
    }

    #[test]
    fn svg_tree_intrinsic_size_handles_physical_units_and_aspect_ratio() {
        let cm_svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="40cm" height="20cm"><rect width="100%" height="100%" fill="blue"/></svg>"#;
        let (w, h) = svg_tree_intrinsic_size(cm_svg).expect("cm svg size");
        assert!(w > 1400.0 && h > 700.0, "unexpected cm size ({w}, {h})");
        assert!(((w / h) - 2.0).abs() < 0.01);

        let renderer = SvgRenderer::new(Arc::new(()));
        let cm_thumb = decode_svg_with_limit(cm_svg, &renderer, Some(INLINE_THUMBNAIL_MAX_EDGE))
            .expect("decode cm svg thumbnail");
        assert_eq!(
            (cm_thumb.size(0).width.0, cm_thumb.size(0).height.0),
            (960, 480)
        );

        // 8in x 4in paired with a square viewBox must keep the 2:1 viewport aspect ratio,
        // never stretching into a 960x960 square.
        let in_with_square_vb = br#"<svg xmlns="http://www.w3.org/2000/svg" width="8in" height="4in" viewBox="0 0 100 100"><rect width="100" height="100" fill="green"/></svg>"#;
        let in_thumb = decode_svg_with_limit(
            in_with_square_vb,
            &renderer,
            Some(INLINE_THUMBNAIL_MAX_EDGE),
        )
        .expect("decode inch svg with square viewBox");
        assert_eq!(
            (in_thumb.size(0).width.0, in_thumb.size(0).height.0),
            (960, 480)
        );
    }

    #[test]
    fn decode_svg_thumbnail_caps_oversized_svg_while_full_res_keeps_native_scale() {
        let renderer = SvgRenderer::new(Arc::new(()));
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="2000" height="1000"><rect width="2000" height="1000" fill="red"/></svg>"#;

        let thumb = decode_svg_with_limit(svg, &renderer, Some(INLINE_THUMBNAIL_MAX_EDGE))
            .expect("decode svg thumbnail");
        assert_eq!((thumb.size(0).width.0, thumb.size(0).height.0), (960, 480));

        let full = decode_svg_with_limit(svg, &renderer, None).expect("decode svg full res");
        assert_eq!((full.size(0).width.0, full.size(0).height.0), (4000, 2000));
    }

    #[test]
    fn decode_static_png_downscales_and_swaps_rgba_to_bgra() {
        // Red=0x12, Green=0x34, Blue=0x56, Alpha=0xFF -> BGRA should be [0x56, 0x34, 0x12, 0xFF]
        let bytes = encode_solid_png(1920, 1080, [0x12, 0x34, 0x56, 0xFF]);

        let thumb =
            decode_raster_with_format(&bytes, ImageFormat::Png, Some(INLINE_THUMBNAIL_MAX_EDGE))
                .expect("decode thumbnail");
        assert_eq!(thumb.len(), 1);
        let buf = thumb[0].buffer();
        assert_eq!(buf.dimensions(), (960, 540));
        assert_eq!(buf.get_pixel(0, 0).0, [0x56, 0x34, 0x12, 0xFF]);

        let full = decode_raster_with_format(&bytes, ImageFormat::Png, None).expect("decode full");
        assert_eq!(full.len(), 1);
        assert_eq!(full[0].buffer().dimensions(), (1920, 1080));
        assert_eq!(full[0].buffer().get_pixel(0, 0).0, [0x56, 0x34, 0x12, 0xFF]);
    }

    #[test]
    fn decode_small_png_is_not_upscaled() {
        let bytes = encode_solid_png(320, 200, [0xAA, 0xBB, 0xCC, 0xFF]);
        let frames =
            decode_raster_with_format(&bytes, ImageFormat::Png, Some(INLINE_THUMBNAIL_MAX_EDGE))
                .expect("decode small png");
        assert_eq!(frames[0].buffer().dimensions(), (320, 200));
        assert_eq!(
            frames[0].buffer().get_pixel(10, 10).0,
            [0xCC, 0xBB, 0xAA, 0xFF]
        );
    }

    #[test]
    fn decode_animated_gif_downscales_frames_and_preserves_delays() {
        let mut bytes = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
            let f1 = Frame::from_parts(
                ImageBuffer::from_pixel(1200, 600, Rgba([0xFF, 0x00, 0x00, 0xFF])),
                0,
                0,
                Delay::from_numer_denom_ms(120, 1),
            );
            let f2 = Frame::from_parts(
                ImageBuffer::from_pixel(1200, 600, Rgba([0x00, 0x00, 0xFF, 0xFF])),
                0,
                0,
                Delay::from_numer_denom_ms(240, 1),
            );
            encoder.encode_frames([f1, f2]).expect("encode gif");
        }

        let frames =
            decode_raster_with_format(&bytes, ImageFormat::Gif, Some(INLINE_THUMBNAIL_MAX_EDGE))
                .expect("decode animated gif");
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].buffer().dimensions(), (960, 480));
        assert_eq!(frames[1].buffer().dimensions(), (960, 480));
        // Frame 1 was RGBA red -> BGRA [0, 0, 255, 255]
        assert_eq!(
            frames[0].buffer().get_pixel(0, 0).0,
            [0x00, 0x00, 0xFF, 0xFF]
        );
        // Frame 2 was RGBA blue -> BGRA [255, 0, 0, 255]
        assert_eq!(
            frames[1].buffer().get_pixel(0, 0).0,
            [0xFF, 0x00, 0x00, 0xFF]
        );
        assert_eq!(frames[0].delay(), Delay::from_numer_denom_ms(120, 1));
        assert_eq!(frames[1].delay(), Delay::from_numer_denom_ms(240, 1));
    }

    #[test]
    fn decode_retina_jpeg_downscales_and_keeps_aspect_ratio() {
        let img = ImageBuffer::from_pixel(3824, 1836, Rgba([0x20, 0x80, 0xE0, 0xFF]));
        let mut out = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(img)
            .to_rgb8()
            .write_to(&mut out, ImageFormat::Jpeg)
            .expect("encode jpeg");
        let bytes = out.into_inner();

        let frames =
            decode_raster_with_format(&bytes, ImageFormat::Jpeg, Some(INLINE_THUMBNAIL_MAX_EDGE))
                .expect("decode retina jpeg");
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].buffer().dimensions(), (960, 461));
        // JPEG compression may shift values slightly; verify R/B channels were swapped to BGRA
        // (original R=0x20, G=0x80, B=0xE0 => BGRA should have B_slot > 0xC0 and R_slot < 0x40).
        let px = frames[0].buffer().get_pixel(100, 100).0;
        assert!(
            px[0] > 0xC0,
            "expected high blue in slot 0 (BGRA), got {px:?}"
        );
        assert!(
            px[2] < 0x40,
            "expected low red in slot 2 (BGRA), got {px:?}"
        );
        assert_eq!(px[3], 0xFF);
    }

    #[test]
    fn decode_static_webp_downscales_to_thumbnail_cap() {
        let img = ImageBuffer::from_pixel(1600, 1200, Rgba([0x10, 0x20, 0xF0, 0xFF]));
        let mut out = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(img)
            .write_to(&mut out, ImageFormat::WebP)
            .expect("encode webp");
        let bytes = out.into_inner();

        let frames =
            decode_raster_with_format(&bytes, ImageFormat::WebP, Some(INLINE_THUMBNAIL_MAX_EDGE))
                .expect("decode webp");
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].buffer().dimensions(), (960, 720));
        assert_eq!(
            frames[0].buffer().get_pixel(10, 10).0,
            [0xF0, 0x20, 0x10, 0xFF]
        );
    }
}
