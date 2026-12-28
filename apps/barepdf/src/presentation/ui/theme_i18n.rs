use crate::infrastructure::{persist_preferences_async, persist_preferences_sync};
use barepdf_core::{ThemeMode, UserPreferences, ViewingMode};
use barepdf_i18n::{Language, ResolvedLanguage};
use barepdf_ui::{AppWindow, ThemeTokens, ToolsState};
use slint::{ComponentHandle, SharedString};
use std::path::{Path, PathBuf};

pub(crate) fn apply_theme(window: &AppWindow, theme: ThemeMode) {
    window.set_current_theme(theme_index(theme));
    window.set_active_custom_theme_id(SharedString::default());
    let tokens = window.global::<ThemeTokens>();
    tokens.set_custom_active(false);
    tokens.set_theme_mode(theme_index(theme));
}

fn color_from_rgb(rgb: (u8, u8, u8)) -> slint::Color {
    slint::Color::from_argb_u8(255, rgb.0, rgb.1, rgb.2)
}

pub(crate) fn apply_active_theme(window: &AppWindow, preferences: &UserPreferences) {
    if let Some(profile) = preferences.active_custom_theme() {
        window.set_current_theme(theme_index(preferences.theme));
        window.set_active_custom_theme_id(SharedString::from(profile.id.as_str()));
        let tokens = window.global::<ThemeTokens>();
        tokens.set_theme_mode(theme_index(preferences.theme));
        tokens.set_custom_is_dark(profile.is_dark);
        tokens.set_custom_canvas(color_from_rgb(profile.resolved_slot_rgb(0)));
        tokens.set_custom_toolbar(color_from_rgb(profile.resolved_slot_rgb(1)));
        tokens.set_custom_sidebar(color_from_rgb(profile.resolved_slot_rgb(2)));
        tokens.set_custom_layer(color_from_rgb(profile.resolved_slot_rgb(3)));
        tokens.set_custom_accent(color_from_rgb(profile.resolved_slot_rgb(4)));
        tokens.set_custom_accent_content(color_from_rgb(profile.resolved_accent_content_rgb()));
        tokens.set_custom_text(color_from_rgb(profile.resolved_slot_rgb(5)));
        tokens.set_custom_text_muted(color_from_rgb(profile.resolved_slot_rgb(6)));
        tokens.set_custom_stroke(color_from_rgb(profile.resolved_slot_rgb(7)));
        tokens.set_custom_window(color_from_rgb(profile.resolved_slot_rgb(8)));
        tokens.set_custom_layer_elevated(color_from_rgb(profile.resolved_slot_rgb(9)));
        tokens.set_custom_control(color_from_rgb(profile.resolved_slot_rgb(10)));
        tokens.set_custom_divider(color_from_rgb(profile.resolved_slot_rgb(11)));
        tokens.set_custom_info(color_from_rgb(profile.resolved_slot_rgb(12)));
        tokens.set_custom_success(color_from_rgb(profile.resolved_slot_rgb(13)));
        tokens.set_custom_warning(color_from_rgb(profile.resolved_slot_rgb(14)));
        tokens.set_custom_danger(color_from_rgb(profile.resolved_slot_rgb(15)));
        tokens.set_custom_active(true);
    } else {
        apply_theme(window, preferences.theme);
    }
}

pub(crate) fn show_banner(window: &AppWindow, message: impl Into<SharedString>, can_retry: bool) {
    window.set_banner_text(message.into());
    window.set_banner_can_retry(can_retry);
    window.set_banner_update_action(false);
    window.set_banner_action_label(SharedString::default());
    window.set_banner_action_enabled(false);
    window.set_banner_visible(true);
}

