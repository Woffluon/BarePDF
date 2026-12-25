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
use crate::application::{Application, DocumentController, ToolController, UpdateController};
use crate::infrastructure::platform::{InstalledPrinter, PlatformFileWatcher};
use crate::infrastructure::OutlineNode;
use barepdf_core::{
    ContinuousLayout, DocumentId, PageIndex, RequestId, Rotation, SecretPassword, TextSelection,
    UserPreferences, ViewingMode, WindowMode, ZoomFactor, ZoomMode,
};
use barepdf_render::RenderKind;
use slint::Timer;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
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

#[derive(Clone)]
pub(crate) struct FlatOutlineEntry {
    pub(crate) path: Vec<usize>,
    pub(crate) page_index: Option<u32>,
    pub(crate) has_children: bool,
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
        let (background_io_sender, background_io_receiver) = std::sync::mpsc::sync_channel(64);
        let (file_change_sender, file_change_receiver) = std::sync::mpsc::sync_channel(16);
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
            tool_controller: ToolController::default(),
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
                Some(crate::application::DocumentState::Ready(doc)) => doc.id() == document_id,
                Some(
                    crate::application::DocumentState::Opening { active, .. }
                    | crate::application::DocumentState::PasswordRequired { active, .. }
                    | crate::application::DocumentState::Failed { active, .. },
                ) => active.as_ref().is_some_and(|doc| doc.id() == document_id),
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
            || self.tool_controller.is_busy()
            || self
                .background_io_in_flight
                .load(std::sync::atomic::Ordering::Acquire)
                > 0
            || self.in_flight.dimensions_request()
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
        self.in_flight
            .set_outline_requested(!self.outline.is_empty());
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
        sidebar_tab: barepdf_core::SidebarTab,
    ) {
        let view = crate::application::ViewState {
            current_page: PageIndex::clamped_from_raw(self.current_page),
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
        self.background_io_pool.take();
    }
}

const BACKGROUND_IO_WORKERS: usize = 2;
const BACKGROUND_IO_QUEUE_CAPACITY: usize = 64;

type BackgroundIoJob = Box<dyn FnOnce() -> BackgroundUiEvent + Send + 'static>;

struct BackgroundIoPool {
    sender: Option<crossbeam_channel::Sender<BackgroundIoJob>>,
    handles: Vec<std::thread::JoinHandle<()>>,
}

impl BackgroundIoPool {
    fn spawn(
        event_sender: &std::sync::mpsc::SyncSender<BackgroundUiEvent>,
        in_flight: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) -> Option<Self> {
        let (job_sender, job_receiver) =
            crossbeam_channel::bounded::<BackgroundIoJob>(BACKGROUND_IO_QUEUE_CAPACITY);
        let mut handles = Vec::with_capacity(BACKGROUND_IO_WORKERS);
        for index in 0..BACKGROUND_IO_WORKERS {
            let rx = job_receiver.clone();
            let tx = event_sender.clone();
            let counter = in_flight.clone();
            match std::thread::Builder::new()
                .name(format!("barepdf-bg-io-{index}"))
                .spawn(move || {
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
                                tracing::error!("background I/O worker task panicked");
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
            handles,
        })
    }

    fn try_send(&self, job: BackgroundIoJob) -> bool {
        self.sender
            .as_ref()
            .is_some_and(|sender| sender.try_send(job).is_ok())
    }
}

impl Drop for BackgroundIoPool {
    fn drop(&mut self) {
        self.sender.take();
        for handle in self.handles.drain(..) {
            let _ = handle.join();
        }
    }
}

#[derive(Debug)]
pub(crate) enum BackgroundUiEvent {
    PrintersEnumerated(Vec<InstalledPrinter>),
    AnnotationsSaved {
        doc_id: DocumentId,
        output_path: PathBuf,
        result: Result<(), String>,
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
