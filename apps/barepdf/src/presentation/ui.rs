#![allow(
    clippy::bool_to_int_with_if,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::map_unwrap_or,
    clippy::redundant_closure_for_method_calls,
    clippy::semicolon_if_nothing_returned,
    clippy::too_many_lines,
    clippy::uninlined_format_args,
    clippy::unchecked_time_subtraction,
    unused_must_use
)]

use crate::app_error::AppError;
use crate::application::{
    DocumentController, OpenTab, OpenTransition, PrintController, RenderController,
};
use crate::diagnostics::{self, DiagnosticEvent};
use crate::infrastructure::{
    default_config_path, load, save_to_file, start_update_worker, CURRENT_VERSION,
};

use barepdf_core::{
    ContinuousLayout, DocumentId, DocumentSession, PageIndex, PdfError, RequestId, SecretPassword,
    ThemeMode, UserPreferences, ViewingMode, WindowMode, ZoomFactor, ZoomMode, MAX_DOCUMENT_PAGES,
    MAX_OPEN_TABS, MAX_OUTLINE_DEPTH, MAX_OUTLINE_ITEMS,
};
use barepdf_i18n::{Language, ResolvedLanguage};
use barepdf_pdf::{OutlineNode, PdfiumEngine};
use barepdf_platform_windows::{
    ask_yes_no, detect_total_ram_mb, install_file_drop, reduce_visual_effects, show_fatal_error,
    system_ui_lcid, WindowsClipboard, WindowsFileDialogs,
};
use barepdf_render::{
    Priority, RenderCommand, RenderError, RenderEvent, RenderJob, RenderKind, RenderScheduler,
    SystemHardwareProfile,
};
use barepdf_ui::{AppWindow, OutlineItem, RecentFileItem, SelectionBox, ThemeTokens};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{
    ComponentHandle, Image, LogicalSize, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString,
    Timer, VecModel,
};
use std::cell::RefCell;
use std::collections::HashSet;
use std::env;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, OnceLock};
use std::time::{Duration, Instant};

#[allow(dead_code)]
pub(crate) const RAW_BITMAP_BUDGET: usize = 64 * 1024 * 1024;
pub(crate) const UI_IMAGE_CACHE_BUDGET: usize = 64 * 1024 * 1024;
pub(crate) const PAGE_IMAGE_BUDGET: usize = 32 * 1024 * 1024;
pub(crate) const THUMB_IMAGE_BUDGET: usize = 16 * 1024 * 1024;
const THUMB_ROW_HEIGHT: f32 = 188.0;
const THUMBNAIL_PREFETCH_ROWS: u32 = 2;
const PAGE_GAP: f32 = 14.0;
pub(crate) const SCROLL_IDLE_DELAY: Duration = Duration::from_millis(180);
const PRESENTATION_MAX_RENDER_EDGE: u32 = 2560;
pub(crate) const TEXT_GEOMETRY_BUDGET: usize = 8 * 1024 * 1024;
const WELCOME_DOCUMENT_NAME: &str = "BarePDF Welcome.pdf";
const WELCOME_PDF: &[u8] = include_bytes!("../../../../assets/barepdf-welcome.pdf");

use super::callbacks::{
    clear_document_transients, requeue_print_preview_for_generation, restore_active_view,
    selected_tool_pages, snapshot_active_view,
};
use super::models::{
    apply_rotation_to_dimensions, refresh_page_model, refresh_tab_model, refresh_thumbnail_model,
    refresh_thumbnail_row, refresh_thumbnail_selection, refresh_tool_thumbnail_row,
    refresh_tool_thumbnails, sync_presentation_page_dimensions,
};
use super::state::{
    fit_bitmap_to_budget, next_crop_preview_request_id, AppState, FlatOutlineEntry, LayoutKey,
    ThumbnailAttempt, CROP_PREVIEW_MAX_EDGE, MAX_THUMBNAIL_RETRY_ATTEMPTS,
    THUMBNAIL_RETRY_COOLDOWN,
};
use super::update_ui::{queue_update_check, render_update_ui, startup_update_check_should_run};

pub(crate) fn run() -> Result<(), AppError> {
    let pdf_engine = match PdfiumEngine::new() {
        Ok(engine) => engine,
        Err(error) => {
            show_fatal_error(
                "BarePDF",
                &format!("PDF engine could not be loaded.\n\n{error}"),
            );
            return Err(error.into());
        }
    };

    if cfg!(windows) {
        barepdf_i18n::set_system_language(barepdf_i18n::detect_system_language_from_lcid(
            system_ui_lcid(),
        ));
    }

    let preferences_path = default_config_path();
    let mut preferences = load(&preferences_path);
    if preferences.update_checks_enabled.is_none() {
        let language = preferences.language.resolve();
        preferences.update_checks_enabled = Some(ask_yes_no(
            barepdf_i18n::t(language, "updates.consent.title"),
            barepdf_i18n::t(language, "updates.consent.body"),
        ));
        persist_preferences(&preferences, &preferences_path, None);
    }
    preferences.viewing_mode = normalize_viewing_mode(preferences.viewing_mode);

    let hardware_profile = SystemHardwareProfile::detect_with_platform_ram(detect_total_ram_mb());
    let scheduler = Rc::new(RenderScheduler::spawn_adaptive(
        pdf_engine,
        &hardware_profile,
    ));
    let dialogs = Arc::new(WindowsFileDialogs);
    let clipboard = Arc::new(WindowsClipboard::new());
    let (mut update_worker, update_receiver) = start_update_worker();
    let update_sender = update_worker.command_sender();
    let update_check_canceller = update_worker.check_canceller();
    let window = AppWindow::new()?;
    window.window().set_size(LogicalSize::new(
        preferences.last_window_width.max(760) as f32,
        preferences.last_window_height.max(520) as f32,
    ));

    let state = Rc::new(RefCell::new(AppState::new(preferences)));
    scheduler.set_invert_colors(state.borrow().preferences.invert_colors);
    let print_controller = match PrintController::spawn() {
        Ok(controller) => Some(Rc::new(RefCell::new(controller))),
        Err(error) => {
            diagnostics::warn_redacted(DiagnosticEvent::PrintWorkerStart, &error);
            None
        }
    };
    initialize_window(&window, &state.borrow());
    update_smartboard_scale(&window, None);
    apply_theme(&window, state.borrow().preferences.theme);
    update_ui_strings(&window, state.borrow().preferences.language.resolve());
    refresh_recent_files(&mut state.borrow_mut(), &window);

    super::callbacks::wire_callbacks(
        &window,
        &state,
        &scheduler,
        dialogs,
        clipboard,
        &preferences_path,
        (
            update_sender.clone(),
            update_check_canceller.clone(),
            print_controller.clone(),
        ),
    );
    super::window_chrome::apply_initial_window_state(&window, &state.borrow().preferences);

    {
        let weak = window.as_weak();
        let state_close = state.clone();
        let preferences_path_close = preferences_path.clone();
        window.window().on_close_requested(move || {
            if let Some(window) = weak.upgrade() {
                persist_window_state_before_close(&window, &state_close, &preferences_path_close);
            }
            slint::CloseRequestResponse::HideWindow
        });
    }

    if startup_update_check_should_run(&state.borrow()) {
        queue_update_check(&update_sender, &update_check_canceller, &state, &window);
    }

    let argument = env::args_os().nth(1);
    let has_saved_tabs = !state.borrow().preferences.open_tabs.is_empty();
    let welcome_seen = state.borrow().preferences.welcome_manifesto_seen;
    let should_open_welcome =
        should_open_welcome_document(argument.is_some(), has_saved_tabs, welcome_seen);
    if let Some(argument) = argument {
        let path = PathBuf::from(argument);
        if path.is_file() {
            begin_open(path, None, &state, &scheduler, &window);
        }
    } else if has_saved_tabs {
        let saved_tabs = state.borrow().preferences.open_tabs.clone();
        let active_index = state.borrow().preferences.active_tab_index;
        for session in saved_tabs {
            if session.path.is_file() {
                begin_open(session.path, None, &state, &scheduler, &window);
            }
        }
        let tabs_len = state.borrow().application.tabs.tabs().len();
        if tabs_len > 0 && active_index < tabs_len {
            let tab_id = state.borrow().application.tabs.tabs()[active_index].id;
            state.borrow_mut().application.tabs.activate(tab_id);
            super::models::refresh_tab_model(&state.borrow(), &window);
        }
    } else if should_open_welcome {
        if let Some(path) = ensure_welcome_document() {
            begin_open(path, None, &state, &scheduler, &window);
        }
    }

    let timer = Rc::new(Timer::default());
    state.borrow_mut().attach_pump_timer(timer.clone());
    super::event_pump::start(
        &timer,
        &window,
        &state,
        &scheduler,
        &preferences_path,
        None,
        (update_receiver, print_controller.clone()),
    );
    let run_result = window.run();
    if let Some(controller) = print_controller {
        if let Err(error) = controller.borrow_mut().shutdown() {
            diagnostics::warn_redacted(DiagnosticEvent::PrintShutdown, &error);
        }
    }
    if let Err(error) = scheduler.shutdown() {
        diagnostics::warn_redacted(DiagnosticEvent::RenderShutdown, &error);
    }
    if let Err(error) = update_worker.shutdown() {
        diagnostics::warn_redacted(DiagnosticEvent::UpdaterShutdown, &error);
    }
    run_result?;

    let mut app = state.borrow_mut();
    let (sessions, active_index) = snapshot_sessions(&app);
    app.preferences.open_tabs = sessions;
    app.preferences.active_tab_index = active_index;
    persist_preferences(&app.preferences, &preferences_path, None);
    app.clear_all_document_passwords();
    Ok(())
}

fn persist_window_state_before_close(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    preferences_path: &Path,
) {
    let mut app = state.borrow_mut();
    snapshot_active_view(&mut app, window);
    super::window_chrome::capture_live_window_state(window, &mut app.preferences);
    let (sessions, active_index) = snapshot_sessions(&app);
    app.preferences.open_tabs = sessions;
    app.preferences.active_tab_index = active_index;
    persist_preferences(&app.preferences, preferences_path, None);
}

pub(crate) fn snapshot_sessions(app: &AppState) -> (Vec<DocumentSession>, usize) {
    let active_id = app.application.tabs.active_id();
    let mut active_index = 0;
    let mut sessions = Vec::new();
    for tab in app.application.tabs.tabs() {
        if let Some(path) = &tab.path {
            if Some(tab.id) == active_id {
                active_index = sessions.len();
            }
            let bookmarks = app
                .preferences
                .open_tabs
                .iter()
                .find(|s| &s.path == path)
                .map(|s| s.bookmarks.clone())
                .unwrap_or_default();
            sessions.push(DocumentSession {
                path: path.clone(),
                page_index: tab.view.current_page.get(),
                scroll_y: tab.view.scroll_y,
                zoom_mode: tab.view.zoom_mode,
                bookmarks,
            });
        }
    }
    (sessions, active_index)
}

fn initialize_window(window: &AppWindow, state: &AppState) {
    window.set_paper_tint(state.preferences.paper_tint as i32);
    window.set_sidebar_visible(state.preferences.sidebar_visible);
    window.set_invert_page_colors(state.preferences.invert_colors);

    window.set_command_palette_open(false);
    window.set_command_palette_query(slint::SharedString::from(""));
    let matching = crate::presentation::hud_commands::filter_hud_commands("");
    let titles: Vec<slint::SharedString> = matching
        .iter()
        .map(|c| slint::SharedString::from(c.title))
        .collect();
    let subtitles: Vec<slint::SharedString> = matching
        .iter()
        .map(|c| slint::SharedString::from(c.subtitle))
        .collect();
    window.set_command_palette_titles(slint::ModelRc::new(slint::VecModel::from(titles)));
    window.set_command_palette_subtitles(slint::ModelRc::new(slint::VecModel::from(subtitles)));

    window.set_current_language(language_index(state.preferences.language));
    window.set_view_mode(view_mode_index(state.viewing_mode));
    window.set_view_mode_label(SharedString::from(view_mode_label(
        state.viewing_mode,
        state.preferences.language.resolve(),
    )));
    window.set_status_text(SharedString::from(barepdf_i18n::t(
        state.preferences.language.resolve(),
        "status.ready",
    )));
    window.set_current_version(SharedString::from(CURRENT_VERSION));
    window.set_update_checks_enabled(state.preferences.update_checks_enabled == Some(true));
    window.set_system_reduce_effects(reduce_visual_effects());
    window.set_zoom_mode(zoom_mode_index(state.zoom_mode));
    window.set_zoom_str(SharedString::from(zoom_percentage(state.zoom_factor)));
    window.set_paper_tint(i32::from(state.preferences.paper_tint));
    render_update_ui(window, state);
}

pub(crate) fn install_native_file_drop(
    window: &AppWindow,
) -> Option<std::sync::mpsc::Receiver<Vec<PathBuf>>> {
    let window_handle = window.window().window_handle();
    install_file_drop(window_handle.window_handle().ok()?)
}

