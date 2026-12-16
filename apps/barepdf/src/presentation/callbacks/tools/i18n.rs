use barepdf_i18n::{t, ResolvedLanguage};
use barepdf_ui::AppWindow;
use slint::SharedString;

pub(crate) fn sync_tools_i18n(window: &AppWindow, language: ResolvedLanguage) {
    window.set_text_tools_split_extract_short(SharedString::from(t(
        language,
        "tools.split_mode.extract_short",
    )));
    window.set_text_tools_split_separate_short(SharedString::from(t(
        language,
        "tools.split_mode.separate_short",
    )));
    window.set_text_tools_rotation_90_short(SharedString::from(t(
        language,
        "tools.rotation.90_short",
    )));
    window.set_text_tools_rotation_180_short(SharedString::from(t(
        language,
        "tools.rotation.180_short",
    )));
    window.set_text_tools_rotation_270_short(SharedString::from(t(
        language,
        "tools.rotation.270_short",
    )));
    window.set_text_tools_drop_crop(SharedString::from(t(language, "tools.drop.crop")));
    window.set_text_tools_drop_reorder(SharedString::from(t(language, "tools.drop.reorder")));
    window.set_text_tools_drop_compress(SharedString::from(t(language, "tools.drop.compress")));
    window
        .set_text_tools_crop_placeholder(SharedString::from(t(language, "tools.crop.placeholder")));
    window.set_text_tools_crop_preset(SharedString::from(t(language, "tools.crop.preset")));
    window.set_text_tools_crop_preset_narrow(SharedString::from(t(
        language,
        "tools.crop.preset.narrow",
    )));
    window.set_text_tools_crop_preset_normal(SharedString::from(t(
        language,
        "tools.crop.preset.normal",
    )));
    window
        .set_text_tools_crop_preset_wide(SharedString::from(t(language, "tools.crop.preset.wide")));
    window.set_text_tools_crop_preset_custom(SharedString::from(t(
        language,
        "tools.crop.preset.custom",
    )));
    window.set_text_tools_crop_preview(SharedString::from(t(language, "tools.crop.preview")));
    window.set_text_tools_crop_left(SharedString::from(t(language, "tools.crop.left")));
    window.set_text_tools_crop_right(SharedString::from(t(language, "tools.crop.right")));
    window.set_text_tools_crop_top(SharedString::from(t(language, "tools.crop.top")));
    window.set_text_tools_crop_bottom(SharedString::from(t(language, "tools.crop.bottom")));
    window.set_text_tools_reorder_hint(SharedString::from(t(language, "tools.reorder.hint")));
    window.set_text_tools_reorder_move_earlier(SharedString::from(t(
        language,
        "tools.reorder.move_earlier",
    )));
    window.set_text_tools_reorder_move_later(SharedString::from(t(
        language,
        "tools.reorder.move_later",
    )));
    window.set_text_tools_reorder_reset(SharedString::from(t(language, "tools.reorder.reset")));
    window.set_text_tools_reorder_sequence_label(SharedString::from(t(
        language,
        "tools.reorder.sequence_label",
    )));
    window.set_text_tools_compress(SharedString::from(t(language, "tools.compress")));
    window.set_text_tools_compress_desc(SharedString::from(t(language, "tools.compress.desc")));
    window.set_text_tools_compress_mode(SharedString::from(t(language, "tools.compress.mode")));
    window.set_text_tools_compress_light(SharedString::from(t(
        language,
        "tools.compress.mode.light",
    )));
    window.set_text_tools_compress_balanced(SharedString::from(t(
        language,
        "tools.compress.mode.balanced",
    )));
    window.set_text_tools_compress_maximum(SharedString::from(t(
        language,
        "tools.compress.mode.maximum",
    )));
    window.set_text_tools_compress_light_detail(SharedString::from(t(
        language,
        "tools.compress.mode.light_detail",
    )));
    window.set_text_tools_compress_balanced_detail(SharedString::from(t(
        language,
        "tools.compress.mode.balanced_detail",
    )));
    window.set_text_tools_compress_maximum_detail(SharedString::from(t(
        language,
        "tools.compress.mode.maximum_detail",
    )));
    window.set_text_tools_compress_vector_note(SharedString::from(t(
        language,
        "tools.compress.vector_note",
    )));
    window
        .set_text_tools_compress_btn_run(SharedString::from(t(language, "tools.compress.btn_run")));
    window.set_text_tools_compress_result_title(SharedString::from(t(
        language,
        "tools.compress.result_title",
    )));
    window.set_text_tools_compress_result_unchanged(SharedString::from(t(
        language,
        "tools.compress.result_unchanged",
    )));
    window.set_text_tools_compress_before(SharedString::from(t(language, "tools.compress.before")));
    window.set_text_tools_compress_after(SharedString::from(t(language, "tools.compress.after")));
    window.set_text_tools_compress_saved(SharedString::from(t(language, "tools.compress.saved")));
    window.set_text_tools_compress_open_output(SharedString::from(t(
        language,
        "tools.compress.open_output",
    )));
    window.set_text_tools_hide_background(SharedString::from(t(language, "tools.log.background")));
    window.set_text_tools_log_title(SharedString::from(t(language, "tools.log.title")));
    window.set_text_tools_log_clear(SharedString::from(t(language, "tools.log.clear")));
    window.set_text_tools_log_empty(SharedString::from(t(language, "tools.log.empty")));
    window.set_text_tools_crop_unit_pt(SharedString::from(t(language, "tools.crop.unit_pt")));
    window.set_text_tools_crop_unit_px(SharedString::from(t(language, "tools.crop.unit_px")));
    window
        .set_text_tools_crop_canvas_hint(SharedString::from(t(language, "tools.crop.canvas_hint")));
    window.set_text_tools_crop_preview_prev(SharedString::from(t(
        language,
        "tools.crop.preview_prev",
    )));
    window.set_text_tools_crop_preview_next(SharedString::from(t(
        language,
        "tools.crop.preview_next",
    )));
}
