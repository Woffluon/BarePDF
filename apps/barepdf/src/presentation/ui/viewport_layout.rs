use super::crop_preview::{
    request_crop_preview_render, reset_crop_preview, tools_source_matches_active_document,
    update_crop_preview_metrics,
};
use super::render_dispatch::{
    ensure_missing_thumbnails_queued, refresh_generation_bound_views,
    request_next_dimensions_batch, request_visible_thumbnails, request_visible_tool_thumbnails,
    send_render_command, trim_caches_to_window, user_is_scrolling,
};
use super::THUMB_ROW_HEIGHT;
use crate::presentation::models::{
    refresh_thumbnail_selection, refresh_tool_thumbnails, sync_current_page_bookmarked,
};
use crate::presentation::state::{AppState, LayoutKey};
use barepdf_core::{ContinuousLayout, PageIndex, ViewingMode, WindowMode, ZoomFactor, ZoomMode};
use barepdf_render::{RenderCommand, RenderScheduler};
use barepdf_ui::{AppWindow, SelectionBox, ToolsState};
use slint::{ComponentHandle, SharedString};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

const PAGE_GAP: f32 = 14.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ViewportSample {
    pub(super) minimized: bool,
    pub(super) raw_window_width: u32,
    pub(super) raw_window_height: u32,
    pub(super) raw_viewport_width: f32,
    pub(super) raw_viewport_height: f32,
    pub(super) scale_factor: f32,
}