#[allow(dead_code)]
pub(crate) fn native_window_handle(window: &AppWindow) -> Option<isize> {
    let window_handle = window.window().window_handle();
    let handle = window_handle.window_handle().ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct ViewportSample {
    minimized: bool,
    raw_window_width: u32,
    raw_window_height: u32,
    raw_viewport_width: f32,
    raw_viewport_height: f32,
    scale_factor: f32,
}

impl ViewportSample {
    fn from_window(window: &AppWindow) -> Self {
        let size = window.window().size();
        Self {
            minimized: super::window_chrome::is_minimized(window),
            raw_window_width: size.width,
            raw_window_height: size.height,
            raw_viewport_width: window.get_pdf_viewport_width(),
            raw_viewport_height: window.get_pdf_viewport_height(),
            scale_factor: window.window().scale_factor(),
        }
    }

    const fn should_skip_viewport_update(self) -> bool {
        self.minimized
            || self.raw_window_width == 0
            || self.raw_window_height == 0
            || !self.raw_viewport_width.is_finite()
            || !self.raw_viewport_height.is_finite()
            || self.raw_viewport_width <= 0.0
            || self.raw_viewport_height <= 0.0
    }
}

fn update_viewport_from_sample(app: &mut AppState, sample: ViewportSample, now: Instant) -> bool {
    if sample.should_skip_viewport_update() {
        return false;
    }
    let width = sample.raw_viewport_width.max(240.0).round() as u32;
    let height = sample.raw_viewport_height.max(240.0).round() as u32;
    let scale = sample.scale_factor.max(0.5);

    if width != app.viewport_width
        || height != app.viewport_height
        || (scale - app.scale_factor).abs() > 0.01
    {
        app.viewport_width = width;
        app.viewport_height = height;
        app.scale_factor = scale;
        app.resize_changed_at = Some(now);
        true
    } else {
        false
    }
}

pub(crate) fn process_view_changes(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &RenderScheduler,
) {
    let sample = ViewportSample::from_window(window);
    let skip_viewport_update = sample.should_skip_viewport_update();
    let thumbnail_scroll = window.get_thumbnail_scroll_y();
    let now = Instant::now();

    let mut app = state.borrow_mut();
    if sample.minimized && app.kinetic_scroll.active {
        app.kinetic_scroll.cancel();
    }
    if app.kinetic_scroll.active {
        app.kinetic_scroll.velocity_y *= 0.94;
        if app.kinetic_scroll.velocity_y.abs() < 0.5 {
            app.kinetic_scroll.cancel();
        } else {
            let kinetic_height = if skip_viewport_update {
                app.viewport_height.max(240)
            } else {
                sample.raw_viewport_height.max(240.0).round() as u32
            };
            let current_scroll = window.get_current_scroll_y();
            let total_height = app.layout.total_height;
            let max_scroll = (kinetic_height as f32 - total_height).min(0.0);
            let new_scroll =
                (current_scroll + app.kinetic_scroll.velocity_y).clamp(max_scroll, 0.0);
            window.set_current_scroll_y(new_scroll);
            if new_scroll == 0.0 || new_scroll == max_scroll {
                app.kinetic_scroll.cancel();
            }
        }
    }
    let scroll = window.get_current_scroll_y();

    if update_viewport_from_sample(&mut app, sample, now) {
        super::window_chrome::sync_window_maximized(window);
    }

    if !skip_viewport_update
        && app
            .resize_changed_at
            .is_some_and(|changed| now.duration_since(changed) >= Duration::from_millis(100))
    {
        app.resize_changed_at = None;
        invalidate_layout_and_render(&mut app, scheduler, window, true);
    }

    if app.viewing_mode == ViewingMode::ContinuousVertical
        && app.page_count() > 0
        && (scroll - app.last_scroll_y).abs() > 12.0
    {
        app.last_scroll_y = scroll;
        app.last_user_scroll_at = Some(now);
        ensure_layout(&mut app);
        let page = app
            .layout
            .primary_page((-scroll).max(0.0), app.viewport_height as f32)
            .get();
        let previous_page = app.current_page;
        app.current_page = page;
        if previous_page != page {
            app.previous_page = Some(previous_page);
        }
        window.set_current_page_str(SharedString::from((page + 1).to_string()));
        request_next_dimensions_batch(&mut app, scheduler);
        let pages = visible_page_indices(&app, window);
        if pages != app.visible_page_indices {
            app.generation = scheduler.bump_generation();
            refresh_generation_bound_views(&mut app, scheduler, window);
        } else if previous_page != page {
            sync_presentation_page_dimensions(&app, window);
            if let Some(document_id) = app.active_document() {
                if !app.text_geometries.contains_key(document_id, page) {
                    let generation = app.generation;
                    send_render_command(
                        &mut app,
                        scheduler,
                        RenderCommand::FetchTextGeometry {
                            document_id,
                            generation,
                            page_index: PageIndex::from_raw(page),
                        },
                    );
                }
            }
        }
        refresh_thumbnail_selection(&mut app, window, previous_page);
    }

    if (thumbnail_scroll - app.last_thumbnail_scroll_y).abs() > THUMB_ROW_HEIGHT * 0.5 {
        app.last_thumbnail_scroll_y = thumbnail_scroll;
        request_visible_thumbnails(&mut app, scheduler, window);
    }

    if window.get_tools_open() {
        let current_tool = window.get_current_tool();
        let current_range = window.get_tools_page_range().to_string();
        if current_range != app.tools.last_tools_page_range {
            app.tools.last_tools_page_range = current_range.clone();
            if (1..=5).contains(&current_tool) {
                refresh_tool_thumbnails(window, &mut app, &current_range);
            }
            if current_tool == 5 {
                let preview_idx = update_crop_preview_metrics(window, &app, &current_range);
                request_crop_preview_render(&mut app, scheduler, window, preview_idx);
            }
        }
        if (1..=6).contains(&current_tool) && app.page_count() > 0 {
            let tool_scroll_y = window.get_tool_thumbnail_scroll_y();
            let first_visible = window.get_tool_thumbnail_first_visible().max(0) as u32;
            let visible_count = window.get_tool_thumbnail_visible_count().max(0) as u32;
            if app.tools.last_tool_thumbnail_visible != Some((first_visible, visible_count))
                || (tool_scroll_y - app.tools.last_tool_thumbnail_scroll_y).abs() > 24.0
            {
                app.tools.last_tool_thumbnail_scroll_y = tool_scroll_y;
                app.tools.last_tool_thumbnail_visible = Some((first_visible, visible_count));
                request_visible_tool_thumbnails(&mut app, scheduler, first_visible, visible_count);
            }
        }
        if (current_tool != 5
            || !tools_source_matches_active_document(&app)
            || app.tools.crop_preview.document_id != app.active_document())
            && (app.tools.crop_preview.active || window.get_crop_preview_has_image())
        {
            reset_crop_preview(&mut app, window);
        }
    } else {
        app.tools.last_tool_thumbnail_visible = None;
        app.tools.last_tool_thumbnail_scroll_y = 0.0;
        if app.tools.crop_preview.active || window.get_crop_preview_has_image() {
            reset_crop_preview(&mut app, window);
        }
    }

    if !window.get_sidebar_visible() || window.get_sidebar_tab() != 0 || app.page_count() == 0 {
        app.tools.sidebar_thumbnail_window = None;
    } else if app.tools.sidebar_thumbnail_window.is_none() && app.status.first_page_ready {
        request_visible_thumbnails(&mut app, scheduler, window);
    }

    ensure_missing_thumbnails_queued(&mut app, scheduler, window, now);

    if app.last_user_scroll_at.is_some() && !user_is_scrolling(app.last_user_scroll_at, now) {
        app.last_user_scroll_at = None;
        let active_pages = app.visible_page_indices.clone();
        trim_caches_to_window(&mut app, scheduler, &active_pages, true);
    }
}

pub(crate) fn invert_rgba_pixels(pixels: &mut [u8]) {
    const MASK: u64 = u64::from_ne_bytes([0xFF, 0xFF, 0xFF, 0x00, 0xFF, 0xFF, 0xFF, 0x00]);
    let (chunks, remainder) = pixels.as_chunks_mut::<8>();
    for chunk in chunks {
        let val = u64::from_ne_bytes(*chunk);
        *chunk = (val ^ MASK).to_ne_bytes();
    }
    let (tail_pixels, _) = remainder.as_chunks_mut::<4>();
    for pixel in tail_pixels {
        pixel[0] ^= 0xFF;
        pixel[1] ^= 0xFF;
        pixel[2] ^= 0xFF;
    }
}

pub(crate) fn handle_render_event(
    event: RenderEvent,
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &RenderScheduler,
    preferences_path: &Path,
) {
    match event {
        RenderEvent::DocumentOpened {
            document_id,
            page_count,
            first_page_dimensions,
        } => {
            let mut app = state.borrow_mut();
            let ready = match DocumentController::opened(
                &mut app.application,
                document_id,
                page_count,
                MAX_DOCUMENT_PAGES,
            ) {
                OpenTransition::Ready(ready) => {
                    app.finalize_opened_document_password(document_id);
                    ready
                }
                OpenTransition::InvalidPageCount => {
                    if app.has_ready_document(document_id) {
                        app.clear_pending_document_password(document_id);
                    } else {
                        app.clear_document_passwords(document_id);
                    }
                    show_banner(
                        window,
                        format!("PDF page count must be between 1 and {MAX_DOCUMENT_PAGES}."),
                        true,
                    );
                    return;
                }
                OpenTransition::Stale => {
                    app.clear_pending_document_password(document_id);
                    return;
                }
            };
            let page_count = ready.page_count().get();
            let path = ready.path().to_path_buf();
            app.start_file_watcher(&path);
            let restored_view = app
                .application
                .tabs
                .active()
                .map(|tab| tab.view.clone())
                .unwrap_or_default();
            app.current_page = restored_view
                .current_page
                .get()
                .min(page_count.saturating_sub(1));
            app.previous_page = None;
            app.first_page_dimensions = first_page_dimensions;
            app.page_dimensions = Arc::new(vec![first_page_dimensions; page_count as usize]);
            app.dimensions_revision += 1;
            app.next_dimensions_start = 1;
            app.in_flight.dimensions_request = false;
            app.layout_key = None;
            let page_dims = Arc::clone(&app.page_dimensions);
            let dims_rev = app.dimensions_revision;
            let next_dims = app.next_dimensions_start;
            if let Some(tab) = app.application.tabs.active_mut() {
                tab.layout = crate::application::TabDocumentLayout {
                    page_dimensions: page_dims,
                    first_page_dimensions,
                    dimensions_revision: dims_rev,
                    next_dimensions_start: next_dims,
                    outline: Arc::new(Vec::new()),
                };
            }
            app.visible_page_indices.clear();
            app.failed_thumbnails.clear();
            app.thumbnail_attempts.clear();
            app.thumbnail_request_pages.clear();
            app.budget_evicted_pages.clear();
            app.last_trimmed_cache = None;
            app.status.first_page_ready = false;
            app.status.profile_recorded = false;
            app.open_started_at = Some(ready.started_at());
            app.outline = Arc::new(Vec::new());
            app.in_flight.outline_requested = false;
            app.expanded_outline.clear();
            app.flat_outline.clear();
            app.selection = None;
            app.last_scroll_y = 0.0;
            app.last_thumbnail_scroll_y = 0.0;
            app.last_user_scroll_at = None;
            app.tools.sidebar_thumbnail_window = None;
            app.tools.tool_thumbnail_window = None;
            app.tools.sidebar_thumbnails_document = None;
            app.tools.tool_thumbnails_document = None;
            reset_crop_preview(&mut app, window);
            let is_welcome_document =
                path.file_name().and_then(|name| name.to_str()) == Some(WELCOME_DOCUMENT_NAME);
            if !is_welcome_document {
                app.preferences
                    .add_recent_file(path.to_string_lossy().into_owned());
            }
            if is_welcome_document && !app.preferences.welcome_manifesto_seen {
                app.preferences.welcome_manifesto_seen = true;
                persist_preferences(&app.preferences, preferences_path, Some(window));
            }

            window.set_has_document(true);
            window.set_password_required(false);
            window.set_password_error(SharedString::default());
            window.set_banner_visible(false);
            window.set_has_selection(false);
            let file_name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("document.pdf");
            window.set_document_title(SharedString::from(file_name));
            window.set_total_pages_str(SharedString::from(page_count.to_string()));
            window.set_status_text(SharedString::from(opened_document_status(
                app.preferences.language.resolve(),
                file_name,
                page_count,
            )));
            refresh_recent_files(&mut app, window);
            refresh_tab_model(&app, window);
            refresh_thumbnail_model(&mut app, window);
            if window.get_tools_open() && app.tools.tools_source_path.is_none() {
                let range = window.get_tools_page_range().to_string();
                app.tools.last_tools_page_range = range.clone();
                refresh_tool_thumbnails(window, &mut app, &range);
                if window.get_current_tool() == 5 {
                    let preview_idx = update_crop_preview_metrics(window, &app, &range);
                    request_crop_preview_render(&mut app, scheduler, window, preview_idx);
                }
            }
            navigate_to_page_inner(app.current_page, &mut app, scheduler, window);
            set_scroll_position(&mut app, window, restored_view.scroll_y);
        }
        RenderEvent::PageRendered {
            request_id,
            generation,
            document_id,
            page_index,
            kind,
            bitmap,
        } => {
            let mut app = state.borrow_mut();
            if app.print.print_preview.accept_render(
                request_id,
                document_id,
                generation,
                page_index,
            ) {
                let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                    bitmap.pixels(),
                    bitmap.width(),
                    bitmap.height(),
                );
                window.set_print_preview_image(Image::from_rgba8(buffer));
                window.set_print_preview_has_image(true);
                return;
            }
            if app
                .tools
                .crop_preview
                .accept_render(request_id, document_id, generation, page_index)
            {
                let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                    bitmap.pixels(),
                    bitmap.width(),
                    bitmap.height(),
                );
                window.set_crop_preview_image(Image::from_rgba8(buffer));
                window.set_crop_preview_has_image(true);
                return;
            }
            if !RenderController::accepts(
                &app.application,
                document_id,
                Some(generation),
                app.generation,
            ) {
                return;
            }
            let cached_image = match kind {
                RenderKind::Page => {
                    app.page_images
                        .get(document_id, page_index.get(), RenderKind::Page)
                }
                RenderKind::Thumbnail => {
                    app.thumbnail_images
                        .get(document_id, page_index.get(), RenderKind::Thumbnail)
                }
            };
            let image = if let Some(existing) = cached_image.filter(|img| {
                img.size().width == bitmap.width() && img.size().height == bitmap.height()
            }) {
                existing
            } else {
                let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                    bitmap.pixels(),
                    bitmap.width(),
                    bitmap.height(),
                );
                if app.preferences.invert_colors && !scheduler.invert_colors() {
                    invert_rgba_pixels(buffer.make_mut_bytes());
                }
                Image::from_rgba8(buffer)
            };
            match kind {
                RenderKind::Page => {
                    app.failed_pages.remove(&(document_id, page_index.get()));
                    app.budget_evicted_pages
                        .remove(&(document_id, page_index.get()));
                    let evicted = app.page_images.insert(
                        document_id,
                        page_index.get(),
                        RenderKind::Page,
                        image.clone(),
                        bitmap.pixels().len(),
                    );
                    for (evicted_doc, evicted_page) in evicted {
                        if evicted_doc == document_id
                            && app.visible_page_indices.contains(&evicted_page)
                            && evicted_page != page_index.get()
                        {
                            app.budget_evicted_pages.insert((evicted_doc, evicted_page));
                        }
                    }
                    if page_index.get() == app.current_page {
                        window.set_page_bitmap(image);
                    }
                    if !app.status.first_page_ready {
                        app.status.first_page_ready = true;
                        record_first_page_profile(&mut app);
                        start_deferred_document_work(&mut app, scheduler, window);
                        render_visible_pages(&mut app, scheduler, window);
                    }
                    refresh_page_model(&mut app, window);
                    if app.tools.crop_preview.active
                        && app.tools.crop_preview.document_id == Some(document_id)
                        && app.tools.crop_preview.page_index == page_index
                        && app.tools.crop_preview.pending.is_none()
                        && !app.tools.crop_preview.failed
                        && !window.get_crop_preview_has_image()
                    {
                        request_crop_preview_render(&mut app, scheduler, window, page_index.get());
                    }
                }
                RenderKind::Thumbnail => {
                    app.thumbnail_request_pages.remove(&request_id);
                    app.failed_thumbnails
                        .remove(&(document_id, page_index.get()));
                    app.thumbnail_attempts
                        .remove(&(document_id, page_index.get()));
                    app.thumbnail_images.insert(
                        document_id,
                        page_index.get(),
                        RenderKind::Thumbnail,
                        image,
                        bitmap.pixels().len(),
                    );
                    refresh_thumbnail_row(&mut app, window, page_index.get());
                    refresh_tool_thumbnail_row(&mut app, window, page_index.get());
                }
            }
        }
        RenderEvent::TextGeometryFetched {
            document_id,
            generation,
            page_index,
            geometry,
        } => {
            let mut app = state.borrow_mut();
            if RenderController::accepts(
                &app.application,
                document_id,
                Some(generation),
                app.generation,
            ) {
                app.text_geometries
                    .insert(document_id, page_index.get(), geometry);
                refresh_page_model(&mut app, window);
            }
        }
        RenderEvent::OutlineFetched {
            document_id,
            outline,
        } => {
            let mut app = state.borrow_mut();
            if RenderController::accepts(&app.application, document_id, None, app.generation) {
                app.outline = Arc::new(outline);
                for index in 0..app.outline.len() {
                    if !app.outline[index].children.is_empty() {
                        app.expanded_outline.insert(vec![index]);
                    }
                }
                refresh_outline_model(&mut app, window);
            }
        }
        RenderEvent::PageDimensionsFetched {
            document_id,
            start,
            dimensions,
        } => {
            let mut app = state.borrow_mut();
            if !RenderController::accepts(&app.application, document_id, None, app.generation) {
                return;
            }
            app.in_flight.dimensions_request = false;
            if dimensions.is_empty() {
                return;
            }
            apply_fetched_page_dimensions(&mut app, window, document_id, start, &dimensions);
            if window.get_tools_open() && window.get_current_tool() == 5 {
                let preview_idx = window.get_crop_preview_page_index().max(0) as u32;
                if preview_idx >= start
                    && preview_idx < start.saturating_add(dimensions.len() as u32)
                {
                    update_crop_preview_page_dimensions(window, &app, preview_idx);
                }
            }
            app.next_dimensions_start = start + dimensions.len() as u32;
            if app.current_page.saturating_add(16) >= app.next_dimensions_start {
                request_next_dimensions_batch(&mut app, scheduler);
            }
            app.generation = scheduler.bump_generation();
            refresh_generation_bound_views(&mut app, scheduler, window);
        }
        RenderEvent::Error {
            request_id,
            document_id,
            generation,
            error,
        } => {
            let mut app = state.borrow_mut();
            if DocumentController::is_pending(&app.application, document_id) {
                match error {
                    RenderError::Pdf(PdfError::PasswordRequired) => {
                        if app.has_ready_document(document_id) {
                            app.clear_pending_document_password(document_id);
                        } else {
                            app.clear_document_passwords(document_id);
                        }
                        let _ =
                            DocumentController::require_password(&mut app.application, document_id);
                        let name = DocumentController::pending_path(&app.application)
                            .and_then(Path::file_name)
                            .and_then(|name| name.to_str())
                            .unwrap_or("document.pdf");
                        window.set_protected_file_name(SharedString::from(name));
                        window.set_password_error(SharedString::default());
                        window.set_password_required(true);
                    }
                    RenderError::Pdf(PdfError::IncorrectPassword) => {
                        if app.has_ready_document(document_id) {
                            app.clear_pending_document_password(document_id);
                        } else {
                            app.clear_document_passwords(document_id);
                        }
                        window.set_password_error(SharedString::from("Incorrect password."));
                        window.set_password_required(true);
                    }
                    other => {
                        let _ = DocumentController::fail(&mut app.application, document_id);
                        if app.has_ready_document(document_id) {
                            app.clear_pending_document_password(document_id);
                        } else {
                            app.clear_document_passwords(document_id);
                        }
                        show_banner(window, format!("Could not open PDF: {other}"), true);
                    }
                }
            } else if RenderController::accepts(
                &app.application,
                document_id,
                generation,
                app.generation,
            ) {
                if generation.is_none() {
                    app.clear_pending_document_password(document_id);
                }
                let _ = app.tools.crop_preview.mark_failed(request_id);
                if let Some(req_id) = request_id {
                    if let Some((req_gen, req_doc, thumb_page)) =
                        app.thumbnail_request_pages.remove(&req_id)
                    {
                        if req_gen == app.generation && req_doc == document_id {
                            app.failed_thumbnails.insert((req_doc, thumb_page));
                        }
                    }
                }
                let visible = app.visible_page_indices.clone();
                for page in visible {
                    if !app
                        .page_images
                        .contains_key(document_id, page, RenderKind::Page)
                    {
                        app.failed_pages.insert((document_id, page));
                    }
                }
                show_banner(window, format!("PDF rendering failed: {error}"), true);
            } else if generation.is_none() {
                app.clear_pending_document_password(document_id);
            }
            refresh_tab_model(&app, window);
        }
        RenderEvent::TextExtracted { .. } | RenderEvent::SearchResults { .. } => {}
    }
}

