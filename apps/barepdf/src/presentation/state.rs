#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

use super::ui::{
    normalize_viewing_mode, TEXT_GEOMETRY_BUDGET, THUMB_IMAGE_BUDGET, UI_IMAGE_CACHE_BUDGET,
};
use crate::application::{Application, DocumentController, UpdateController};
use crate::infrastructure::{ToolJobKey, ToolWorker};
use barepdf_core::{
    ContinuousLayout, DocumentId, PageCount, PageIndex, PageTextGeometry, RequestId, Rotation,
    SecretPassword, TextSelection, UserPreferences, ViewingMode, WindowMode, ZoomFactor, ZoomMode,
};
use barepdf_pdf::conversion::CancellationToken;
use barepdf_pdf::OutlineNode;
use barepdf_render::RenderKind;
use lru::LruCache;
use slint::{Image, Rgba8Pixel, Timer};
use std::collections::{HashMap, HashSet};
use std::mem::size_of;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_TEXT_GEOMETRIES: usize = 32;

pub(crate) const PRINT_PREVIEW_REQUEST_MASK: u64 = 1 << 63;
pub(crate) const PRINT_PREVIEW_MAX_EDGE: u32 = 960;
static PRINT_PREVIEW_REQUEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);

pub(crate) const CROP_PREVIEW_REQUEST_MASK: u64 = 1 << 62;
pub(crate) const CROP_PREVIEW_MAX_EDGE: u32 = 960;
static CROP_PREVIEW_REQUEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);

pub(crate) const THUMBNAIL_RETRY_COOLDOWN: Duration = Duration::from_millis(300);
pub(crate) const MAX_THUMBNAIL_RETRY_ATTEMPTS: u8 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ThumbnailAttempt {
    pub(crate) last_attempt: Instant,
    pub(crate) attempts: u8,
}

#[must_use]
pub(crate) fn next_print_preview_request_id() -> RequestId {
    let sequence = PRINT_PREVIEW_REQUEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    RequestId::new(PRINT_PREVIEW_REQUEST_MASK | (sequence & !PRINT_PREVIEW_REQUEST_MASK).max(1))
}

#[must_use]
pub(crate) fn next_crop_preview_request_id() -> RequestId {
    let sequence = CROP_PREVIEW_REQUEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let reserved_masks = PRINT_PREVIEW_REQUEST_MASK | CROP_PREVIEW_REQUEST_MASK;
    RequestId::new(CROP_PREVIEW_REQUEST_MASK | (sequence & !reserved_masks).max(1))
}

