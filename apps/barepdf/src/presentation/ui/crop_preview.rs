use super::render_dispatch::send_render_command;
use crate::presentation::callbacks::selected_tool_pages;
use crate::presentation::state::{next_crop_preview_request_id, AppState, CROP_PREVIEW_MAX_EDGE};
use barepdf_core::{PageIndex, RenderDimensions, Rotation};
use barepdf_render::{
    Priority, RenderCommand, RenderJob, RenderKind, RenderScheduler, RenderTarget,
};
use barepdf_ui::{AppWindow, ToolsState};
use slint::{ComponentHandle, Image};

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "Dimensions are finite positive values clamped to 1..=CROP_PREVIEW_MAX_EDGE"
)]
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
        .page_dimensions()
        .get(preview_idx as usize)
        .copied()
        .unwrap_or_else(|| app.first_page_dimensions());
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
    window.set_crop_preview_page_index(i32::try_from(preview_idx).unwrap_or(i32::MAX));
    window.set_crop_page_width(pw);
    window.set_crop_page_height(ph);
}

pub(crate) fn update_crop_preview_metrics(window: &AppWindow, app: &AppState, range: &str) -> u32 {
    let total = app.page_count();
    let preview_idx = selected_tool_pages(range, total)
        .into_iter()
        .next()
        .map_or_else(
            || {
                if total > 0 {
                    app.current_page().get().min(total - 1)
                } else {
                    0
                }
            },
            |p| p.saturating_sub(1),
        );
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
    if !window.global::<ToolsState>().get_tools_open()
        || window.get_current_tool() != 5
        || app.page_count() == 0
    {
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
    let Some(page) = PageIndex::checked_new(target_page) else {
        reset_crop_preview(app, window);
        return;
    };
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
        .page_dimensions()
        .get(target_page as usize)
        .copied()
        .unwrap_or_else(|| app.first_page_dimensions());
    let (target_width, target_height) = crop_preview_dimensions(dimensions);
    if app.status.first_page_ready && app.rotation() == Rotation::Degrees0 {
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
    let Some(render_dims) = RenderDimensions::new(target_width, target_height) else {
        reset_crop_preview(app, window);
        return;
    };
    let request_id = next_crop_preview_request_id();
    app.tools
        .crop_preview
        .open(document_id, app.generation, page);
    app.tools.crop_preview.expect_render(request_id, page);
    window.set_crop_preview_has_image(false);
    window.set_crop_preview_image(Image::default());
    let target = RenderTarget::new(
        app.generation,
        document_id,
        page,
        render_dims,
        Rotation::Degrees0,
        RenderKind::Page,
    );
    let command = RenderCommand::RenderPage(Box::new(RenderJob::new(
        request_id,
        target,
        Priority::Visible,
    )));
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
    let tools = window.global::<ToolsState>();
    if !tools.get_tools_open() || window.get_current_tool() != 5 {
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
        let range = tools.get_tools_page_range().to_string();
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
    if window.global::<ToolsState>().get_tools_open()
        && window.get_current_tool() == 5
        && tools_source_matches_active_document(app)
        && app.active_document().is_some()
    {
        if !app.tools.crop_preview.active {
            let preview_idx =
                u32::try_from(window.get_crop_preview_page_index().max(0)).unwrap_or(0);
            request_crop_preview_render(app, scheduler, window, preview_idx);
        }
    } else {
        reset_crop_preview(app, window);
    }
}