pub(crate) fn begin_open(
    path: PathBuf,
    mut password: Option<SecretPassword>,
    state: &Rc<RefCell<AppState>>,
    scheduler: &RenderScheduler,
    window: &AppWindow,
) {
    if !is_pdf_path(&path) {
        if let Some(ref mut secret) = password {
            secret.clear();
        }
        show_banner(window, "Choose an existing PDF file.", false);
        return;
    }
    let path = std::path::absolute(&path).unwrap_or(path);
    let title = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("document.pdf")
        .to_string();
    window.set_password_required(false);
    window.set_password_error(SharedString::default());
    let document_id = {
        let mut app = state.borrow_mut();
        snapshot_active_view(&mut app, window);
        let previous_tab = app.application.tabs.active_id();
        if matches!(
            app.application.tabs.open(path.clone(), title),
            OpenTab::Full
        ) {
            if let Some(ref mut secret) = password {
                secret.clear();
            }
            show_banner(
                window,
                format!("A maximum of {MAX_OPEN_TABS} tabs can be open."),
                false,
            );
            return;
        }
        if app.application.tabs.active_id() != previous_tab {
            app.generation = scheduler.bump_generation();
            app.previous_page = None;
            app.failed_thumbnails.clear();
            app.thumbnail_attempts.clear();
            app.thumbnail_request_pages.clear();
            app.tools.sidebar_thumbnails_document = None;
            app.tools.tool_thumbnails_document = None;
            reset_crop_preview(&mut app, window);
            clear_document_transients(&mut app, window);
        }
        restore_active_view(&mut app, window);
        let Some(tab_id) = app.application.tabs.active_id() else {
            if let Some(ref mut secret) = password {
                secret.clear();
            }
            return;
        };
        DocumentId::new(tab_id.get())
    };
    let mut app = state.borrow_mut();
    DocumentController::begin_open(
        &mut app.application,
        document_id,
        path.clone(),
        Instant::now(),
    );
    app.set_pending_document_password(document_id, password.clone());
    window.set_status_text(SharedString::from("Opening document…"));
    window.set_password_error(SharedString::default());
    if !send_render_command(
        &mut app,
        scheduler,
        RenderCommand::OpenDocument {
            document_id,
            path,
            password,
        },
    ) {
        DocumentController::cancel_open(&mut app.application, document_id);
        app.clear_pending_document_password(document_id);
        show_banner(window, "PDF work queue is unavailable. Try again.", true);
    }
    refresh_tab_model(&app, window);
}

fn should_open_welcome_document(
    has_explicit_argument: bool,
    has_saved_tabs: bool,
    welcome_seen: bool,
) -> bool {
    !has_explicit_argument && !has_saved_tabs && !welcome_seen
}

fn ensure_welcome_document() -> Option<PathBuf> {
    let config_path = default_config_path();
    let parent = config_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let path = parent.join(WELCOME_DOCUMENT_NAME);

    if matches!(std::fs::read(&path), Ok(bytes) if bytes == WELCOME_PDF) {
        return Some(path);
    }

    if let Err(e) = std::fs::create_dir_all(parent) {
        tracing::warn!(error = %e, "failed to create directory for welcome document");
        return None;
    }

    match tempfile::NamedTempFile::new_in(parent) {
        Ok(mut temp) => {
            use std::io::Write;
            if let Err(e) = temp.write_all(WELCOME_PDF) {
                tracing::warn!(error = %e, "failed to write welcome document bytes");
                return None;
            }
            if let Err(e) = temp.persist(&path) {
                tracing::warn!(error = %e, "failed to persist welcome document");
                return None;
            }
            Some(path)
        }
        Err(e) => {
            tracing::warn!(error = %e, "failed to create tempfile for welcome document");
            None
        }
    }
}

pub(crate) fn send_render_command(
    app: &mut AppState,
    scheduler: &RenderScheduler,
    command: RenderCommand,
) -> bool {
    let sent = scheduler.send_command(command);
    if sent {
        app.wake_pump();
    }
    sent
}

pub(crate) fn navigate_to_page(
    page: u32,
    state: &Rc<RefCell<AppState>>,
    scheduler: &RenderScheduler,
    window: &AppWindow,
) {
    let mut app = state.borrow_mut();
    navigate_to_page_inner(page, &mut app, scheduler, window);
}

fn set_scroll_position(app: &mut AppState, window: &AppWindow, scroll_y: f32) {
    app.last_scroll_y = scroll_y;
    window.set_current_scroll_y(scroll_y);
}

pub(crate) fn navigate_to_page_inner(
    page: u32,
    app: &mut AppState,
    scheduler: &RenderScheduler,
    window: &AppWindow,
) {
    if app.page_count() == 0 {
        return;
    }
    let previous_page = app.current_page;
    let Some(page) = DocumentController::page_index(&app.application, page) else {
        return;
    };
    app.current_page = page.get();
    if previous_page != app.current_page {
        app.previous_page = Some(previous_page);
    }
    ensure_layout(app);
    if app.viewing_mode == ViewingMode::ContinuousVertical
        && app.window_mode != WindowMode::Presentation
    {
        if let Some(scroll_y) = app
            .layout
            .pages
            .get(app.current_page as usize)
            .map(|page| -page.y_offset)
        {
            set_scroll_position(app, window, scroll_y);
        }
    }
    app.generation = scheduler.bump_generation();
    window.set_current_page_str(SharedString::from((app.current_page + 1).to_string()));
    request_next_dimensions_batch(app, scheduler);
    refresh_generation_bound_views(app, scheduler, window);
    refresh_thumbnail_selection(app, window, previous_page);
}

pub(crate) fn invalidate_layout_and_render(
    app: &mut AppState,
    scheduler: &RenderScheduler,
    window: &AppWindow,
    clear_images: bool,
) {
    let old_anchor =
        if app.viewing_mode == ViewingMode::ContinuousVertical && !app.layout.pages.is_empty() {
            Some(app.layout.compute_anchor(
                (-window.get_current_scroll_y()).max(0.0),
                app.layout_viewport_height.max(1) as f32,
            ))
        } else {
            None
        };
    app.layout_key = None;
    ensure_layout(app);
    if let Some(anchor) = old_anchor {
        set_scroll_position(app, window, -app.layout.restore_anchor(anchor));
    }
    if clear_images {
        if let Some(document) = app.active_document() {
            app.page_images.remove_document(document);
        }
        app.last_trimmed_cache = None;
    }
    app.generation = scheduler.bump_generation();
    refresh_generation_bound_views(app, scheduler, window);
}

pub(crate) fn refresh_generation_bound_views(
    app: &mut AppState,
    scheduler: &RenderScheduler,
    window: &AppWindow,
) {
    app.failed_pages.clear();
    app.budget_evicted_pages.clear();
    app.failed_thumbnails.clear();
    app.thumbnail_attempts.clear();
    app.thumbnail_request_pages.clear();
    run_generation_refreshes(
        app,
        |app| render_visible_pages(app, scheduler, window),
        |app| {
            request_visible_thumbnails(app, scheduler, window);
            requeue_visible_tool_thumbnails_for_generation(app, scheduler, window);
        },
        |app| {
            requeue_print_preview_for_generation(app, scheduler, window);
            requeue_crop_preview_for_generation(app, scheduler, window);
        },
    );
}

fn run_generation_refreshes<T>(
    target: &mut T,
    refresh_pages: impl FnOnce(&mut T),
    refresh_thumbnails: impl FnOnce(&mut T),
    refresh_print_preview: impl FnOnce(&mut T),
) {
    refresh_pages(target);
    refresh_thumbnails(target);
    refresh_print_preview(target);
}

pub(crate) fn ensure_layout(app: &mut AppState) {
    let key = LayoutKey {
        width: app.viewport_width,
        height: app.viewport_height,
        zoom_mode: app.zoom_mode,
        rotation: app.rotation,
        dimensions_revision: app.dimensions_revision,
    };
    if app.layout_key.as_ref() == Some(&key) {
        return;
    }
    let rotated = matches!(
        app.rotation,
        barepdf_core::Rotation::Degrees90 | barepdf_core::Rotation::Degrees270
    );
    let rotated_dimensions;
    let dimensions_slice: &[(f32, f32)] = if rotated {
        rotated_dimensions = app
            .page_dimensions
            .iter()
            .map(|&(w, h)| (h, w))
            .collect::<Vec<_>>();
        &rotated_dimensions
    } else {
        app.page_dimensions.as_slice()
    };
    let effective_viewport_width = if app.viewing_mode == ViewingMode::TwoPageSpread
        || app.viewing_mode == ViewingMode::BookMode
    {
        app.viewport_width.saturating_sub(64).max(2) / 2
    } else {
        app.viewport_width.saturating_sub(32).max(1)
    };
    app.layout = ContinuousLayout::compute(
        dimensions_slice,
        effective_viewport_width,
        app.viewport_height.saturating_sub(32).max(1),
        app.zoom_mode,
        1.0,
        PAGE_GAP,
    );
    app.layout_viewport_height = app.viewport_height.max(1);
    app.layout_key = Some(key);
}

pub(crate) fn visible_page_indices(app: &AppState, window: &AppWindow) -> Vec<u32> {
    if app.page_count() == 0 {
        return Vec::new();
    }
    if app.window_mode == WindowMode::Presentation || app.viewing_mode == ViewingMode::SinglePage {
        return vec![app.current_page];
    }
    if app.viewing_mode == ViewingMode::TwoPageSpread {
        let base = app.current_page & !1;
        if base + 1 < app.page_count() {
            return vec![base, base + 1];
        }
        return vec![base.min(app.page_count().saturating_sub(1))];
    }
    if app.viewing_mode == ViewingMode::BookMode {
        if app.current_page == 0 {
            return vec![0];
        }
        let base = 1 + ((app.current_page - 1) & !1);
        if base + 1 < app.page_count() {
            return vec![base, base + 1];
        }
        return vec![base.min(app.page_count().saturating_sub(1))];
    }
    let visible = app.layout.visible_pages(
        (-window.get_current_scroll_y()).max(0.0),
        app.viewport_height as f32,
    );
    let first = visible
        .first()
        .map(|page| page.get())
        .unwrap_or(app.current_page);
    let last = visible
        .last()
        .map(|page| page.get())
        .unwrap_or(app.current_page);
    let max_page = app.page_count().saturating_sub(1);
    if app.zoom_factor.get() >= 3.0 {
        (first..=last.min(max_page)).collect()
    } else {
        (first.saturating_sub(2)..=last.saturating_add(2).min(max_page)).collect()
    }
}

fn presentation_render_size(page: (f32, f32), viewport: (u32, u32), dpi_scale: f32) -> (u32, u32) {
    let page_width = page.0.max(1.0);
    let page_height = page.1.max(1.0);
    let fit_scale = (viewport.0 as f32 / page_width)
        .min(viewport.1 as f32 / page_height)
        .max(0.01);
    let mut width = page_width * fit_scale * dpi_scale;
    let mut height = page_height * fit_scale * dpi_scale;
    let edge_scale = (PRESENTATION_MAX_RENDER_EDGE as f32 / width.max(height)).min(1.0);
    width *= edge_scale;
    height *= edge_scale;
    (
        width.round().max(1.0) as u32,
        height.round().max(1.0) as u32,
    )
}

fn user_is_scrolling(last_scroll: Option<Instant>, now: Instant) -> bool {
    last_scroll.is_some_and(|last| now.saturating_duration_since(last) < SCROLL_IDLE_DELAY)
}

pub(crate) fn trim_caches_to_window(
    app: &mut AppState,
    scheduler: &RenderScheduler,
    pages: &[u32],
    evict_inactive_documents: bool,
) {
    let Some(document_id) = app.active_document() else {
        return;
    };
    let (keep_start, keep_end) = match (pages.iter().copied().min(), pages.iter().copied().max()) {
        (Some(min), Some(max)) => (min, max),
        _ => (app.current_page, app.current_page),
    };
    app.page_images
        .evict_outside_window(document_id, keep_start, keep_end);
    if evict_inactive_documents {
        app.page_images.evict_other_documents(document_id);
        app.thumbnail_images.evict_other_documents(document_id);
    }
    let trim_key = (document_id, keep_start, keep_end, evict_inactive_documents);
    if app.last_trimmed_cache != Some(trim_key)
        && send_render_command(
            app,
            scheduler,
            RenderCommand::TrimCache {
                document_id,
                keep_start,
                keep_end,
                evict_inactive_documents,
            },
        )
    {
        app.last_trimmed_cache = Some(trim_key);
    }
}

pub(crate) fn render_visible_pages(
    app: &mut AppState,
    scheduler: &RenderScheduler,
    window: &AppWindow,
) {
    let Some(document_id) = app.active_document() else {
        return;
    };
    ensure_layout(app);
    if let Some(effective_zoom) = effective_zoom_factor(app) {
        app.update_cache_budget_for_zoom(effective_zoom);
    }
    window.set_document_total_height(app.layout.total_height);

    let pages = visible_page_indices(app, window);
    trim_caches_to_window(app, scheduler, &pages, false);

    for page in pages.iter().copied() {
        let Some(layout_page) = app.layout.pages.get(page as usize) else {
            continue;
        };
        // Show the first bitmap at logical resolution, then immediately replace it with the
        // native-DPI render. This keeps startup responsive without leaving high-DPI displays soft.
        let render_scale = if app.status.first_page_ready {
            app.scale_factor
        } else {
            0.45
        };
        let (render_width, render_height) = if app.window_mode == WindowMode::Presentation {
            presentation_render_size(
                apply_rotation_to_dimensions(
                    app.page_dimensions
                        .get(page as usize)
                        .copied()
                        .unwrap_or(app.first_page_dimensions),
                    app.rotation,
                ),
                (app.viewport_width, app.viewport_height),
                render_scale,
            )
        } else {
            (
                ((layout_page.width as f32) * render_scale).round() as u32,
                ((layout_page.height as f32) * render_scale).round() as u32,
            )
        };
        let (render_width, render_height) =
            fit_bitmap_to_budget(render_width.max(1), render_height.max(1), PAGE_IMAGE_BUDGET);
        send_render_command(
            app,
            scheduler,
            RenderCommand::RenderPage(RenderJob {
                request_id: RequestId::new(unique_id()),
                generation: app.generation,
                document_id,
                page_index: PageIndex::from_raw(page),
                target_width: render_width,
                target_height: render_height,
                rotation: app.rotation,
                priority: if page == app.current_page {
                    Priority::Visible
                } else {
                    Priority::Prefetch
                },
                kind: RenderKind::Page,
            }),
        );
    }

    if app.status.first_page_ready {
        for page in pages.iter().copied() {
            if !app.text_geometries.contains_key(document_id, page) {
                send_render_command(
                    app,
                    scheduler,
                    RenderCommand::FetchTextGeometry {
                        document_id,
                        generation: app.generation,
                        page_index: PageIndex::from_raw(page),
                    },
                );
            }
        }
    }
    refresh_page_model(app, window);
}

pub(crate) fn thumbnail_target_pixel_size(
    page_dimensions: (f32, f32),
    scale_factor: f32,
) -> (u32, u32) {
    let (width, height) = page_dimensions;
    let target_width = (140.0 * scale_factor).round() as u32;
    let target_height = (target_width as f32 * height / width.max(1.0)).round() as u32;
    (target_width.clamp(1, 512), target_height.clamp(1, 768))
}

pub(crate) fn apply_fetched_page_dimensions(
    app: &mut AppState,
    window: &AppWindow,
    document_id: DocumentId,
    start: u32,
    dimensions: &[(f32, f32)],
) {
    let restore_scroll = !user_is_scrolling(app.last_user_scroll_at, Instant::now());
    ensure_layout(app);
    let anchor = app.layout.compute_anchor(
        (-window.get_current_scroll_y()).max(0.0),
        app.layout_viewport_height.max(1) as f32,
    );
    let scale_factor = app.scale_factor;
    let mut changed_thumbnail_pages = Vec::new();
    let dims = Arc::make_mut(&mut app.page_dimensions);
    for (offset, new_dimensions) in dimensions.iter().copied().enumerate() {
        if let Some(slot) = dims.get_mut(start as usize + offset) {
            let old_dimensions = *slot;
            if old_dimensions != new_dimensions {
                *slot = new_dimensions;
                if thumbnail_target_pixel_size(old_dimensions, scale_factor)
                    != thumbnail_target_pixel_size(new_dimensions, scale_factor)
                {
                    changed_thumbnail_pages.push(start.saturating_add(offset as u32));
                }
            }
        }
    }
    app.dimensions_revision += 1;
    app.layout_key = None;
    ensure_layout(app);
    if restore_scroll && app.viewing_mode == ViewingMode::ContinuousVertical {
        let scroll_y = -app.layout.restore_anchor(anchor);
        set_scroll_position(app, window, scroll_y);
    }
    for index in changed_thumbnail_pages {
        app.thumbnail_images.remove_page(document_id, index);
    }
    for index in start..start.saturating_add(dimensions.len() as u32) {
        refresh_thumbnail_row(app, window, index);
        refresh_tool_thumbnail_row(app, window, index);
    }
}

pub(crate) fn crop_preview_dimensions(dimensions: (f32, f32)) -> (u32, u32) {
    let (width, height) = dimensions;
    let pw = if width.is_finite() && width > 1.0 {
        width
    } else {
        612.0
    };
    let ph = if height.is_finite() && height > 1.0 {
        height
    } else {
        792.0
    };
    let scale = CROP_PREVIEW_MAX_EDGE as f32 / pw.max(ph);
    (
        (pw * scale)
            .round()
            .clamp(1.0, CROP_PREVIEW_MAX_EDGE as f32) as u32,
        (ph * scale)
            .round()
            .clamp(1.0, CROP_PREVIEW_MAX_EDGE as f32) as u32,
    )
}

pub(crate) fn tools_source_matches_active_document(app: &AppState) -> bool {
    let Some(ref source_path) = app.tools.tools_source_path else {
        return app.application.ready_document().is_some();
    };
    app.application
        .ready_document()
        .is_some_and(|doc| doc.path() == source_path.as_path())
}

pub(crate) fn update_crop_preview_page_dimensions(
    window: &AppWindow,
    app: &AppState,
    preview_idx: u32,
) {
    let (raw_w, raw_h) = app
        .page_dimensions
        .get(preview_idx as usize)
        .copied()
        .unwrap_or(app.first_page_dimensions);
    let pw = if raw_w.is_finite() && raw_w > 1.0 {
        raw_w
    } else {
        612.0
    };
    let ph = if raw_h.is_finite() && raw_h > 1.0 {
        raw_h
    } else {
        792.0
    };
    window.set_crop_preview_page_index(preview_idx as i32);
    window.set_crop_page_width(pw);
    window.set_crop_page_height(ph);
}

