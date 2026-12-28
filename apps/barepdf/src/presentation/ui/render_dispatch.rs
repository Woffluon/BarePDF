use super::crop_preview::{
    request_crop_preview_render, requeue_crop_preview_for_generation, reset_crop_preview,
    update_crop_preview_page_dimensions,
};
use super::document_open::{refresh_outline_model, refresh_recent_files, WELCOME_DOCUMENT_NAME};
use super::theme_i18n::{opened_document_status, persist_preferences, show_banner};
use super::viewport_layout::{
    effective_zoom_factor, ensure_layout, navigate_to_page_inner, set_scroll_position,
    visible_page_indices,
};
use super::{
    PAGE_IMAGE_BUDGET, PRESENTATION_MAX_RENDER_EDGE, SCROLL_IDLE_DELAY, THUMBNAIL_PREFETCH_ROWS,
    THUMB_ROW_HEIGHT,
};
use crate::application::{accepts_render_event, OpenTransition};
use crate::presentation::callbacks::requeue_print_preview_for_generation;
use crate::presentation::models::{
    apply_rotation_to_dimensions, refresh_page_model, refresh_tab_model, refresh_thumbnail_model,
    refresh_thumbnail_row, refresh_tool_thumbnail_row, refresh_tool_thumbnails,
};
use crate::presentation::state::{
    fit_bitmap_to_budget, AppState, CacheTrimKey, ThumbnailAttempt, ThumbnailRequestMeta,
    MAX_THUMBNAIL_RETRY_ATTEMPTS, THUMBNAIL_RETRY_COOLDOWN,
};
use barepdf_core::{
    DocumentId, PageIndex, PdfError, RenderDimensions, RequestId, ViewingMode, WindowMode,
    MAX_DOCUMENT_PAGES,
};
use barepdf_i18n::LanguageExt as _;
use barepdf_render::{
    Priority, RenderCommand, RenderError, RenderErrorEvent, RenderEvent, RenderJob, RenderKind,
    RenderScheduler, RenderTarget, TextGeometryFetchedEvent,
};
use barepdf_ui::{AppWindow, ToolsState};
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer, SharedString};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

static UNIQUE_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

