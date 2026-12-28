use barepdf_i18n::LanguageExt as _;
use barepdf_render::RenderScheduler;
use barepdf_ui::{AppWindow, ThumbnailItem, ToolsState};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use super::super::super::models::refresh_tool_thumbnails;
use super::super::super::state::AppState;
use super::super::super::ui::{
    request_crop_preview_render, reset_crop_preview, update_crop_preview_metrics,
};
use super::{current_tool_source, refresh_merge_files, selected_tool_pages};

const PX_PER_PT: f32 = 96.0 / 72.0;

#[must_use]
pub(super) fn pt_to_px(pt: f32) -> f32 {
    pt * PX_PER_PT
}

pub(super) fn px_to_pt(px: f32) -> f32 {
    px / PX_PER_PT
}

#[must_use]
pub(super) fn margins_to_points(
    margins: (f32, f32, f32, f32),
    is_px: bool,
) -> (f32, f32, f32, f32) {
    if is_px {
        (
            px_to_pt(margins.0),
            px_to_pt(margins.1),
            px_to_pt(margins.2),
            px_to_pt(margins.3),
        )
    } else {
        margins
    }
}

pub(super) fn format_margin_value(pts: f32, is_px: bool) -> String {
    let raw = if is_px { pt_to_px(pts) } else { pts };
    let val = if raw.is_finite() {
        raw.clamp(0.0, 2000.0)
    } else {
        0.0
    };
    if (val - val.round()).abs() < 0.05 {
        format!("{val:.0}")
    } else {
        format!("{val:.1}")
    }
}

pub(super) fn format_byte_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * 1024;
    const GB: u64 = 1024 * 1024 * 1024;
    if bytes < KB {
        format!("{bytes} B")
    } else if bytes < MB {
        let tenths = (u128::from(bytes) * 10 + u128::from(KB) / 2) / u128::from(KB);
        format!("{}.{} KB", tenths / 10, tenths % 10)
    } else if bytes < GB {
        let hundredths = (u128::from(bytes) * 100 + u128::from(MB) / 2) / u128::from(MB);
        format!("{}.{:02} MB", hundredths / 100, hundredths % 100)
    } else {
        let hundredths = (u128::from(bytes) * 100 + u128::from(GB) / 2) / u128::from(GB);
        format!("{}.{:02} GB", hundredths / 100, hundredths % 100)
    }
}

pub(super) fn format_reorder_sequence(items: &[ThumbnailItem]) -> String {
    items
        .iter()
        .map(|item| (item.page_index + 1).to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn parse_crop_margin(raw: &str) -> Result<f32, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(0.0);
    }
    trimmed
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .ok_or("tools.error.invalid_range")
}

pub(super) fn compute_crop_boxes(
    range_str: &str,
    margins: (f32, f32, f32, f32),
    page_dimensions: &[(f32, f32)],
    fallback_dimensions: (f32, f32),
    total_pages: u32,
) -> Result<Vec<barepdf_core::PageCropRect>, &'static str> {
    let (left_margin, bottom_margin, right_margin, top_margin) = margins;
    if !left_margin.is_finite()
        || !bottom_margin.is_finite()
        || !right_margin.is_finite()
        || !top_margin.is_finite()
        || left_margin < 0.0
        || bottom_margin < 0.0
        || right_margin < 0.0
        || top_margin < 0.0
    {
        return Err("tools.error.invalid_range");
    }

    if total_pages == 0 {
        return Err("tools.error.no_pages");
    }

    let trimmed_range = range_str.trim();
    let target_pages = if trimmed_range.is_empty() {
        (1..=total_pages).collect()
    } else {
        let selected = selected_tool_pages(trimmed_range, total_pages);
        if selected.is_empty() {
            return Err("tools.error.invalid_range");
        }
        selected
    };

    let mut crops = Vec::with_capacity(target_pages.len());
    for page in target_pages {
        let Ok(typed_page_index) = barepdf_core::PageIndex::try_from_raw(page.saturating_sub(1))
        else {
            return Err("tools.error.invalid_range");
        };
        let page_index = typed_page_index.get() as usize;
        let (raw_w, raw_h) = page_dimensions
            .get(page_index)
            .copied()
            .unwrap_or(fallback_dimensions);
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

        let left = left_margin;
        let bottom = bottom_margin;
        let right = pw - right_margin;
        let top = ph - top_margin;
        if right <= left + 1.0 || top <= bottom + 1.0 {
            return Err("tools.error.invalid_range");
        }

        crops.push(barepdf_core::PageCropRect {
            page_index: typed_page_index,
            left,
            bottom,
            right,
            top,
        });
    }

    Ok(crops)
}

pub(super) fn apply_crop_preset_margins(window: &AppWindow, preset: i32) {
    let margin_pt = match preset {
        0 => Some(18.0_f32),
        1 => Some(36.0_f32),
        2 => Some(54.0_f32),
        _ => None,
    };
    window.set_crop_preset(preset.clamp(0, 3));
    if let Some(pt) = margin_pt {
        window.set_crop_left_pt(pt);
        window.set_crop_right_pt(pt);
        window.set_crop_top_pt(pt);
        window.set_crop_bottom_pt(pt);
        let formatted = SharedString::from(format_margin_value(pt, window.get_crop_unit_px()));
        window.set_crop_left_input(formatted.clone());
        window.set_crop_right_input(formatted.clone());
        window.set_crop_top_input(formatted.clone());
        window.set_crop_bottom_input(formatted);
    }
}