pub(crate) fn update_crop_preview_metrics(window: &AppWindow, app: &AppState, range: &str) -> u32 {
    let total = app.page_count();
    let preview_idx = selected_tool_pages(range, total)
        .into_iter()
        .next()
        .map(|p| p.saturating_sub(1))
        .unwrap_or_else(|| {
            if total > 0 {
                app.current_page.min(total - 1)
            } else {
                0
            }
        });
    update_crop_preview_page_dimensions(window, app, preview_idx);
    preview_idx
}

pub(crate) fn reset_crop_preview(app: &mut AppState, window: &AppWindow) {
    app.tools.crop_preview.reset();
    window.set_crop_preview_has_image(false);
    window.set_crop_preview_image(Image::default());
}

pub(crate) fn request_crop_preview_render(
    app: &mut AppState,
    scheduler: &RenderScheduler,
    window: &AppWindow,
    page_index: u32,
) {
    if !window.get_tools_open() || window.get_current_tool() != 5 || app.page_count() == 0 {
        reset_crop_preview(app, window);
        return;
    }
    if !tools_source_matches_active_document(app) {
        reset_crop_preview(app, window);
        return;
    }
    let Some(document_id) = app.active_document() else {
        reset_crop_preview(app, window);
        return;
    };
    let target_page = page_index.min(app.page_count().saturating_sub(1));
    let page = PageIndex::from_raw(target_page);
    if app.tools.crop_preview.active
        && app.tools.crop_preview.document_id == Some(document_id)
        && app.tools.crop_preview.generation == app.generation
        && app.tools.crop_preview.page_index == page
        && ((window.get_crop_preview_has_image() && app.tools.crop_preview.pending.is_none())
            || app.tools.crop_preview.pending.is_some())
    {
        return;
    }
    let dimensions = app
        .page_dimensions
        .get(target_page as usize)
        .copied()
        .unwrap_or(app.first_page_dimensions);
    let (target_width, target_height) = crop_preview_dimensions(dimensions);
    if app.status.first_page_ready && app.rotation == barepdf_core::Rotation::Degrees0 {
        if let Some(cached) = app
            .page_images
            .get(document_id, target_page, RenderKind::Page)
        {
            let size = cached.size();
            if size.width >= target_width && size.height >= target_height {
                app.tools
                    .crop_preview
                    .open(document_id, app.generation, page);
                window.set_crop_preview_image(cached);
                window.set_crop_preview_has_image(true);
                return;
            }
        }
    }
    let request_id = next_crop_preview_request_id();
    app.tools
        .crop_preview
        .open(document_id, app.generation, page);
    app.tools.crop_preview.expect_render(request_id, page);
    window.set_crop_preview_has_image(false);
    window.set_crop_preview_image(Image::default());
    let command = RenderCommand::RenderPage(RenderJob {
        request_id,
        generation: app.generation,
        document_id,
        page_index: page,
        target_width,
        target_height,
        rotation: barepdf_core::Rotation::Degrees0,
        priority: Priority::Visible,
        kind: RenderKind::Page,
    });
    if !send_render_command(app, scheduler, command)
        && app
            .tools
            .crop_preview
            .pending
            .is_some_and(|pending| pending.request_id == request_id)
    {
        app.tools.crop_preview.pending = None;
    }
}

pub(crate) fn requeue_crop_preview_for_generation(
    app: &mut AppState,
    scheduler: &RenderScheduler,
    window: &AppWindow,
) {
    if !window.get_tools_open() || window.get_current_tool() != 5 {
        if app.tools.crop_preview.active || window.get_crop_preview_has_image() {
            reset_crop_preview(app, window);
        }
        return;
    }
    let active_doc = app.active_document();
    if active_doc.is_none() || !tools_source_matches_active_document(app) {
        reset_crop_preview(app, window);
        return;
    }
    if app.tools.crop_preview.active && app.tools.crop_preview.document_id != active_doc {
        reset_crop_preview(app, window);
        let range = window.get_tools_page_range().to_string();
        let preview_idx = update_crop_preview_metrics(window, app, &range);
        request_crop_preview_render(app, scheduler, window, preview_idx);
        return;
    }
    if app.tools.crop_preview.active {
        app.tools.crop_preview.generation = app.generation;
        if app.tools.crop_preview.pending.is_some()
            || (!window.get_crop_preview_has_image() && !app.tools.crop_preview.failed)
        {
            app.tools.crop_preview.pending = None;
            let page_idx = app.tools.crop_preview.page_index.get();
            request_crop_preview_render(app, scheduler, window, page_idx);
        }
    }
}

pub(crate) fn sync_crop_preview_after_source_change(
    app: &mut AppState,
    scheduler: &RenderScheduler,
    window: &AppWindow,
) {
    if window.get_tools_open()
        && window.get_current_tool() == 5
        && tools_source_matches_active_document(app)
        && app.active_document().is_some()
    {
        if !app.tools.crop_preview.active {
            let preview_idx = window.get_crop_preview_page_index().max(0) as u32;
            request_crop_preview_render(app, scheduler, window, preview_idx);
        }
    } else {
        reset_crop_preview(app, window);
    }
}

fn requeue_visible_tool_thumbnails_for_generation(
    app: &mut AppState,
    scheduler: &RenderScheduler,
    window: &AppWindow,
) {
    if !window.get_tools_open() || !(1..=6).contains(&window.get_current_tool()) {
        return;
    }
    let first_visible = window.get_tool_thumbnail_first_visible().max(0) as u32;
    let visible_count = window.get_tool_thumbnail_visible_count().max(0) as u32;
    if visible_count > 0 {
        request_visible_tool_thumbnails(app, scheduler, first_visible, visible_count);
    }
}

fn ensure_missing_thumbnails_queued(
    app: &mut AppState,
    scheduler: &RenderScheduler,
    window: &AppWindow,
    now: Instant,
) {
    let Some(document_id) = app.active_document() else {
        return;
    };
    let page_count = app.page_count();
    if page_count == 0 {
        return;
    }
    let max_page = page_count.saturating_sub(1);
    let mut seen = HashSet::new();
    let mut try_queue_range = |app: &mut AppState, range: Option<(u32, u32)>| {
        let Some((start, end)) = range else {
            return;
        };
        let start = start.min(max_page);
        let end = end.min(max_page);
        if start > end {
            return;
        }
        for index in start..=end {
            if !seen.insert(index) {
                continue;
            }
            if app
                .thumbnail_images
                .contains_key(document_id, index, RenderKind::Thumbnail)
                || app.failed_thumbnails.contains(&(document_id, index))
            {
                continue;
            }
            if let Some(attempt) = app.thumbnail_attempts.get(&(document_id, index)) {
                if attempt.attempts >= MAX_THUMBNAIL_RETRY_ATTEMPTS
                    || now.saturating_duration_since(attempt.last_attempt)
                        < THUMBNAIL_RETRY_COOLDOWN
                {
                    continue;
                }
            }
            queue_thumbnail_render_at(app, scheduler, document_id, index, now);
        }
    };

    if window.get_tools_open() && (1..=6).contains(&window.get_current_tool()) {
        try_queue_range(app, app.tools.tool_thumbnail_window);
    }
    if window.get_sidebar_visible() && window.get_sidebar_tab() == 0 && app.status.first_page_ready
    {
        try_queue_range(app, app.tools.sidebar_thumbnail_window);
    }
}

fn evict_thumbnails_outside_active_windows(app: &mut AppState, document_id: DocumentId) {
    let mut keep_ranges = Vec::with_capacity(5);
    if let Some(sidebar) = app.tools.sidebar_thumbnail_window {
        keep_ranges.push(sidebar);
    }
    if let Some(tools) = app.tools.tool_thumbnail_window {
        keep_ranges.push(tools);
    }
    if keep_ranges.is_empty() {
        return;
    }
    keep_ranges.push((app.current_page, app.current_page));
    if let Some(prev) = app.previous_page {
        keep_ranges.push((prev, prev));
    }
    if app.tools.crop_preview.active && app.tools.crop_preview.document_id == Some(document_id) {
        let crop_page = app.tools.crop_preview.page_index.get();
        keep_ranges.push((crop_page, crop_page));
    }
    app.thumbnail_images
        .evict_outside_windows(document_id, &keep_ranges);
}

pub(crate) fn queue_thumbnail_render(
    app: &mut AppState,
    scheduler: &RenderScheduler,
    document_id: DocumentId,
    index: u32,
) {
    queue_thumbnail_render_at(app, scheduler, document_id, index, Instant::now());
}

fn queue_thumbnail_render_at(
    app: &mut AppState,
    scheduler: &RenderScheduler,
    document_id: DocumentId,
    index: u32,
    now: Instant,
) {
    if app
        .thumbnail_images
        .contains_key(document_id, index, RenderKind::Thumbnail)
        || app.failed_thumbnails.contains(&(document_id, index))
    {
        return;
    }
    let (target_width, target_height) = thumbnail_target_pixel_size(
        app.page_dimensions
            .get(index as usize)
            .copied()
            .unwrap_or(app.first_page_dimensions),
        app.scale_factor,
    );
    let request_id = RequestId::new(unique_id());
    let sent = send_render_command(
        app,
        scheduler,
        RenderCommand::RenderPage(RenderJob {
            request_id,
            generation: app.generation,
            document_id,
            page_index: PageIndex::from_raw(index),
            target_width,
            target_height,
            rotation: app.rotation,
            priority: Priority::Thumbnail,
            kind: RenderKind::Thumbnail,
        }),
    );
    let entry = app
        .thumbnail_attempts
        .entry((document_id, index))
        .or_insert(ThumbnailAttempt {
            last_attempt: now,
            attempts: 0,
        });
    entry.last_attempt = now;
    entry.attempts = entry.attempts.saturating_add(1);
    if sent {
        app.thumbnail_request_pages
            .insert(request_id, (app.generation, document_id, index));
    }
}

pub(crate) fn request_visible_thumbnails(
    app: &mut AppState,
    scheduler: &RenderScheduler,
    window: &AppWindow,
) {
    let sidebar_active =
        window.get_sidebar_visible() && window.get_sidebar_tab() == 0 && app.page_count() > 0;
    if !sidebar_active {
        app.tools.sidebar_thumbnail_window = None;
        return;
    }
    let page_indices = thumbnail_render_window(
        app.page_count(),
        window.get_thumbnail_scroll_y(),
        window.get_sidebar_viewport_height(),
    );
    if page_indices.is_empty() {
        app.tools.sidebar_thumbnail_window = None;
        return;
    }
    app.tools.sidebar_thumbnail_window =
        Some((page_indices.start, page_indices.end.saturating_sub(1)));
    if !app.status.first_page_ready {
        return;
    }
    let Some(document_id) = app.active_document() else {
        return;
    };
    evict_thumbnails_outside_active_windows(app, document_id);
    for index in page_indices {
        queue_thumbnail_render(app, scheduler, document_id, index);
    }
}

pub(crate) fn request_visible_tool_thumbnails(
    app: &mut AppState,
    scheduler: &RenderScheduler,
    first_visible: u32,
    visible_count: u32,
) {
    let page_count = app.page_count();
    if page_count == 0 || visible_count == 0 {
        app.tools.tool_thumbnail_window = None;
        return;
    }
    let Some(document_id) = app.active_document() else {
        app.tools.tool_thumbnail_window = None;
        return;
    };
    let max_page = page_count.saturating_sub(1);
    let clamped_first = first_visible.min(max_page);
    let visible_end = clamped_first
        .saturating_add(visible_count.saturating_sub(1))
        .min(max_page);
    let prefetch = if visible_count <= 1 { 1 } else { 4 };
    let start = clamped_first.saturating_sub(prefetch);
    let end = visible_end.saturating_add(prefetch).min(max_page);
    app.tools.tool_thumbnail_window = Some((start, end));

    evict_thumbnails_outside_active_windows(app, document_id);

    for index in clamped_first..=visible_end {
        queue_thumbnail_render(app, scheduler, document_id, index);
    }
    for index in start..clamped_first {
        queue_thumbnail_render(app, scheduler, document_id, index);
    }
    for index in visible_end.saturating_add(1)..=end {
        queue_thumbnail_render(app, scheduler, document_id, index);
    }
}

fn thumbnail_render_window(
    page_count: u32,
    scroll_y: f32,
    viewport_height: f32,
) -> std::ops::Range<u32> {
    let first_visible = ((-scroll_y).max(0.0) / THUMB_ROW_HEIGHT) as u32;
    let visible_count = (viewport_height.max(1.0) / THUMB_ROW_HEIGHT).ceil() as u32;
    let start = first_visible.saturating_sub(THUMBNAIL_PREFETCH_ROWS);
    let end = (first_visible + visible_count + THUMBNAIL_PREFETCH_ROWS).min(page_count);
    start..end
}

fn start_deferred_document_work(
    app: &mut AppState,
    scheduler: &RenderScheduler,
    window: &AppWindow,
) {
    request_next_dimensions_batch(app, scheduler);
    request_visible_thumbnails(app, scheduler, window);
    if window.get_sidebar_tab() == 1 && !app.in_flight.outline_requested {
        if let Some(document_id) = app.active_document() {
            app.in_flight.outline_requested =
                send_render_command(app, scheduler, RenderCommand::FetchOutline { document_id });
        }
    }
    if let Some(document_id) = app.active_document() {
        send_render_command(
            app,
            scheduler,
            RenderCommand::FetchTextGeometry {
                document_id,
                generation: app.generation,
                page_index: PageIndex::from_raw(app.current_page),
            },
        );
    }
}

pub(crate) fn request_next_dimensions_batch(app: &mut AppState, scheduler: &RenderScheduler) {
    if app.in_flight.dimensions_request || app.next_dimensions_start >= app.page_count() {
        return;
    }
    if let Some(document_id) = app.active_document() {
        app.in_flight.dimensions_request = send_render_command(
            app,
            scheduler,
            RenderCommand::FetchPageDimensions {
                document_id,
                start: app.next_dimensions_start,
                count: 32,
            },
        );
    }
}

pub(crate) fn refresh_outline_model(app: &mut AppState, window: &AppWindow) {
    let mut items = Vec::new();
    let mut flat = Vec::new();
    flatten_outline(&app.outline, &app.expanded_outline, &mut items, &mut flat);
    app.flat_outline = flat;
    window.set_outline_items(ModelRc::new(VecModel::from(items)));
}

fn flatten_outline(
    nodes: &[OutlineNode],
    expanded: &HashSet<Vec<usize>>,
    items: &mut Vec<OutlineItem>,
    flat: &mut Vec<FlatOutlineEntry>,
) {
    struct Frame<'a> {
        nodes: &'a [OutlineNode],
        next: usize,
    }

    let mut path = Vec::new();
    let mut stack = vec![Frame { nodes, next: 0 }];
    while let Some(frame) = stack.last_mut() {
        if items.len() >= MAX_OUTLINE_ITEMS {
            tracing::warn!(limit = MAX_OUTLINE_ITEMS, "outline truncated at item limit");
            break;
        }
        if frame.next == frame.nodes.len() {
            stack.pop();
            if !stack.is_empty() {
                path.pop();
            }
            continue;
        }

        let index = frame.next;
        frame.next += 1;
        let node = &frame.nodes[index];
        path.push(index);
        let has_children = !node.children.is_empty();
        let is_expanded = has_children && expanded.contains(&path);
        items.push(OutlineItem {
            title: SharedString::from(if node.title.is_empty() {
                "Untitled"
            } else {
                &node.title
            }),
            page_index: node.page_index.map(|page| page as i32).unwrap_or(-1),
            depth: i32::try_from(path.len().saturating_sub(1)).unwrap_or(i32::MAX),
            has_children,
            expanded: is_expanded,
        });
        flat.push(FlatOutlineEntry {
            path: path.clone(),
            page_index: node.page_index,
            has_children,
        });
        if is_expanded && path.len() < MAX_OUTLINE_DEPTH {
            stack.push(Frame {
                nodes: &node.children,
                next: 0,
            });
        } else {
            if is_expanded && has_children {
                tracing::warn!(
                    limit = MAX_OUTLINE_DEPTH,
                    "outline truncated at depth limit"
                );
            }
            path.pop();
        }
    }
}

fn refresh_recent_files(app: &mut AppState, window: &AppWindow) {
    let items = app
        .preferences
        .recent_files
        .iter()
        .take(5)
        .map(|path| {
            let name = Path::new(path)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(path);
            RecentFileItem {
                name: SharedString::from(name),
                path: SharedString::from(path),
            }
        })
        .collect::<Vec<_>>();
    window.set_recent_files(ModelRc::new(VecModel::from(items)));
}

pub(crate) fn pointer_to_pdf(app: &AppState, page: u32, x: f32, y: f32) -> (f32, f32) {
    let (page_width, page_height) = app
        .page_dimensions
        .get(page as usize)
        .copied()
        .unwrap_or(app.first_page_dimensions);
    let (display_width, display_height) = app
        .layout
        .pages
        .get(page as usize)
        .map(|page| (page.width as f32, page.height as f32))
        .unwrap_or((page_width, page_height));
    (
        x * page_width / display_width.max(1.0),
        page_height - y * page_height / display_height.max(1.0),
    )
}