impl ViewportSample {
    fn from_window(window: &AppWindow) -> Self {
        let size = window.window().size();
        Self {
            minimized: crate::presentation::window_chrome::is_minimized(window),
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

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "Viewport extents are validated finite and clamped >= 240.0"
)]
pub(super) fn update_viewport_from_sample(
    app: &mut AppState,
    sample: ViewportSample,
    now: Instant,
) -> bool {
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

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::too_many_lines,
    reason = "Coordinates view/scroll/thumbnail updates per frame with bounded viewport dimensions"
)]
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
            if !new_scroll.is_finite() || new_scroll >= -0.01 || new_scroll <= max_scroll + 0.01 {
                app.kinetic_scroll.cancel();
            }
        }
    }
    let scroll = window.get_current_scroll_y();

    if update_viewport_from_sample(&mut app, sample, now) {
        crate::presentation::window_chrome::sync_window_maximized(window);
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
        let page_index = app
            .layout
            .primary_page((-scroll).max(0.0), app.viewport_height as f32);
        let page = page_index.get();
        let previous_page = app.current_page();
        app.set_current_page(page_index);
        if previous_page != page_index {
            app.previous_page = Some(previous_page);
        }
        window.set_current_page_str(SharedString::from((page + 1).to_string()));
        request_next_dimensions_batch(&mut app, scheduler);
        let pages = visible_page_indices(&app, window);
        if pages != app.visible_page_indices {
            app.generation = scheduler.bump_generation();
            refresh_generation_bound_views(&mut app, scheduler, window);
        } else if previous_page != page_index {
            crate::presentation::models::sync_presentation_page_dimensions(&app, window);
            if let Some(document_id) = app.active_document() {
                if !app.text_geometries.contains_key(document_id, page) {
                    let generation = app.generation;
                    if !send_render_command(
                        &mut app,
                        scheduler,
                        RenderCommand::FetchTextGeometry {
                            document_id,
                            generation,
                            page_index,
                        },
                    ) {
                        tracing::debug!(
                            document_id = document_id.get(),
                            page,
                            "Skipped text geometry fetch because render queue is full or closed"
                        );
                    }
                }
            }
        }
        refresh_thumbnail_selection(&mut app, window, previous_page.get());
        if previous_page != page_index {
            sync_current_page_bookmarked(&app, window);
        }
    }

    if (thumbnail_scroll - app.last_thumbnail_scroll_y).abs() > THUMB_ROW_HEIGHT * 0.5 {
        app.last_thumbnail_scroll_y = thumbnail_scroll;
        request_visible_thumbnails(&mut app, scheduler, window);
    }

    let tools = window.global::<ToolsState>();
    if tools.get_tools_open() {
        let current_tool = window.get_current_tool();
        let current_range = tools.get_tools_page_range().to_string();
        if current_range != app.tools.last_tools_page_range {
            app.tools.last_tools_page_range.clone_from(&current_range);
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

    let thumbnails_tab_active =
        barepdf_core::SidebarTab::from_slint_index(window.get_sidebar_tab())
            == Some(barepdf_core::SidebarTab::Thumbnails);
    if !window.get_sidebar_visible() || !thumbnails_tab_active || app.page_count() == 0 {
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

pub(crate) fn navigate_to_page(
    page: u32,
    state: &Rc<RefCell<AppState>>,
    scheduler: &RenderScheduler,
    window: &AppWindow,
) {
    let mut app = state.borrow_mut();
    navigate_to_page_inner(page, &mut app, scheduler, window);
}

pub(super) fn set_scroll_position(app: &mut AppState, window: &AppWindow, scroll_y: f32) {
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
    let previous_page = app.current_page();
    let Some(page) = app.application.page_index(page) else {
        return;
    };
    app.set_current_page(page);
    if previous_page != page {
        app.previous_page = Some(previous_page);
    }
    ensure_layout(app);
    if app.viewing_mode == ViewingMode::ContinuousVertical
        && app.window_mode != WindowMode::Presentation
    {
        if let Some(scroll_y) = app
            .layout
            .pages
            .get(page.get() as usize)
            .map(|page| -page.y_offset)
        {
            set_scroll_position(app, window, scroll_y);
        }
    }
    app.generation = scheduler.bump_generation();
    window.set_current_page_str(SharedString::from((page.get() + 1).to_string()));
    request_next_dimensions_batch(app, scheduler);
    refresh_generation_bound_views(app, scheduler, window);
    refresh_thumbnail_selection(app, window, previous_page.get());
    sync_current_page_bookmarked(app, window);
}

#[allow(
    clippy::cast_precision_loss,
    reason = "Layout viewport height is a small UI dimension"
)]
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

pub(crate) fn ensure_layout(app: &mut AppState) {
    let zoom_mode = app.zoom_mode();
    let rotation = app.rotation();
    let key = LayoutKey {
        width: app.viewport_width,
        height: app.viewport_height,
        zoom_mode,
        rotation,
        dimensions_revision: app.dimensions_revision(),
    };
    if app.layout_key.as_ref() == Some(&key) {
        return;
    }
    let rotated = matches!(
        rotation,
        barepdf_core::Rotation::Degrees90 | barepdf_core::Rotation::Degrees270
    );
    let rotated_dimensions;
    let dimensions_slice: &[(f32, f32)] = if rotated {
        rotated_dimensions = app
            .page_dimensions()
            .iter()
            .map(|&(w, h)| (h, w))
            .collect::<Vec<_>>();
        &rotated_dimensions
    } else {
        app.page_dimensions().as_slice()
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
        zoom_mode,
        1.0,
        PAGE_GAP,
    );
    app.layout_viewport_height = app.viewport_height.max(1);
    app.layout_key = Some(key);
}

#[allow(
    clippy::cast_precision_loss,
    reason = "Viewport height is a small UI dimension"
)]
pub(crate) fn visible_page_indices(app: &AppState, window: &AppWindow) -> Vec<PageIndex> {
    let page_count = app.page_count();
    if page_count == 0 {
        return Vec::new();
    }
    let current_page = app.current_page();
    let current_raw = current_page.get();
    if app.window_mode == WindowMode::Presentation || app.viewing_mode == ViewingMode::SinglePage {
        return vec![current_page];
    }
    if app.viewing_mode == ViewingMode::TwoPageSpread {
        let base = current_raw & !1;
        if base + 1 < page_count {
            return [base, base + 1]
                .into_iter()
                .filter_map(PageIndex::checked_new)
                .collect();
        }
        return PageIndex::checked_new(base.min(page_count.saturating_sub(1)))
            .into_iter()
            .collect();
    }
    if app.viewing_mode == ViewingMode::BookMode {
        if current_raw == 0 {
            return vec![PageIndex::zero()];
        }
        let base = 1 + ((current_raw - 1) & !1);
        if base + 1 < page_count {
            return [base, base + 1]
                .into_iter()
                .filter_map(PageIndex::checked_new)
                .collect();
        }
        return PageIndex::checked_new(base.min(page_count.saturating_sub(1)))
            .into_iter()
            .collect();
    }
    let visible = app.layout.visible_pages(
        (-window.get_current_scroll_y()).max(0.0),
        app.viewport_height as f32,
    );
    let first = visible.first().copied().map_or(current_raw, PageIndex::get);
    let last = visible.last().copied().map_or(current_raw, PageIndex::get);
    let max_page = page_count.saturating_sub(1);
    let range = if app.zoom_factor().get() >= 3.0 {
        first..=last.min(max_page)
    } else {
        first.saturating_sub(2)..=last.saturating_add(2).min(max_page)
    };
    range.filter_map(PageIndex::checked_new).collect()
}

