use crate::infrastructure::platform::InstalledPrinter;
use barepdf_core::{DocumentId, PageCount, PageIndex, RequestId};
use barepdf_render::RenderGeneration;
use std::collections::HashMap;
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use super::caches::{CommittedOverlayCache, PageOverlayCache};

pub(crate) const PRINT_PREVIEW_REQUEST_MASK: u64 = 1 << 63;
pub(crate) const PRINT_PREVIEW_MAX_EDGE: u32 = 960;
static PRINT_PREVIEW_REQUEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);
const PRINT_PREVIEW_FALLBACK_ID: RequestId =
    RequestId::from_non_zero(NonZeroU64::MIN.saturating_add(PRINT_PREVIEW_REQUEST_MASK - 1));

pub(crate) const CROP_PREVIEW_REQUEST_MASK: u64 = 1 << 62;
pub(crate) const CROP_PREVIEW_MAX_EDGE: u32 = 960;
static CROP_PREVIEW_REQUEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);
const CROP_PREVIEW_FALLBACK_ID: RequestId =
    RequestId::from_non_zero(NonZeroU64::MIN.saturating_add(CROP_PREVIEW_REQUEST_MASK - 1));

#[must_use]
pub(crate) fn next_print_preview_request_id() -> RequestId {
    let sequence = PRINT_PREVIEW_REQUEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    RequestId::new(PRINT_PREVIEW_REQUEST_MASK | (sequence & !PRINT_PREVIEW_REQUEST_MASK).max(1))
        .unwrap_or(PRINT_PREVIEW_FALLBACK_ID)
}

#[must_use]
pub(crate) fn next_crop_preview_request_id() -> RequestId {
    let sequence = CROP_PREVIEW_REQUEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let reserved_masks = PRINT_PREVIEW_REQUEST_MASK | CROP_PREVIEW_REQUEST_MASK;
    RequestId::new(CROP_PREVIEW_REQUEST_MASK | (sequence & !reserved_masks).max(1))
        .unwrap_or(CROP_PREVIEW_FALLBACK_ID)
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
    pub(crate) generation: RenderGeneration,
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
            generation: RenderGeneration::new(0),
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
        generation: RenderGeneration,
        page_count: PageCount,
        page_index: PageIndex,
    ) {
        self.open = true;
        self.document_id = Some(document_id);
        self.generation = generation;
        self.page_count = page_count;
        let clamped_page = page_index.get().min(page_count.get() - 1);
        self.page_index = PageIndex::clamped_from_raw(clamped_page);
        self.preview_pages = (0..page_count.get())
            .map(PageIndex::clamped_from_raw)
            .collect();
        self.preview_index = usize::try_from(clamped_page).unwrap_or(0);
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
        generation: RenderGeneration,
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
    pub(crate) generation: RenderGeneration,
    pub(crate) page_index: PageIndex,
    pub(crate) pending: Option<PendingPreviewRender>,
    pub(crate) failed: bool,
}

impl Default for CropPreviewState {
    fn default() -> Self {
        Self {
            active: false,
            document_id: None,
            generation: RenderGeneration::new(0),
            page_index: PageIndex::zero(),
            pending: None,
            failed: false,
        }
    }
}

impl CropPreviewState {
    pub(crate) fn open(
        &mut self,
        document_id: DocumentId,
        generation: RenderGeneration,
        page_index: PageIndex,
    ) {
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
        generation: RenderGeneration,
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
        self.generation = RenderGeneration::new(0);
        self.page_index = PageIndex::zero();
        self.pending = None;
        self.failed = false;
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum DrawingTool {
    #[default]
    Pan,
    Pen,
    Eraser,
    Typewriter,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct NormalizedPoint {
    pub(crate) x: f32,
    pub(crate) y: f32,
}

impl NormalizedPoint {
    #[must_use]
    pub(crate) const fn clamped(x: f32, y: f32) -> Self {
        Self {
            x: x.clamp(0.0, 1.0),
            y: y.clamp(0.0, 1.0),
        }
    }

    #[must_use]
    pub(crate) const fn as_tuple(self) -> (f32, f32) {
        (self.x, self.y)
    }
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
    pub(crate) cached_printers: Vec<InstalledPrinter>,
    pub(crate) print_preview: PrintPreviewState,
}

pub(crate) struct ToolsSession {
    pub(crate) tools_merge_files: Vec<PathBuf>,
    pub(crate) tools_source_path: Option<PathBuf>,
    pub(crate) tool_password_source: Option<PathBuf>,
    pub(crate) tool_source_token: u64,
    pub(crate) next_tool_job_id: u64,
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
    pub(crate) active_tool: DrawingTool,
    pub(crate) drawing_eraser_size_index: usize,
    pub(crate) drawing_toolbar_at_bottom: bool,
    pub(crate) last_eraser_point: Option<(barepdf_core::PageIndex, NormalizedPoint)>,
    pub(crate) stroke_start_time: Option<std::time::Instant>,
    pub(crate) stroke_start_point: Option<NormalizedPoint>,
    pub(crate) annotation_history: HashMap<DocumentId, barepdf_core::AnnotationHistory>,
    pub(crate) committed_overlay_cache: Option<CommittedOverlayCache>,
    pub(crate) page_overlay_cache: PageOverlayCache,
    pub(crate) sign_pad_strokes: Vec<Vec<barepdf_core::NormalizedPoint>>,
    pub(crate) sign_pad_active_stroke: Option<Vec<barepdf_core::NormalizedPoint>>,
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
            active_tool: DrawingTool::Pan,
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
        self.active_tool = tool;
    }

    #[must_use]
    pub(crate) fn is_pan(&self) -> bool {
        self.active_tool == DrawingTool::Pan
    }

    #[must_use]
    pub(crate) fn is_eraser(&self) -> bool {
        self.active_tool == DrawingTool::Eraser
    }

    #[must_use]
    pub(crate) fn is_typewriter(&self) -> bool {
        self.active_tool == DrawingTool::Typewriter
    }
}