pub(crate) fn compute_selection_boxes(
    app: &mut AppState,
    page: u32,
    target_width: f32,
    target_height: f32,
) -> Vec<SelectionBox> {
    let Some(selection) = app.selection else {
        return Vec::new();
    };
    let Some((start, end)) = selection.range_for_page(PageIndex::from_raw(page)) else {
        return Vec::new();
    };
    let Some(document) = app.active_document() else {
        return Vec::new();
    };
    let Some(geometry) = app.text_geometries.get(document, page) else {
        return Vec::new();
    };
    let (page_width, page_height) = app
        .page_dimensions
        .get(page as usize)
        .copied()
        .unwrap_or(app.first_page_dimensions);
    let start = (start as usize).min(geometry.glyphs.len());
    let end = (end as usize).min(geometry.glyphs.len());
    geometry.glyphs[start..end]
        .iter()
        .filter(|glyph| glyph.width > 0.0 && glyph.height > 0.0)
        .map(|glyph| SelectionBox {
            x: glyph.x * target_width / page_width.max(1.0),
            y: (page_height - glyph.y - glyph.height) * target_height / page_height.max(1.0),
            width: glyph.width * target_width / page_width.max(1.0),
            height: glyph.height * target_height / page_height.max(1.0),
        })
        .collect()
}

pub(crate) fn compute_search_highlights(
    app: &AppState,
    page: u32,
    target_width: f32,
    target_height: f32,
) -> Vec<SelectionBox> {
    if app.search.search_matches.is_empty() {
        return Vec::new();
    }
    let (page_width, page_height) = app
        .page_dimensions
        .get(page as usize)
        .copied()
        .unwrap_or(app.first_page_dimensions);
    let mut boxes = Vec::new();
    for m in &app.search.search_matches {
        if m.page_index.get() == page {
            for glyph in &m.glyph_boxes {
                if glyph.width > 0.0 && glyph.height > 0.0 {
                    boxes.push(SelectionBox {
                        x: glyph.x * target_width / page_width.max(1.0),
                        y: (page_height - glyph.y - glyph.height) * target_height
                            / page_height.max(1.0),
                        width: glyph.width * target_width / page_width.max(1.0),
                        height: glyph.height * target_height / page_height.max(1.0),
                    });
                }
            }
        }
    }
    boxes
}

fn effective_zoom_factor(app: &AppState) -> Option<ZoomFactor> {
    if matches!(app.zoom_mode, ZoomMode::Custom(_)) {
        return Some(app.zoom_factor);
    }
    let layout_page = app.layout.pages.get(app.current_page as usize)?;
    let page_width = app
        .page_dimensions
        .get(app.current_page as usize)
        .map(|dimensions| dimensions.0)
        .unwrap_or(app.first_page_dimensions.0)
        .max(1.0);
    Some(ZoomFactor::new(layout_page.width as f32 / page_width))
}

pub(crate) fn sync_effective_zoom(app: &mut AppState) {
    if matches!(app.zoom_mode, ZoomMode::Custom(_)) {
        let zoom = app.zoom_factor;
        app.update_cache_budget_for_zoom(zoom);
        return;
    }
    ensure_layout(app);
    let Some(zoom_factor) = effective_zoom_factor(app) else {
        return;
    };
    app.zoom_factor = zoom_factor;
    app.update_cache_budget_for_zoom(zoom_factor);
}

pub(crate) fn zoom_mode_index(mode: ZoomMode) -> i32 {
    match mode {
        ZoomMode::FitWidth => 1,
        ZoomMode::FitPage => 2,
        ZoomMode::ActualSize | ZoomMode::Custom(_) => 0,
    }
}

pub(crate) fn zoom_percentage(factor: ZoomFactor) -> String {
    format!("{}%", (factor.get() * 100.0).round())
}

pub(crate) fn update_zoom_ui(window: &AppWindow, mode: ZoomMode, factor: ZoomFactor) {
    window.set_zoom_mode(zoom_mode_index(mode));
    window.set_zoom_str(SharedString::from(zoom_percentage(factor)));
}

pub(crate) fn save_zoom_preference(app: &mut AppState) {
    app.preferences.zoom_mode = app.zoom_mode;
}

fn record_first_page_profile(app: &mut AppState) {
    if app.status.profile_recorded {
        return;
    }
    app.status.profile_recorded = true;
    let Some(started) = app.open_started_at else {
        return;
    };
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    if let Some(path) = env::var_os("BAREPDF_PROFILE_FILE") {
        let payload = format!("{{\"first_bitmap_ms\":{elapsed_ms:.2}}}\n");
        let _ = std::thread::Builder::new()
            .name("barepdf-profile-io".into())
            .spawn(move || {
                let _ = std::fs::write(path, payload);
            });
    }
}

pub(crate) fn apply_theme(window: &AppWindow, theme: ThemeMode) {
    window.set_current_theme(theme_index(theme));
    window
        .global::<ThemeTokens>()
        .set_theme_mode(theme_index(theme));
}

pub(crate) fn show_banner(window: &AppWindow, message: impl Into<SharedString>, can_retry: bool) {
    window.set_banner_text(message.into());
    window.set_banner_can_retry(can_retry);
    window.set_banner_update_action(false);
    window.set_banner_action_label(SharedString::default());
    window.set_banner_action_enabled(false);
    window.set_banner_visible(true);
}

struct PrefsSaveRequest {
    preferences: UserPreferences,
    path: PathBuf,
    done: Option<mpsc::SyncSender<bool>>,
}

fn get_prefs_sender() -> Option<&'static mpsc::Sender<PrefsSaveRequest>> {
    static SENDER: OnceLock<Option<mpsc::Sender<PrefsSaveRequest>>> = OnceLock::new();
    SENDER
        .get_or_init(|| {
            let (sender, receiver) = mpsc::channel();
            match std::thread::Builder::new()
                .name("barepdf-prefs-io".into())
                .spawn(move || run_prefs_worker(receiver))
            {
                Ok(_) => Some(sender),
                Err(error) => {
                    diagnostics::warn_redacted(DiagnosticEvent::PreferencesSave, &error);
                    None
                }
            }
        })
        .as_ref()
}

fn run_prefs_worker(receiver: mpsc::Receiver<PrefsSaveRequest>) {
    while let Ok(mut request) = receiver.recv() {
        let mut done_senders = Vec::new();
        if let Some(done) = request.done.take() {
            done_senders.push(done);
        }

        while let Ok(next) = receiver.try_recv() {
            if next.path == request.path {
                request.preferences = next.preferences;
                if let Some(done) = next.done {
                    done_senders.push(done);
                }
            } else {
                let res = save_to_file(&request.preferences, &request.path);
                let ok = res.is_ok();
                if let Err(ref error) = res {
                    diagnostics::warn_redacted(DiagnosticEvent::PreferencesSave, error);
                }
                for tx in done_senders.drain(..) {
                    let _ = tx.send(ok);
                }

                request = next;
                if let Some(done) = request.done.take() {
                    done_senders.push(done);
                }
            }
        }

        let res = save_to_file(&request.preferences, &request.path);
        let ok = res.is_ok();
        if let Err(ref error) = res {
            diagnostics::warn_redacted(DiagnosticEvent::PreferencesSave, error);
        }
        for tx in done_senders {
            let _ = tx.send(ok);
        }
    }
}

pub(crate) fn persist_preferences(
    preferences: &UserPreferences,
    preferences_path: &Path,
    window: Option<&AppWindow>,
) {
    if window.is_some() {
        if let Some(sender) = get_prefs_sender() {
            let req = PrefsSaveRequest {
                preferences: preferences.clone(),
                path: preferences_path.to_path_buf(),
                done: None,
            };
            if sender.send(req).is_ok() {
                return;
            }
        }
    } else if let Some(sender) = get_prefs_sender() {
        let (tx, rx) = mpsc::sync_channel(1);
        let req = PrefsSaveRequest {
            preferences: preferences.clone(),
            path: preferences_path.to_path_buf(),
            done: Some(tx),
        };
        if sender.send(req).is_ok() {
            if let Ok(ok) = rx.recv_timeout(Duration::from_secs(5)) {
                if !ok {
                    // Failure diagnostic event was already recorded in run_prefs_worker
                }
                return;
            }
        }
    }

    if let Err(error) = save_to_file(preferences, preferences_path) {
        diagnostics::warn_redacted(DiagnosticEvent::PreferencesSave, &error);
        if let Some(window) = window {
            show_banner(window, "Preferences could not be saved.", false);
        }
    }
}

pub(crate) fn parse_drop_paths(text: &str) -> Option<Result<PathBuf, &'static str>> {
    let paths = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let decoded = line
                .strip_prefix("file:///")
                .unwrap_or(line)
                .replace("%20", " ")
                .replace('/', "\\");
            PathBuf::from(decoded)
        })
        .collect::<Vec<_>>();
    if paths.is_empty() {
        return None;
    }
    if paths.len() != 1 {
        return Some(Err("Drop exactly one PDF file."));
    }
    let path = paths.into_iter().next()?;
    if !is_pdf_path(&path) {
        return Some(Err("Only PDF files are supported."));
    }
    Some(Ok(path))
}

pub(crate) fn is_pdf_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"))
}

pub(crate) fn validated_page_input(input: &str, page_count: u32) -> Option<u32> {
    input
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|page| (1..=page_count).contains(page))
        .map(|page| page - 1)
}

pub(crate) fn normalize_viewing_mode(mode: ViewingMode) -> ViewingMode {
    match mode {
        ViewingMode::SinglePage => ViewingMode::SinglePage,
        ViewingMode::TwoPageSpread => ViewingMode::TwoPageSpread,
        ViewingMode::BookMode => ViewingMode::BookMode,
        _ => ViewingMode::ContinuousVertical,
    }
}

pub(crate) fn theme_from_index(index: i32) -> ThemeMode {
    match index {
        1 => ThemeMode::Light,
        2 => ThemeMode::Dark,
        _ => ThemeMode::System,
    }
}

fn theme_index(theme: ThemeMode) -> i32 {
    match theme {
        ThemeMode::System => 0,
        ThemeMode::Light => 1,
        ThemeMode::Dark => 2,
    }
}

fn language_index(language: Language) -> i32 {
    match language {
        Language::System => 0,
        Language::English => 1,
        Language::Turkish => 2,
    }
}

pub(crate) fn view_mode_index(mode: ViewingMode) -> i32 {
    match mode {
        ViewingMode::SinglePage => 1,
        ViewingMode::TwoPageSpread => 2,
        ViewingMode::BookMode => 3,
        _ => 0,
    }
}

pub(crate) fn view_mode_label(mode: ViewingMode, language: ResolvedLanguage) -> &'static str {
    barepdf_i18n::t(
        language,
        match mode {
            ViewingMode::SinglePage => "view.mode.single",
            ViewingMode::TwoPageSpread => "view.mode.two_page",
            ViewingMode::BookMode => "view.mode.book",
            _ => "view.mode.continuous",
        },
    )
}

fn opened_document_status(language: ResolvedLanguage, name: &str, pages: u32) -> String {
    barepdf_i18n::t(language, "status.opened")
        .replace("{name}", name)
        .replace("{pages}", &pages.to_string())
}

pub(crate) fn update_ui_strings(window: &AppWindow, language: ResolvedLanguage) {
    macro_rules! set_text {
        ($setter:ident, $key:literal) => {
            window.$setter(SharedString::from(barepdf_i18n::t(language, $key)))
        };
    }
    set_text!(set_text_open, "open.file");
    set_text!(set_text_sidebar, "sidebar.toggle");
    set_text!(set_text_thumbnails, "sidebar.thumbnails");
    set_text!(set_text_outline, "sidebar.outline");
    set_text!(set_text_bookmarks, "sidebar.bookmarks");
    set_text!(set_text_new_tab, "tab.new");
    set_text!(set_text_view, "view.mode");
    set_text!(set_text_zoom_in, "zoom.in");
    set_text!(set_text_zoom_out, "zoom.out");
    set_text!(set_text_zoom, "zoom.label");
    set_text!(set_text_fit_width, "zoom.fit_width");
    set_text!(set_text_fit_page, "zoom.fit_page");
    set_text!(set_text_actual_size, "zoom.actual_size");
    set_text!(set_text_fullscreen, "fullscreen");
    set_text!(set_text_presentation, "presentation");
    set_text!(set_text_settings, "settings");
    set_text!(set_text_copy, "context.copy");
    set_text!(set_text_select_all, "context.select_all");
    set_text!(set_text_close, "settings.close");
    set_text!(set_text_empty_title, "empty.title");
    set_text!(set_text_empty_desc, "empty.desc");
    set_text!(set_text_no_outline, "outline.empty");
    set_text!(set_text_recent, "recent.title");
    set_text!(set_text_retry, "action.retry");
    set_text!(set_text_dismiss, "action.dismiss");
    set_text!(set_text_loading, "status.loading");
    set_text!(set_text_updates, "updates");
    set_text!(set_text_update_enabled, "updates.enabled");
    set_text!(set_text_update_disabled, "updates.disabled");
    set_text!(set_text_check_now, "updates.check_now");
    set_text!(set_text_print, "print.action");
    set_text!(set_text_cancel_print, "print.cancel");
    set_text!(set_text_toolbar_more, "toolbar.more");
    set_text!(set_text_toolbar_rotate, "toolbar.rotate");
    set_text!(set_text_toolbar_draw, "toolbar.draw");
    set_text!(set_text_toolbar_pan, "toolbar.pan");
    set_text!(set_text_toolbar_dock_top, "toolbar.dock_top");
    set_text!(set_text_toolbar_dock_bottom, "toolbar.dock_bottom");
    set_text!(set_text_toolbar_sign, "toolbar.sign");
    set_text!(set_text_context_find, "context.find");
    set_text!(set_text_context_highlight, "context.highlight");
    set_text!(set_text_context_rotate_cw, "context.rotate_cw");
    set_text!(set_text_context_fit_page, "context.fit_page");
    set_text!(set_text_draw_pen, "draw.pen");
    set_text!(set_text_draw_eraser, "draw.eraser");
    set_text!(set_text_draw_undo, "draw.undo");
    set_text!(set_text_draw_redo, "draw.redo");
    set_text!(set_text_draw_clear, "draw.clear");
    set_text!(set_text_draw_save, "draw.save");
    set_text!(set_text_draw_save_as, "draw.save_as");
    set_text!(set_text_draw_discard, "draw.discard");
    set_text!(set_text_sign_title, "sign.title");
    set_text!(set_text_sign_draw_tab, "sign.draw_tab");
    set_text!(set_text_sign_image_tab, "sign.image_tab");
    set_text!(set_text_sign_pick_image, "sign.pick_image");
    set_text!(set_text_sign_clear, "sign.clear");
    set_text!(set_text_sign_place, "sign.place");
    set_text!(set_text_sign_apply, "sign.apply");
    set_text!(set_text_sign_cancel, "sign.cancel");
    set_text!(set_text_print_preview_title, "print.preview.title");
    set_text!(
        set_text_print_preview_cancel_tooltip,
        "print.preview.cancel_tooltip"
    );
    set_text!(set_text_print_preview_empty, "print.preview.empty");
    set_text!(set_text_print_preview_page, "print.preview.page");
    set_text!(
        set_text_print_preview_page_range,
        "print.preview.page_range"
    );
    set_text!(
        set_text_print_preview_range_placeholder,
        "print.preview.range_placeholder"
    );
    set_text!(
        set_text_print_preview_range_accessible,
        "print.preview.range_accessible"
    );
    set_text!(
        set_text_print_preview_orientation,
        "print.preview.orientation"
    );
    set_text!(
        set_text_print_preview_orientation_auto,
        "print.preview.orientation.auto"
    );
    set_text!(
        set_text_print_preview_orientation_portrait,
        "print.preview.orientation.portrait"
    );
    set_text!(
        set_text_print_preview_orientation_landscape,
        "print.preview.orientation.landscape"
    );
    set_text!(set_text_print_preview_continue, "print.preview.continue");
    set_text!(set_text_print_preview_printer, "print.preview.printer");
    set_text!(
        set_text_print_preview_select_printer,
        "print.preview.select_printer"
    );
    set_text!(set_text_print_preview_copies, "print.preview.copies");
    set_text!(set_text_print_preview_all_pages, "print.preview.all_pages");
    set_text!(
        set_text_print_preview_current_page,
        "print.preview.current_page"
    );
    set_text!(
        set_text_print_preview_custom_range,
        "print.preview.custom_range"
    );
    set_text!(
        set_text_print_preview_more_settings,
        "print.preview.more_settings"
    );
    set_text!(
        set_text_print_preview_paper_size,
        "print.preview.paper_size"
    );
    set_text!(set_text_print_preview_duplex, "print.preview.duplex");
    set_text!(
        set_text_print_preview_duplex_off,
        "print.preview.duplex.off"
    );
    set_text!(
        set_text_print_preview_duplex_long,
        "print.preview.duplex.long"
    );
    set_text!(
        set_text_print_preview_duplex_short,
        "print.preview.duplex.short"
    );
    set_text!(set_text_print_preview_scale, "print.preview.scale");
    set_text!(set_text_print_preview_scale_fit, "print.preview.scale.fit");
    set_text!(
        set_text_print_preview_scale_custom,
        "print.preview.scale.custom"
    );
    set_text!(set_text_print_preview_n_up, "print.preview.n_up");
    set_text!(set_text_prev_page, "page.previous");
    set_text!(set_text_next_page, "page.next");
    set_text!(set_text_password_title, "password.title");
    set_text!(set_text_password_placeholder, "password.placeholder");
    set_text!(set_text_password_cancel, "password.cancel");
    set_text!(set_text_password_unlock, "password.unlock");
    set_text!(set_text_settings_language, "settings.language");
    set_text!(set_text_settings_theme, "settings.theme");
    set_text!(set_text_settings_system, "settings.theme.system");
    set_text!(set_text_settings_english, "language.english");
    set_text!(set_text_settings_turkish, "language.turkish");
    set_text!(set_text_settings_light, "settings.theme.light");
    set_text!(set_text_settings_dark, "settings.theme.dark");
    set_text!(set_text_settings_appearance, "settings.appearance");
    set_text!(set_text_minimize, "window.minimize");
    set_text!(set_text_maximize, "window.maximize");
    set_text!(set_text_restore, "window.restore");
    set_text!(set_text_fit, "toolbar.fit");
    set_text!(set_text_search, "toolbar.search");
    set_text!(set_text_command_palette, "toolbar.command_palette");
    set_text!(set_text_settings_developer, "settings.developer");
    set_text!(set_text_settings_website, "settings.project_website");
    set_text!(set_text_settings_manifesto, "settings.manifesto");
    set_text!(
        set_text_settings_manifesto_button,
        "settings.manifesto.button"
    );
    set_text!(set_text_settings_about, "settings.about");
    set_text!(set_text_settings_invert_colors, "settings_invert_colors");
    set_text!(set_text_tools_select_all, "tools.pages.select_all");
    set_text!(
        set_text_tools_clear_selection,
        "tools.pages.clear_selection"
    );
    set_text!(set_text_tools_convert_all, "tools.convert.all_pages");
    set_text!(set_text_tools_convert_custom, "tools.convert.custom_range");
    set_text!(set_text_tools_btn_convert_all, "tools.convert.btn_all");
    set_text!(set_text_tools, "tools.title");
    set_text!(set_text_tools_tooltip, "tools.tooltip");
    set_text!(set_text_tools_merge, "tools.merge");
    set_text!(set_text_tools_merge_desc, "tools.merge.desc");
    set_text!(set_text_tools_split, "tools.split");
    set_text!(set_text_tools_split_desc, "tools.split.desc");
    set_text!(set_text_tools_delete, "tools.delete_pages");
    set_text!(set_text_tools_delete_desc, "tools.delete_pages.desc");
    set_text!(set_text_tools_rotate, "tools.rotate");
    set_text!(set_text_tools_rotate_desc, "tools.rotate.desc");
    set_text!(set_text_tools_btn_add_files, "tools.btn.add_files");
    set_text!(set_text_tools_btn_move_up, "tools.btn.move_up");
    set_text!(set_text_tools_btn_move_down, "tools.btn.move_down");
    set_text!(set_text_tools_btn_remove, "tools.btn.remove");
    set_text!(set_text_tools_btn_clear, "tools.btn.clear");
    set_text!(set_text_tools_btn_cancel, "tools.btn.cancel");
    set_text!(set_text_tools_btn_save, "tools.btn.save");
    set_text!(set_text_tools_btn_execute, "tools.btn.execute");
    set_text!(set_text_tools_label_pages, "tools.label.pages");
    set_text!(set_text_tools_label_split_mode, "tools.label.split_mode");
    set_text!(set_text_tools_split_extract, "tools.split_mode.extract");
    set_text!(set_text_tools_split_separate, "tools.split_mode.separate");
    set_text!(set_text_tools_label_rotation, "tools.label.rotation");
    set_text!(set_text_tools_rotation_90, "tools.rotation.90");
    set_text!(set_text_tools_rotation_180, "tools.rotation.180");
    set_text!(set_text_tools_rotation_270, "tools.rotation.270");
    set_text!(set_text_tools_convert, "tools.convert");
    set_text!(set_text_tools_convert_desc, "tools.convert.desc");
    set_text!(set_text_tools_crop, "tools.crop");
    set_text!(set_text_tools_crop_desc, "tools.crop.desc");
    set_text!(set_text_tools_reorder, "tools.reorder");
    set_text!(set_text_tools_reorder_desc, "tools.organizer.desc");
    set_text!(set_text_tools_drop_merge, "tools.drop.merge");
    set_text!(set_text_tools_drop_split, "tools.drop.split");
    set_text!(set_text_tools_drop_delete, "tools.drop.delete");
    set_text!(set_text_tools_drop_rotate, "tools.drop.rotate");
    set_text!(set_text_tools_drop_convert, "tools.drop.convert");
    set_text!(set_text_tools_pages_unit, "tools.pages.unit");
    set_text!(set_text_tools_pages_empty_hint, "tools.pages.empty_hint");
    set_text!(
        set_text_tools_split_placeholder,
        "tools.range.split_placeholder"
    );
    set_text!(
        set_text_tools_delete_placeholder,
        "tools.range.delete_placeholder"
    );
    set_text!(
        set_text_tools_rotate_placeholder,
        "tools.range.rotate_placeholder"
    );
    set_text!(set_text_tools_format, "tools.format");
    set_text!(set_text_tools_resolution, "tools.resolution");
    set_text!(set_text_tools_jpeg_quality, "tools.jpeg_quality");
    set_text!(set_text_tools_merge_drag_hint, "tools.merge.drag_hint");
    set_text!(
        set_text_tools_merge_dragged_hint,
        "tools.merge.dragged_hint"
    );
}

