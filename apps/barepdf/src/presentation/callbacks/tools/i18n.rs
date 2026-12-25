use barepdf_i18n::{t, ResolvedLanguage};
use barepdf_ui::{AppWindow, ToolsState};
use slint::{ComponentHandle, SharedString};

pub(crate) fn sync_tools_i18n(window: &AppWindow, language: ResolvedLanguage) {
    let tools = window.global::<ToolsState>();
    sync_tools_crop_and_reorder_i18n(&tools, language);
    sync_tools_compress_and_log_i18n(&tools, language);
}

fn sync_tools_crop_and_reorder_i18n(tools: &ToolsState<'_>, language: ResolvedLanguage) {
    macro_rules! set_text {
        ($setter:ident, $key:literal) => {
            tools.$setter(SharedString::from(t(language, $key)))
        };
    }
    set_text!(
        set_text_tools_split_extract_short,
        "tools.split_mode.extract_short"
    );
    set_text!(
        set_text_tools_split_separate_short,
        "tools.split_mode.separate_short"
    );
    set_text!(set_text_tools_rotation_90_short, "tools.rotation.90_short");
    set_text!(
        set_text_tools_rotation_180_short,
        "tools.rotation.180_short"
    );
    set_text!(
        set_text_tools_rotation_270_short,
        "tools.rotation.270_short"
    );
    set_text!(set_text_tools_drop_crop, "tools.drop.crop");
    set_text!(set_text_tools_drop_reorder, "tools.drop.reorder");
    set_text!(set_text_tools_drop_compress, "tools.drop.compress");
    set_text!(set_text_tools_crop_placeholder, "tools.crop.placeholder");
    set_text!(set_text_tools_crop_preset, "tools.crop.preset");
    set_text!(
        set_text_tools_crop_preset_narrow,
        "tools.crop.preset.narrow"
    );
    set_text!(
        set_text_tools_crop_preset_normal,
        "tools.crop.preset.normal"
    );
    set_text!(set_text_tools_crop_preset_wide, "tools.crop.preset.wide");
    set_text!(
        set_text_tools_crop_preset_custom,
        "tools.crop.preset.custom"
    );
    set_text!(set_text_tools_crop_preview, "tools.crop.preview");
    set_text!(set_text_tools_crop_left, "tools.crop.left");
    set_text!(set_text_tools_crop_right, "tools.crop.right");
    set_text!(set_text_tools_crop_top, "tools.crop.top");
    set_text!(set_text_tools_crop_bottom, "tools.crop.bottom");
    set_text!(set_text_tools_reorder_hint, "tools.reorder.hint");
    set_text!(
        set_text_tools_reorder_move_earlier,
        "tools.reorder.move_earlier"
    );
    set_text!(
        set_text_tools_reorder_move_later,
        "tools.reorder.move_later"
    );
    set_text!(set_text_tools_reorder_reset, "tools.reorder.reset");
    set_text!(
        set_text_tools_reorder_sequence_label,
        "tools.reorder.sequence_label"
    );
    set_text!(set_text_tools_crop_unit_pt, "tools.crop.unit_pt");
    set_text!(set_text_tools_crop_unit_px, "tools.crop.unit_px");
    set_text!(set_text_tools_crop_canvas_hint, "tools.crop.canvas_hint");
    set_text!(set_text_tools_crop_preview_prev, "tools.crop.preview_prev");
    set_text!(set_text_tools_crop_preview_next, "tools.crop.preview_next");
}

fn sync_tools_compress_and_log_i18n(tools: &ToolsState<'_>, language: ResolvedLanguage) {
    macro_rules! set_text {
        ($setter:ident, $key:literal) => {
            tools.$setter(SharedString::from(t(language, $key)))
        };
    }
    set_text!(set_text_tools_compress, "tools.compress");
    set_text!(set_text_tools_compress_desc, "tools.compress.desc");
    set_text!(set_text_tools_compress_mode, "tools.compress.mode");
    set_text!(set_text_tools_compress_light, "tools.compress.mode.light");
    set_text!(
        set_text_tools_compress_balanced,
        "tools.compress.mode.balanced"
    );
    set_text!(
        set_text_tools_compress_maximum,
        "tools.compress.mode.maximum"
    );
    set_text!(
        set_text_tools_compress_light_detail,
        "tools.compress.mode.light_detail"
    );
    set_text!(
        set_text_tools_compress_balanced_detail,
        "tools.compress.mode.balanced_detail"
    );
    set_text!(
        set_text_tools_compress_maximum_detail,
        "tools.compress.mode.maximum_detail"
    );
    set_text!(
        set_text_tools_compress_vector_note,
        "tools.compress.vector_note"
    );
    set_text!(set_text_tools_compress_btn_run, "tools.compress.btn_run");
    set_text!(
        set_text_tools_compress_result_title,
        "tools.compress.result_title"
    );
    set_text!(
        set_text_tools_compress_result_unchanged,
        "tools.compress.result_unchanged"
    );
    set_text!(set_text_tools_compress_before, "tools.compress.before");
    set_text!(set_text_tools_compress_after, "tools.compress.after");
    set_text!(set_text_tools_compress_saved, "tools.compress.saved");
    set_text!(
        set_text_tools_compress_open_output,
        "tools.compress.open_output"
    );
    set_text!(set_text_tools_hide_background, "tools.log.background");
    set_text!(set_text_tools_log_title, "tools.log.title");
    set_text!(set_text_tools_log_clear, "tools.log.clear");
    set_text!(set_text_tools_log_empty, "tools.log.empty");
}