fn default_print_preview_range(page_count: PageCount) -> String {
    if page_count.get() == 1 {
        "1".into()
    } else {
        format!("1-{}", page_count.get())
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PendingPreviewRender {
    pub(crate) request_id: RequestId,
    pub(crate) page_index: PageIndex,
}

#[derive(Debug)]
pub(crate) struct PrintPreviewState {
    pub(crate) open: bool,
    pub(crate) document_id: Option<DocumentId>,
    pub(crate) generation: u64,
    pub(crate) page_count: PageCount,
    pub(crate) page_index: PageIndex,
    pub(crate) preview_pages: Vec<PageIndex>,
    pub(crate) preview_index: usize,
    pub(crate) orientation: i32,
    pub(crate) duplex: i32,
    pub(crate) range: String,
    pub(crate) pending: Option<PendingPreviewRender>,
}

impl Default for PrintPreviewState {
    fn default() -> Self {
        Self {
            open: false,
            document_id: None,
            generation: 0,
            page_count: PageCount::ONE,
            page_index: PageIndex::zero(),
            preview_pages: vec![PageIndex::zero()],
            preview_index: 0,
            orientation: 0,
            duplex: 0,
            range: "1".into(),
            pending: None,
        }
    }
}

impl PrintPreviewState {
    pub(crate) fn open(
        &mut self,
        document_id: DocumentId,
        generation: u64,
        page_count: PageCount,
        page_index: PageIndex,
    ) {
        self.open = true;
        self.document_id = Some(document_id);
        self.generation = generation;
        self.page_count = page_count;
        let clamped_page = page_index.get().min(page_count.get() - 1);
        self.page_index = PageIndex::from_raw(clamped_page);
        self.preview_pages = (0..page_count.get()).map(PageIndex::from_raw).collect();
        self.preview_index = clamped_page as usize;
        self.orientation = 0;
        self.duplex = 0;
        self.range = default_print_preview_range(page_count);
        self.pending = None;
    }

    pub(crate) fn expect_render(&mut self, request_id: RequestId, page_index: PageIndex) {
        self.pending = Some(PendingPreviewRender {
            request_id,
            page_index,
        });
    }

    pub(crate) fn accept_render(
        &mut self,
        request_id: RequestId,
        document_id: DocumentId,
        generation: u64,
        page_index: PageIndex,
    ) -> bool {
        let matches = self.open
            && self.document_id == Some(document_id)
            && self.generation == generation
            && self.pending.is_some_and(|pending| {
                pending.request_id == request_id
                    && pending.page_index == page_index
                    && self.page_index == page_index
            });
        if matches {
            self.pending = None;
        }
        matches
    }

    pub(crate) fn close(&mut self) {
        self.open = false;
        self.pending = None;
    }

    pub(crate) fn set_preview_pages(&mut self, pages: Vec<PageIndex>) {
        if pages.is_empty() {
            return;
        }
        if let Some(pos) = pages.iter().position(|&p| p == self.page_index) {
            self.preview_index = pos;
        } else {
            self.preview_index = self.preview_index.min(pages.len() - 1);
            if let Some(&new_page) = pages.get(self.preview_index) {
                self.page_index = new_page;
            }
        }
        self.preview_pages = pages;
    }

    pub(crate) fn step_previous_page(&mut self) -> Option<PageIndex> {
        if self.preview_index > 0 {
            self.preview_index -= 1;
            let page = self.preview_pages.get(self.preview_index).copied()?;
            self.page_index = page;
            Some(page)
        } else {
            None
        }
    }

    pub(crate) fn step_next_page(&mut self) -> Option<PageIndex> {
        if self.preview_index + 1 < self.preview_pages.len() {
            self.preview_index += 1;
            let page = self.preview_pages.get(self.preview_index).copied()?;
            self.page_index = page;
            Some(page)
        } else {
            None
        }
    }
}

#[derive(Debug)]
pub(crate) struct CropPreviewState {
    pub(crate) active: bool,
    pub(crate) document_id: Option<DocumentId>,
    pub(crate) generation: u64,
    pub(crate) page_index: PageIndex,
    pub(crate) pending: Option<PendingPreviewRender>,
    pub(crate) failed: bool,
}

impl Default for CropPreviewState {
    fn default() -> Self {
        Self {
            active: false,
            document_id: None,
            generation: 0,
            page_index: PageIndex::zero(),
            pending: None,
            failed: false,
        }
    }
}

impl CropPreviewState {
    pub(crate) fn open(&mut self, document_id: DocumentId, generation: u64, page_index: PageIndex) {
        self.active = true;
        self.document_id = Some(document_id);
        self.generation = generation;
        self.page_index = page_index;
        self.pending = None;
        self.failed = false;
    }

    pub(crate) fn expect_render(&mut self, request_id: RequestId, page_index: PageIndex) {
        self.page_index = page_index;
        self.pending = Some(PendingPreviewRender {
            request_id,
            page_index,
        });
        self.failed = false;
    }

    pub(crate) fn accept_render(
        &mut self,
        request_id: RequestId,
        document_id: DocumentId,
        generation: u64,
        page_index: PageIndex,
    ) -> bool {
        let matches = self.active
            && self.document_id == Some(document_id)
            && self.generation == generation
            && self.pending.is_some_and(|pending| {
                pending.request_id == request_id
                    && pending.page_index == page_index
                    && self.page_index == page_index
            });
        if matches {
            self.pending = None;
            self.failed = false;
        }
        matches
    }

    pub(crate) fn mark_failed(&mut self, request_id: Option<RequestId>) -> bool {
        let Some(req_id) = request_id else {
            return false;
        };
        if self
            .pending
            .is_some_and(|pending| pending.request_id == req_id)
        {
            self.pending = None;
            self.failed = true;
            true
        } else {
            false
        }
    }

    pub(crate) fn reset(&mut self) {
        self.active = false;
        self.document_id = None;
        self.generation = 0;
        self.page_index = PageIndex::zero();
        self.pending = None;
        self.failed = false;
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DocumentStatus {
    pub(crate) first_page_ready: bool,
    pub(crate) profile_recorded: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(crate) struct KineticScrollState {
    pub(crate) active: bool,
    pub(crate) velocity_y: f32,
    pub(crate) last_drag_time: Option<Instant>,
    pub(crate) last_drag_y: f32,
}

impl KineticScrollState {
    pub(crate) fn cancel(&mut self) {
        self.active = false;
        self.velocity_y = 0.0;
        self.last_drag_time = None;
    }

    pub(crate) fn start(&mut self, velocity_y: f32) {
        self.active = true;
        self.velocity_y = velocity_y;
        self.last_drag_time = None;
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct InFlightFlags {
    pub(crate) dimensions_request: bool,
    pub(crate) outline_requested: bool,
    pub(crate) printer_enum: bool,
    pub(crate) annotation_save: bool,
}

#[derive(Clone, PartialEq)]
pub(crate) struct LayoutKey {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) zoom_mode: ZoomMode,
    pub(crate) rotation: Rotation,
    pub(crate) dimensions_revision: u64,
}

#[derive(Clone)]
pub(crate) struct FlatOutlineEntry {
    pub(crate) path: Vec<usize>,
    pub(crate) page_index: Option<u32>,
    pub(crate) has_children: bool,
}

struct CachedImage {
    image: Image,
    bytes: usize,
}

pub(crate) struct UiImageCache {
    entries: LruCache<(DocumentId, u32, RenderKind), CachedImage>,
    bytes: usize,
    budget: usize,
}

struct CachedTextGeometry {
    geometry: Arc<PageTextGeometry>,
    bytes: usize,
}

pub(crate) struct TextGeometryCache {
    entries: LruCache<(DocumentId, u32), CachedTextGeometry>,
    bytes: usize,
}

impl TextGeometryCache {
    pub(crate) fn new() -> Self {
        Self {
            entries: LruCache::new(
                NonZeroUsize::new(MAX_TEXT_GEOMETRIES).unwrap_or(NonZeroUsize::MIN),
            ),
            bytes: 0,
        }
    }

    pub(crate) fn contains_key(&self, document: DocumentId, page_index: u32) -> bool {
        self.entries.peek(&(document, page_index)).is_some()
    }

    pub(crate) fn get(
        &mut self,
        document: DocumentId,
        page_index: u32,
    ) -> Option<Arc<PageTextGeometry>> {
        self.entries
            .get(&(document, page_index))
            .map(|entry| Arc::clone(&entry.geometry))
    }

    pub(crate) fn insert(
        &mut self,
        document: DocumentId,
        page_index: u32,
        geometry: PageTextGeometry,
    ) {
        let key = (document, page_index);
        let bytes = size_of::<PageTextGeometry>()
            .saturating_add(
                geometry
                    .glyphs
                    .capacity()
                    .saturating_mul(size_of::<barepdf_core::GlyphRect>()),
            )
            .saturating_add(
                geometry
                    .links
                    .capacity()
                    .saturating_mul(size_of::<barepdf_core::PageLink>()),
            );
        if bytes > TEXT_GEOMETRY_BUDGET {
            return;
        }

        if let Some(previous) = self.entries.pop(&key) {
            self.bytes = self.bytes.saturating_sub(previous.bytes);
        }
        while self.entries.len() >= MAX_TEXT_GEOMETRIES
            || self.bytes.saturating_add(bytes) > TEXT_GEOMETRY_BUDGET
        {
            let Some((_oldest, previous)) = self.entries.pop_lru() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(previous.bytes);
        }

        self.bytes = self.bytes.saturating_add(bytes);
        self.entries.put(
            key,
            CachedTextGeometry {
                geometry: Arc::new(geometry),
                bytes,
            },
        );
    }

    pub(crate) fn remove_document(&mut self, document: DocumentId) {
        let keys: Vec<(DocumentId, u32)> = self
            .entries
            .iter()
            .filter_map(|(&(entry_document, page), _)| {
                (entry_document == document).then_some((entry_document, page))
            })
            .collect();
        for key in keys {
            if let Some(previous) = self.entries.pop(&key) {
                self.bytes = self.bytes.saturating_sub(previous.bytes);
            }
        }
    }

    pub(crate) fn in_page_order(&self, document: DocumentId) -> Vec<Arc<PageTextGeometry>> {
        let mut geometries = self
            .entries
            .iter()
            .filter(|(&(entry_document, _), _)| entry_document == document)
            .map(|(_, entry)| Arc::clone(&entry.geometry))
            .collect::<Vec<_>>();
        geometries.sort_unstable_by_key(|geometry| geometry.page_index);
        geometries
    }
}

impl UiImageCache {
    pub(crate) fn new(budget: usize) -> Self {
        Self {
            entries: LruCache::new(NonZeroUsize::new(512).unwrap_or(NonZeroUsize::MIN)),
            bytes: 0,
            budget,
        }
    }

    pub(crate) fn get(
        &mut self,
        document: DocumentId,
        page: u32,
        kind: RenderKind,
    ) -> Option<Image> {
        self.entries
            .get(&(document, page, kind))
            .map(|cached| cached.image.clone())
    }

    pub(crate) fn contains_key(&self, document: DocumentId, page: u32, kind: RenderKind) -> bool {
        self.entries.contains(&(document, page, kind))
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) const fn budget(&self) -> usize {
        self.budget
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) const fn bytes(&self) -> usize {
        self.bytes
    }

    pub(crate) fn set_budget(&mut self, new_budget: usize) {
        self.budget = new_budget;
        self.evict_to_budget();
    }

    pub(crate) fn evict_to_budget(&mut self) -> Vec<(DocumentId, u32)> {
        let mut evicted_keys = Vec::new();
        while self.bytes > self.budget {
            let Some((key, evicted)) = self.entries.pop_lru() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(evicted.bytes);
            evicted_keys.push((key.0, key.1));
        }
        evicted_keys
    }

    pub(crate) fn update_cache_budget_for_zoom(&mut self, zoom: ZoomFactor) {
        self.set_budget(adaptive_cache_budget(zoom));
    }

    pub(crate) fn insert(
        &mut self,
        document: DocumentId,
        page: u32,
        kind: RenderKind,
        image: Image,
        bytes: usize,
    ) -> Vec<(DocumentId, u32)> {
        if bytes > self.budget {
            return vec![(document, page)];
        }
        if let Some(old) = self
            .entries
            .put((document, page, kind), CachedImage { image, bytes })
        {
            self.bytes = self.bytes.saturating_sub(old.bytes);
        }
        self.bytes = self.bytes.saturating_add(bytes);
        self.evict_to_budget()
    }

    pub(crate) fn remove_document(&mut self, document: DocumentId) {
        self.remove_matching(|key| key.0 == document);
    }

    pub(crate) fn remove_page(&mut self, document: DocumentId, page: u32) {
        self.remove_matching(|key| key.0 == document && key.1 == page);
    }

    pub(crate) fn evict_outside_window(
        &mut self,
        document: DocumentId,
        keep_start: u32,
        keep_end: u32,
    ) -> usize {
        self.evict_outside_windows(document, &[(keep_start, keep_end)])
    }

    pub(crate) fn evict_outside_windows(
        &mut self,
        document: DocumentId,
        keep_ranges: &[(u32, u32)],
    ) -> usize {
        if keep_ranges.is_empty() {
            return 0;
        }
        self.remove_matching(|key| {
            key.0 == document
                && !keep_ranges
                    .iter()
                    .any(|&(start, end)| start <= end && (start..=end).contains(&key.1))
        })
    }

    pub(crate) fn evict_other_documents(&mut self, active_document: DocumentId) -> usize {
        self.remove_matching(|key| key.0 != active_document)
    }

    fn remove_matching<F>(&mut self, mut predicate: F) -> usize
    where
        F: FnMut(&(DocumentId, u32, RenderKind)) -> bool,
    {
        let keys = self
            .entries
            .iter()
            .filter_map(|(key, _)| predicate(key).then_some(*key))
            .collect::<Vec<_>>();
        let mut freed = 0usize;
        for key in keys {
            if let Some(removed) = self.entries.pop(&key) {
                self.bytes = self.bytes.saturating_sub(removed.bytes);
                freed = freed.saturating_add(removed.bytes);
            }
        }
        freed
    }
}

pub(crate) const ERASER_RADII: [f32; 4] = [0.015, 0.028, 0.048, 0.075];

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CommittedOverlayCache {
    pub(crate) document_id: DocumentId,
    pub(crate) page: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixels: Vec<u8>,
}

/// Per-page cache of rendered committed annotation overlays (no active stroke).
/// Keyed by `(document, page)` with the expected overlay dimensions; an Image
/// handle clone is cheap, so hits avoid re-rendering unchanged pages during
/// pointer-move refreshes. Entries are invalidated by annotation mutations
/// (see `presentation/callbacks/drawing.rs`) and bounded by `MAX_ENTRIES`.
pub(crate) struct PageOverlayCache {
    entries: HashMap<(DocumentId, u32), (u32, u32, Image)>,
    pub(crate) hits: u64,
    pub(crate) misses: u64,
}

impl Default for PageOverlayCache {
    fn default() -> Self {
        Self::new()
    }
}

impl PageOverlayCache {
    pub(crate) const MAX_ENTRIES: usize = 8;

    pub(crate) fn new() -> Self {
        Self {
            entries: HashMap::new(),
            hits: 0,
            misses: 0,
        }
    }

    pub(crate) fn get(
        &mut self,
        document: DocumentId,
        page: u32,
        width: u32,
        height: u32,
    ) -> Option<Image> {
        match self.entries.get(&(document, page)) {
            Some((cached_width, cached_height, image))
                if *cached_width == width && *cached_height == height =>
            {
                self.hits = self.hits.saturating_add(1);
                Some(image.clone())
            }
            _ => {
                self.misses = self.misses.saturating_add(1);
                None
            }
        }
    }

    pub(crate) fn insert(
        &mut self,
        document: DocumentId,
        page: u32,
        width: u32,
        height: u32,
        image: Image,
    ) {
        if width == 0 || height == 0 {
            return;
        }
        if !self.entries.contains_key(&(document, page)) && self.entries.len() >= Self::MAX_ENTRIES
        {
            self.entries.clear();
        }
        self.entries
            .insert((document, page), (width, height, image));
    }

    pub(crate) fn remove_page(&mut self, document: DocumentId, page: u32) {
        self.entries.remove(&(document, page));
    }

    #[cfg(test)]
    pub(crate) fn entries_len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn clear_document(&mut self, document: DocumentId) {
        self.entries
            .retain(|(entry_document, _), _| *entry_document != document);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawingTool {
    Pan,
    Pen,
    Eraser,
    Typewriter,
}

#[derive(Default)]
pub(crate) struct SearchSession {
    pub(crate) search_query: Option<barepdf_core::search::SearchQuery>,
    pub(crate) search_matches: Vec<barepdf_core::search::SearchMatch>,
    pub(crate) active_search_match: usize,
}

impl SearchSession {
    pub(crate) fn clear(&mut self) {
        self.search_query = None;
        self.search_matches.clear();
        self.active_search_match = 0;
    }
}

#[derive(Default)]
pub(crate) struct PrintSession {
    pub(crate) cached_printers: Vec<barepdf_platform_windows::InstalledPrinter>,
    pub(crate) print_preview: PrintPreviewState,
}

pub(crate) struct ToolsSession {
    pub(crate) tools_merge_files: Vec<PathBuf>,
    pub(crate) tools_source_path: Option<PathBuf>,
    pub(crate) tool_password_source: Option<PathBuf>,
    pub(crate) tool_source_token: u64,
    pub(crate) next_tool_job_id: u64,
    pub(crate) active_tool_job: Option<ActiveToolJob>,
    pub(crate) tool_worker: Option<ToolWorker>,
    pub(crate) sidebar_thumbnail_window: Option<(u32, u32)>,
    pub(crate) tool_thumbnail_window: Option<(u32, u32)>,
    pub(crate) last_tool_thumbnail_scroll_y: f32,
    pub(crate) last_tool_thumbnail_visible: Option<(u32, u32)>,
    pub(crate) last_tools_page_range: String,
    pub(crate) sidebar_thumbnails_document: Option<DocumentId>,
    pub(crate) tool_thumbnails_document: Option<DocumentId>,
    pub(crate) crop_preview: CropPreviewState,
}

impl Default for ToolsSession {
    fn default() -> Self {
        Self {
            tools_merge_files: Vec::new(),
            tools_source_path: None,
            tool_password_source: None,
            tool_source_token: 1,
            next_tool_job_id: 1,
            active_tool_job: None,
            tool_worker: None,
            sidebar_thumbnail_window: None,
            tool_thumbnail_window: None,
            last_tool_thumbnail_scroll_y: 0.0,
            last_tool_thumbnail_visible: None,
            last_tools_page_range: String::new(),
            sidebar_thumbnails_document: None,
            tool_thumbnails_document: None,
            crop_preview: CropPreviewState::default(),
        }
    }
}

pub(crate) struct DrawingSession {
    pub(crate) annotations: HashMap<DocumentId, barepdf_core::DocumentAnnotations>,
    pub(crate) active_stroke: Option<barepdf_core::InkStroke>,
    pub(crate) drawing_color: barepdf_core::InkColor,
    pub(crate) drawing_width_pts: f32,
    pub(crate) drawing_eraser: bool,
    pub(crate) drawing_typewriter: bool,
    pub(crate) pan_mode: bool,
    pub(crate) drawing_eraser_size_index: usize,
    pub(crate) drawing_toolbar_at_bottom: bool,
    pub(crate) last_eraser_point: Option<(barepdf_core::PageIndex, f32, f32)>,
    pub(crate) stroke_start_time: Option<std::time::Instant>,
    pub(crate) stroke_start_point: Option<(f32, f32)>,
    pub(crate) annotation_history: HashMap<DocumentId, barepdf_core::AnnotationHistory>,
    pub(crate) committed_overlay_cache: Option<CommittedOverlayCache>,
    pub(crate) page_overlay_cache: PageOverlayCache,
    pub(crate) sign_pad_strokes: Vec<Vec<(f32, f32)>>,
    pub(crate) sign_pad_active_stroke: Option<Vec<(f32, f32)>>,
    pub(crate) sign_uploaded_image: Option<(u32, u32, Vec<u8>)>,
    pub(crate) sign_pen_thickness: f32,
}

impl Default for DrawingSession {
    fn default() -> Self {
        Self {
            annotations: HashMap::new(),
            active_stroke: None,
            drawing_color: barepdf_core::InkColor::Black,
            drawing_width_pts: 4.0,
            drawing_eraser: false,
            drawing_typewriter: false,
            pan_mode: true,
            drawing_eraser_size_index: 1,
            drawing_toolbar_at_bottom: false,
            last_eraser_point: None,
            stroke_start_time: None,
            stroke_start_point: None,
            annotation_history: HashMap::new(),
            committed_overlay_cache: None,
            page_overlay_cache: PageOverlayCache::new(),
            sign_pad_strokes: Vec::new(),
            sign_pad_active_stroke: None,
            sign_uploaded_image: None,
            sign_pen_thickness: 2.0,
        }
    }
}

impl DrawingSession {
    pub(crate) fn activate_drawing_tool(&mut self, tool: DrawingTool) {
        match tool {
            DrawingTool::Pan => {
                self.pan_mode = true;
                self.drawing_eraser = false;
                self.drawing_typewriter = false;
            }
            DrawingTool::Pen => {
                self.pan_mode = false;
                self.drawing_eraser = false;
                self.drawing_typewriter = false;
            }
            DrawingTool::Eraser => {
                self.pan_mode = false;
                self.drawing_eraser = true;
                self.drawing_typewriter = false;
            }
            DrawingTool::Typewriter => {
                self.pan_mode = false;
                self.drawing_eraser = false;
                self.drawing_typewriter = true;
            }
        }
    }
}

pub(crate) struct AppState {
    pub(crate) application: Application,
    pub(crate) current_page: u32,
    pub(crate) previous_page: Option<u32>,
    pub(crate) viewing_mode: ViewingMode,
    pub(crate) zoom_mode: ZoomMode,
    pub(crate) zoom_factor: ZoomFactor,
    pub(crate) rotation: Rotation,
    pub(crate) first_page_dimensions: (f32, f32),
    pub(crate) page_dimensions: Arc<Vec<(f32, f32)>>,
    pub(crate) dimensions_revision: u64,
    pub(crate) next_dimensions_start: u32,
    pub(crate) in_flight: InFlightFlags,
    pub(crate) layout: ContinuousLayout,
    pub(crate) layout_key: Option<LayoutKey>,
    pub(crate) visible_page_indices: Vec<u32>,
    pub(crate) generation: u64,
    pub(crate) status: DocumentStatus,
    pub(crate) open_started_at: Option<Instant>,
    pub(crate) window_mode: WindowMode,
    pub(crate) pre_fullscreen_maximized: Option<bool>,
    pub(crate) preferences: UserPreferences,
    pub(crate) text_geometries: TextGeometryCache,
    pub(crate) selection: Option<TextSelection>,
    pub(crate) is_selecting: bool,
    pub(crate) last_click_time: Instant,
    pub(crate) click_count: u32,
    pub(crate) last_scroll_y: f32,
    pub(crate) last_thumbnail_scroll_y: f32,
    pub(crate) last_user_scroll_at: Option<Instant>,
    pub(crate) viewport_width: u32,
    pub(crate) viewport_height: u32,
    pub(crate) layout_viewport_height: u32,
    pub(crate) scale_factor: f32,
    pub(crate) resize_changed_at: Option<Instant>,
    pub(crate) outline: Arc<Vec<OutlineNode>>,
    pub(crate) expanded_outline: HashSet<Vec<usize>>,
    pub(crate) flat_outline: Vec<FlatOutlineEntry>,
    pub(crate) page_images: UiImageCache,
    pub(crate) thumbnail_images: UiImageCache,
    pub(crate) failed_pages: HashSet<(DocumentId, u32)>,
    pub(crate) failed_thumbnails: HashSet<(DocumentId, u32)>,
    pub(crate) thumbnail_attempts: HashMap<(DocumentId, u32), ThumbnailAttempt>,
    pub(crate) thumbnail_request_pages: HashMap<RequestId, (u64, DocumentId, u32)>,
    pub(crate) budget_evicted_pages: HashSet<(DocumentId, u32)>,
    pub(crate) last_trimmed_cache: Option<(DocumentId, u32, u32, bool)>,
    pub(crate) update: UpdateController,
    pub(crate) search: SearchSession,
    pub(crate) print: PrintSession,
    pub(crate) tools: ToolsSession,
    pub(crate) drawing: DrawingSession,
    pub(crate) pending_close_tab_id: Option<barepdf_core::DocumentId>,
    pending_document_passwords: HashMap<DocumentId, SecretPassword>,
    document_passwords: HashMap<DocumentId, SecretPassword>,
    background_io_sender: std::sync::mpsc::Sender<BackgroundUiEvent>,
    background_io_receiver: std::sync::mpsc::Receiver<BackgroundUiEvent>,
    background_io_in_flight: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub(crate) kinetic_scroll: KineticScrollState,
    pub(crate) file_watcher: Option<barepdf_platform_windows::WindowsDocumentFileWatcher>,
    file_change_sender: std::sync::mpsc::Sender<PathBuf>,
    file_change_receiver: std::sync::mpsc::Receiver<PathBuf>,
    pump_timer: Option<Rc<Timer>>,
    pump_active_until: Option<Instant>,
}

impl AppState {
    pub(crate) fn new(mut preferences: UserPreferences) -> Self {
        preferences.viewing_mode = normalize_viewing_mode(preferences.viewing_mode);
        let initial_zoom = match preferences.zoom_mode {
            ZoomMode::Custom(factor) => factor,
            _ => ZoomFactor::default(),
        };
        let (background_io_sender, background_io_receiver) = std::sync::mpsc::channel();
        let (file_change_sender, file_change_receiver) = std::sync::mpsc::channel();
        Self {
            application: Application::default(),
            current_page: 0,
            previous_page: None,
            viewing_mode: preferences.viewing_mode,
            zoom_mode: preferences.zoom_mode,
            zoom_factor: initial_zoom,
            rotation: Rotation::Degrees0,
            first_page_dimensions: (612.0, 792.0),
            page_dimensions: Arc::new(Vec::new()),
            dimensions_revision: 0,
            next_dimensions_start: 1,
            in_flight: InFlightFlags::default(),
            layout: ContinuousLayout::default(),
            layout_key: None,
            visible_page_indices: Vec::new(),
            generation: 1,
            status: DocumentStatus::default(),
            open_started_at: None,
            window_mode: WindowMode::Normal,
            pre_fullscreen_maximized: None,
            preferences,
            text_geometries: TextGeometryCache::new(),
            selection: None,
            is_selecting: false,
            last_click_time: Instant::now(),
            click_count: 0,
            last_scroll_y: 0.0,
            last_thumbnail_scroll_y: 0.0,
            last_user_scroll_at: None,
            viewport_width: 900,
            viewport_height: 700,
            layout_viewport_height: 800,
            scale_factor: 1.0,
            resize_changed_at: None,
            outline: Arc::new(Vec::new()),
            expanded_outline: HashSet::new(),
            flat_outline: Vec::new(),
            page_images: UiImageCache::new(adaptive_cache_budget(initial_zoom)),
            thumbnail_images: UiImageCache::new(THUMB_IMAGE_BUDGET),
            failed_pages: HashSet::new(),
            failed_thumbnails: HashSet::new(),
            thumbnail_attempts: HashMap::new(),
            thumbnail_request_pages: HashMap::new(),
            budget_evicted_pages: HashSet::new(),
            last_trimmed_cache: None,
            update: UpdateController::default(),
            search: SearchSession::default(),
            print: PrintSession::default(),
            tools: ToolsSession::default(),
            drawing: DrawingSession::default(),
            pending_close_tab_id: None,
            pending_document_passwords: HashMap::new(),
            document_passwords: HashMap::new(),
            background_io_sender,
            background_io_receiver,
            background_io_in_flight: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            kinetic_scroll: KineticScrollState::default(),
            file_watcher: None,
            file_change_sender,
            file_change_receiver,
            pump_timer: None,
            pump_active_until: None,
        }
    }

    pub(crate) fn activate_drawing_tool(&mut self, tool: DrawingTool) {
        self.drawing.activate_drawing_tool(tool);
    }

    pub(crate) fn try_recv_file_change(&self) -> Option<PathBuf> {
        self.file_change_receiver.try_recv().ok()
    }

    #[cfg(test)]
    pub(crate) fn notify_file_changed(&mut self, path: PathBuf) {
        let _ = self.file_change_sender.send(path);
        self.wake_pump();
    }

    pub(crate) fn start_file_watcher(&mut self, path: &std::path::Path) {
        if path.is_file() {
            let tx = self.file_change_sender.clone();
            if let Ok(watcher) = barepdf_platform_windows::WindowsDocumentFileWatcher::with_callback(
                path,
                std::time::Duration::from_millis(150),
                move |event| {
                    let _ = tx.send(event.path().to_path_buf());
                },
            ) {
                self.file_watcher = Some(watcher);
            }
        }
    }

    pub(crate) fn stop_file_watcher(&mut self) {
        if let Some(watcher) = self.file_watcher.take() {
            watcher.stop();
        }
    }

    pub(crate) fn spawn_background_io<F>(&mut self, task: F)
    where
        F: FnOnce() -> BackgroundUiEvent + Send + 'static,
    {
        let sender = self.background_io_sender.clone();
        let in_flight = self.background_io_in_flight.clone();
        in_flight.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.wake_pump();
        std::thread::spawn(move || {
            let _guard = BackgroundIoGuard(in_flight);
            let _ = sender.send(task());
        });
    }

    pub(crate) fn try_recv_background_io(&self) -> Option<BackgroundUiEvent> {
        self.background_io_receiver.try_recv().ok()
    }

    pub(crate) fn active_document(&self) -> Option<DocumentId> {
        self.application
            .ready_document()
            .map(crate::application::ReadyDocument::id)
    }

    pub(crate) fn set_pending_document_password(
        &mut self,
        document_id: DocumentId,
        password: Option<SecretPassword>,
    ) {
        self.clear_pending_document_password(document_id);
        if let Some(password) = password {
            self.pending_document_passwords
                .insert(document_id, password);
        }
    }

    pub(crate) fn finalize_opened_document_password(&mut self, document_id: DocumentId) {
        let pending = self.pending_document_passwords.remove(&document_id);
        if let Some(mut previous) = self.document_passwords.remove(&document_id) {
            previous.clear();
        }
        if let Some(password) = pending {
            self.document_passwords.insert(document_id, password);
        }
    }

    pub(crate) fn clear_pending_document_password(&mut self, document_id: DocumentId) {
        if let Some(mut password) = self.pending_document_passwords.remove(&document_id) {
            password.clear();
        }
    }

    pub(crate) fn clear_document_passwords(&mut self, document_id: DocumentId) {
        self.clear_pending_document_password(document_id);
        if let Some(mut password) = self.document_passwords.remove(&document_id) {
            password.clear();
        }
    }

    pub(crate) fn clear_all_document_passwords(&mut self) {
        for (_, mut password) in self.pending_document_passwords.drain() {
            password.clear();
        }
        for (_, mut password) in self.document_passwords.drain() {
            password.clear();
        }
    }

    #[must_use]
    pub(crate) fn document_password(&self, document_id: DocumentId) -> Option<&SecretPassword> {
        self.document_passwords.get(&document_id)
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn pending_document_password(
        &self,
        document_id: DocumentId,
    ) -> Option<&SecretPassword> {
        self.pending_document_passwords.get(&document_id)
    }

    #[must_use]
    pub(crate) fn has_ready_document(&self, document_id: DocumentId) -> bool {
        self.application
            .tabs
            .tabs()
            .iter()
            .any(|tab| match &tab.document {
                Some(crate::application::DocumentState::Ready(doc)) => doc.id == document_id,
                Some(
                    crate::application::DocumentState::Opening { active, .. }
                    | crate::application::DocumentState::PasswordRequired { active, .. }
                    | crate::application::DocumentState::Failed { active, .. },
                ) => active.as_ref().is_some_and(|doc| doc.id == document_id),
                None => false,
            })
    }

    pub(crate) fn page_count(&self) -> u32 {
        self.application
            .ready_document()
            .map_or(0, |document| document.page_count().get())
    }

    pub(crate) fn attach_pump_timer(&mut self, timer: Rc<Timer>) {
        self.pump_timer = Some(timer);
    }

    pub(crate) fn wake_pump(&mut self) {
        self.pump_active_until = Some(Instant::now() + Duration::from_millis(500));
        if let Some(timer) = self.pump_timer.as_ref() {
            timer.set_interval(super::event_pump::ACTIVE_INTERVAL);
        }
    }

    pub(crate) fn update_cache_budget_for_zoom(&mut self, zoom: ZoomFactor) {
        self.page_images.update_cache_budget_for_zoom(zoom);
    }

    fn has_pending_thumbnail_work(&self) -> bool {
        let Some(document_id) = self.active_document() else {
            return false;
        };
        let page_count = self.page_count();
        if page_count == 0 {
            return false;
        }
        let max_page = page_count.saturating_sub(1);
        let range_has_pending = |range: Option<(u32, u32)>| {
            let Some((start, end)) = range else {
                return false;
            };
            let start = start.min(max_page);
            let end = end.min(max_page);
            (start..=end).any(|page| {
                !self
                    .thumbnail_images
                    .contains_key(document_id, page, RenderKind::Thumbnail)
                    && !self.failed_thumbnails.contains(&(document_id, page))
                    && self
                        .thumbnail_attempts
                        .get(&(document_id, page))
                        .is_some_and(|attempt| attempt.attempts < MAX_THUMBNAIL_RETRY_ATTEMPTS)
            })
        };
        (self.status.first_page_ready && range_has_pending(self.tools.sidebar_thumbnail_window))
            || range_has_pending(self.tools.tool_thumbnail_window)
    }

    pub(crate) fn pump_requires_active(&self, now: Instant) -> bool {
        self.kinetic_scroll.active
            || self.update.is_busy()
            || self.tools.active_tool_job.is_some()
            || self
                .background_io_in_flight
                .load(std::sync::atomic::Ordering::Acquire)
                > 0
            || self.in_flight.dimensions_request
            || self.resize_changed_at.is_some()
            || self.active_document().is_some_and(|document| {
                self.visible_page_indices.iter().any(|page| {
                    !self
                        .page_images
                        .contains_key(document, *page, RenderKind::Page)
                        && !self.failed_pages.contains(&(document, *page))
                        && !self.budget_evicted_pages.contains(&(document, *page))
                })
            })
            || self.has_pending_thumbnail_work()
            || DocumentController::pending_path(&self.application).is_some()
            || self
                .last_user_scroll_at
                .is_some_and(|started| now.duration_since(started) < super::ui::SCROLL_IDLE_DELAY)
            || self
                .pump_active_until
                .is_some_and(|deadline| now < deadline)
    }

    pub(crate) fn request_presentation_mode(&mut self) -> bool {
        if self.window_mode != WindowMode::Presentation {
            self.window_mode = WindowMode::Presentation;
            true
        } else {
            false
        }
    }

    pub(crate) fn request_exit_special_mode(&mut self) -> bool {
        if self.window_mode != WindowMode::Normal {
            self.window_mode = WindowMode::Normal;
            true
        } else {
            false
        }
    }

    pub(crate) fn request_toggle_fullscreen(&mut self) -> WindowMode {
        self.window_mode = match self.window_mode {
            WindowMode::Normal => WindowMode::FullScreen,
            WindowMode::FullScreen | WindowMode::Presentation => WindowMode::Normal,
        };
        self.window_mode
    }

    pub(crate) fn snapshot_active_tab_layout(&mut self) {
        let layout = crate::application::TabDocumentLayout {
            page_dimensions: Arc::clone(&self.page_dimensions),
            first_page_dimensions: self.first_page_dimensions,
            dimensions_revision: self.dimensions_revision,
            next_dimensions_start: self.next_dimensions_start,
            outline: Arc::clone(&self.outline),
        };
        if let Some(tab) = self.application.tabs.active_mut() {
            tab.layout = layout;
        }
    }

    pub(crate) fn restore_active_tab_layout(&mut self) {
        let Some(tab) = self.application.tabs.active() else {
            return;
        };
        self.page_dimensions = Arc::clone(&tab.layout.page_dimensions);
        self.first_page_dimensions = tab.layout.first_page_dimensions;
        self.dimensions_revision = tab.layout.dimensions_revision;
        self.next_dimensions_start = tab.layout.next_dimensions_start;
        self.outline = Arc::clone(&tab.layout.outline);
        self.in_flight.outline_requested = !self.outline.is_empty();
        self.expanded_outline.clear();
        for index in 0..self.outline.len() {
            if !self.outline[index].children.is_empty() {
                self.expanded_outline.insert(vec![index]);
            }
        }
        self.flat_outline.clear();
    }

    pub(crate) fn capture_active_tab_view(
        &mut self,
        scroll_y: f32,
        sidebar_visible: bool,
        sidebar_tab: i32,
    ) {
        let view = crate::application::ViewState {
            current_page: PageIndex::from_raw(self.current_page),
            zoom_mode: self.zoom_mode,
            zoom_factor: self.zoom_factor,
            rotation: self.rotation,
            scroll_y,
            sidebar_visible,
            sidebar_tab,
        };
        self.snapshot_active_tab_layout();
        if let Some(tab) = self.application.tabs.active_mut() {
            tab.view = view;
        }
    }

    pub(crate) fn apply_active_tab_view(&mut self) -> Option<crate::application::ViewState> {
        let view = self.application.tabs.active()?.view.clone();
        self.current_page = view.current_page.get();
        self.zoom_mode = view.zoom_mode;
        self.zoom_factor = view.zoom_factor;
        self.update_cache_budget_for_zoom(self.zoom_factor);
        self.rotation = view.rotation;
        self.last_scroll_y = view.scroll_y;
        self.restore_active_tab_layout();
        Some(view)
    }
}

impl Drop for AppState {
    fn drop(&mut self) {
        self.clear_all_document_passwords();
    }
}

#[must_use]
pub(crate) fn adaptive_cache_budget(zoom: ZoomFactor) -> usize {
    if zoom.factor() <= 1.25 {
        24 * 1024 * 1024
    } else if zoom.factor() <= 2.0 {
        48 * 1024 * 1024
    } else {
        UI_IMAGE_CACHE_BUDGET
    }
}

#[derive(Debug)]
pub(crate) enum BackgroundUiEvent {
    PrintersEnumerated(Vec<barepdf_platform_windows::InstalledPrinter>),
    AnnotationsSaved {
        doc_id: DocumentId,
        output_path: PathBuf,
        result: Result<(), String>,
    },
    SignatureImageDecoded {
        result: Result<(u32, u32, Vec<u8>), String>,
    },
}

struct BackgroundIoGuard(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Drop for BackgroundIoGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

pub(crate) struct ActiveToolJob {
    pub(crate) key: ToolJobKey,
    pub(crate) cancellation: CancellationToken,
}

pub(crate) fn fit_bitmap_to_budget(width: u32, height: u32, budget: usize) -> (u32, u32) {
    let max_pixels = u64::try_from(budget / size_of::<Rgba8Pixel>()).unwrap_or(u64::MAX);
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    if pixels <= max_pixels {
        return (width, height);
    }

    let scale = (max_pixels as f64 / pixels as f64).sqrt();
    let mut fitted_width = (f64::from(width) * scale).round().max(1.0) as u32;
    let mut fitted_height = (f64::from(height) * scale).round().max(1.0) as u32;
    while u64::from(fitted_width).saturating_mul(u64::from(fitted_height)) > max_pixels {
        if fitted_width >= fitted_height && fitted_width > 1 {
            fitted_width -= 1;
        } else if fitted_height > 1 {
            fitted_height -= 1;
        } else {
            break;
        }
    }
    (fitted_width, fitted_height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use barepdf_core::PageIndex;
    use std::path::PathBuf;

    #[test]
    fn update_resize_and_scroll_keep_pump_active() {
        let now = Instant::now();
        let mut app = AppState::new(UserPreferences::default());

        assert!(app.update.begin_check());
        assert!(app.pump_requires_active(now));
        app.update.mark_current();
        app.resize_changed_at = Some(now);
        assert!(app.pump_requires_active(now));
        app.resize_changed_at = None;
        app.last_user_scroll_at = Some(now);
        assert!(app.pump_requires_active(now));
    }

    #[test]
    fn render_command_wake_has_bounded_active_window() {
        let mut app = AppState::new(UserPreferences::default());
        app.wake_pump();

        assert!(app.pump_requires_active(Instant::now()));
        assert!(!app.pump_requires_active(Instant::now() + Duration::from_secs(1)));
    }

    #[test]
    fn missing_visible_render_keeps_pump_active() {
        let mut app = AppState::new(UserPreferences::default());
        let document_id = DocumentId::new(1);
        DocumentController::begin_open(
            &mut app.application,
            document_id,
            PathBuf::from("fixture.pdf"),
            Instant::now(),
        );
        assert!(matches!(
            DocumentController::opened(&mut app.application, document_id, 1, 10_000),
            crate::application::OpenTransition::Ready(_)
        ));
        app.visible_page_indices.push(0);

        assert!(app.pump_requires_active(Instant::now()));
    }

    #[test]
    fn kinetic_scroll_keeps_pump_active_and_decays_correctly() {
        let mut app = AppState::new(UserPreferences::default());
        let now = Instant::now();
        assert!(!app.pump_requires_active(now));

        app.kinetic_scroll.start(20.0);
        assert!(app.kinetic_scroll.active);
        assert_eq!(app.kinetic_scroll.velocity_y, 20.0);
        assert!(app.pump_requires_active(now));

        app.kinetic_scroll.cancel();
        assert!(!app.kinetic_scroll.active);
        assert_eq!(app.kinetic_scroll.velocity_y, 0.0);
        assert!(!app.pump_requires_active(now));
    }

    #[test]
    fn active_tool_job_and_background_io_keep_unified_pump_active_without_250ms_lag() {
        let mut app = AppState::new(UserPreferences::default());
        let now = Instant::now();
        assert!(!app.pump_requires_active(now));

        app.tools.active_tool_job = Some(ActiveToolJob {
            key: ToolJobKey::new(1, 1, 1),
            cancellation: CancellationToken::new(),
        });
        assert!(app.pump_requires_active(now));
        app.tools.active_tool_job = None;
        assert!(!app.pump_requires_active(now));
    }

    #[test]
    fn failed_visible_page_does_not_cause_infinite_60hz_pump_polling() {
        let mut app = AppState::new(UserPreferences::default());
        let document_id = DocumentId::new(1);
        DocumentController::begin_open(
            &mut app.application,
            document_id,
            PathBuf::from("fixture.pdf"),
            Instant::now(),
        );
        assert!(matches!(
            DocumentController::opened(&mut app.application, document_id, 1, 10_000),
            crate::application::OpenTransition::Ready(_)
        ));
        app.visible_page_indices.push(0);
        assert!(app.pump_requires_active(Instant::now()));

        // When page render fails, marking the page in failed_pages stops infinite 60Hz polling
        app.failed_pages.insert((document_id, 0));
        assert!(!app.pump_requires_active(Instant::now()));
    }

    #[test]
    fn budget_evicted_visible_page_does_not_cause_infinite_60hz_pump_polling() {
        let mut app = AppState::new(UserPreferences::default());
        let document_id = DocumentId::new(1);
        DocumentController::begin_open(
            &mut app.application,
            document_id,
            PathBuf::from("fixture.pdf"),
            Instant::now(),
        );
        assert!(matches!(
            DocumentController::opened(&mut app.application, document_id, 5, 10_000),
            crate::application::OpenTransition::Ready(_)
        ));
        app.visible_page_indices = vec![0, 1, 2, 3, 4];
        assert!(app.pump_requires_active(Instant::now()));

        for page in 1..=4 {
            app.page_images
                .insert(document_id, page, RenderKind::Page, Image::default(), 1024);
        }
        // Page 0 was evicted due to tight cache budget
        app.budget_evicted_pages.insert((document_id, 0));
        assert!(!app.pump_requires_active(Instant::now()));
    }

    #[test]
    fn text_geometry_is_isolated_by_document() {
        let mut cache = TextGeometryCache::new();
        let first = DocumentId::new(1);
        let second = DocumentId::new(2);
        cache.insert(
            first,
            0,
            PageTextGeometry {
                page_index: PageIndex::zero(),
                glyphs: Vec::new(),
                links: Vec::new(),
            },
        );

        assert!(cache.contains_key(first, 0));
        assert!(!cache.contains_key(second, 0));
        assert!(cache.get(second, 0).is_none());
    }

    #[test]
    fn page_overlay_cache_serves_matching_dimensions_and_tracks_hits_and_misses() {
        let doc = DocumentId::new(1);
        let mut cache = PageOverlayCache::default();

        assert!(cache.get(doc, 0, 100, 50).is_none(), "empty cache misses");
        assert_eq!(cache.misses, 1);
        assert_eq!(cache.hits, 0);

        cache.insert(doc, 0, 100, 50, Image::default());
        assert!(
            cache.get(doc, 0, 100, 50).is_some(),
            "matching dims must hit"
        );
        assert_eq!(cache.hits, 1);

        assert!(
            cache.get(doc, 0, 101, 50).is_none(),
            "dimension mismatch must miss (stale entry)"
        );
        assert_eq!(cache.misses, 2);
        assert_eq!(cache.hits, 1);

        assert!(
            cache.get(DocumentId::new(2), 0, 100, 50).is_none(),
            "other document must miss"
        );
        assert_eq!(cache.misses, 3);
    }

    #[test]
    fn page_overlay_cache_invalidates_page_and_document_selectively() {
        let doc = DocumentId::new(1);
        let other = DocumentId::new(2);
        let mut cache = PageOverlayCache::default();
        cache.insert(doc, 0, 100, 50, Image::default());
        cache.insert(doc, 1, 100, 50, Image::default());
        cache.insert(other, 0, 100, 50, Image::default());

        cache.remove_page(doc, 0);
        assert!(cache.get(doc, 0, 100, 50).is_none());
        assert!(
            cache.get(doc, 1, 100, 50).is_some(),
            "sibling page must survive"
        );
        assert!(
            cache.get(other, 0, 100, 50).is_some(),
            "other document must survive"
        );

        cache.clear_document(doc);
        assert!(cache.get(doc, 1, 100, 50).is_none());
        assert!(
            cache.get(other, 0, 100, 50).is_some(),
            "other document must survive document clear"
        );
    }

    #[test]
    fn page_overlay_cache_caps_entries_and_rejects_empty_images() {
        let doc = DocumentId::new(1);
        let mut cache = PageOverlayCache::default();

        cache.insert(doc, 0, 0, 0, Image::default());
        assert!(cache.get(doc, 0, 0, 0).is_none(), "empty dims not cached");

        for page in 0..12u32 {
            cache.insert(doc, page, 10, 10, Image::default());
        }
        assert!(
            cache.entries_len() <= PageOverlayCache::MAX_ENTRIES,
            "cache must stay bounded"
        );
        assert!(
            cache.get(doc, 11, 10, 10).is_some(),
            "most recent page must remain cached"
        );
    }

    #[test]
    fn thumbnail_cache_can_invalidate_one_page_without_evicting_siblings() {
        let mut cache = UiImageCache::new(32);
        let first = DocumentId::new(1);
        cache.insert(first, 0, RenderKind::Thumbnail, Image::default(), 4);
        cache.insert(first, 1, RenderKind::Thumbnail, Image::default(), 4);

        cache.remove_page(first, 0);

        assert!(!cache.contains_key(first, 0, RenderKind::Thumbnail));
        assert!(cache.contains_key(first, 1, RenderKind::Thumbnail));
    }

    #[test]
    fn page_image_cache_holds_multiple_large_pages_without_thrashing() {
        let mut cache = UiImageCache::new(UI_IMAGE_CACHE_BUDGET);
        let doc = DocumentId::new(1);
        let page_bytes = 24 * 1024 * 1024; // ~24MB per 350% A4 page

        cache.insert(doc, 0, RenderKind::Page, Image::default(), page_bytes);
        cache.insert(doc, 1, RenderKind::Page, Image::default(), page_bytes);

        assert!(cache.contains_key(doc, 0, RenderKind::Page));
        assert!(cache.contains_key(doc, 1, RenderKind::Page));
    }

    #[test]
    fn adaptive_budget_scales_correctly_with_zoom() {
        assert_eq!(
            adaptive_cache_budget(ZoomFactor::new(1.0)),
            24 * 1024 * 1024
        );
        assert_eq!(
            adaptive_cache_budget(ZoomFactor::new(1.25)),
            24 * 1024 * 1024
        );
        assert_eq!(
            adaptive_cache_budget(ZoomFactor::new(1.5)),
            48 * 1024 * 1024
        );
        assert_eq!(
            adaptive_cache_budget(ZoomFactor::new(2.0)),
            48 * 1024 * 1024
        );
        assert_eq!(
            adaptive_cache_budget(ZoomFactor::new(2.5)),
            64 * 1024 * 1024
        );
        assert_eq!(
            adaptive_cache_budget(ZoomFactor::new(3.5)),
            64 * 1024 * 1024
        );
    }

    #[test]
    fn cache_evicts_lru_pages_when_zoom_decreases() {
        let mut app = AppState::new(UserPreferences::default());
        let doc = DocumentId::new(1);
        let page_bytes = 20 * 1024 * 1024; // 20 MB

        // Set zoom to 350% -> 64 MB budget
        app.update_cache_budget_for_zoom(ZoomFactor::new(3.5));
        assert_eq!(app.page_images.budget(), 64 * 1024 * 1024);

        // Insert 3 pages (3 * 20 MB = 60 MB, fits in 64 MB)
        app.page_images
            .insert(doc, 0, RenderKind::Page, Image::default(), page_bytes);
        app.page_images
            .insert(doc, 1, RenderKind::Page, Image::default(), page_bytes);
        app.page_images
            .insert(doc, 2, RenderKind::Page, Image::default(), page_bytes);

        assert_eq!(app.page_images.bytes(), 60 * 1024 * 1024);
        assert!(app.page_images.contains_key(doc, 0, RenderKind::Page));
        assert!(app.page_images.contains_key(doc, 1, RenderKind::Page));
        assert!(app.page_images.contains_key(doc, 2, RenderKind::Page));

        // Decrease zoom to 100% -> 24 MB budget
        app.update_cache_budget_for_zoom(ZoomFactor::new(1.0));
        assert_eq!(app.page_images.budget(), 24 * 1024 * 1024);

        // Under 24 MB budget, only 1 page of 20MB can fit (oldest 2 evicted)
        assert!(app.page_images.bytes() <= 24 * 1024 * 1024);
        assert_eq!(app.page_images.bytes(), 20 * 1024 * 1024);
        assert!(!app.page_images.contains_key(doc, 0, RenderKind::Page));
        assert!(!app.page_images.contains_key(doc, 1, RenderKind::Page));
        assert!(app.page_images.contains_key(doc, 2, RenderKind::Page));
    }

    #[test]
    fn tab_switch_evicts_cache_if_exceeding_new_tab_budget() {
        let mut app = AppState::new(UserPreferences::default());
        let doc1 = DocumentId::new(1);
        let doc2 = DocumentId::new(2);

        // Tab 1 at 350% zoom (64MB budget)
        app.update_cache_budget_for_zoom(ZoomFactor::new(3.5));
        let page_bytes = 20 * 1024 * 1024; // 20 MB each
        app.page_images
            .insert(doc1, 0, RenderKind::Page, Image::default(), page_bytes);
        app.page_images
            .insert(doc1, 1, RenderKind::Page, Image::default(), page_bytes);
        app.page_images
            .insert(doc1, 2, RenderKind::Page, Image::default(), page_bytes);
        assert_eq!(app.page_images.bytes(), 60 * 1024 * 1024);

        // Switching to Tab 2 which is at 100% zoom (24MB budget)
        let tab2_zoom = ZoomFactor::new(1.0);
        app.update_cache_budget_for_zoom(tab2_zoom);
        assert_eq!(app.page_images.budget(), 24 * 1024 * 1024);
        assert!(app.page_images.bytes() <= 24 * 1024 * 1024);
        assert_eq!(app.page_images.bytes(), 20 * 1024 * 1024);

        // Add page for doc2 (4 MB -> 20 + 4 = 24 MB)
        app.page_images
            .insert(doc2, 0, RenderKind::Page, Image::default(), 4 * 1024 * 1024);
        assert_eq!(app.page_images.bytes(), 24 * 1024 * 1024);
        assert!(app.page_images.contains_key(doc2, 0, RenderKind::Page));
    }

    #[test]
    fn ui_image_cache_evict_outside_window_and_other_documents() {
        let mut cache = UiImageCache::new(1024);
        let doc1 = DocumentId::new(1);
        let doc2 = DocumentId::new(2);

        for page in 0..8 {
            cache.insert(doc1, page, RenderKind::Page, Image::default(), 100);
        }
        cache.insert(doc2, 0, RenderKind::Page, Image::default(), 100);
        assert_eq!(cache.bytes(), 900);

        // Keep window 2..=6 (±2 around page 4) for doc1
        let freed = cache.evict_outside_window(doc1, 2, 6);
        assert_eq!(freed, 300);
        assert_eq!(cache.bytes(), 600);
        assert!(!cache.contains_key(doc1, 0, RenderKind::Page));
        assert!(!cache.contains_key(doc1, 1, RenderKind::Page));
        assert!(!cache.contains_key(doc1, 7, RenderKind::Page));
        for page in 2..=6 {
            assert!(cache.contains_key(doc1, page, RenderKind::Page));
        }
        assert!(cache.contains_key(doc2, 0, RenderKind::Page));

        let freed_other = cache.evict_other_documents(doc1);
        assert_eq!(freed_other, 100);
        assert_eq!(cache.bytes(), 500);
        assert!(!cache.contains_key(doc2, 0, RenderKind::Page));
    }

    #[test]
    fn multi_tab_switch_preserves_dimensions_and_layout() {
        let mut app = AppState::new(UserPreferences::default());
        let doc1 = DocumentId::new(1);
        DocumentController::begin_open(
            &mut app.application,
            doc1,
            PathBuf::from("large.pdf"),
            Instant::now(),
        );
        let _ = DocumentController::opened(&mut app.application, doc1, 50, 10_000);
        app.page_dimensions = Arc::new(vec![(595.0, 842.0); 50]);
        app.first_page_dimensions = (595.0, 842.0);
        app.dimensions_revision = 5;
        app.next_dimensions_start = 51;
        app.outline = Arc::new(vec![OutlineNode {
            title: "Intro".into(),
            page_index: Some(0),
            children: Vec::new(),
        }]);

        let tab1_id = app.application.tabs.active_id().unwrap();
        if let Some(tab) = app.application.tabs.active_mut() {
            tab.layout = crate::application::TabDocumentLayout {
                page_dimensions: Arc::clone(&app.page_dimensions),
                first_page_dimensions: app.first_page_dimensions,
                dimensions_revision: app.dimensions_revision,
                next_dimensions_start: app.next_dimensions_start,
                outline: Arc::clone(&app.outline),
            };
        }

        let doc2 = DocumentId::new(2);
        let _ = app
            .application
            .tabs
            .open(PathBuf::from("small.pdf"), "small".into());
        let tab2_id = app.application.tabs.active_id().unwrap();
        assert_ne!(tab1_id, tab2_id);
        DocumentController::begin_open(
            &mut app.application,
            doc2,
            PathBuf::from("small.pdf"),
            Instant::now(),
        );
        let _ = DocumentController::opened(&mut app.application, doc2, 10, 10_000);
        app.page_dimensions = Arc::new(vec![(612.0, 792.0); 10]);
        app.first_page_dimensions = (612.0, 792.0);
        app.dimensions_revision = 1;
        app.next_dimensions_start = 11;
        app.outline = Arc::new(Vec::new());

        if let Some(tab) = app.application.tabs.active_mut() {
            tab.layout = crate::application::TabDocumentLayout {
                page_dimensions: Arc::clone(&app.page_dimensions),
                first_page_dimensions: app.first_page_dimensions,
                dimensions_revision: app.dimensions_revision,
                next_dimensions_start: app.next_dimensions_start,
                outline: Arc::clone(&app.outline),
            };
        }

        assert_eq!(app.page_count(), 10);
        assert_eq!(app.page_dimensions.len(), 10);

        assert!(app.application.tabs.activate(tab1_id));
        let tab1_layout = app.application.tabs.active().unwrap().layout.clone();
        app.page_dimensions = tab1_layout.page_dimensions;
        app.first_page_dimensions = tab1_layout.first_page_dimensions;
        app.dimensions_revision = tab1_layout.dimensions_revision;
        app.next_dimensions_start = tab1_layout.next_dimensions_start;
        app.outline = tab1_layout.outline;

        assert_eq!(app.page_count(), 50);
        assert_eq!(app.page_dimensions.len(), 50);
        assert_eq!(app.first_page_dimensions, (595.0, 842.0));
        assert_eq!(app.dimensions_revision, 5);
        assert_eq!(app.next_dimensions_start, 51);
        assert_eq!(app.outline.len(), 1);
        assert_eq!(app.outline[0].title, "Intro");

        app.layout =
            ContinuousLayout::compute(&app.page_dimensions, 800, 600, ZoomMode::FitPage, 1.0, 10.0);
        assert_eq!(app.layout.pages.len(), 50);
    }

    #[test]
    fn window_mode_state_transitions_follow_contract() {
        let mut app = AppState::new(UserPreferences::default());
        assert_eq!(app.window_mode, WindowMode::Normal);

        // WindowMode::Normal -> request_presentation_mode -> WindowMode::Presentation
        assert!(app.request_presentation_mode());
        assert_eq!(app.window_mode, WindowMode::Presentation);
        // Redundant call is a no-op returning false
        assert!(!app.request_presentation_mode());

        // WindowMode::Presentation -> request_exit_special_mode -> WindowMode::Normal
        assert!(app.request_exit_special_mode());
        assert_eq!(app.window_mode, WindowMode::Normal);
        // Redundant call is a no-op returning false
        assert!(!app.request_exit_special_mode());

        // WindowMode::Presentation -> request_toggle_fullscreen -> WindowMode::Normal
        // (F11 in presentation mode returns directly to normal mode)
        assert!(app.request_presentation_mode());
        assert_eq!(app.window_mode, WindowMode::Presentation);
        assert_eq!(app.request_toggle_fullscreen(), WindowMode::Normal);
        assert_eq!(app.window_mode, WindowMode::Normal);

        // WindowMode::Normal -> request_toggle_fullscreen -> WindowMode::FullScreen -> request_toggle_fullscreen -> WindowMode::Normal
        assert_eq!(app.request_toggle_fullscreen(), WindowMode::FullScreen);
        assert_eq!(app.window_mode, WindowMode::FullScreen);
        assert_eq!(app.request_toggle_fullscreen(), WindowMode::Normal);
        assert_eq!(app.window_mode, WindowMode::Normal);

        // ESC from FullScreen returns to Normal
        assert_eq!(app.request_toggle_fullscreen(), WindowMode::FullScreen);
        assert!(app.request_exit_special_mode());
        assert_eq!(app.window_mode, WindowMode::Normal);
    }

    #[test]
    fn multi_tab_document_layout_isolation_across_multiple_switches() {
        let mut app = AppState::new(UserPreferences::default());

        // Setup Tab 1: 50 pages A4
        let doc1 = DocumentId::new(101);
        DocumentController::begin_open(
            &mut app.application,
            doc1,
            PathBuf::from("doc1.pdf"),
            Instant::now(),
        );
        let _ = DocumentController::opened(&mut app.application, doc1, 50, 10_000);
        let tab1_id = app.application.tabs.active_id().unwrap();

        app.page_dimensions = Arc::new(vec![(595.0, 842.0); 50]);
        app.first_page_dimensions = (595.0, 842.0);
        app.dimensions_revision = 3;
        app.next_dimensions_start = 51;
        app.outline = Arc::new(vec![OutlineNode {
            title: "Doc 1 Intro".into(),
            page_index: Some(0),
            children: Vec::new(),
        }]);
        app.snapshot_active_tab_layout();

        // Setup Tab 2: 10 pages Letter
        let doc2 = DocumentId::new(202);
        let _ = app
            .application
            .tabs
            .open(PathBuf::from("doc2.pdf"), "doc2".into());
        let tab2_id = app.application.tabs.active_id().unwrap();
        assert_ne!(tab1_id, tab2_id);

        DocumentController::begin_open(
            &mut app.application,
            doc2,
            PathBuf::from("doc2.pdf"),
            Instant::now(),
        );
        let _ = DocumentController::opened(&mut app.application, doc2, 10, 10_000);

        app.page_dimensions = Arc::new(vec![(612.0, 792.0); 10]);
        app.first_page_dimensions = (612.0, 792.0);
        app.dimensions_revision = 1;
        app.next_dimensions_start = 11;
        app.outline = Arc::new(vec![
            OutlineNode {
                title: "Chapter 1".into(),
                page_index: Some(0),
                children: Vec::new(),
            },
            OutlineNode {
                title: "Chapter 2".into(),
                page_index: Some(4),
                children: Vec::new(),
            },
        ]);
        app.snapshot_active_tab_layout();

        // Switch to Tab 1
        assert!(app.application.tabs.activate(tab1_id));
        app.restore_active_tab_layout();

        assert_eq!(app.page_count(), 50);
        assert_eq!(app.page_dimensions.len(), 50);
        assert_eq!(app.first_page_dimensions, (595.0, 842.0));
        assert_eq!(app.dimensions_revision, 3);
        assert_eq!(app.next_dimensions_start, 51);
        assert_eq!(app.outline.len(), 1);
        assert_eq!(app.outline[0].title, "Doc 1 Intro");
        app.layout =
            ContinuousLayout::compute(&app.page_dimensions, 800, 600, ZoomMode::FitPage, 1.0, 10.0);
        assert_eq!(app.layout.pages.len(), 50);

        // Switch to Tab 2
        assert!(app.application.tabs.activate(tab2_id));
        app.restore_active_tab_layout();

        assert_eq!(app.page_count(), 10);
        assert_eq!(app.page_dimensions.len(), 10);
        assert_eq!(app.first_page_dimensions, (612.0, 792.0));
        assert_eq!(app.dimensions_revision, 1);
        assert_eq!(app.next_dimensions_start, 11);
        assert_eq!(app.outline.len(), 2);
        assert_eq!(app.outline[0].title, "Chapter 1");
        assert_eq!(app.outline[1].title, "Chapter 2");
        app.layout =
            ContinuousLayout::compute(&app.page_dimensions, 800, 600, ZoomMode::FitPage, 1.0, 10.0);
        assert_eq!(app.layout.pages.len(), 10);

        // Switch back to Tab 1 once more to prove idempotency
        assert!(app.application.tabs.activate(tab1_id));
        app.restore_active_tab_layout();
        assert_eq!(app.page_count(), 50);
        assert_eq!(app.page_dimensions.len(), 50);
        assert_eq!(app.outline.len(), 1);
    }

    #[test]
    fn adaptive_image_cache_eviction_and_oversized_rejection() {
        let budget = 100;
        let mut cache = UiImageCache::new(budget);
        let doc = DocumentId::new(1);

        // 1. Oversized image (> budget) must be rejected without increasing bytes
        cache.insert(doc, 0, RenderKind::Page, Image::default(), 150);
        assert!(!cache.contains_key(doc, 0, RenderKind::Page));
        assert_eq!(cache.bytes, 0);

        // 2. Insert two items within budget: 40 + 40 = 80 <= 100
        cache.insert(doc, 1, RenderKind::Page, Image::default(), 40);
        cache.insert(doc, 2, RenderKind::Page, Image::default(), 40);
        assert_eq!(cache.bytes, 80);
        assert!(cache.contains_key(doc, 1, RenderKind::Page));
        assert!(cache.contains_key(doc, 2, RenderKind::Page));

        // 3. Access page 1 to make it most-recently used
        let _ = cache.get(doc, 1, RenderKind::Page);

        // 4. Insert another item of 40 bytes: total becomes 80 + 40 = 120 > 100
        // LRU entry (page 2, since page 1 was accessed) must be evicted!
        cache.insert(doc, 3, RenderKind::Page, Image::default(), 40);
        assert_eq!(cache.bytes, 80);
        assert!(cache.contains_key(doc, 1, RenderKind::Page));
        assert!(!cache.contains_key(doc, 2, RenderKind::Page));
        assert!(cache.contains_key(doc, 3, RenderKind::Page));

        // 5. Remove document purges all remaining entries and resets byte count
        cache.remove_document(doc);
        assert_eq!(cache.bytes, 0);
        assert!(!cache.contains_key(doc, 1, RenderKind::Page));
        assert!(!cache.contains_key(doc, 3, RenderKind::Page));
    }

    #[test]
    fn wave2_task4_state_fields_and_constants_defaults() {
        assert_eq!(ERASER_RADII, [0.015, 0.028, 0.048, 0.075]);
        let app = AppState::new(UserPreferences::default());
        assert!(app.drawing.pan_mode);
        assert_eq!(app.drawing.drawing_eraser_size_index, 1);
        assert!(!app.drawing.drawing_toolbar_at_bottom);
        assert_eq!(app.drawing.sign_pen_thickness, 2.0);
        assert_eq!(app.drawing.last_eraser_point, None);
        assert!(app.drawing.annotation_history.is_empty());
        assert_eq!(app.drawing.committed_overlay_cache, None);
    }

    #[test]
    fn modular_sessions_defaults() {
        let mut app = AppState::new(UserPreferences::default());
        assert!(app.search.search_matches.is_empty());
        assert!(app.search.search_query.is_none());
        assert_eq!(app.search.active_search_match, 0);

        assert!(app.print.cached_printers.is_empty());
        assert!(!app.print.print_preview.open);

        assert!(app.tools.tools_merge_files.is_empty());
        assert_eq!(app.tools.next_tool_job_id, 1);
        assert_eq!(app.tools.tool_source_token, 1);
        assert!(app.tools.active_tool_job.is_none());

        assert!(app.drawing.pan_mode);
        assert_eq!(app.drawing.drawing_width_pts, 4.0);
        app.activate_drawing_tool(DrawingTool::Eraser);
        assert!(app.drawing.drawing_eraser);
        assert!(!app.drawing.pan_mode);
    }

    #[test]
    fn capture_and_apply_active_tab_view_isolates_full_view_state_across_tabs() {
        let mut app = AppState::new(UserPreferences::default());

        let doc1 = DocumentId::new(1);
        DocumentController::begin_open(
            &mut app.application,
            doc1,
            PathBuf::from("tab1.pdf"),
            Instant::now(),
        );
        let _ = DocumentController::opened(&mut app.application, doc1, 20, 10_000);
        let tab1_id = app.application.tabs.active_id().expect("tab 1 active");

        app.current_page = 7;
        app.zoom_mode = ZoomMode::Custom(ZoomFactor::new(2.5));
        app.zoom_factor = ZoomFactor::new(2.5);
        app.rotation = Rotation::Degrees90;
        app.page_dimensions = Arc::new(vec![(595.0, 842.0); 20]);
        app.first_page_dimensions = (595.0, 842.0);
        app.dimensions_revision = 4;
        app.next_dimensions_start = 21;
        app.capture_active_tab_view(-420.0, false, 1);

        let doc2 = DocumentId::new(2);
        let _ = app
            .application
            .tabs
            .open(PathBuf::from("tab2.pdf"), "tab2".into());
        let tab2_id = app.application.tabs.active_id().expect("tab 2 active");
        assert_ne!(tab1_id, tab2_id);
        DocumentController::begin_open(
            &mut app.application,
            doc2,
            PathBuf::from("tab2.pdf"),
            Instant::now(),
        );
        let _ = DocumentController::opened(&mut app.application, doc2, 8, 10_000);

        app.current_page = 2;
        app.zoom_mode = ZoomMode::FitWidth;
        app.zoom_factor = ZoomFactor::new(1.0);
        app.rotation = Rotation::Degrees270;
        app.page_dimensions = Arc::new(vec![(612.0, 792.0); 8]);
        app.first_page_dimensions = (612.0, 792.0);
        app.dimensions_revision = 2;
        app.next_dimensions_start = 9;
        app.capture_active_tab_view(-128.0, true, 2);

        // Switch back to Tab 1 and verify no leakage from Tab 2
        assert!(app.application.tabs.activate(tab1_id));
        let view1 = app.apply_active_tab_view().expect("restored tab 1 view");
        assert_eq!(app.current_page, 7);
        assert_eq!(app.zoom_mode, ZoomMode::Custom(ZoomFactor::new(2.5)));
        assert_eq!(app.zoom_factor, ZoomFactor::new(2.5));
        assert_eq!(app.rotation, Rotation::Degrees90);
        assert!((app.last_scroll_y - (-420.0)).abs() < f32::EPSILON);
        assert!((view1.scroll_y - (-420.0)).abs() < f32::EPSILON);
        assert!(!view1.sidebar_visible);
        assert_eq!(view1.sidebar_tab, 1);
        assert_eq!(app.page_dimensions.len(), 20);
        assert_eq!(app.page_images.budget(), 64 * 1024 * 1024);

        // Switch back to Tab 2 and verify no leakage from Tab 1
        assert!(app.application.tabs.activate(tab2_id));
        let view2 = app.apply_active_tab_view().expect("restored tab 2 view");
        assert_eq!(app.current_page, 2);
        assert_eq!(app.zoom_mode, ZoomMode::FitWidth);
        assert_eq!(app.zoom_factor, ZoomFactor::new(1.0));
        assert_eq!(app.rotation, Rotation::Degrees270);
        assert!((app.last_scroll_y - (-128.0)).abs() < f32::EPSILON);
        assert!((view2.scroll_y - (-128.0)).abs() < f32::EPSILON);
        assert!(view2.sidebar_visible);
        assert_eq!(view2.sidebar_tab, 2);
        assert_eq!(app.page_dimensions.len(), 8);
        assert_eq!(app.page_images.budget(), 24 * 1024 * 1024);
    }

    #[test]
    fn document_password_lifecycle_stores_promotes_and_clears() {
        let mut app = AppState::new(UserPreferences::default());
        let doc1 = DocumentId::new(1);
        let doc2 = DocumentId::new(2);
        let doc3 = DocumentId::new(3);

        app.set_pending_document_password(doc1, Some(SecretPassword::new("first-pass".into())));
        app.set_pending_document_password(doc1, Some(SecretPassword::new("second-pass".into())));
        assert_eq!(
            app.pending_document_password(doc1)
                .map(SecretPassword::expose),
            Some("second-pass")
        );
        assert!(app.document_password(doc1).is_none());

        app.finalize_opened_document_password(doc1);
        assert!(app.pending_document_password(doc1).is_none());
        assert_eq!(
            app.document_password(doc1).map(SecretPassword::expose),
            Some("second-pass")
        );
        let redacted = format!("{:?}", app.document_password(doc1));
        assert!(redacted.contains("[REDACTED]"));
        assert!(!redacted.contains("second-pass"));

        app.set_pending_document_password(doc2, Some(SecretPassword::new("doc2-secret".into())));
        app.finalize_opened_document_password(doc2);
        assert_eq!(
            app.document_password(doc2).map(SecretPassword::expose),
            Some("doc2-secret")
        );

        // Re-opening doc1 without password clears prior active password without touching doc2.
        app.set_pending_document_password(doc1, None);
        app.finalize_opened_document_password(doc1);
        assert!(app.document_password(doc1).is_none());
        assert_eq!(
            app.document_password(doc2).map(SecretPassword::expose),
            Some("doc2-secret")
        );

        // Clearing pending vs active vs all.
        app.set_pending_document_password(doc3, Some(SecretPassword::new("pending-only".into())));
        app.clear_pending_document_password(doc3);
        assert!(app.pending_document_password(doc3).is_none());

        app.clear_document_passwords(doc2);
        assert!(app.document_password(doc2).is_none());

        app.set_pending_document_password(doc1, Some(SecretPassword::new("p1".into())));
        app.set_pending_document_password(doc2, Some(SecretPassword::new("p2".into())));
        app.finalize_opened_document_password(doc2);
        app.clear_all_document_passwords();
        assert!(app.pending_document_password(doc1).is_none());
        assert!(app.document_password(doc2).is_none());
    }

    #[test]
    fn ui_image_cache_evict_outside_windows_keeps_disjoint_ranges_and_ignores_empty() {
        let mut cache = UiImageCache::new(4096);
        let doc1 = DocumentId::new(1);
        let doc2 = DocumentId::new(2);

        for page in 0..20 {
            cache.insert(doc1, page, RenderKind::Thumbnail, Image::default(), 100);
        }
        cache.insert(doc2, 0, RenderKind::Thumbnail, Image::default(), 100);
        assert_eq!(cache.bytes(), 2100);

        // Empty keep_ranges deletes nothing.
        assert_eq!(cache.evict_outside_windows(doc1, &[]), 0);
        assert_eq!(cache.bytes(), 2100);

        // Keep both sidebar window (0..=4) and PDF Tools window (14..=17) simultaneously.
        let freed = cache.evict_outside_windows(doc1, &[(0, 4), (14, 17)]);
        assert_eq!(freed, 1100);
        assert_eq!(cache.bytes(), 1000);
        for page in 0..20 {
            let expected = (0..=4).contains(&page) || (14..=17).contains(&page);
            assert_eq!(
                cache.contains_key(doc1, page, RenderKind::Thumbnail),
                expected,
                "page {page}"
            );
        }
        assert!(cache.contains_key(doc2, 0, RenderKind::Thumbnail));
    }

    #[test]
    fn app_state_initializes_layout_viewport_height_and_thumbnail_windows() {
        let app = AppState::new(UserPreferences::default());
        assert_eq!(app.layout_viewport_height, 800);
        assert_eq!(app.tools.sidebar_thumbnail_window, None);
        assert_eq!(app.tools.tool_thumbnail_window, None);
        assert_eq!(app.pre_fullscreen_maximized, None);
        assert_eq!(app.previous_page, None);
    }

    #[test]
    fn crop_preview_state_uses_isolated_mask_validates_renders_and_resets() {
        let doc1 = DocumentId::new(11);
        let doc2 = DocumentId::new(12);
        let req1 = next_crop_preview_request_id();
        let req2 = next_crop_preview_request_id();
        assert_ne!(req1, req2);
        assert_ne!(req1.get() & CROP_PREVIEW_REQUEST_MASK, 0);
        assert_eq!(req1.get() & PRINT_PREVIEW_REQUEST_MASK, 0);

        let mut crop = CropPreviewState::default();
        crop.open(doc1, 5, PageIndex::from_raw(2));
        crop.expect_render(req1, PageIndex::from_raw(2));
        assert!(crop.active);
        assert!(!crop.failed);

        // Reject mismatched request id, document id, generation, or page index.
        assert!(!crop.accept_render(req2, doc1, 5, PageIndex::from_raw(2)));
        assert!(!crop.accept_render(req1, doc2, 5, PageIndex::from_raw(2)));
        assert!(!crop.accept_render(req1, doc1, 4, PageIndex::from_raw(2)));
        assert!(!crop.accept_render(req1, doc1, 5, PageIndex::from_raw(1)));
        assert!(crop.pending.is_some());

        // Accept exact match.
        assert!(crop.accept_render(req1, doc1, 5, PageIndex::from_raw(2)));
        assert!(crop.pending.is_none());

        // Mark failure only for current pending request, then verify reset clears all fields.
        crop.expect_render(req2, PageIndex::from_raw(3));
        assert!(!crop.mark_failed(Some(req1)));
        assert!(!crop.failed);
        assert!(crop.mark_failed(Some(req2)));
        assert!(crop.failed);
        assert!(crop.pending.is_none());

        crop.reset();
        assert!(!crop.active);
        assert_eq!(crop.document_id, None);
        assert_eq!(crop.generation, 0);
        assert_eq!(crop.page_index, PageIndex::zero());
        assert!(crop.pending.is_none());
        assert!(!crop.failed);
    }

    #[test]
    fn has_pending_thumbnail_work_and_pump_requires_active_ignore_failed_and_exhausted_pages() {
        let mut app = AppState::new(UserPreferences::default());
        let doc_id = DocumentId::new(21);
        DocumentController::begin_open(
            &mut app.application,
            doc_id,
            PathBuf::from("thumbs.pdf"),
            Instant::now(),
        );
        let _ = DocumentController::opened(&mut app.application, doc_id, 4, 10_000);
        let now = Instant::now();
        app.status.first_page_ready = true;
        app.tools.sidebar_thumbnail_window = Some((0, 2));
        app.thumbnail_images
            .insert(doc_id, 0, RenderKind::Thumbnail, Image::default(), 64);
        app.thumbnail_attempts.insert(
            (doc_id, 1),
            ThumbnailAttempt {
                last_attempt: now,
                attempts: 1,
            },
        );
        app.thumbnail_attempts.insert(
            (doc_id, 2),
            ThumbnailAttempt {
                last_attempt: now,
                attempts: 1,
            },
        );

        // Pages 1 and 2 are queued/pending -> keeps pump active.
        assert!(app.has_pending_thumbnail_work());
        assert!(app.pump_requires_active(now));

        // Exhaust retries on page 1 and mark page 2 failed -> pump becomes idle.
        app.thumbnail_attempts.insert(
            (doc_id, 1),
            ThumbnailAttempt {
                last_attempt: now,
                attempts: MAX_THUMBNAIL_RETRY_ATTEMPTS,
            },
        );
        app.failed_thumbnails.insert((doc_id, 2));
        assert!(!app.has_pending_thumbnail_work());
        assert!(!app.pump_requires_active(now));
    }
}
