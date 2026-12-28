mod caches;
mod sessions;
#[cfg(test)]
mod tests;

pub(crate) use caches::{
    adaptive_cache_budget, fit_bitmap_to_budget, ActiveStrokeStamp, CommittedOverlayCache,
    TextGeometryCache, UiImageCache, ERASER_RADII,
};
pub(crate) use sessions::{
    next_crop_preview_request_id, next_print_preview_request_id, DrawingSession, DrawingTool,
    NormalizedPoint, PrintSession, SearchSession, ToolsSession, CROP_PREVIEW_MAX_EDGE,
    PRINT_PREVIEW_MAX_EDGE,
};
#[cfg(test)]
pub(crate) use sessions::{
    PrintPreviewState, CROP_PREVIEW_REQUEST_MASK, PRINT_PREVIEW_REQUEST_MASK,
};

use super::ui::{normalize_viewing_mode, THUMB_IMAGE_BUDGET};
use crate::application::{
    Application, TabDocumentLayout, ToolController, UpdateController, ViewState,
};
use crate::infrastructure::platform::{InstalledPrinter, PlatformFileWatcher};
use crate::infrastructure::{LazyToolWorker, OutlineNode};
use barepdf_core::{
    ContinuousLayout, DocumentId, PageIndex, PdfError, RequestId, Rotation, SecretPassword,
    TextSelection, UserPreferences, ViewingMode, WindowMode, ZoomFactor, ZoomMode,
};
use barepdf_render::{RenderGeneration, RenderKind};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) const THUMBNAIL_RETRY_COOLDOWN: Duration = Duration::from_millis(300);
pub(crate) const MAX_THUMBNAIL_RETRY_ATTEMPTS: u8 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ThumbnailAttempt {
    pub(crate) last_attempt: Instant,
    pub(crate) attempts: u8,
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
pub(crate) struct InFlightFlags(u8);

impl InFlightFlags {
    const DIMENSIONS_REQUEST: u8 = 1 << 0;
    const OUTLINE_REQUESTED: u8 = 1 << 1;
    const PRINTER_ENUM: u8 = 1 << 2;
    const ANNOTATION_SAVE: u8 = 1 << 3;

    const fn get(self, mask: u8) -> bool {
        (self.0 & mask) != 0
    }

    fn set(&mut self, mask: u8, value: bool) {
        if value {
            self.0 |= mask;
        } else {
            self.0 &= !mask;
        }
    }

    #[must_use]
    pub(crate) const fn dimensions_request(self) -> bool {
        self.get(Self::DIMENSIONS_REQUEST)
    }

    pub(crate) fn set_dimensions_request(&mut self, value: bool) {
        self.set(Self::DIMENSIONS_REQUEST, value);
    }

    #[must_use]
    pub(crate) const fn outline_requested(self) -> bool {
        self.get(Self::OUTLINE_REQUESTED)
    }

    pub(crate) fn set_outline_requested(&mut self, value: bool) {
        self.set(Self::OUTLINE_REQUESTED, value);
    }

    #[must_use]
    pub(crate) const fn printer_enum(self) -> bool {
        self.get(Self::PRINTER_ENUM)
    }

    pub(crate) fn set_printer_enum(&mut self, value: bool) {
        self.set(Self::PRINTER_ENUM, value);
    }

    #[must_use]
    pub(crate) const fn annotation_save(self) -> bool {
        self.get(Self::ANNOTATION_SAVE)
    }

    pub(crate) fn set_annotation_save(&mut self, value: bool) {
        self.set(Self::ANNOTATION_SAVE, value);
    }
}

#[derive(Clone, PartialEq)]
pub(crate) struct LayoutKey {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) zoom_mode: ZoomMode,
    pub(crate) rotation: Rotation,
    pub(crate) dimensions_revision: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ThumbnailRequestMeta {
    pub(crate) generation: RenderGeneration,
    pub(crate) document_id: DocumentId,
    pub(crate) page_index: PageIndex,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CacheTrimKey {
    pub(crate) document_id: DocumentId,
    pub(crate) keep_start: u32,
    pub(crate) keep_end: u32,
    pub(crate) evict_inactive_documents: bool,
}

#[derive(Clone)]
pub(crate) struct FlatOutlineEntry {
    pub(crate) path: Vec<usize>,
    pub(crate) page_index: Option<PageIndex>,
    pub(crate) has_children: bool,
}

pub(crate) struct AppState {
    pub(crate) application: Application,
    fallback_view: ViewState,
    fallback_layout: TabDocumentLayout,
    pub(crate) previous_page: Option<PageIndex>,
    pub(crate) viewing_mode: ViewingMode,
    pub(crate) in_flight: InFlightFlags,
    pub(crate) layout: ContinuousLayout,
    pub(crate) layout_key: Option<LayoutKey>,
    pub(crate) visible_page_indices: Vec<PageIndex>,
    pub(crate) generation: RenderGeneration,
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
    pub(crate) expanded_outline: HashSet<Vec<usize>>,
    pub(crate) flat_outline: Vec<FlatOutlineEntry>,
    pub(crate) page_images: UiImageCache,
    pub(crate) thumbnail_images: UiImageCache,
    pub(crate) failed_pages: HashSet<(DocumentId, PageIndex)>,
    pub(crate) failed_thumbnails: HashSet<(DocumentId, PageIndex)>,
    pub(crate) thumbnail_attempts: HashMap<(DocumentId, PageIndex), ThumbnailAttempt>,
    pub(crate) thumbnail_request_pages: HashMap<RequestId, ThumbnailRequestMeta>,
    pub(crate) budget_evicted_pages: HashSet<(DocumentId, PageIndex)>,
    pub(crate) last_trimmed_cache: Option<CacheTrimKey>,
    pub(crate) update: UpdateController,
    pub(crate) search: SearchSession,
    pub(crate) print: PrintSession,
    pub(crate) tools: ToolsSession,
    pub(crate) tool_controller: ToolController,
    pub(crate) drawing: DrawingSession,
    pub(crate) pending_close_tab_id: Option<barepdf_core::DocumentId>,
    pending_document_passwords: HashMap<DocumentId, SecretPassword>,
    document_passwords: HashMap<DocumentId, SecretPassword>,
    background_io_sender: std::sync::mpsc::SyncSender<BackgroundUiEvent>,
    background_io_receiver: std::sync::mpsc::Receiver<BackgroundUiEvent>,
    background_io_in_flight: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    background_io_pool: Option<BackgroundIoPool>,
    pub(crate) kinetic_scroll: KineticScrollState,
    pub(crate) file_watcher: Option<PlatformFileWatcher>,
    file_change_sender: std::sync::mpsc::SyncSender<PathBuf>,
    file_change_receiver: std::sync::mpsc::Receiver<PathBuf>,
    pump_active_until: Option<Instant>,
    pump_wake_requested: Arc<AtomicBool>,
}

impl AppState {
    pub(crate) fn new(mut preferences: UserPreferences) -> Self {
        preferences.viewing_mode = normalize_viewing_mode(preferences.viewing_mode);
        let initial_zoom = match preferences.zoom_mode {
            ZoomMode::Custom(factor) => factor,
            _ => ZoomFactor::default(),
        };
        let fallback_view = ViewState {
            zoom_mode: preferences.zoom_mode,
            zoom_factor: initial_zoom,
            ..ViewState::default()
        };
        let (background_io_sender, background_io_receiver) = std::sync::mpsc::sync_channel(64);
        let (file_change_sender, file_change_receiver) = std::sync::mpsc::sync_channel(16);
        Self {
            application: Application::default(),
            fallback_view,
            fallback_layout: TabDocumentLayout::default(),
            previous_page: None,
            viewing_mode: preferences.viewing_mode,
            in_flight: InFlightFlags::default(),
            layout: ContinuousLayout::default(),
            layout_key: None,
            visible_page_indices: Vec::new(),
            generation: RenderGeneration::INITIAL,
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
            tool_controller: ToolController::new(Box::new(LazyToolWorker::new())),
            drawing: DrawingSession::default(),
            pending_close_tab_id: None,
            pending_document_passwords: HashMap::new(),
            document_passwords: HashMap::new(),
            background_io_sender,
            background_io_receiver,
            background_io_in_flight: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            background_io_pool: None,
            kinetic_scroll: KineticScrollState::default(),
            file_watcher: None,
            file_change_sender,
            file_change_receiver,
            pump_active_until: None,
            pump_wake_requested: Arc::new(AtomicBool::new(false)),
        }
    }

    fn active_view(&self) -> &ViewState {
        self.application
            .tabs
            .active()
            .map_or(&self.fallback_view, |tab| &tab.view)
    }

    fn active_view_mut(&mut self) -> &mut ViewState {
        self.application
            .tabs
            .active_mut()
            .map_or(&mut self.fallback_view, |tab| &mut tab.view)
    }

    fn active_layout(&self) -> &TabDocumentLayout {
        self.application
            .tabs
            .active()
            .map_or(&self.fallback_layout, |tab| &tab.layout)
    }

    fn active_layout_mut(&mut self) -> &mut TabDocumentLayout {
        self.application
            .tabs
            .active_mut()
            .map_or(&mut self.fallback_layout, |tab| &mut tab.layout)
    }

    #[must_use]
    pub(crate) fn current_page(&self) -> PageIndex {
        self.active_view().current_page
    }

    pub(crate) fn set_current_page(&mut self, page: PageIndex) {
        self.active_view_mut().current_page = page;
    }

    #[must_use]
    pub(crate) fn zoom_mode(&self) -> ZoomMode {
        self.active_view().zoom_mode
    }

    pub(crate) fn set_zoom_mode(&mut self, mode: ZoomMode) {
        self.active_view_mut().zoom_mode = mode;
    }

    #[must_use]
    pub(crate) fn zoom_factor(&self) -> ZoomFactor {
        self.active_view().zoom_factor
    }

    pub(crate) fn set_zoom_factor(&mut self, factor: ZoomFactor) {
        self.active_view_mut().zoom_factor = factor;
    }

    #[must_use]
    pub(crate) fn rotation(&self) -> Rotation {
        self.active_view().rotation
    }

    pub(crate) fn set_rotation(&mut self, rotation: Rotation) {
        self.active_view_mut().rotation = rotation;
    }

    #[must_use]
    pub(crate) fn first_page_dimensions(&self) -> (f32, f32) {
        self.active_layout().first_page_dimensions
    }

    pub(crate) fn set_first_page_dimensions(&mut self, dimensions: (f32, f32)) {
        self.active_layout_mut().first_page_dimensions = dimensions;
    }

    #[must_use]
    pub(crate) fn page_dimensions(&self) -> &Arc<Vec<(f32, f32)>> {
        &self.active_layout().page_dimensions
    }

    pub(crate) fn page_dimensions_mut(&mut self) -> &mut Arc<Vec<(f32, f32)>> {
        &mut self.active_layout_mut().page_dimensions
    }

    pub(crate) fn set_page_dimensions(&mut self, dimensions: Arc<Vec<(f32, f32)>>) {
        self.active_layout_mut().page_dimensions = dimensions;
    }

    #[must_use]
    pub(crate) fn dimensions_revision(&self) -> u64 {
        self.active_layout().dimensions_revision
    }

    pub(crate) fn bump_dimensions_revision(&mut self) {
        let layout = self.active_layout_mut();
        layout.dimensions_revision = layout.dimensions_revision.saturating_add(1);
    }

    #[must_use]
    pub(crate) fn next_dimensions_start(&self) -> u32 {
        self.active_layout().next_dimensions_start
    }

    pub(crate) fn set_next_dimensions_start(&mut self, start: u32) {
        self.active_layout_mut().next_dimensions_start = start;
    }

    #[must_use]
    pub(crate) fn outline(&self) -> &Arc<Vec<OutlineNode>> {
        &self.active_layout().outline
    }

    pub(crate) fn set_outline(&mut self, outline: Arc<Vec<OutlineNode>>) {
        self.active_layout_mut().outline = outline;
    }

    pub(crate) fn activate_drawing_tool(&mut self, tool: DrawingTool) {
        self.drawing.activate_drawing_tool(tool);
    }

    pub(crate) fn try_recv_file_change(&self) -> Option<PathBuf> {
        self.file_change_receiver.try_recv().ok()
    }

    #[cfg(test)]
    pub(crate) fn notify_file_changed(&mut self, path: PathBuf) {
        if let Err(err) = self.file_change_sender.try_send(path) {
            tracing::debug!(error = %err, "dropped test file change notification");
        }
        self.wake_pump();
    }

    pub(crate) fn start_file_watcher(&mut self, path: &std::path::Path) {
        if path.is_file() {
            let tx = self.file_change_sender.clone();
            if let Ok(watcher) = PlatformFileWatcher::with_callback(
                path,
                std::time::Duration::from_millis(150),
                move |event| {
                    if let Err(err) = tx.try_send(event.path().clone()) {
                        tracing::debug!(error = %err, "dropped file watcher event");
                    }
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

    pub(crate) fn spawn_background_io<F>(&mut self, task: F) -> bool
    where
        F: FnOnce() -> BackgroundUiEvent + Send + 'static,
    {
        if self.background_io_pool.is_none() {
            self.background_io_pool =
                BackgroundIoPool::spawn(&self.background_io_sender, &self.background_io_in_flight);
        }
        let Some(pool) = self.background_io_pool.as_ref() else {
            tracing::warn!("background I/O pool unavailable; task dropped");
            return false;
        };
        self.background_io_in_flight
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        if pool.try_send(Box::new(task)) {
            self.wake_pump();
            true
        } else {
            self.background_io_in_flight
                .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
            tracing::warn!("background I/O queue full or closed; task dropped");
            false
        }
    }

    pub(crate) fn request_background_io_shutdown(&mut self) {
        if let Some(pool) = self.background_io_pool.as_mut() {
            pool.request_shutdown();
        }
    }

    pub(crate) fn shutdown_background_io_until(&mut self, deadline: Instant) -> bool {
        let Some(mut pool) = self.background_io_pool.take() else {
            return true;
        };
        pool.shutdown_until(deadline)
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn background_io_panicked(&self) -> bool {
        self.background_io_pool
            .as_ref()
            .is_some_and(BackgroundIoPool::has_panicked_worker)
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
        self.application.tabs.tabs().iter().any(|tab| {
            tab.document
                .active
                .as_ref()
                .is_some_and(|doc| doc.id() == document_id)
        })
    }

    pub(crate) fn page_count(&self) -> u32 {
        self.application
            .ready_document()
            .map_or(0, |document| document.page_count().get())
    }

    pub(crate) fn wake_pump(&mut self) {
        self.pump_active_until = Some(Instant::now() + Duration::from_millis(500));
        self.pump_wake_requested.store(true, Ordering::Release);
        super::event_pump::wake_tick_timer();
    }

    #[must_use]
    pub(crate) fn take_pump_wake_requested(&self) -> bool {
        self.pump_wake_requested.swap(false, Ordering::AcqRel)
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
                let Some(page_index) = PageIndex::checked_new(page) else {
                    return false;
                };
                !self
                    .thumbnail_images
                    .contains_key(document_id, page, RenderKind::Thumbnail)
                    && !self.failed_thumbnails.contains(&(document_id, page_index))
                    && self
                        .thumbnail_attempts
                        .get(&(document_id, page_index))
                        .is_some_and(|attempt| attempt.attempts < MAX_THUMBNAIL_RETRY_ATTEMPTS)
            })
        };
        (self.status.first_page_ready && range_has_pending(self.tools.sidebar_thumbnail_window))
            || range_has_pending(self.tools.tool_thumbnail_window)
    }

    pub(crate) fn pump_requires_active(&self, now: Instant) -> bool {
        self.kinetic_scroll.active
            || self.update.is_busy()
            || self.tool_controller.is_busy()
            || self
                .background_io_in_flight
                .load(std::sync::atomic::Ordering::Acquire)
                > 0
            || self.in_flight.dimensions_request()
            || self.resize_changed_at.is_some()
            || self.active_document().is_some_and(|document| {
                self.visible_page_indices.iter().any(|&page| {
                    !self
                        .page_images
                        .contains_key(document, page.get(), RenderKind::Page)
                        && !self.failed_pages.contains(&(document, page))
                        && !self.budget_evicted_pages.contains(&(document, page))
                })
            })
            || self.has_pending_thumbnail_work()
            || self.application.pending_path().is_some()
            || self
                .last_user_scroll_at
                .is_some_and(|started| now.duration_since(started) < super::ui::SCROLL_IDLE_DELAY)
            || self
                .pump_active_until
                .is_some_and(|deadline| now < deadline)
    }

    pub(crate) fn request_presentation_mode(&mut self) -> bool {
        if self.window_mode == WindowMode::Presentation {
            false
        } else {
            self.window_mode = WindowMode::Presentation;
            true
        }
    }

    pub(crate) fn request_exit_special_mode(&mut self) -> bool {
        if self.window_mode == WindowMode::Normal {
            false
        } else {
            self.window_mode = WindowMode::Normal;
            true
        }
    }

    pub(crate) fn request_toggle_fullscreen(&mut self) -> WindowMode {
        self.window_mode = match self.window_mode {
            WindowMode::Normal => WindowMode::FullScreen,
            WindowMode::FullScreen | WindowMode::Presentation => WindowMode::Normal,
        };
        self.window_mode
    }

    pub(crate) fn restore_active_tab_layout(&mut self) {
        let outline_len = self.outline().len();
        self.in_flight.set_outline_requested(outline_len > 0);
        self.expanded_outline.clear();
        for index in 0..outline_len {
            if !self.outline()[index].children.is_empty() {
                self.expanded_outline.insert(vec![index]);
            }
        }
        self.flat_outline.clear();
    }

    pub(crate) fn capture_active_tab_view(
        &mut self,
        scroll_y: f32,
        sidebar_visible: bool,
        sidebar_tab: barepdf_core::SidebarTab,
    ) {
        if let Some(tab) = self.application.tabs.active_mut() {
            tab.view.scroll_y = scroll_y;
            tab.view.sidebar_visible = sidebar_visible;
            tab.view.sidebar_tab = sidebar_tab;
        }
    }

    pub(crate) fn apply_active_tab_view(&mut self) -> Option<crate::application::ViewState> {
        let view = self.application.tabs.active()?.view.clone();
        self.update_cache_budget_for_zoom(view.zoom_factor);
        self.last_scroll_y = view.scroll_y;
        self.restore_active_tab_layout();
        Some(view)
    }
}

impl Drop for AppState {
    fn drop(&mut self) {
        self.clear_all_document_passwords();
        self.background_io_pool.take();
    }
}

const BACKGROUND_IO_WORKERS: usize = 2;
const BACKGROUND_IO_QUEUE_CAPACITY: usize = 64;
const BACKGROUND_IO_DROP_BUDGET: Duration = Duration::from_millis(500);

type BackgroundIoJob = Box<dyn FnOnce() -> BackgroundUiEvent + Send + 'static>;

struct WorkerDoneGuard(crossbeam_channel::Sender<()>);

impl Drop for WorkerDoneGuard {
    fn drop(&mut self) {
        let _ = self.0.try_send(());
    }
}

struct BackgroundIoPool {
    sender: Option<crossbeam_channel::Sender<BackgroundIoJob>>,
    done_receiver: crossbeam_channel::Receiver<()>,
    handles: Vec<std::thread::JoinHandle<()>>,
    worker_panicked: Arc<AtomicBool>,
}

impl BackgroundIoPool {
    fn spawn(
        event_sender: &std::sync::mpsc::SyncSender<BackgroundUiEvent>,
        in_flight: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) -> Option<Self> {
        let (job_sender, job_receiver) =
            crossbeam_channel::bounded::<BackgroundIoJob>(BACKGROUND_IO_QUEUE_CAPACITY);
        let (done_sender, done_receiver) = crossbeam_channel::bounded::<()>(BACKGROUND_IO_WORKERS);
        let worker_panicked = Arc::new(AtomicBool::new(false));
        let mut handles = Vec::with_capacity(BACKGROUND_IO_WORKERS);
        for index in 0..BACKGROUND_IO_WORKERS {
            let rx = job_receiver.clone();
            let tx = event_sender.clone();
            let counter = in_flight.clone();
            let panicked = worker_panicked.clone();
            let done_tx = done_sender.clone();
            match std::thread::Builder::new()
                .name(format!("barepdf-bg-io-{index}"))
                .spawn(move || {
                    let _done_guard = WorkerDoneGuard(done_tx);
                    while let Ok(task) = rx.recv() {
                        let _guard = BackgroundIoGuard(counter.clone());
                        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(task)) {
                            Ok(event) => {
                                if let Err(err) = tx.try_send(event) {
                                    tracing::warn!(
                                        error = %err,
                                        "dropped background I/O result event"
                                    );
                                }
                            }
                            Err(_) => {
                                panicked.store(true, Ordering::Release);
                                tracing::error!(
                                    worker = index,
                                    "background I/O worker task panicked; stopping worker"
                                );
                                break;
                            }
                        }
                    }
                }) {
                Ok(handle) => handles.push(handle),
                Err(error) => {
                    tracing::warn!(%error, worker = index, "failed to spawn background I/O worker");
                }
            }
        }
        if handles.is_empty() {
            return None;
        }
        Some(Self {
            sender: Some(job_sender),
            done_receiver,
            handles,
            worker_panicked,
        })
    }

    fn has_panicked_worker(&self) -> bool {
        self.worker_panicked.load(Ordering::Acquire)
    }

    fn try_send(&self, job: BackgroundIoJob) -> bool {
        self.sender
            .as_ref()
            .is_some_and(|sender| sender.try_send(job).is_ok())
    }

    fn request_shutdown(&mut self) {
        self.sender.take();
    }

    fn shutdown_until(&mut self, deadline: Instant) -> bool {
        self.request_shutdown();
        if self.handles.is_empty() {
            return true;
        }
        let mut remaining = self.handles.len();
        while remaining > 0 {
            let timeout = deadline.saturating_duration_since(Instant::now());
            match self.done_receiver.recv_timeout(timeout) {
                Ok(()) => {
                    remaining -= 1;
                }
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    tracing::warn!(
                        remaining_workers = remaining,
                        panicked = self.has_panicked_worker(),
                        "background I/O pool did not drain before shutdown deadline"
                    );
                    self.handles.clear();
                    return false;
                }
            }
        }
        for handle in self.handles.drain(..) {
            let _ = handle.join();
        }
        true
    }
}

impl Drop for BackgroundIoPool {
    fn drop(&mut self) {
        let _ = self.shutdown_until(Instant::now() + BACKGROUND_IO_DROP_BUDGET);
    }
}

#[derive(Debug)]
pub(crate) enum BackgroundUiEvent {
    PrintersEnumerated(Vec<InstalledPrinter>),
    AnnotationsSaved {
        doc_id: DocumentId,
        output_path: PathBuf,
        result: Result<(), PdfError>,
    },
    SignatureImageDecoded {
        result: Result<(u32, u32, Vec<u8>), String>,
    },
    ThemeExported {
        lang: barepdf_i18n::ResolvedLanguage,
        ok: bool,
    },
    ThemeFileRead {
        lang: barepdf_i18n::ResolvedLanguage,
        raw: Option<String>,
        preferences_path: PathBuf,
    },
    CompressSourceSizeReady {
        token: u64,
        size_text: String,
    },
    WelcomeDocumentReady(Option<PathBuf>),
}

struct BackgroundIoGuard(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Drop for BackgroundIoGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}