pub(super) fn reset_reorder_model(window: &AppWindow, app: &mut AppState) {
    refresh_tool_thumbnails(window, app, "");
    let thumb_model = window.get_tool_thumbnails();
    let mut items = Vec::with_capacity(thumb_model.row_count());
    for idx in 0..thumb_model.row_count() {
        if let Some(mut item) = thumb_model.row_data(idx) {
            item.is_selected = false;
            items.push(item);
        }
    }
    let sequence = format_reorder_sequence(&items);
    let initial_sel = if items.is_empty() { -1 } else { 0 };
    window.set_reorder_items(ModelRc::new(VecModel::from(items)));
    window.set_reorder_sequence_input(SharedString::from(sequence));
    window.set_selected_reorder_index(initial_sel);
    window.set_reorder_drag_index(-1);
    window.set_reorder_hover_index(-1);
}

pub(super) fn refresh_compress_source_size(window: &AppWindow, app: &mut AppState) {
    let Some(path) = current_tool_source(app) else {
        window.set_compress_source_size(SharedString::default());
        return;
    };
    let token = app.tools.tool_source_token;
    window.set_compress_source_size(SharedString::default());
    if !app.spawn_background_io(move || {
        let size_text = std::fs::metadata(&path)
            .ok()
            .map_or_else(String::new, |meta| format_byte_size(meta.len()));
        crate::presentation::state::BackgroundUiEvent::CompressSourceSizeReady { token, size_text }
    }) {
        tracing::warn!("background I/O queue unavailable; compress source size skipped");
        let lang = app.preferences.language.resolve();
        crate::presentation::ui::show_banner(
            window,
            barepdf_i18n::t(lang, "tools.error.busy"),
            false,
        );
    }
}

pub(super) fn initialize_tool_panel(
    window: &AppWindow,
    app: &mut AppState,
    scheduler: &RenderScheduler,
    tool_id: i32,
) {
    let tools = window.global::<ToolsState>();
    window.set_current_tool(tool_id);
    tools.set_tools_error(SharedString::new());
    tools.set_tools_working(app.tool_controller.is_busy());
    refresh_compress_source_size(window, app);
    if tool_id != 5 {
        reset_crop_preview(app, window);
    }

    match tool_id {
        0 => {
            app.tools.tool_thumbnail_window = None;
            app.tools.last_tool_thumbnail_visible = None;
            app.tools.last_tools_page_range.clear();
            refresh_merge_files(window, app);
            window.set_selected_merge_index(-1);
            window.set_merge_drag_index(-1);
            window.set_merge_hover_index(-1);
        }
        1..=3 => {
            let range = if app.application.ready_document().is_some() {
                (app.current_page().get() + 1).to_string()
            } else {
                String::new()
            };
            tools.set_tools_page_range(SharedString::from(range.clone()));
            app.tools.last_tools_page_range.clone_from(&range);
            app.tools.last_tool_thumbnail_scroll_y = 0.0;
            app.tools.last_tool_thumbnail_visible = Some((0, 12));
            tools.set_tools_split_mode(0);
            tools.set_tools_rotation(1);
            refresh_tool_thumbnails(window, app, &range);
            super::super::super::ui::request_visible_tool_thumbnails(app, scheduler, 0, 12);
        }
        4 => {
            let count = app.page_count();
            let range = if count == 0 {
                String::new()
            } else if count == 1 {
                "1".to_string()
            } else {
                format!("1-{count}")
            };
            tools.set_tools_convert_scope(0);
            tools.set_tools_page_range(SharedString::from(range.clone()));
            app.tools.last_tools_page_range.clone_from(&range);
            app.tools.last_tool_thumbnail_scroll_y = 0.0;
            app.tools.last_tool_thumbnail_visible = Some((0, 12));
            refresh_tool_thumbnails(window, app, &range);
            super::super::super::ui::request_visible_tool_thumbnails(app, scheduler, 0, 12);
        }
        5 => {
            tools.set_tools_page_range(SharedString::new());
            app.tools.last_tools_page_range.clear();
            app.tools.last_tool_thumbnail_scroll_y = 0.0;
            app.tools.last_tool_thumbnail_visible = Some((0, 12));
            apply_crop_preset_margins(window, window.get_crop_preset());
            refresh_tool_thumbnails(window, app, "");
            let preview_idx = update_crop_preview_metrics(window, app, "");
            super::super::super::ui::request_visible_tool_thumbnails(app, scheduler, 0, 12);
            request_crop_preview_render(app, scheduler, window, preview_idx);
        }
        6 => {
            app.tools.last_tools_page_range.clear();
            app.tools.last_tool_thumbnail_scroll_y = 0.0;
            app.tools.last_tool_thumbnail_visible = Some((0, 12));
            reset_reorder_model(window, app);
            super::super::super::ui::request_visible_tool_thumbnails(app, scheduler, 0, 12);
        }
        7 => {
            app.tools.tool_thumbnail_window = None;
            app.tools.last_tool_thumbnail_visible = None;
            app.tools.last_tools_page_range.clear();
            window.set_compress_has_result(false);
            window.set_compress_unchanged(false);
            window.set_compress_before_size(SharedString::new());
            window.set_compress_after_size(SharedString::new());
            window.set_compress_saved_percent(SharedString::new());
            window.set_compress_output_path(SharedString::new());
        }
        _ => {}
    }
}