static UNIQUE_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

fn unique_id() -> u64 {
    UNIQUE_ID_COUNTER.fetch_add(1, Ordering::Relaxed)
}

pub fn update_smartboard_scale(window: &AppWindow, manual_scale: Option<f32>) {
    let multiplier = manual_scale.unwrap_or_else(|| {
        let size = window.window().size();
        if size.width >= 3840 {
            1.5
        } else {
            1.0
        }
    });
    window
        .global::<ThemeTokens>()
        .set_smartboard_mode(multiplier > 1.2);
    window
        .global::<ThemeTokens>()
        .set_scale_multiplier(multiplier);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_opens_welcome_when_no_document_was_requested() {
        assert!(should_open_welcome_document(false, false, false));
        assert!(!should_open_welcome_document(false, false, true));
    }

    #[test]
    fn startup_preserves_explicit_and_saved_documents() {
        assert!(!should_open_welcome_document(true, false, false));
        assert!(!should_open_welcome_document(false, true, false));
    }

    #[test]
    fn generation_refresh_requeues_each_visible_surface_once() {
        let mut calls = [0_u8; 3];

        run_generation_refreshes(
            &mut calls,
            |calls| calls[0] += 1,
            |calls| calls[1] += 1,
            |calls| calls[2] += 1,
        );

        assert_eq!(calls, [1, 1, 1]);
    }

    #[test]
    fn initial_thumbnail_window_includes_the_first_page_without_scroll() {
        let pages = thumbnail_render_window(12, 0.0, THUMB_ROW_HEIGHT);

        assert_eq!(pages.start, 0);
        assert!(pages.contains(&0));
    }

    #[test]
    fn page_input_is_one_based_and_bounded() {
        assert_eq!(validated_page_input("1", 12), Some(0));
        assert_eq!(validated_page_input("12", 12), Some(11));
        assert_eq!(validated_page_input("0", 12), None);
        assert_eq!(validated_page_input("13", 12), None);
        assert_eq!(validated_page_input("abc", 12), None);
    }

    #[test]
    fn opened_document_status_uses_the_selected_language_template() {
        assert_eq!(
            opened_document_status(ResolvedLanguage::Turkish, "örnek.pdf", 2),
            "örnek.pdf (2 sayfa)"
        );
    }

    #[test]
    fn supported_view_modes_preserve_book_mode() {
        assert_eq!(
            normalize_viewing_mode(ViewingMode::BookMode),
            ViewingMode::BookMode
        );
        assert_eq!(
            normalize_viewing_mode(ViewingMode::TwoPageSpread),
            ViewingMode::TwoPageSpread
        );
        assert_eq!(
            normalize_viewing_mode(ViewingMode::SinglePage),
            ViewingMode::SinglePage
        );
        assert_eq!(view_mode_index(ViewingMode::BookMode), 3);
        assert_eq!(
            view_mode_label(ViewingMode::BookMode, ResolvedLanguage::English),
            "Book View"
        );
    }

    #[test]
    fn dropped_file_must_be_one_pdf() {
        assert!(matches!(parse_drop_paths("C:/book.pdf"), Some(Ok(_))));
        assert!(matches!(
            parse_drop_paths("C:/one.pdf\nC:/two.pdf"),
            Some(Err(_))
        ));
        assert!(matches!(parse_drop_paths("C:/note.txt"), Some(Err(_))));
    }

    #[test]
    fn theme_indices_map_to_all_supported_modes() {
        assert_eq!(theme_from_index(0), ThemeMode::System);
        assert_eq!(theme_from_index(1), ThemeMode::Light);
        assert_eq!(theme_from_index(2), ThemeMode::Dark);
    }

    #[test]
    fn zoom_mode_indices_distinguish_fit_modes() {
        assert_eq!(zoom_mode_index(ZoomMode::Custom(ZoomFactor::default())), 0);
        assert_eq!(zoom_mode_index(ZoomMode::ActualSize), 0);
        assert_eq!(zoom_mode_index(ZoomMode::FitWidth), 1);
        assert_eq!(zoom_mode_index(ZoomMode::FitPage), 2);
    }

    #[test]
    fn outline_flattens_nested_targets_and_respects_expansion() {
        let outline = vec![OutlineNode {
            title: "Chapter".into(),
            page_index: None,
            children: vec![OutlineNode {
                title: "Section".into(),
                page_index: Some(3),
                children: Vec::new(),
            }],
        }];
        let mut expanded = HashSet::new();
        expanded.insert(vec![0]);
        let mut items = Vec::new();
        let mut flat = Vec::new();
        flatten_outline(&outline, &expanded, &mut items, &mut flat);
        assert_eq!(items.len(), 2);
        assert_eq!(items[1].depth, 1);
        assert_eq!(flat[1].page_index, Some(3));
    }

    #[test]
    fn outline_flattening_has_a_fixed_item_limit() {
        let outline = (0..=MAX_OUTLINE_ITEMS)
            .map(|index| OutlineNode {
                title: index.to_string(),
                page_index: None,
                children: Vec::new(),
            })
            .collect::<Vec<_>>();
        let mut items = Vec::new();
        let mut flat = Vec::new();

        flatten_outline(&outline, &HashSet::new(), &mut items, &mut flat);

        assert_eq!(items.len(), MAX_OUTLINE_ITEMS);
        assert_eq!(flat.len(), MAX_OUTLINE_ITEMS);
    }

    #[test]
    fn active_scroll_does_not_allow_anchor_restore() {
        let now = Instant::now();
        assert!(user_is_scrolling(
            Some(now - Duration::from_millis(50)),
            now
        ));
        assert!(!user_is_scrolling(
            Some(now - Duration::from_millis(250)),
            now
        ));
        assert!(!user_is_scrolling(None, now));
    }

    #[test]
    fn presentation_render_is_bounded_and_keeps_aspect_ratio() {
        let (width, height) = presentation_render_size((612.0, 792.0), (3840, 2160), 2.0);
        assert!(width <= PRESENTATION_MAX_RENDER_EDGE);
        assert!(height <= PRESENTATION_MAX_RENDER_EDGE);
        assert!((width as f32 / height as f32 - 612.0 / 792.0).abs() < 0.01);
    }

    #[test]
    fn page_render_size_fits_image_cache_budget() {
        let (width, height) = fit_bitmap_to_budget(4096, 4096, PAGE_IMAGE_BUDGET);

        assert!(
            usize::try_from(width)
                .unwrap()
                .saturating_mul(usize::try_from(height).unwrap())
                .saturating_mul(std::mem::size_of::<Rgba8Pixel>())
                <= PAGE_IMAGE_BUDGET
        );
        const { assert!(PAGE_IMAGE_BUDGET <= UI_IMAGE_CACHE_BUDGET) };
    }

    #[test]
    fn zoom_350_percent_standard_page_fits_within_page_budget() {
        // A4: 595 x 842 at 350% (3.5x) zoom = 2083 x 2947 pixels (~24.5 MB RGBA8)
        let (width, height) = fit_bitmap_to_budget(2083, 2947, PAGE_IMAGE_BUDGET);
        assert_eq!((width, height), (2083, 2947));

        // Letter: 612 x 792 at 350% (3.5x) zoom = 2142 x 2772 pixels (~23.8 MB RGBA8)
        let (width, height) = fit_bitmap_to_budget(2142, 2772, PAGE_IMAGE_BUDGET);
        assert_eq!((width, height), (2142, 2772));
    }

    #[test]
    fn invert_rgba_pixels_inverts_rgb_and_preserves_alpha() {
        let mut pixels = [
            0, 10, 200, 255, // Pixel 1
            255, 245, 55, 128, // Pixel 2
            128, 128, 128, 0, // Pixel 3
        ];
        invert_rgba_pixels(&mut pixels);
        assert_eq!(
            pixels,
            [255, 245, 55, 255, 0, 10, 200, 128, 127, 127, 127, 0,]
        );
    }

    #[test]
    fn invert_rgba_pixels_handles_arbitrary_pixel_counts() {
        for count in [0, 1, 2, 3, 4, 7, 8, 15, 16, 65] {
            let mut pixels = Vec::with_capacity(count * 4);
            let mut expected = Vec::with_capacity(count * 4);
            for i in 0..count {
                let r = (i * 7) as u8;
                let g = (i * 13) as u8;
                let b = (i * 17) as u8;
                let a = (i * 23) as u8;
                pixels.extend_from_slice(&[r, g, b, a]);
                expected.extend_from_slice(&[255 - r, 255 - g, 255 - b, a]);
            }
            invert_rgba_pixels(&mut pixels);
            assert_eq!(pixels, expected, "failed for count={count}");
        }
    }

    #[test]
    fn snapshot_sessions_preserves_bookmarks_for_open_tabs() {
        use barepdf_core::preferences::BookmarkEntry;
        let mut app = AppState::new(UserPreferences::default());
        let path = std::path::PathBuf::from("test_doc.pdf");
        let _ = app.application.tabs.open(path.clone(), "test_doc".into());
        let bookmark = BookmarkEntry {
            page_index: 3,
            title: "Important Section".into(),
            created_unix: 12345678,
        };
        app.preferences.open_tabs = vec![DocumentSession {
            path: path.clone(),
            page_index: 2,
            scroll_y: 100.0,
            zoom_mode: ZoomMode::FitWidth,
            bookmarks: vec![bookmark.clone()],
        }];

        let (sessions, _active_index) = snapshot_sessions(&app);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].path, path);
        assert_eq!(sessions[0].bookmarks, vec![bookmark]);
    }

    #[test]
    fn visible_page_indices_skips_prefetch_at_high_zoom() {
        crate::presentation::test_support::run_on_ui_thread(|| {
            let mut app = AppState::new(UserPreferences::default());
            let doc_id = DocumentId::new(1);
            crate::application::DocumentController::begin_open(
                &mut app.application,
                doc_id,
                PathBuf::from("test.pdf"),
                Instant::now(),
            );
            let _ = crate::application::DocumentController::opened(
                &mut app.application,
                doc_id,
                10,
                10_000,
            );

            app.page_dimensions = Arc::new(vec![(600.0, 800.0); 10]);
            app.viewport_width = 800;
            app.viewport_height = 600;
            app.layout = ContinuousLayout::compute(
                &app.page_dimensions,
                800,
                600,
                ZoomMode::FitPage,
                1.0,
                10.0,
            );
            app.current_page = 4;
            let window = AppWindow::new().unwrap();
            window.set_current_scroll_y(-app.layout.pages[4].y_offset);

            // At zoom < 3.0 (default 1.0), ±2 neighbors are included
            app.zoom_factor = ZoomFactor::new(1.0);
            let normal_indices = visible_page_indices(&app, &window);
            assert!(!normal_indices.contains(&1));
            assert!(normal_indices.contains(&2));
            assert!(normal_indices.contains(&3));
            assert!(normal_indices.contains(&4));
            assert!(normal_indices.contains(&5));
            assert!(normal_indices.contains(&6));
            assert!(!normal_indices.contains(&7));

            // At zoom >= 3.0, off-screen ±2 neighbors are skipped
            app.zoom_factor = ZoomFactor::new(3.0);
            let high_zoom_indices = visible_page_indices(&app, &window);
            // Page 4 is visible; neighbors 2, 3, 5, and 6 are not prefetched if not in viewport
            assert_eq!(high_zoom_indices, vec![4]);
        });
    }

    #[test]
    fn update_smartboard_scale_applies_thresholds_and_manual_overrides() {
        crate::presentation::test_support::run_on_ui_thread(|| {
            let window = AppWindow::new().unwrap();
            update_smartboard_scale(&window, Some(1.5));
            assert!(window.global::<ThemeTokens>().get_smartboard_mode());
            assert!((window.global::<ThemeTokens>().get_scale_multiplier() - 1.5).abs() < 1e-4);

            update_smartboard_scale(&window, Some(1.0));
            assert!(!window.global::<ThemeTokens>().get_smartboard_mode());
            assert!((window.global::<ThemeTokens>().get_scale_multiplier() - 1.0).abs() < 1e-4);
        });
    }

    #[test]
    fn kinetic_scroll_physics_decay_cutoff_and_boundary_clamping() {
        use barepdf_core::{PageCount, PageIndex, PdfError, RawBitmap, Rotation};
        use barepdf_pdf::{OutlineNode, PdfBackend, PdfDocument, TextSpan};

        struct MockDoc;
        impl PdfDocument for MockDoc {
            fn page_count(&self) -> Result<PageCount, PdfError> {
                Ok(PageCount::ONE)
            }
            fn page_dimensions(&self, _page_index: PageIndex) -> Result<(f32, f32), PdfError> {
                Ok((600.0, 800.0))
            }
            fn render_page(
                &self,
                _page_index: PageIndex,
                _target_width: u32,
                _target_height: u32,
                _rotation: Rotation,
            ) -> Result<RawBitmap, PdfError> {
                RawBitmap::new(1, 1, vec![0, 0, 0, 255])
                    .map_err(|e| PdfError::InvalidPdfReason(e.to_string()))
            }
            fn extract_text(&self, _page_index: PageIndex) -> Result<String, PdfError> {
                Ok(String::new())
            }
            fn extract_text_spans(
                &self,
                _page_index: PageIndex,
            ) -> Result<Vec<TextSpan>, PdfError> {
                Ok(Vec::new())
            }
            fn get_page_text_geometry(
                &self,
                page_index: PageIndex,
            ) -> Result<barepdf_core::PageTextGeometry, PdfError> {
                Ok(barepdf_core::PageTextGeometry {
                    page_index,
                    glyphs: Vec::new(),
                    links: Vec::new(),
                })
            }
            fn get_outline(&self) -> Result<Vec<OutlineNode>, PdfError> {
                Ok(Vec::new())
            }
        }

        struct MockBackend;
        impl PdfBackend for MockBackend {
            fn open_path(
                &self,
                _path: &std::path::Path,
                _password: Option<&str>,
            ) -> Result<Box<dyn PdfDocument>, PdfError> {
                Ok(Box::new(MockDoc))
            }
            fn open_bytes(
                &self,
                _bytes: Vec<u8>,
                _password: Option<&str>,
            ) -> Result<Box<dyn PdfDocument>, PdfError> {
                Ok(Box::new(MockDoc))
            }
        }

        crate::presentation::test_support::run_on_ui_thread(|| {
            let window = AppWindow::new().unwrap();
            let state = Rc::new(RefCell::new(AppState::new(UserPreferences::default())));
            let scheduler =
                RenderScheduler::spawn(MockBackend, barepdf_core::MemoryBudget::default());

            // Configure document layout
            let total_height = 2000.0;
            let viewport_height = window.get_pdf_viewport_height().max(240.0).round();
            let max_scroll = (viewport_height - total_height).min(0.0);
            {
                let mut app = state.borrow_mut();
                app.viewport_height = viewport_height as u32;
                app.layout.total_height = total_height;
                window.set_current_scroll_y(-500.0);
            }

            // 1. Friction decay step
            state.borrow_mut().kinetic_scroll.start(100.0);
            process_view_changes(&window, &state, &scheduler);
            assert!(state.borrow().kinetic_scroll.active);
            let expected_vel = 100.0 * 0.94;
            assert!((state.borrow().kinetic_scroll.velocity_y - expected_vel).abs() < 1e-4);
            assert_eq!(window.get_current_scroll_y(), -500.0 + expected_vel);

            // 2. Velocity cutoff below 0.5 deactivates kinetic scroll
            state.borrow_mut().kinetic_scroll.velocity_y = 0.52; // 0.52 * 0.94 = 0.4888 < 0.5
            process_view_changes(&window, &state, &scheduler);
            assert!(!state.borrow().kinetic_scroll.active);

            // 3. Clamping and cutoff at upper boundary (0.0)
            window.set_current_scroll_y(-10.0);
            state.borrow_mut().kinetic_scroll.start(50.0);
            process_view_changes(&window, &state, &scheduler);
            assert_eq!(window.get_current_scroll_y(), 0.0);
            assert!(!state.borrow().kinetic_scroll.active);

            // 4. Clamping and cutoff at lower boundary (max_scroll)
            window.set_current_scroll_y(max_scroll + 20.0);
            state.borrow_mut().kinetic_scroll.start(-50.0);
            process_view_changes(&window, &state, &scheduler);
            assert_eq!(window.get_current_scroll_y(), max_scroll);
            assert!(!state.borrow().kinetic_scroll.active);

            scheduler.shutdown();
        });
    }

    #[test]
    fn trim_caches_to_window_evicts_distant_pages_and_coalesces_worker_commands() {
        use barepdf_core::{PageCount, PageIndex, PdfError, RawBitmap, Rotation};
        use barepdf_pdf::{OutlineNode, PdfBackend, PdfDocument, TextSpan};

        struct MockDoc;
        impl PdfDocument for MockDoc {
            fn page_count(&self) -> Result<PageCount, PdfError> {
                Ok(PageCount::new(10).expect("non-zero"))
            }
            fn page_dimensions(&self, _page_index: PageIndex) -> Result<(f32, f32), PdfError> {
                Ok((600.0, 800.0))
            }
            fn render_page(
                &self,
                _page_index: PageIndex,
                _target_width: u32,
                _target_height: u32,
                _rotation: Rotation,
            ) -> Result<RawBitmap, PdfError> {
                RawBitmap::new(1, 1, vec![0, 0, 0, 255])
                    .map_err(|e| PdfError::InvalidPdfReason(e.to_string()))
            }
            fn extract_text(&self, _page_index: PageIndex) -> Result<String, PdfError> {
                Ok(String::new())
            }
            fn extract_text_spans(
                &self,
                _page_index: PageIndex,
            ) -> Result<Vec<TextSpan>, PdfError> {
                Ok(Vec::new())
            }
            fn get_page_text_geometry(
                &self,
                page_index: PageIndex,
            ) -> Result<barepdf_core::PageTextGeometry, PdfError> {
                Ok(barepdf_core::PageTextGeometry {
                    page_index,
                    glyphs: Vec::new(),
                    links: Vec::new(),
                })
            }
            fn get_outline(&self) -> Result<Vec<OutlineNode>, PdfError> {
                Ok(Vec::new())
            }
        }

        struct MockBackend;
        impl PdfBackend for MockBackend {
            fn open_path(
                &self,
                _path: &std::path::Path,
                _password: Option<&str>,
            ) -> Result<Box<dyn PdfDocument>, PdfError> {
                Ok(Box::new(MockDoc))
            }
            fn open_bytes(
                &self,
                _bytes: Vec<u8>,
                _password: Option<&str>,
            ) -> Result<Box<dyn PdfDocument>, PdfError> {
                Ok(Box::new(MockDoc))
            }
        }

        let mut app = AppState::new(UserPreferences::default());
        let doc1 = DocumentId::new(1);
        let doc2 = DocumentId::new(2);
        crate::application::DocumentController::begin_open(
            &mut app.application,
            doc1,
            PathBuf::from("doc1.pdf"),
            Instant::now(),
        );
        let _ =
            crate::application::DocumentController::opened(&mut app.application, doc1, 10, 10_000);

        for page in 0..10 {
            app.page_images
                .insert(doc1, page, RenderKind::Page, Image::default(), 1024);
        }
        app.page_images
            .insert(doc2, 0, RenderKind::Page, Image::default(), 1024);
        app.thumbnail_images
            .insert(doc2, 0, RenderKind::Thumbnail, Image::default(), 512);

        let scheduler = RenderScheduler::spawn(MockBackend, barepdf_core::MemoryBudget::default());
        trim_caches_to_window(&mut app, &scheduler, &[2, 3, 4, 5, 6], false);

        for page in 0..10 {
            assert_eq!(
                app.page_images.contains_key(doc1, page, RenderKind::Page),
                (2..=6).contains(&page)
            );
        }
        assert!(app.page_images.contains_key(doc2, 0, RenderKind::Page));
        assert_eq!(app.last_trimmed_cache, Some((doc1, 2, 6, false)));

        // Idle trim evicts inactive document UI caches too
        trim_caches_to_window(&mut app, &scheduler, &[2, 3, 4, 5, 6], true);
        assert!(!app.page_images.contains_key(doc2, 0, RenderKind::Page));
        assert!(!app
            .thumbnail_images
            .contains_key(doc2, 0, RenderKind::Thumbnail));
        assert_eq!(app.last_trimmed_cache, Some((doc1, 2, 6, true)));
        let _ = scheduler.shutdown();
    }

    #[test]
    fn persist_preferences_synchronously_saves_when_window_is_none() {
        let temp_dir = tempfile::tempdir().expect("create temp dir");
        let path = temp_dir.path().join("config.json");
        let prefs = UserPreferences {
            last_window_width: 1234,
            last_window_height: 5678,
            ..UserPreferences::default()
        };

        persist_preferences(&prefs, &path, None);

        let loaded = crate::infrastructure::load(&path);
        assert_eq!(loaded.last_window_width, 1234);
        assert_eq!(loaded.last_window_height, 5678);
    }

    #[test]
    fn persist_preferences_coalesces_rapid_updates() {
        let temp_dir = tempfile::tempdir().expect("create temp dir");
        let path = temp_dir.path().join("config_coalesce.json");

        if let Some(sender) = get_prefs_sender() {
            for i in 1..=20 {
                let prefs = UserPreferences {
                    last_window_width: 1000 + i,
                    ..UserPreferences::default()
                };
                let _ = sender.send(PrefsSaveRequest {
                    preferences: prefs,
                    path: path.clone(),
                    done: None,
                });
            }
        }

        let prefs = UserPreferences {
            last_window_width: 9999,
            ..UserPreferences::default()
        };
        persist_preferences(&prefs, &path, None);

        let loaded = crate::infrastructure::load(&path);
        assert_eq!(loaded.last_window_width, 9999);
    }

    #[test]
    fn begin_open_and_render_events_manage_secret_password_lifecycle() {
        use barepdf_core::{PageCount, PageIndex, PdfError, RawBitmap, Rotation};
        use barepdf_pdf::{OutlineNode, PdfBackend, PdfDocument, TextSpan};

        struct MockDoc;
        impl PdfDocument for MockDoc {
            fn page_count(&self) -> Result<PageCount, PdfError> {
                Ok(PageCount::ONE)
            }
            fn page_dimensions(&self, _page_index: PageIndex) -> Result<(f32, f32), PdfError> {
                Ok((600.0, 800.0))
            }
            fn render_page(
                &self,
                _page_index: PageIndex,
                _target_width: u32,
                _target_height: u32,
                _rotation: Rotation,
            ) -> Result<RawBitmap, PdfError> {
                RawBitmap::new(1, 1, vec![0, 0, 0, 255])
                    .map_err(|e| PdfError::InvalidPdfReason(e.to_string()))
            }
            fn extract_text(&self, _page_index: PageIndex) -> Result<String, PdfError> {
                Ok(String::new())
            }
            fn extract_text_spans(
                &self,
                _page_index: PageIndex,
            ) -> Result<Vec<TextSpan>, PdfError> {
                Ok(Vec::new())
            }
            fn get_page_text_geometry(
                &self,
                page_index: PageIndex,
            ) -> Result<barepdf_core::PageTextGeometry, PdfError> {
                Ok(barepdf_core::PageTextGeometry {
                    page_index,
                    glyphs: Vec::new(),
                    links: Vec::new(),
                })
            }
            fn get_outline(&self) -> Result<Vec<OutlineNode>, PdfError> {
                Ok(Vec::new())
            }
        }

        struct MockBackend;
        impl PdfBackend for MockBackend {
            fn open_path(
                &self,
                _path: &std::path::Path,
                _password: Option<&str>,
            ) -> Result<Box<dyn PdfDocument>, PdfError> {
                Ok(Box::new(MockDoc))
            }
            fn open_bytes(
                &self,
                _bytes: Vec<u8>,
                _password: Option<&str>,
            ) -> Result<Box<dyn PdfDocument>, PdfError> {
                Ok(Box::new(MockDoc))
            }
        }

        crate::presentation::test_support::run_on_ui_thread(|| {
            let temp_dir = tempfile::tempdir().expect("tempdir");
            let enc_path = temp_dir.path().join("encrypted.pdf");
            let corrupt_path = temp_dir.path().join("corrupt.pdf");
            let invalid_pages_path = temp_dir.path().join("invalid_pages.pdf");
            let queue_down_path = temp_dir.path().join("queue_down.pdf");
            for path in [
                &enc_path,
                &corrupt_path,
                &invalid_pages_path,
                &queue_down_path,
            ] {
                std::fs::write(path, b"%PDF-1.4\n").expect("stub pdf");
            }
            let prefs_path = temp_dir.path().join("prefs.json");

            let window = AppWindow::new().expect("window");
            let state = Rc::new(RefCell::new(AppState::new(UserPreferences::default())));
            let scheduler =
                RenderScheduler::spawn(MockBackend, barepdf_core::MemoryBudget::default());

            // 1. Incorrect password immediately clears pending password.
            begin_open(
                enc_path.clone(),
                Some(SecretPassword::new("wrong-pass".into())),
                &state,
                &scheduler,
                &window,
            );
            let doc1 = DocumentId::new(
                state
                    .borrow()
                    .application
                    .tabs
                    .active_id()
                    .expect("tab1")
                    .get(),
            );
            assert_eq!(
                state
                    .borrow()
                    .pending_document_password(doc1)
                    .map(SecretPassword::expose),
                Some("wrong-pass")
            );
            assert!(state.borrow().document_password(doc1).is_none());

            handle_render_event(
                RenderEvent::Error {
                    request_id: None,
                    document_id: doc1,
                    generation: None,
                    error: RenderError::Pdf(PdfError::IncorrectPassword),
                },
                &window,
                &state,
                &scheduler,
                &prefs_path,
            );
            assert!(state.borrow().pending_document_password(doc1).is_none());
            assert!(state.borrow().document_password(doc1).is_none());

            // 2. Correct password promotes pending -> active on DocumentOpened.
            begin_open(
                enc_path,
                Some(SecretPassword::new("right-password".into())),
                &state,
                &scheduler,
                &window,
            );
            handle_render_event(
                RenderEvent::DocumentOpened {
                    document_id: doc1,
                    page_count: 1,
                    first_page_dimensions: (600.0, 800.0),
                },
                &window,
                &state,
                &scheduler,
                &prefs_path,
            );
            assert!(state.borrow().pending_document_password(doc1).is_none());
            assert_eq!(
                state
                    .borrow()
                    .document_password(doc1)
                    .map(SecretPassword::expose),
                Some("right-password")
            );

            // 3. Generic open failure clears second document's pending/active password without harming doc1.
            begin_open(
                corrupt_path,
                Some(SecretPassword::new("corrupt-secret".into())),
                &state,
                &scheduler,
                &window,
            );
            let doc2 = DocumentId::new(
                state
                    .borrow()
                    .application
                    .tabs
                    .active_id()
                    .expect("tab2")
                    .get(),
            );
            assert_ne!(doc1, doc2);
            handle_render_event(
                RenderEvent::Error {
                    request_id: None,
                    document_id: doc2,
                    generation: None,
                    error: RenderError::Pdf(PdfError::InvalidPdfReason("corrupt".into())),
                },
                &window,
                &state,
                &scheduler,
                &prefs_path,
            );
            assert!(state.borrow().pending_document_password(doc2).is_none());
            assert!(state.borrow().document_password(doc2).is_none());
            assert_eq!(
                state
                    .borrow()
                    .document_password(doc1)
                    .map(SecretPassword::expose),
                Some("right-password")
            );

            // 4. InvalidPageCount clears pending password.
            begin_open(
                invalid_pages_path,
                Some(SecretPassword::new("too-many-pages".into())),
                &state,
                &scheduler,
                &window,
            );
            let doc3 = DocumentId::new(
                state
                    .borrow()
                    .application
                    .tabs
                    .active_id()
                    .expect("tab3")
                    .get(),
            );
            handle_render_event(
                RenderEvent::DocumentOpened {
                    document_id: doc3,
                    page_count: MAX_DOCUMENT_PAGES + 1,
                    first_page_dimensions: (600.0, 800.0),
                },
                &window,
                &state,
                &scheduler,
                &prefs_path,
            );
            assert!(state.borrow().pending_document_password(doc3).is_none());
            assert!(state.borrow().document_password(doc3).is_none());

            // 5. Queue send failure cancels open and clears pending password.
            let _ = scheduler.shutdown();
            begin_open(
                queue_down_path,
                Some(SecretPassword::new("unsent-secret".into())),
                &state,
                &scheduler,
                &window,
            );
            let doc4 = DocumentId::new(
                state
                    .borrow()
                    .application
                    .tabs
                    .active_id()
                    .expect("tab4")
                    .get(),
            );
            assert!(state.borrow().pending_document_password(doc4).is_none());
            assert!(state.borrow().document_password(doc4).is_none());
        });
    }

    #[test]
    fn viewport_sample_skips_minimized_and_zero_sized_frames() {
        let mut app = AppState::new(UserPreferences::default());
        app.viewport_width = 1280;
        app.viewport_height = 860;
        let now = Instant::now();

        let minimized = ViewportSample {
            minimized: true,
            raw_window_width: 1280,
            raw_window_height: 860,
            raw_viewport_width: 1020.0,
            raw_viewport_height: 780.0,
            scale_factor: 1.0,
        };
        assert!(!update_viewport_from_sample(&mut app, minimized, now));
        assert_eq!(app.viewport_width, 1280);
        assert_eq!(app.viewport_height, 860);
        assert_eq!(app.resize_changed_at, None);

        let zero_window = ViewportSample {
            minimized: false,
            raw_window_width: 0,
            raw_window_height: 0,
            raw_viewport_width: 240.0,
            raw_viewport_height: 240.0,
            scale_factor: 1.0,
        };
        assert!(!update_viewport_from_sample(&mut app, zero_window, now));
        assert_eq!(app.viewport_width, 1280);
        assert_eq!(app.viewport_height, 860);
        assert_eq!(app.resize_changed_at, None);

        let zero_viewport = ViewportSample {
            minimized: false,
            raw_window_width: 800,
            raw_window_height: 80,
            raw_viewport_width: 540.0,
            raw_viewport_height: 0.0,
            scale_factor: 1.0,
        };
        assert!(!update_viewport_from_sample(&mut app, zero_viewport, now));
        assert_eq!(app.viewport_height, 860);
        assert_eq!(app.resize_changed_at, None);

        let restored = ViewportSample {
            minimized: false,
            raw_window_width: 1100,
            raw_window_height: 760,
            raw_viewport_width: 1100.0,
            raw_viewport_height: 680.0,
            scale_factor: 1.0,
        };
        assert!(update_viewport_from_sample(&mut app, restored, now));
        assert_eq!(app.viewport_width, 1100);
        assert_eq!(app.viewport_height, 680);
        assert_eq!(app.resize_changed_at, Some(now));
    }

    #[test]
    fn delayed_resize_invalidate_layout_uses_prior_layout_viewport_height_for_anchor() {
        use barepdf_core::{PageCount, PageIndex, PdfError, RawBitmap, Rotation};
        use barepdf_pdf::{OutlineNode, PdfBackend, PdfDocument, TextSpan};

        struct MockDoc;
        impl PdfDocument for MockDoc {
            fn page_count(&self) -> Result<PageCount, PdfError> {
                Ok(PageCount::new(10).expect("10 pages"))
            }
            fn page_dimensions(&self, _page_index: PageIndex) -> Result<(f32, f32), PdfError> {
                Ok((612.0, 792.0))
            }
            fn render_page(
                &self,
                _page_index: PageIndex,
                _target_width: u32,
                _target_height: u32,
                _rotation: Rotation,
            ) -> Result<RawBitmap, PdfError> {
                RawBitmap::new(1, 1, vec![0, 0, 0, 255])
                    .map_err(|e| PdfError::InvalidPdfReason(e.to_string()))
            }
            fn extract_text(&self, _page_index: PageIndex) -> Result<String, PdfError> {
                Ok(String::new())
            }
            fn extract_text_spans(
                &self,
                _page_index: PageIndex,
            ) -> Result<Vec<TextSpan>, PdfError> {
                Ok(Vec::new())
            }
            fn get_page_text_geometry(
                &self,
                page_index: PageIndex,
            ) -> Result<barepdf_core::PageTextGeometry, PdfError> {
                Ok(barepdf_core::PageTextGeometry {
                    page_index,
                    glyphs: Vec::new(),
                    links: Vec::new(),
                })
            }
            fn get_outline(&self) -> Result<Vec<OutlineNode>, PdfError> {
                Ok(Vec::new())
            }
        }

        struct MockBackend;
        impl PdfBackend for MockBackend {
            fn open_path(
                &self,
                _path: &std::path::Path,
                _password: Option<&str>,
            ) -> Result<Box<dyn PdfDocument>, PdfError> {
                Ok(Box::new(MockDoc))
            }
            fn open_bytes(
                &self,
                _bytes: Vec<u8>,
                _password: Option<&str>,
            ) -> Result<Box<dyn PdfDocument>, PdfError> {
                Ok(Box::new(MockDoc))
            }
        }

        crate::presentation::test_support::run_on_ui_thread(|| {
            let mut app = AppState::new(UserPreferences::default());
            let doc_id = DocumentId::new(91);
            DocumentController::begin_open(
                &mut app.application,
                doc_id,
                PathBuf::from("anchor.pdf"),
                Instant::now(),
            );
            let _ = DocumentController::opened(&mut app.application, doc_id, 10, 10_000);
            app.viewing_mode = ViewingMode::ContinuousVertical;
            app.zoom_mode = ZoomMode::FitPage;
            app.first_page_dimensions = (612.0, 792.0);
            app.page_dimensions = Arc::new(vec![(612.0, 792.0); 10]);
            app.viewport_width = 240;
            app.viewport_height = 240;
            ensure_layout(&mut app);
            assert_eq!(app.layout_viewport_height, 240);

            let window = AppWindow::new().expect("window");
            let scheduler =
                RenderScheduler::spawn(MockBackend, barepdf_core::MemoryBudget::default());

            // Delayed resize: viewport changes 100ms before invalidate_layout_and_render runs.
            // `app.layout` still corresponds to `layout_viewport_height == 240`.
            window.set_current_scroll_y(0.0);
            app.viewport_width = 1280;
            app.viewport_height = 900;
            assert_eq!(app.layout_viewport_height, 240);

            invalidate_layout_and_render(&mut app, &scheduler, &window, true);

            assert_eq!(app.layout_viewport_height, 900);
            let primary = app
                .layout
                .primary_page((-window.get_current_scroll_y()).max(0.0), 900.0);
            assert_eq!(
                primary,
                PageIndex::zero(),
                "delayed resize from compact layout must remain anchored on page 0"
            );

            // Mid-document page 4 also stays anchored when shrinking back and restoring.
            let page4_mid = app.layout.pages[4].y_offset + app.layout.pages[4].height as f32 * 0.4;
            window.set_current_scroll_y(-page4_mid);
            app.viewport_width = 240;
            app.viewport_height = 240;
            invalidate_layout_and_render(&mut app, &scheduler, &window, true);
            assert_eq!(app.layout_viewport_height, 240);
            assert_eq!(
                app.layout
                    .primary_page((-window.get_current_scroll_y()).max(0.0), 240.0),
                PageIndex::from_raw(4)
            );

            app.viewport_width = 1280;
            app.viewport_height = 900;
            invalidate_layout_and_render(&mut app, &scheduler, &window, true);
            assert_eq!(app.layout_viewport_height, 900);
            assert_eq!(
                app.layout
                    .primary_page((-window.get_current_scroll_y()).max(0.0), 900.0),
                PageIndex::from_raw(4)
            );

            let _ = scheduler.shutdown();
        });
    }

    #[test]
    fn tool_and_sidebar_thumbnail_windows_do_not_evict_each_other() {
        use barepdf_core::{PageCount, PageIndex, PdfError, RawBitmap, Rotation};
        use barepdf_pdf::{OutlineNode, PdfBackend, PdfDocument, TextSpan};

        struct MockDoc;
        impl PdfDocument for MockDoc {
            fn page_count(&self) -> Result<PageCount, PdfError> {
                Ok(PageCount::new(200).expect("200 pages"))
            }
            fn page_dimensions(&self, _page_index: PageIndex) -> Result<(f32, f32), PdfError> {
                Ok((600.0, 800.0))
            }
            fn render_page(
                &self,
                _page_index: PageIndex,
                _target_width: u32,
                _target_height: u32,
                _rotation: Rotation,
            ) -> Result<RawBitmap, PdfError> {
                RawBitmap::new(1, 1, vec![0, 0, 0, 255])
                    .map_err(|e| PdfError::InvalidPdfReason(e.to_string()))
            }
            fn extract_text(&self, _page_index: PageIndex) -> Result<String, PdfError> {
                Ok(String::new())
            }
            fn extract_text_spans(
                &self,
                _page_index: PageIndex,
            ) -> Result<Vec<TextSpan>, PdfError> {
                Ok(Vec::new())
            }
            fn get_page_text_geometry(
                &self,
                page_index: PageIndex,
            ) -> Result<barepdf_core::PageTextGeometry, PdfError> {
                Ok(barepdf_core::PageTextGeometry {
                    page_index,
                    glyphs: Vec::new(),
                    links: Vec::new(),
                })
            }
            fn get_outline(&self) -> Result<Vec<OutlineNode>, PdfError> {
                Ok(Vec::new())
            }
        }

        struct MockBackend;
        impl PdfBackend for MockBackend {
            fn open_path(
                &self,
                _path: &std::path::Path,
                _password: Option<&str>,
            ) -> Result<Box<dyn PdfDocument>, PdfError> {
                Ok(Box::new(MockDoc))
            }
            fn open_bytes(
                &self,
                _bytes: Vec<u8>,
                _password: Option<&str>,
            ) -> Result<Box<dyn PdfDocument>, PdfError> {
                Ok(Box::new(MockDoc))
            }
        }

        let mut app = AppState::new(UserPreferences::default());
        let doc_id = DocumentId::new(55);
        DocumentController::begin_open(
            &mut app.application,
            doc_id,
            PathBuf::from("big.pdf"),
            Instant::now(),
        );
        let _ = DocumentController::opened(&mut app.application, doc_id, 200, 10_000);
        app.first_page_dimensions = (600.0, 800.0);
        app.page_dimensions = Arc::new(vec![(600.0, 800.0); 200]);
        app.tools.sidebar_thumbnail_window = Some((0, 5));
        for page in 0..=5 {
            app.thumbnail_images
                .insert(doc_id, page, RenderKind::Thumbnail, Image::default(), 64);
        }

        let scheduler = RenderScheduler::spawn(MockBackend, barepdf_core::MemoryBudget::default());

        // Grid scroll in PDF Tools at pages 146..154 preserves sidebar 0..=5.
        request_visible_tool_thumbnails(&mut app, &scheduler, 146, 8);
        assert_eq!(app.tools.tool_thumbnail_window, Some((142, 157)));
        for page in 0..=5 {
            assert!(
                app.thumbnail_images
                    .contains_key(doc_id, page, RenderKind::Thumbnail),
                "sidebar thumbnail {page} should remain cached"
            );
        }

        // Single-page Crop preview request (visible_count == 1) updates window cleanly.
        request_visible_tool_thumbnails(&mut app, &scheduler, 100, 1);
        assert_eq!(app.tools.tool_thumbnail_window, Some((99, 101)));
        for page in 0..=5 {
            assert!(
                app.thumbnail_images
                    .contains_key(doc_id, page, RenderKind::Thumbnail),
                "sidebar thumbnail {page} should remain cached during crop preview"
            );
        }

        let _ = scheduler.shutdown();
    }

    #[test]
    fn evict_thumbnails_outside_active_windows_preserves_current_and_previous_page() {
        let mut app = AppState::new(UserPreferences::default());
        let doc_id = DocumentId::new(56);
        DocumentController::begin_open(
            &mut app.application,
            doc_id,
            PathBuf::from("keep-selected.pdf"),
            Instant::now(),
        );
        let _ = DocumentController::opened(&mut app.application, doc_id, 40, 10_000);
        app.current_page = 2;
        app.previous_page = Some(5);
        app.tools.sidebar_thumbnail_window = Some((20, 25));
        app.tools.tool_thumbnail_window = None;

        for page in 0..=30 {
            app.thumbnail_images
                .insert(doc_id, page, RenderKind::Thumbnail, Image::default(), 64);
        }

        evict_thumbnails_outside_active_windows(&mut app, doc_id);

        assert!(app
            .thumbnail_images
            .contains_key(doc_id, 2, RenderKind::Thumbnail));
        assert!(app
            .thumbnail_images
            .contains_key(doc_id, 5, RenderKind::Thumbnail));
        for page in 20..=25 {
            assert!(app
                .thumbnail_images
                .contains_key(doc_id, page, RenderKind::Thumbnail));
        }
        assert!(!app
            .thumbnail_images
            .contains_key(doc_id, 0, RenderKind::Thumbnail));
        assert!(!app
            .thumbnail_images
            .contains_key(doc_id, 10, RenderKind::Thumbnail));
    }

    #[test]
    fn apply_fetched_page_dimensions_keeps_cache_on_subpixel_diff_and_row_bitmap_on_resize() {
        use slint::Model;
        crate::presentation::test_support::run_on_ui_thread(|| {
            let mut app = AppState::new(UserPreferences::default());
            let doc_id = DocumentId::new(57);
            DocumentController::begin_open(
                &mut app.application,
                doc_id,
                PathBuf::from("dims.pdf"),
                Instant::now(),
            );
            let _ = DocumentController::opened(&mut app.application, doc_id, 2, 10_000);
            app.first_page_dimensions = (600.0, 800.0);
            app.page_dimensions = Arc::new(vec![(600.0, 800.0), (600.0, 800.0)]);

            let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(2, 2);
            buf.make_mut_bytes().fill(220);
            app.thumbnail_images.insert(
                doc_id,
                0,
                RenderKind::Thumbnail,
                Image::from_rgba8(buf),
                16,
            );

            let window = barepdf_ui::AppWindow::new().expect("slint app window");
            refresh_thumbnail_model(&mut app, &window);

            // Subpixel float difference that rounds to identical thumbnail pixels keeps cached entry.
            apply_fetched_page_dimensions(&mut app, &window, doc_id, 0, &[(600.01, 800.01)]);
            assert!(app
                .thumbnail_images
                .contains_key(doc_id, 0, RenderKind::Thumbnail));

            // Significant aspect-ratio change clears stale cache for re-render,
            // yet existing UI row keeps its bitmap until the new bitmap arrives.
            apply_fetched_page_dimensions(&mut app, &window, doc_id, 0, &[(1200.0, 600.0)]);
            assert!(!app
                .thumbnail_images
                .contains_key(doc_id, 0, RenderKind::Thumbnail));
            let row = window.get_thumbnail_items().row_data(0).unwrap();
            assert!(row.has_bitmap);
            assert_eq!(row.bitmap.size().width, 2);
        });
    }

    #[test]
    fn process_view_changes_tracks_tool_scroll_and_crop_preview_avoids_page_cache() {
        use barepdf_core::{PageCount, PageIndex, PdfError, RawBitmap, Rotation};
        use barepdf_pdf::{OutlineNode, PdfBackend, PdfDocument, TextSpan};

        struct MockDoc;
        impl PdfDocument for MockDoc {
            fn page_count(&self) -> Result<PageCount, PdfError> {
                Ok(PageCount::new(20).expect("20 pages"))
            }
            fn page_dimensions(&self, _page_index: PageIndex) -> Result<(f32, f32), PdfError> {
                Ok((600.0, 800.0))
            }
            fn render_page(
                &self,
                _page_index: PageIndex,
                _target_width: u32,
                _target_height: u32,
                _rotation: Rotation,
            ) -> Result<RawBitmap, PdfError> {
                RawBitmap::new(1, 1, vec![0, 0, 0, 255])
                    .map_err(|e| PdfError::InvalidPdfReason(e.to_string()))
            }
            fn extract_text(&self, _page_index: PageIndex) -> Result<String, PdfError> {
                Ok(String::new())
            }
            fn extract_text_spans(
                &self,
                _page_index: PageIndex,
            ) -> Result<Vec<TextSpan>, PdfError> {
                Ok(Vec::new())
            }
            fn get_page_text_geometry(
                &self,
                page_index: PageIndex,
            ) -> Result<barepdf_core::PageTextGeometry, PdfError> {
                Ok(barepdf_core::PageTextGeometry {
                    page_index,
                    glyphs: Vec::new(),
                    links: Vec::new(),
                })
            }
            fn get_outline(&self) -> Result<Vec<OutlineNode>, PdfError> {
                Ok(Vec::new())
            }
        }

        struct MockBackend;
        impl PdfBackend for MockBackend {
            fn open_path(
                &self,
                _path: &std::path::Path,
                _password: Option<&str>,
            ) -> Result<Box<dyn PdfDocument>, PdfError> {
                Ok(Box::new(MockDoc))
            }
            fn open_bytes(
                &self,
                _bytes: Vec<u8>,
                _password: Option<&str>,
            ) -> Result<Box<dyn PdfDocument>, PdfError> {
                Ok(Box::new(MockDoc))
            }
        }

        crate::presentation::test_support::run_on_ui_thread(|| {
            let temp_dir = tempfile::tempdir().expect("tempdir");
            let prefs_path = temp_dir.path().join("prefs.json");
            let mut app = AppState::new(UserPreferences::default());
            let doc_id = DocumentId::new(58);
            DocumentController::begin_open(
                &mut app.application,
                doc_id,
                PathBuf::from("crop-tools.pdf"),
                Instant::now(),
            );
            let _ = DocumentController::opened(&mut app.application, doc_id, 20, 10_000);
            app.first_page_dimensions = (600.0, 800.0);
            app.page_dimensions = Arc::new(vec![(600.0, 800.0); 20]);

            let window = barepdf_ui::AppWindow::new().expect("slint app window");
            window.set_tools_open(true);
            window.set_current_tool(5);
            window.set_tool_thumbnail_first_visible(8);
            window.set_tool_thumbnail_visible_count(6);
            window.set_tool_thumbnail_scroll_y(420.0);

            let scheduler =
                RenderScheduler::spawn(MockBackend, barepdf_core::MemoryBudget::default());
            let state = Rc::new(RefCell::new(app));

            process_view_changes(&window, &state, &scheduler);
            {
                let mut app_guard = state.borrow_mut();
                assert_eq!(app_guard.tools.last_tool_thumbnail_scroll_y, 420.0);
                assert_eq!(app_guard.tools.last_tool_thumbnail_visible, Some((8, 6)));
                assert_eq!(app_guard.tools.tool_thumbnail_window, Some((4, 17)));

                request_crop_preview_render(&mut app_guard, &scheduler, &window, 3);
                assert!(app_guard.tools.crop_preview.active);
            }

            let (req_id, generation) = {
                let app_guard = state.borrow();
                let pending = app_guard
                    .tools
                    .crop_preview
                    .pending
                    .expect("crop preview render should be pending");
                assert_ne!(
                    pending.request_id.get()
                        & crate::presentation::state::CROP_PREVIEW_REQUEST_MASK,
                    0
                );
                (pending.request_id, app_guard.generation)
            };

            let bitmap = Arc::new(RawBitmap::new(2, 2, vec![255; 16]).expect("2x2 bitmap"));
            handle_render_event(
                RenderEvent::PageRendered {
                    request_id: req_id,
                    generation,
                    document_id: doc_id,
                    page_index: PageIndex::from_raw(3),
                    kind: RenderKind::Page,
                    bitmap,
                },
                &window,
                &state,
                &scheduler,
                &prefs_path,
            );

            assert!(window.get_crop_preview_has_image());
            assert_eq!(window.get_crop_preview_image().size().width, 2);
            assert!(
                !state
                    .borrow()
                    .page_images
                    .contains_key(doc_id, 3, RenderKind::Page),
                "crop preview render must not pollute main page cache"
            );

            let _ = scheduler.shutdown();
        });
    }
}