pub(crate) fn persist_preferences(
    preferences: &UserPreferences,
    preferences_path: &Path,
    window: Option<&AppWindow>,
) {
    if let Some(window) = window {
        if !persist_preferences_async(preferences, preferences_path) {
            show_banner(window, "Preferences could not be saved.", false);
        }
    } else if !persist_preferences_sync(preferences, preferences_path) {
        crate::diagnostics::warn_redacted(
            crate::diagnostics::DiagnosticEvent::PreferencesSave,
            &"synchronous preferences save failed",
        );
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
                .replace("%20", " ");
            let normalized = if cfg!(windows) {
                decoded.replace('/', "\\")
            } else if line
                .get(..8)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:///"))
            {
                format!("/{decoded}")
            } else {
                decoded
            };
            PathBuf::from(normalized)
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

pub(crate) const fn normalize_viewing_mode(mode: ViewingMode) -> ViewingMode {
    mode
}

pub(crate) fn theme_from_index(index: i32) -> ThemeMode {
    match index {
        1 => ThemeMode::Light,
        2 => ThemeMode::Dark,
        3 => ThemeMode::Sepia,
        4 => ThemeMode::Midnight,
        _ => ThemeMode::System,
    }
}

pub(super) const fn theme_index(theme: ThemeMode) -> i32 {
    match theme {
        ThemeMode::System => 0,
        ThemeMode::Light => 1,
        ThemeMode::Dark => 2,
        ThemeMode::Sepia => 3,
        ThemeMode::Midnight => 4,
    }
}

pub(super) const fn language_index(language: Language) -> i32 {
    match language {
        Language::System => 0,
        Language::English => 1,
        Language::Turkish => 2,
    }
}

pub(crate) const fn view_mode_index(mode: ViewingMode) -> i32 {
    match mode {
        ViewingMode::SinglePage => 1,
        ViewingMode::TwoPageSpread => 2,
        ViewingMode::BookMode => 3,
        ViewingMode::ContinuousVertical => 0,
    }
}

pub(crate) fn view_mode_label(mode: ViewingMode, language: ResolvedLanguage) -> &'static str {
    barepdf_i18n::t(
        language,
        match mode {
            ViewingMode::SinglePage => "view.mode.single",
            ViewingMode::TwoPageSpread => "view.mode.two_page",
            ViewingMode::BookMode => "view.mode.book",
            ViewingMode::ContinuousVertical => "view.mode.continuous",
        },
    )
}

pub(super) fn opened_document_status(language: ResolvedLanguage, name: &str, pages: u32) -> String {
    barepdf_i18n::t(language, "status.opened")
        .replace("{name}", name)
        .replace("{pages}", &pages.to_string())
}

#[allow(
    clippy::too_many_lines,
    reason = "Declarative mapping of all Slint i18n properties"
)]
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
    set_text!(set_text_bookmark_add, "bookmark.add");
    set_text!(set_text_bookmark_remove, "bookmark.remove");
    set_text!(set_text_bookmark_title_placeholder, "bookmark.placeholder");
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
    set_text!(set_text_settings_sepia, "settings.theme.sepia");
    set_text!(set_text_settings_midnight, "settings.theme.midnight");
    set_text!(set_text_theme_quick, "toolbar.theme");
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
    let tools = window.global::<ToolsState>();
    macro_rules! set_tools_text {
        ($setter:ident, $key:literal) => {
            tools.$setter(SharedString::from(barepdf_i18n::t(language, $key)))
        };
    }
    set_tools_text!(set_text_tools_select_all, "tools.pages.select_all");
    set_tools_text!(
        set_text_tools_clear_selection,
        "tools.pages.clear_selection"
    );
    set_tools_text!(set_text_tools_convert_all, "tools.convert.all_pages");
    set_tools_text!(set_text_tools_convert_custom, "tools.convert.custom_range");
    set_tools_text!(set_text_tools_btn_convert_all, "tools.convert.btn_all");
    set_text!(set_text_tools, "tools.title");
    set_tools_text!(set_text_tools_tooltip, "tools.tooltip");
    set_tools_text!(set_text_tools_merge, "tools.merge");
    set_tools_text!(set_text_tools_merge_desc, "tools.merge.desc");
    set_tools_text!(set_text_tools_split, "tools.split");
    set_tools_text!(set_text_tools_split_desc, "tools.split.desc");
    set_tools_text!(set_text_tools_delete, "tools.delete_pages");
    set_tools_text!(set_text_tools_delete_desc, "tools.delete_pages.desc");
    set_tools_text!(set_text_tools_rotate, "tools.rotate");
    set_tools_text!(set_text_tools_rotate_desc, "tools.rotate.desc");
    set_tools_text!(set_text_tools_btn_add_files, "tools.btn.add_files");
    set_tools_text!(set_text_tools_btn_move_up, "tools.btn.move_up");
    set_tools_text!(set_text_tools_btn_move_down, "tools.btn.move_down");
    set_tools_text!(set_text_tools_btn_remove, "tools.btn.remove");
    set_tools_text!(set_text_tools_btn_clear, "tools.btn.clear");
    set_tools_text!(set_text_tools_btn_cancel, "tools.btn.cancel");
    set_tools_text!(set_text_tools_btn_save, "tools.btn.save");
    set_tools_text!(set_text_tools_btn_execute, "tools.btn.execute");
    set_tools_text!(set_text_tools_label_pages, "tools.label.pages");
    set_tools_text!(set_text_tools_label_split_mode, "tools.label.split_mode");
    set_tools_text!(set_text_tools_split_extract, "tools.split_mode.extract");
    set_tools_text!(set_text_tools_split_separate, "tools.split_mode.separate");
    set_tools_text!(set_text_tools_label_rotation, "tools.label.rotation");
    set_tools_text!(set_text_tools_rotation_90, "tools.rotation.90");
    set_tools_text!(set_text_tools_rotation_180, "tools.rotation.180");
    set_tools_text!(set_text_tools_rotation_270, "tools.rotation.270");
    set_tools_text!(set_text_tools_convert, "tools.convert");
    set_tools_text!(set_text_tools_convert_desc, "tools.convert.desc");
    set_tools_text!(set_text_tools_crop, "tools.crop");
    set_tools_text!(set_text_tools_crop_desc, "tools.crop.desc");
    set_tools_text!(set_text_tools_reorder, "tools.reorder");
    set_tools_text!(set_text_tools_reorder_desc, "tools.organizer.desc");
    set_tools_text!(set_text_tools_drop_merge, "tools.drop.merge");
    set_tools_text!(set_text_tools_drop_split, "tools.drop.split");
    set_tools_text!(set_text_tools_drop_delete, "tools.drop.delete");
    set_tools_text!(set_text_tools_drop_rotate, "tools.drop.rotate");
    set_tools_text!(set_text_tools_drop_convert, "tools.drop.convert");
    set_tools_text!(set_text_tools_pages_unit, "tools.pages.unit");
    set_tools_text!(set_text_tools_pages_empty_hint, "tools.pages.empty_hint");
    set_tools_text!(
        set_text_tools_split_placeholder,
        "tools.range.split_placeholder"
    );
    set_tools_text!(
        set_text_tools_delete_placeholder,
        "tools.range.delete_placeholder"
    );
    set_tools_text!(
        set_text_tools_rotate_placeholder,
        "tools.range.rotate_placeholder"
    );
    set_tools_text!(set_text_tools_format, "tools.format");
    set_tools_text!(set_text_tools_resolution, "tools.resolution");
    set_tools_text!(set_text_tools_jpeg_quality, "tools.jpeg_quality");
    set_tools_text!(set_text_tools_merge_drag_hint, "tools.merge.drag_hint");
    set_tools_text!(
        set_text_tools_merge_dragged_hint,
        "tools.merge.dragged_hint"
    );
    set_text!(set_text_paper_tint_label, "paper_tint.label");
    set_text!(set_text_paper_tint_normal, "paper_tint.normal");
    set_text!(set_text_paper_tint_sepia, "paper_tint.sepia");
    set_text!(set_text_paper_tint_night, "paper_tint.night");
    set_text!(set_text_paper_tint_amber, "paper_tint.amber");
    set_text!(set_text_theme_customize, "theme.customize");
    set_text!(set_text_custom_themes_title, "theme.custom_title");
    set_text!(set_text_studio_title, "theme.studio.title");
    set_text!(set_text_studio_new_from, "theme.studio.new_from");
    set_text!(set_text_studio_rename, "theme.studio.rename");
    set_text!(set_text_studio_dark_mode, "theme.studio.dark_mode");
    set_text!(set_text_studio_core_colors, "theme.studio.core_colors");
    set_text!(
        set_text_studio_advanced_colors,
        "theme.studio.advanced_colors"
    );
    set_text!(set_text_studio_auto, "theme.studio.auto");
    set_text!(set_text_studio_reset, "theme.studio.reset");
    set_text!(set_text_studio_delete, "theme.studio.delete");
    set_text!(set_text_studio_duplicate, "theme.studio.duplicate");
    set_text!(set_text_studio_export_file, "theme.studio.export_file");
    set_text!(set_text_studio_import_file, "theme.studio.import_file");
    set_text!(set_text_studio_copy_json, "theme.studio.copy_json");
    set_text!(set_text_studio_paste_json, "theme.studio.paste_json");
    set_text!(set_text_studio_empty, "theme.studio.empty");

    let slot_keys = [
        "theme.slot.canvas",
        "theme.slot.toolbar",
        "theme.slot.sidebar",
        "theme.slot.layer",
        "theme.slot.accent",
        "theme.slot.text",
        "theme.slot.text_muted",
        "theme.slot.stroke",
        "theme.slot.window",
        "theme.slot.layer_elevated",
        "theme.slot.control",
        "theme.slot.divider",
        "theme.slot.info",
        "theme.slot.success",
        "theme.slot.warning",
        "theme.slot.danger",
    ];
    let slot_labels: Vec<SharedString> = slot_keys
        .iter()
        .map(|key| SharedString::from(barepdf_i18n::t(language, key)))
        .collect();
    window.set_text_studio_slot_labels(slint::ModelRc::new(slint::VecModel::from(slot_labels)));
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