pub(super) fn unique_id() -> u64 {
    UNIQUE_ID_COUNTER.fetch_add(1, Ordering::Relaxed)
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

#[allow(
    clippy::too_many_lines,
    reason = "Single dispatch match over RenderEvent variants sharing state borrow"
)]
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
            let ready = match app
                .application
                .opened(document_id, page_count, MAX_DOCUMENT_PAGES)
            {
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
                .map_or_else(Default::default, |tab| tab.view.clone());
            let clamped_page = PageIndex::clamped_from_raw(
                restored_view
                    .current_page
                    .get()
                    .min(page_count.saturating_sub(1)),
            );
            app.set_current_page(clamped_page);
            app.previous_page = None;
            app.set_first_page_dimensions(first_page_dimensions);
            app.set_page_dimensions(Arc::new(vec![first_page_dimensions; page_count as usize]));
            app.bump_dimensions_revision();
            app.set_next_dimensions_start(1);
            app.in_flight.set_dimensions_request(false);
            app.layout_key = None;
            app.set_outline(Arc::new(Vec::new()));
            app.visible_page_indices.clear();
            app.failed_thumbnails.clear();
            app.thumbnail_attempts.clear();
            app.thumbnail_request_pages.clear();
            app.budget_evicted_pages.clear();
            app.last_trimmed_cache = None;
            app.status.first_page_ready = false;
            app.status.profile_recorded = false;
            app.open_started_at = Some(ready.started_at());
            app.in_flight.set_outline_requested(false);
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
            let tools = window.global::<ToolsState>();
            if tools.get_tools_open() && app.tools.tools_source_path.is_none() {
                let range = tools.get_tools_page_range().to_string();
                app.tools.last_tools_page_range.clone_from(&range);
                refresh_tool_thumbnails(window, &mut app, &range);
                if window.get_current_tool() == 5 {
                    let preview_idx =
                        super::crop_preview::update_crop_preview_metrics(window, &app, &range);
                    request_crop_preview_render(&mut app, scheduler, window, preview_idx);
                }
            }
            let target_page = app.current_page().get();
            navigate_to_page_inner(target_page, &mut app, scheduler, window);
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
            if !accepts_render_event(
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
                    app.failed_pages.remove(&(document_id, page_index));
                    app.budget_evicted_pages.remove(&(document_id, page_index));
                    let evicted = app.page_images.insert(
                        document_id,
                        page_index.get(),
                        RenderKind::Page,
                        image.clone(),
                        bitmap.pixels().len(),
                    );
                    for (evicted_doc, evicted_page) in evicted {
                        if let Some(evicted_page_index) = PageIndex::checked_new(evicted_page) {
                            if evicted_doc == document_id
                                && app.visible_page_indices.contains(&evicted_page_index)
                                && evicted_page_index != page_index
                            {
                                app.budget_evicted_pages
                                    .insert((evicted_doc, evicted_page_index));
                            }
                        }
                    }
                    if page_index == app.current_page() {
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
                    app.failed_thumbnails.remove(&(document_id, page_index));
                    app.thumbnail_attempts.remove(&(document_id, page_index));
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
        RenderEvent::TextGeometryFetched(event) => {
            let TextGeometryFetchedEvent {
                document_id,
                generation,
                page_index,
                geometry,
            } = *event;
            let mut app = state.borrow_mut();
            if accepts_render_event(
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
            if accepts_render_event(&app.application, document_id, None, app.generation) {
                let outline_len = outline.len();
                let expanded_roots: Vec<usize> = outline
                    .iter()
                    .enumerate()
                    .filter_map(|(index, node)| (!node.children.is_empty()).then_some(index))
                    .collect();
                app.set_outline(Arc::new(outline));
                if outline_len > 0 {
                    for index in expanded_roots {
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
            if !accepts_render_event(&app.application, document_id, None, app.generation) {
                return;
            }
            app.in_flight.set_dimensions_request(false);
            if dimensions.is_empty() {
                return;
            }
            apply_fetched_page_dimensions(&mut app, window, document_id, start, &dimensions);
            if window.global::<ToolsState>().get_tools_open() && window.get_current_tool() == 5 {
                let preview_idx =
                    u32::try_from(window.get_crop_preview_page_index().max(0)).unwrap_or(0);
                let dims_len = u32::try_from(dimensions.len()).unwrap_or(u32::MAX);
                if preview_idx >= start && preview_idx < start.saturating_add(dims_len) {
                    update_crop_preview_page_dimensions(window, &app, preview_idx);
                }
            }
            let dims_len = u32::try_from(dimensions.len()).unwrap_or(0);
            app.set_next_dimensions_start(start.saturating_add(dims_len));
            if app.current_page().get().saturating_add(16) >= app.next_dimensions_start() {
                request_next_dimensions_batch(&mut app, scheduler);
            }
            app.generation = scheduler.bump_generation();
            refresh_generation_bound_views(&mut app, scheduler, window);
        }
        RenderEvent::Error(event) => {
            let RenderErrorEvent {
                request_id,
                document_id,
                generation,
                error,
            } = *event;
            let mut app = state.borrow_mut();
            let Some(document_id) = document_id else {
                let _ = app.tools.crop_preview.mark_failed(request_id);
                show_banner(window, format!("PDF rendering failed: {error}"), true);
                refresh_tab_model(&app, window);
                return;
            };
            if app.application.is_pending(document_id) {
                match error {
                    RenderError::Pdf(PdfError::PasswordRequired) => {
                        if app.has_ready_document(document_id) {
                            app.clear_pending_document_password(document_id);
                        } else {
                            app.clear_document_passwords(document_id);
                        }
                        let _ = app.application.require_password(document_id);
                        let name = app
                            .application
                            .pending_path()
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
                        let _ = app.application.fail(document_id);
                        if app.has_ready_document(document_id) {
                            app.clear_pending_document_password(document_id);
                        } else {
                            app.clear_document_passwords(document_id);
                        }
                        show_banner(window, format!("Could not open PDF: {other}"), true);
                    }
                }
            } else if accepts_render_event(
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
                    if let Some(meta) = app.thumbnail_request_pages.remove(&req_id) {
                        if meta.generation == app.generation && meta.document_id == document_id {
                            app.failed_thumbnails
                                .insert((meta.document_id, meta.page_index));
                        }
                    }
                }
                let visible = app.visible_page_indices.clone();
                for page in visible {
                    if !app
                        .page_images
                        .contains_key(document_id, page.get(), RenderKind::Page)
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
        RenderEvent::TextExtracted(_) | RenderEvent::SearchResults(_) => {}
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

pub(super) fn run_generation_refreshes<T>(
    target: &mut T,
    refresh_pages: impl FnOnce(&mut T),
    refresh_thumbnails: impl FnOnce(&mut T),
    refresh_print_preview: impl FnOnce(&mut T),
) {
    refresh_pages(target);
    refresh_thumbnails(target);
    refresh_print_preview(target);
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "Viewport and page dimensions are clamped to positive finite render bounds"
)]
pub(super) fn presentation_render_size(
    page: (f32, f32),
    viewport: (u32, u32),
    dpi_scale: f32,
) -> (u32, u32) {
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

pub(super) fn user_is_scrolling(last_scroll: Option<Instant>, now: Instant) -> bool {
    last_scroll.is_some_and(|last| now.saturating_duration_since(last) < SCROLL_IDLE_DELAY)
}

pub(crate) fn trim_caches_to_window(
    app: &mut AppState,
    scheduler: &RenderScheduler,
    pages: &[PageIndex],
    evict_inactive_documents: bool,
) {
    let Some(document_id) = app.active_document() else {
        return;
    };
    let (keep_start, keep_end) = match (
        pages.iter().map(|page| page.get()).min(),
        pages.iter().map(|page| page.get()).max(),
    ) {
        (Some(min), Some(max)) => (min, max),
        _ => {
            let current = app.current_page().get();
            (current, current)
        }
    };
    app.page_images
        .evict_outside_window(document_id, keep_start, keep_end);
    if evict_inactive_documents {
        app.page_images.evict_other_documents(document_id);
        app.thumbnail_images.evict_other_documents(document_id);
    }
    let trim_key = CacheTrimKey {
        document_id,
        keep_start,
        keep_end,
        evict_inactive_documents,
    };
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

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "Layout extents are clamped positive values fitted to PAGE_IMAGE_BUDGET"
)]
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

    let rotation = app.rotation();
    let current_page = app.current_page();
    let first_page_dimensions = app.first_page_dimensions();
    for page_index in pages.iter().copied() {
        let page = page_index.get();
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
                    app.page_dimensions()
                        .get(page as usize)
                        .copied()
                        .unwrap_or(first_page_dimensions),
                    rotation,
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
        let Some(dimensions) = RenderDimensions::new(render_width, render_height) else {
            continue;
        };
        let Some(request_id) = RequestId::new(unique_id()) else {
            continue;
        };
        let target = RenderTarget::new(
            app.generation,
            document_id,
            page_index,
            dimensions,
            rotation,
            RenderKind::Page,
        );
        if !send_render_command(
            app,
            scheduler,
            RenderCommand::RenderPage(Box::new(RenderJob::new(
                request_id,
                target,
                if page_index == current_page {
                    Priority::Visible
                } else {
                    Priority::Prefetch
                },
            ))),
        ) {
            tracing::debug!(
                document_id = document_id.get(),
                page,
                "Skipped visible page render command because queue is full or closed"
            );
        }
    }

    if app.status.first_page_ready {
        for page_index in pages.iter().copied() {
            if !app
                .text_geometries
                .contains_key(document_id, page_index.get())
                && !send_render_command(
                    app,
                    scheduler,
                    RenderCommand::FetchTextGeometry {
                        document_id,
                        generation: app.generation,
                        page_index,
                    },
                )
            {
                tracing::debug!(
                    document_id = document_id.get(),
                    page = page_index.get(),
                    "Skipped text geometry fetch because queue is full or closed"
                );
            }
        }
    }
    refresh_page_model(app, window);
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "Thumbnail target pixels are clamped to 1..=768"
)]
pub(crate) fn thumbnail_target_pixel_size(
    page_dimensions: (f32, f32),
    scale_factor: f32,
) -> (u32, u32) {
    let (width, height) = page_dimensions;
    let target_width = (140.0 * scale_factor).round() as u32;
    let target_height = (target_width as f32 * height / width.max(1.0)).round() as u32;
    (target_width.clamp(1, 512), target_height.clamp(1, 768))
}

#[allow(
    clippy::cast_precision_loss,
    reason = "Layout viewport height is a small UI dimension"
)]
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
    let dims = Arc::make_mut(app.page_dimensions_mut());
    for (offset, new_dimensions) in dimensions.iter().copied().enumerate() {
        let Some(offset_u32) = u32::try_from(offset).ok() else {
            continue;
        };
        if let Some(slot) = dims.get_mut(start as usize + offset) {
            let old_dimensions = *slot;
            if old_dimensions != new_dimensions {
                *slot = new_dimensions;
                if thumbnail_target_pixel_size(old_dimensions, scale_factor)
                    != thumbnail_target_pixel_size(new_dimensions, scale_factor)
                {
                    changed_thumbnail_pages.push(start.saturating_add(offset_u32));
                }
            }
        }
    }
    app.bump_dimensions_revision();
    app.layout_key = None;
    ensure_layout(app);
    if restore_scroll && app.viewing_mode == ViewingMode::ContinuousVertical {
        let scroll_y = -app.layout.restore_anchor(anchor);
        set_scroll_position(app, window, scroll_y);
    }
    for index in changed_thumbnail_pages {
        app.thumbnail_images.remove_page(document_id, index);
    }
    let dims_len = u32::try_from(dimensions.len()).unwrap_or(0);
    for index in start..start.saturating_add(dims_len) {
        refresh_thumbnail_row(app, window, index);
        refresh_tool_thumbnail_row(app, window, index);
    }
}

fn requeue_visible_tool_thumbnails_for_generation(
    app: &mut AppState,
    scheduler: &RenderScheduler,
    window: &AppWindow,
) {
    if !window.global::<ToolsState>().get_tools_open()
        || !(1..=6).contains(&window.get_current_tool())
    {
        return;
    }
    let first_visible =
        u32::try_from(window.get_tool_thumbnail_first_visible().max(0)).unwrap_or(0);
    let visible_count =
        u32::try_from(window.get_tool_thumbnail_visible_count().max(0)).unwrap_or(0);
    if visible_count > 0 {
        request_visible_tool_thumbnails(app, scheduler, first_visible, visible_count);
    }
}

pub(super) fn ensure_missing_thumbnails_queued(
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
            let Some(page_index) = PageIndex::checked_new(index) else {
                continue;
            };
            if app
                .thumbnail_images
                .contains_key(document_id, index, RenderKind::Thumbnail)
                || app.failed_thumbnails.contains(&(document_id, page_index))
            {
                continue;
            }
            if let Some(attempt) = app.thumbnail_attempts.get(&(document_id, page_index)) {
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

    if window.global::<ToolsState>().get_tools_open()
        && (1..=6).contains(&window.get_current_tool())
    {
        try_queue_range(app, app.tools.tool_thumbnail_window);
    }
    let thumbnails_tab_active =
        barepdf_core::SidebarTab::from_slint_index(window.get_sidebar_tab())
            == Some(barepdf_core::SidebarTab::Thumbnails);
    if window.get_sidebar_visible() && thumbnails_tab_active && app.status.first_page_ready {
        try_queue_range(app, app.tools.sidebar_thumbnail_window);
    }
}

pub(super) fn evict_thumbnails_outside_active_windows(app: &mut AppState, document_id: DocumentId) {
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
    let current = app.current_page().get();
    keep_ranges.push((current, current));
    if let Some(prev) = app.previous_page {
        keep_ranges.push((prev.get(), prev.get()));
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
    let Some(page_index) = PageIndex::checked_new(index) else {
        return;
    };
    if app
        .thumbnail_images
        .contains_key(document_id, index, RenderKind::Thumbnail)
        || app.failed_thumbnails.contains(&(document_id, page_index))
    {
        return;
    }
    let (target_width, target_height) = thumbnail_target_pixel_size(
        app.page_dimensions()
            .get(index as usize)
            .copied()
            .unwrap_or_else(|| app.first_page_dimensions()),
        app.scale_factor,
    );
    let Some(dimensions) = RenderDimensions::new(target_width, target_height) else {
        return;
    };
    let Some(request_id) = RequestId::new(unique_id()) else {
        return;
    };
    let target = RenderTarget::new(
        app.generation,
        document_id,
        page_index,
        dimensions,
        app.rotation(),
        RenderKind::Thumbnail,
    );
    let sent = send_render_command(
        app,
        scheduler,
        RenderCommand::RenderPage(Box::new(RenderJob::new(
            request_id,
            target,
            Priority::Thumbnail,
        ))),
    );
    let entry = app
        .thumbnail_attempts
        .entry((document_id, page_index))
        .or_insert(ThumbnailAttempt {
            last_attempt: now,
            attempts: 0,
        });
    entry.last_attempt = now;
    entry.attempts = entry.attempts.saturating_add(1);
    if sent {
        app.thumbnail_request_pages.insert(
            request_id,
            ThumbnailRequestMeta {
                generation: app.generation,
                document_id,
                page_index,
            },
        );
    }
}

pub(crate) fn request_visible_thumbnails(
    app: &mut AppState,
    scheduler: &RenderScheduler,
    window: &AppWindow,
) {
    let sidebar_active = window.get_sidebar_visible()
        && barepdf_core::SidebarTab::from_slint_index(window.get_sidebar_tab())
            == Some(barepdf_core::SidebarTab::Thumbnails)
        && app.page_count() > 0;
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

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "Scroll offset and viewport height are clamped non-negative before row division"
)]
pub(super) fn thumbnail_render_window(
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
    if barepdf_core::SidebarTab::from_slint_index(window.get_sidebar_tab())
        == Some(barepdf_core::SidebarTab::Outline)
        && !app.in_flight.outline_requested()
    {
        if let Some(document_id) = app.active_document() {
            let sent =
                send_render_command(app, scheduler, RenderCommand::FetchOutline { document_id });
            app.in_flight.set_outline_requested(sent);
        }
    }
    if let Some(document_id) = app.active_document() {
        let page_index = app.current_page();
        if !send_render_command(
            app,
            scheduler,
            RenderCommand::FetchTextGeometry {
                document_id,
                generation: app.generation,
                page_index,
            },
        ) {
            tracing::debug!(
                document_id = document_id.get(),
                page = page_index.get(),
                "Skipped initial text geometry fetch because queue is full or closed"
            );
        }
    }
}

pub(crate) fn request_next_dimensions_batch(app: &mut AppState, scheduler: &RenderScheduler) {
    let next_start = app.next_dimensions_start();
    if app.in_flight.dimensions_request() || next_start >= app.page_count() {
        return;
    }
    if let Some(document_id) = app.active_document() {
        let sent = send_render_command(
            app,
            scheduler,
            RenderCommand::FetchPageDimensions {
                document_id,
                start: next_start,
                count: 32,
            },
        );
        app.in_flight.set_dimensions_request(sent);
    }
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
    crate::presentation::callbacks::record_profile_line(format!(
        "{{\"first_bitmap_ms\":{elapsed_ms:.2}}}\n"
    ));
}
