mod bootstrap;
mod crop_preview;
mod document_open;
mod render_dispatch;
#[cfg(test)]
mod tests;
mod theme_i18n;
mod viewport_layout;

use std::time::Duration;

pub(crate) use bootstrap::{
    install_native_file_drop, run, CallbackWiringContext, EventPumpChannels,
};
pub(crate) use crop_preview::{
    request_crop_preview_render, reset_crop_preview, sync_crop_preview_after_source_change,
    update_crop_preview_metrics, update_crop_preview_page_dimensions,
};
pub(crate) use document_open::{begin_open, refresh_outline_model};
pub(crate) use render_dispatch::{
    handle_render_event, queue_thumbnail_render, refresh_generation_bound_views,
    render_visible_pages, request_next_dimensions_batch, request_visible_thumbnails,
    request_visible_tool_thumbnails, send_render_command,
};
pub(crate) use theme_i18n::{
    apply_active_theme, is_pdf_path, normalize_viewing_mode, parse_drop_paths, persist_preferences,
    show_banner, theme_from_index, update_ui_strings, validated_page_input, view_mode_index,
    view_mode_label,
};
pub(crate) use viewport_layout::{
    compute_search_highlights, compute_selection_boxes, ensure_layout,
    invalidate_layout_and_render, navigate_to_page, navigate_to_page_inner, pointer_to_pdf,
    process_view_changes, save_zoom_preference, sync_effective_zoom, update_zoom_ui,
    visible_page_indices, zoom_mode_index, zoom_percentage,
};

pub(crate) const UI_IMAGE_CACHE_BUDGET: usize = 64 * 1024 * 1024;
pub(crate) const PAGE_IMAGE_BUDGET: usize = 32 * 1024 * 1024;
pub(crate) const THUMB_IMAGE_BUDGET: usize = 16 * 1024 * 1024;
const THUMB_ROW_HEIGHT: f32 = 188.0;
const THUMBNAIL_PREFETCH_ROWS: u32 = 2;
pub(crate) const SCROLL_IDLE_DELAY: Duration = Duration::from_millis(180);
const PRESENTATION_MAX_RENDER_EDGE: u32 = 2560;
pub(crate) const TEXT_GEOMETRY_BUDGET: usize = 8 * 1024 * 1024;