#[allow(
    clippy::cast_precision_loss,
    reason = "Layout box dimensions are small pixel extents"
)]
pub(crate) fn pointer_to_pdf(app: &AppState, page: u32, x: f32, y: f32) -> (f32, f32) {
    let (page_width, page_height) = app
        .page_dimensions()
        .get(page as usize)
        .copied()
        .unwrap_or_else(|| app.first_page_dimensions());
    let (display_width, display_height) = app
        .layout
        .pages
        .get(page as usize)
        .map_or((page_width, page_height), |page| {
            (page.width as f32, page.height as f32)
        });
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
    let Some(page_index) = PageIndex::checked_new(page) else {
        return Vec::new();
    };
    let Some((start, end)) = selection.range_for_page(page_index) else {
        return Vec::new();
    };
    let Some(document) = app.active_document() else {
        return Vec::new();
    };
    let Some(geometry) = app.text_geometries.get(document, page) else {
        return Vec::new();
    };
    let (page_width, page_height) = app
        .page_dimensions()
        .get(page as usize)
        .copied()
        .unwrap_or_else(|| app.first_page_dimensions());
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
        .page_dimensions()
        .get(page as usize)
        .copied()
        .unwrap_or_else(|| app.first_page_dimensions());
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

#[allow(
    clippy::cast_precision_loss,
    reason = "Layout box width is a small pixel extent"
)]
pub(super) fn effective_zoom_factor(app: &AppState) -> Option<ZoomFactor> {
    if matches!(app.zoom_mode(), ZoomMode::Custom(_)) {
        return Some(app.zoom_factor());
    }
    let current = app.current_page().get() as usize;
    let layout_page = app.layout.pages.get(current)?;
    let page_width = app
        .page_dimensions()
        .get(current)
        .map_or(app.first_page_dimensions().0, |dimensions| dimensions.0)
        .max(1.0);
    Some(ZoomFactor::new(layout_page.width as f32 / page_width))
}

pub(crate) fn sync_effective_zoom(app: &mut AppState) {
    if matches!(app.zoom_mode(), ZoomMode::Custom(_)) {
        let zoom = app.zoom_factor();
        app.update_cache_budget_for_zoom(zoom);
        return;
    }
    ensure_layout(app);
    let Some(zoom_factor) = effective_zoom_factor(app) else {
        return;
    };
    app.set_zoom_factor(zoom_factor);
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
    app.preferences.zoom_mode = app.zoom_mode();
}
