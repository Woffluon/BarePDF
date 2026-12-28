use crate::infrastructure::platform::{PlatformClipboard, PlatformFileDialogs};
use crate::presentation::models::{refresh_custom_theme_models, studio_target_profile};
use crate::presentation::state::AppState;
use crate::presentation::ui::{apply_active_theme, persist_preferences, theme_from_index};
use barepdf_core::{
    export_custom_theme_json, format_hex_rgb, hsv_to_rgb, import_custom_theme_json,
    make_unique_custom_theme_id, normalize_hex_color, CustomThemeProfile, ThemeMode,
    UserPreferences, MAX_CUSTOM_THEMES, MAX_CUSTOM_THEME_JSON_BYTES,
};
use barepdf_i18n::{t, LanguageExt as _, ResolvedLanguage};
use barepdf_ui::AppWindow;
use slint::{ComponentHandle, SharedString};
use std::cell::RefCell;
use std::fs::File;
use std::io::Read as _;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

fn preset_slug(mode: ThemeMode) -> &'static str {
    match mode {
        ThemeMode::System => "custom-system",
        ThemeMode::Light => "custom-light",
        ThemeMode::Dark => "custom-dark",
        ThemeMode::Sepia => "custom-sepia",
        ThemeMode::Midnight => "custom-midnight",
    }
}

fn preset_display_name(lang: ResolvedLanguage, mode: ThemeMode) -> &'static str {
    let key = match mode {
        ThemeMode::System => "settings.theme.system",
        ThemeMode::Light => "settings.theme.light",
        ThemeMode::Dark => "settings.theme.dark",
        ThemeMode::Sepia => "settings.theme.sepia",
        ThemeMode::Midnight => "settings.theme.midnight",
    };
    t(lang, key)
}

fn resolve_profile_index(preferences: &UserPreferences, id: &str) -> Option<usize> {
    if !id.is_empty() {
        return preferences.custom_themes.iter().position(|p| p.id == id);
    }
    if let Some(active_id) = preferences.active_custom_theme_id.as_deref() {
        if let Some(idx) = preferences
            .custom_themes
            .iter()
            .position(|p| p.id == active_id)
        {
            return Some(idx);
        }
    }
    (!preferences.custom_themes.is_empty()).then_some(0)
}

fn ensure_studio_target_active_mut(app: &mut AppState) -> (Option<&mut CustomThemeProfile>, bool) {
    let Some(target_id) = studio_target_profile(&app.preferences).map(|p| p.id.clone()) else {
        return (None, false);
    };
    let mut reset_tint = false;
    if app.preferences.active_custom_theme_id.as_deref() != Some(target_id.as_str()) {
        app.preferences.active_custom_theme_id = Some(target_id.clone());
        app.preferences.paper_tint = 0;
        reset_tint = true;
    }
    let profile = app
        .preferences
        .custom_themes
        .iter_mut()
        .find(|p| p.id == target_id);
    (profile, reset_tint)
}

fn sanitize_export_filename(name: &str) -> String {
    let clean: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = clean.trim_matches('-');
    let base = if trimmed.is_empty() {
        "barepdf-theme"
    } else {
        trimmed
    };
    format!("{base}.json")
}

fn read_bounded_json_file(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut buf = Vec::new();
    let max_read = u64::try_from(MAX_CUSTOM_THEME_JSON_BYTES)
        .ok()?
        .saturating_add(1);
    file.take(max_read).read_to_end(&mut buf).ok()?;
    if buf.len() > MAX_CUSTOM_THEME_JSON_BYTES {
        return None;
    }
    String::from_utf8(buf).ok()
}

pub(super) fn insert_and_activate_imported_theme(
    app: &mut AppState,
    window: &AppWindow,
    preferences_path: &Path,
    mut profile: CustomThemeProfile,
    status_message: String,
) {
    profile.id = make_unique_custom_theme_id(&app.preferences.custom_themes, &profile.id);
    app.preferences.active_custom_theme_id = Some(profile.id.clone());
    app.preferences.custom_themes.push(profile);
    app.preferences.paper_tint = 0;
    window.set_paper_tint(0);
    window.set_studio_status_message(SharedString::from(status_message));
    apply_active_theme(window, &app.preferences);
    refresh_custom_theme_models(app, window, true);
    persist_preferences(&app.preferences, preferences_path, Some(window));
}

#[allow(
    clippy::too_many_lines,
    reason = "Wires all theme preset and Theme Studio Slint callbacks in one cohesive block"
)]
pub(super) fn connect_theme_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    preferences_path: &Path,
    dialogs: Arc<PlatformFileDialogs>,
    clipboard: Arc<PlatformClipboard>,
) {
    let weak = window.as_weak();
    let state_theme = state.clone();
    let preferences_path_theme = preferences_path.to_path_buf();
    window.on_request_change_theme(move |index| {
        let theme = theme_from_index(index);
        let window = weak.upgrade();
        if let Some(ref window) = window {
            window.set_paper_tint(0);
        }
        let mut app = state_theme.borrow_mut();
        app.preferences.theme = theme;
        app.preferences.active_custom_theme_id = None;
        app.preferences.paper_tint = 0;
        if let Some(ref window) = window {
            apply_active_theme(window, &app.preferences);
            refresh_custom_theme_models(&app, window, true);
        }
        persist_preferences(&app.preferences, &preferences_path_theme, window.as_ref());
    });

    let weak = window.as_weak();
    let state_open_studio = state.clone();
    window.on_request_open_theme_studio(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        window.set_studio_status_message(SharedString::default());
        {
            let app = state_open_studio.borrow();
            refresh_custom_theme_models(&app, &window, true);
        }
        window.set_theme_studio_open(true);
    });

    let weak = window.as_weak();
    let state_select = state.clone();
    let prefs_select = preferences_path.to_path_buf();
    window.on_request_select_custom_theme(move |id| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let found = {
            let mut app = state_select.borrow_mut();
            if !app
                .preferences
                .custom_themes
                .iter()
                .any(|p| p.id == id.as_str())
            {
                return;
            }
            app.preferences.active_custom_theme_id = Some(id.to_string());
            app.preferences.paper_tint = 0;
            apply_active_theme(&window, &app.preferences);
            refresh_custom_theme_models(&app, &window, true);
            persist_preferences(&app.preferences, &prefs_select, Some(&window));
            true
        };
        if found {
            window.set_paper_tint(0);
            window.set_studio_status_message(SharedString::default());
        }
    });

    let weak = window.as_weak();
    let state_create = state.clone();
    let prefs_create = preferences_path.to_path_buf();
    window.on_request_create_custom_theme(move |preset_index| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let limit_msg = {
            let mut app = state_create.borrow_mut();
            let lang = app.preferences.language.resolve();
            if app.preferences.custom_themes.len() >= MAX_CUSTOM_THEMES {
                Some(t(lang, "theme.studio.status.limit"))
            } else {
                let mode = theme_from_index(preset_index);
                let id =
                    make_unique_custom_theme_id(&app.preferences.custom_themes, preset_slug(mode));
                let name = t(lang, "theme.studio.default_name")
                    .replace("{name}", preset_display_name(lang, mode));
                let profile = CustomThemeProfile::from_preset(mode, id.clone(), name);
                app.preferences.custom_themes.push(profile);
                app.preferences.active_custom_theme_id = Some(id);
                app.preferences.paper_tint = 0;
                apply_active_theme(&window, &app.preferences);
                refresh_custom_theme_models(&app, &window, true);
                persist_preferences(&app.preferences, &prefs_create, Some(&window));
                None
            }
        };
        if let Some(msg) = limit_msg {
            window.set_studio_status_message(SharedString::from(msg));
        } else {
            window.set_paper_tint(0);
            window.set_studio_status_message(SharedString::default());
        }
    });

    let weak = window.as_weak();
    let state_dup = state.clone();
    let prefs_dup = preferences_path.to_path_buf();
    window.on_request_duplicate_custom_theme(move |id| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let limit_msg = {
            let mut app = state_dup.borrow_mut();
            let lang = app.preferences.language.resolve();
            if app.preferences.custom_themes.len() >= MAX_CUSTOM_THEMES {
                Some(t(lang, "theme.studio.status.limit"))
            } else {
                let Some(idx) = resolve_profile_index(&app.preferences, id.as_str()) else {
                    return;
                };
                let Some(mut copy) = app.preferences.custom_themes.get(idx).cloned() else {
                    return;
                };
                copy.id = make_unique_custom_theme_id(&app.preferences.custom_themes, &copy.id);
                copy.name = t(lang, "theme.studio.copy_suffix").replace("{name}", &copy.name);
                copy.sanitize();
                app.preferences.active_custom_theme_id = Some(copy.id.clone());
                app.preferences.custom_themes.push(copy);
                app.preferences.paper_tint = 0;
                apply_active_theme(&window, &app.preferences);
                refresh_custom_theme_models(&app, &window, true);
                persist_preferences(&app.preferences, &prefs_dup, Some(&window));
                None
            }
        };
        if let Some(msg) = limit_msg {
            window.set_studio_status_message(SharedString::from(msg));
        } else {
            window.set_paper_tint(0);
            window.set_studio_status_message(SharedString::default());
        }
    });

    let weak = window.as_weak();
    let state_rename = state.clone();
    let prefs_rename = preferences_path.to_path_buf();
    window.on_request_rename_custom_theme(move |id, new_name| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let trimmed = new_name.as_str().trim();
        if trimmed.is_empty() {
            return;
        }
        let mut app = state_rename.borrow_mut();
        let Some(idx) = resolve_profile_index(&app.preferences, id.as_str()) else {
            return;
        };
        let Some(theme) = app.preferences.custom_themes.get_mut(idx) else {
            return;
        };
        theme.name = trimmed.to_string();
        theme.sanitize();
        refresh_custom_theme_models(&app, &window, false);
        persist_preferences(&app.preferences, &prefs_rename, Some(&window));
    });

    let weak = window.as_weak();
    let state_dark = state.clone();
    let prefs_dark = preferences_path.to_path_buf();
    window.on_request_set_custom_theme_dark(move |id, is_dark| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let mut app = state_dark.borrow_mut();
        let Some(idx) = resolve_profile_index(&app.preferences, id.as_str()) else {
            return;
        };
        let Some(theme) = app.preferences.custom_themes.get_mut(idx) else {
            return;
        };
        theme.is_dark = is_dark;
        apply_active_theme(&window, &app.preferences);
        refresh_custom_theme_models(&app, &window, false);
        persist_preferences(&app.preferences, &prefs_dark, Some(&window));
    });

    let weak = window.as_weak();
    let state_delete = state.clone();
    let prefs_delete = preferences_path.to_path_buf();
    window.on_request_delete_custom_theme(move |id| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let lang = {
            let mut app = state_delete.borrow_mut();
            let Some(idx) = resolve_profile_index(&app.preferences, id.as_str()) else {
                return;
            };
            let removed = app.preferences.custom_themes.remove(idx);
            if app.preferences.active_custom_theme_id.as_deref() == Some(removed.id.as_str()) {
                app.preferences.active_custom_theme_id = None;
            }
            let lang = app.preferences.language.resolve();
            apply_active_theme(&window, &app.preferences);
            refresh_custom_theme_models(&app, &window, true);
            persist_preferences(&app.preferences, &prefs_delete, Some(&window));
            lang
        };
        window
            .set_studio_status_message(SharedString::from(t(lang, "theme.studio.status.deleted")));
    });

    let weak = window.as_weak();
    let state_reset = state.clone();
    let prefs_reset = preferences_path.to_path_buf();
    window.on_request_reset_custom_theme(move |id| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let lang = {
            let mut app = state_reset.borrow_mut();
            let Some(idx) = resolve_profile_index(&app.preferences, id.as_str()) else {
                return;
            };
            let Some(theme) = app.preferences.custom_themes.get_mut(idx) else {
                return;
            };
            theme.reset_to_preset();
            let lang = app.preferences.language.resolve();
            apply_active_theme(&window, &app.preferences);
            refresh_custom_theme_models(&app, &window, true);
            persist_preferences(&app.preferences, &prefs_reset, Some(&window));
            lang
        };
        window.set_studio_status_message(SharedString::from(t(lang, "theme.studio.status.reset")));
    });

    let weak = window.as_weak();
    let state_slot = state.clone();
    window.on_request_studio_select_slot(move |slot| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let clamped = slot.clamp(
            0,
            i32::try_from(CustomThemeProfile::TOTAL_SLOT_COUNT - 1).unwrap_or(15),
        );
        window.set_studio_selected_slot(clamped);
        let app = state_slot.borrow();
        refresh_custom_theme_models(&app, &window, true);
    });

    let weak = window.as_weak();
    let state_hsv = state.clone();
    let prefs_hsv = preferences_path.to_path_buf();
    let hsv_persist_timer = Rc::new(slint::Timer::default());
    window.on_request_studio_hsv_changed(move |h, s, v| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let slot = usize::try_from(window.get_studio_selected_slot())
            .unwrap_or(0)
            .min(CustomThemeProfile::TOTAL_SLOT_COUNT - 1);
        let rgb = hsv_to_rgb(h, s, v);
        let hex = format_hex_rgb(rgb);
        let reset_tint = {
            let mut app = state_hsv.borrow_mut();
            let (profile, reset_tint) = ensure_studio_target_active_mut(&mut app);
            let Some(profile) = profile else {
                return;
            };
            if !profile.set_slot_hex(slot, &hex) {
                return;
            }
            apply_active_theme(&window, &app.preferences);
            refresh_custom_theme_models(&app, &window, false);
            reset_tint
        };
        if reset_tint {
            window.set_paper_tint(0);
        }
        window.set_studio_picker_h(if h.is_finite() {
            h.rem_euclid(360.0)
        } else {
            0.0
        });
        window.set_studio_picker_s(if s.is_finite() {
            s.clamp(0.0, 1.0)
        } else {
            0.0
        });
        window.set_studio_picker_v(if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        });
        window.set_studio_status_message(SharedString::default());
        let state_debounced = state_hsv.clone();
        let prefs_debounced = prefs_hsv.clone();
        let weak_debounced = window.as_weak();
        hsv_persist_timer.start(
            slint::TimerMode::SingleShot,
            std::time::Duration::from_millis(150),
            move || {
                let app = state_debounced.borrow();
                let win = weak_debounced.upgrade();
                persist_preferences(&app.preferences, &prefs_debounced, win.as_ref());
            },
        );
    });

    let weak = window.as_weak();
    let state_hex = state.clone();
    let prefs_hex = preferences_path.to_path_buf();
    window.on_request_studio_hex_submitted(move |raw_hex| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let slot = usize::try_from(window.get_studio_selected_slot())
            .unwrap_or(0)
            .min(CustomThemeProfile::TOTAL_SLOT_COUNT - 1);
        let outcome = {
            let mut app = state_hex.borrow_mut();
            let lang = app.preferences.language.resolve();
            let Some(normalized) = normalize_hex_color(raw_hex.as_str()) else {
                drop(app);
                window.set_studio_status_message(SharedString::from(t(
                    lang,
                    "theme.studio.status.invalid_hex",
                )));
                return;
            };
            let (profile, reset_tint) = ensure_studio_target_active_mut(&mut app);
            let Some(profile) = profile else {
                return;
            };
            let _ = profile.set_slot_hex(slot, &normalized);
            apply_active_theme(&window, &app.preferences);
            refresh_custom_theme_models(&app, &window, true);
            persist_preferences(&app.preferences, &prefs_hex, Some(&window));
            reset_tint
        };
        if outcome {
            window.set_paper_tint(0);
        }
        window.set_studio_status_message(SharedString::default());
    });

    let weak = window.as_weak();
    let state_reset_slot = state.clone();
    let prefs_reset_slot = preferences_path.to_path_buf();
    window.on_request_studio_reset_slot(move |slot| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let Ok(slot_idx) = usize::try_from(slot) else {
            return;
        };
        let reset_tint = {
            let mut app = state_reset_slot.borrow_mut();
            let (profile, reset_tint) = ensure_studio_target_active_mut(&mut app);
            let Some(profile) = profile else {
                return;
            };
            if !profile.reset_slot(slot_idx) {
                return;
            }
            apply_active_theme(&window, &app.preferences);
            refresh_custom_theme_models(&app, &window, true);
            persist_preferences(&app.preferences, &prefs_reset_slot, Some(&window));
            reset_tint
        };
        if reset_tint {
            window.set_paper_tint(0);
        }
        window.set_studio_status_message(SharedString::default());
    });

    let weak = window.as_weak();
    let state_export = state.clone();
    let dialogs_export = Arc::clone(&dialogs);
    window.on_request_export_custom_theme_file(move |id| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let (lang, default_name, json) = {
            let app = state_export.borrow();
            let lang = app.preferences.language.resolve();
            let Some(idx) = resolve_profile_index(&app.preferences, id.as_str()) else {
                return;
            };
            let Some(profile) = app.preferences.custom_themes.get(idx) else {
                return;
            };
            (
                lang,
                sanitize_export_filename(&profile.name),
                export_custom_theme_json(profile),
            )
        };
        if let Some(path) = dialogs_export.save_json_file(&default_name) {
            let queued = state_export.borrow_mut().spawn_background_io(move || {
                let result = (|| -> std::io::Result<()> {
                    let parent = path
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or_else(|| Path::new("."));
                    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
                    std::io::Write::write_all(&mut tmp, json.as_bytes())?;
                    tmp.persist(&path).map_err(|e| e.error)?;
                    Ok(())
                })();
                crate::presentation::state::BackgroundUiEvent::ThemeExported {
                    lang,
                    ok: result.is_ok(),
                }
            });
            if !queued {
                window.set_studio_status_message(SharedString::from(t(
                    lang,
                    "theme.studio.status.export_error",
                )));
            }
        }
    });

    let weak = window.as_weak();
    let state_import = state.clone();
    let prefs_import = preferences_path.to_path_buf();
    let dialogs_import = dialogs;
    window.on_request_import_custom_theme_file(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let (lang, at_limit) = {
            let app = state_import.borrow();
            (
                app.preferences.language.resolve(),
                app.preferences.custom_themes.len() >= MAX_CUSTOM_THEMES,
            )
        };
        if at_limit {
            window.set_studio_status_message(SharedString::from(t(
                lang,
                "theme.studio.status.limit",
            )));
            return;
        }
        let Some(path) = dialogs_import.pick_json_file() else {
            return;
        };
        let prefs_path = prefs_import.clone();
        let queued = state_import.borrow_mut().spawn_background_io(move || {
            let raw = read_bounded_json_file(&path);
            crate::presentation::state::BackgroundUiEvent::ThemeFileRead {
                lang,
                raw,
                preferences_path: prefs_path,
            }
        });
        if !queued {
            window.set_studio_status_message(SharedString::from(t(
                lang,
                "theme.studio.status.import_error",
            )));
        }
    });

    let weak = window.as_weak();
    let state_copy = state.clone();
    let clipboard_copy = Arc::clone(&clipboard);
    window.on_request_copy_custom_theme_json(move |id| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let (lang, json) = {
            let app = state_copy.borrow();
            let lang = app.preferences.language.resolve();
            let Some(idx) = resolve_profile_index(&app.preferences, id.as_str()) else {
                return;
            };
            let Some(profile) = app.preferences.custom_themes.get(idx) else {
                return;
            };
            (lang, export_custom_theme_json(profile))
        };
        let msg_key = match clipboard_copy.set_text(&json) {
            Ok(()) => "theme.studio.status.copied",
            Err(_) => "theme.studio.status.clipboard_error",
        };
        window.set_studio_status_message(SharedString::from(t(lang, msg_key)));
    });

    let weak = window.as_weak();
    let state_paste = state.clone();
    let prefs_paste = preferences_path.to_path_buf();
    window.on_request_paste_custom_theme_json(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let (lang, at_limit) = {
            let app = state_paste.borrow();
            (
                app.preferences.language.resolve(),
                app.preferences.custom_themes.len() >= MAX_CUSTOM_THEMES,
            )
        };
        if at_limit {
            window.set_studio_status_message(SharedString::from(t(
                lang,
                "theme.studio.status.limit",
            )));
            return;
        }
        let Ok(raw) = clipboard.get_text() else {
            window.set_studio_status_message(SharedString::from(t(
                lang,
                "theme.studio.status.clipboard_error",
            )));
            return;
        };
        let Ok(profile) = import_custom_theme_json(&raw) else {
            window.set_studio_status_message(SharedString::from(t(
                lang,
                "theme.studio.status.import_error",
            )));
            return;
        };
        let mut app = state_paste.borrow_mut();
        if app.preferences.custom_themes.len() >= MAX_CUSTOM_THEMES {
            window.set_studio_status_message(SharedString::from(t(
                lang,
                "theme.studio.status.limit",
            )));
            return;
        }
        let msg = t(lang, "theme.studio.status.pasted").to_string();
        insert_and_activate_imported_theme(&mut app, &window, &prefs_paste, profile, msg);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model;

    #[test]
    fn theme_callbacks_manage_custom_themes_and_reset_paper_tint() {
        crate::presentation::test_support::run_on_ui_thread(|| {
            let dir = tempfile::tempdir().expect("temp dir");
            let prefs_path = dir.path().join("prefs.json");
            let state = Rc::new(RefCell::new(AppState::new(UserPreferences {
                paper_tint: 2,
                ..UserPreferences::default()
            })));
            let window = AppWindow::new().expect("headless AppWindow constructs");
            window.set_paper_tint(2);
            let dialogs = Arc::new(PlatformFileDialogs);
            let clipboard = Arc::new(PlatformClipboard::new());

            connect_theme_callbacks(&window, &state, &prefs_path, dialogs, clipboard);

            // Create custom theme from Dark (index 2) resets paper_tint to 0
            window.invoke_request_create_custom_theme(2);
            assert_eq!(state.borrow().preferences.custom_themes.len(), 1);
            assert_eq!(state.borrow().preferences.paper_tint, 0);
            assert_eq!(window.get_paper_tint(), 0);
            assert!(window
                .global::<barepdf_ui::ThemeTokens>()
                .get_custom_active());

            let created_id = state.borrow().preferences.custom_themes[0].id.clone();

            // Select slot 8 (window) and submit hex -> sets override
            window.invoke_request_studio_select_slot(8);
            window.invoke_request_studio_hex_submitted(SharedString::from("#112233"));
            assert!(window.get_studio_slot_is_override().row_data(8).unwrap());
            assert_eq!(
                window.get_studio_slot_hexes().row_data(8).unwrap().as_str(),
                "#112233"
            );

            // Reset slot 8 back to Auto
            window.invoke_request_studio_reset_slot(8);
            assert!(!window.get_studio_slot_is_override().row_data(8).unwrap());

            // Switching to preset theme clears active custom theme and resets paper_tint
            state.borrow_mut().preferences.paper_tint = 2;
            window.set_paper_tint(2);
            window.invoke_request_change_theme(3);
            assert_eq!(state.borrow().preferences.theme, ThemeMode::Sepia);
            assert_eq!(state.borrow().preferences.active_custom_theme_id, None);
            assert_eq!(state.borrow().preferences.paper_tint, 0);
            assert_eq!(window.get_paper_tint(), 0);
            assert!(!window
                .global::<barepdf_ui::ThemeTokens>()
                .get_custom_active());

            // Selecting custom theme again resets paper_tint and activates custom theme
            state.borrow_mut().preferences.paper_tint = 3;
            window.set_paper_tint(3);
            window.invoke_request_select_custom_theme(SharedString::from(created_id.as_str()));
            assert_eq!(state.borrow().preferences.paper_tint, 0);
            assert_eq!(window.get_paper_tint(), 0);
            assert!(window
                .global::<barepdf_ui::ThemeTokens>()
                .get_custom_active());

            // Duplicate, rename, delete
            window.invoke_request_duplicate_custom_theme(SharedString::from(created_id.as_str()));
            assert_eq!(state.borrow().preferences.custom_themes.len(), 2);
            let dup_id = state.borrow().preferences.custom_themes[1].id.clone();
            window.invoke_request_rename_custom_theme(
                SharedString::from(dup_id.as_str()),
                SharedString::from("Ocean"),
            );
            assert_eq!(state.borrow().preferences.custom_themes[1].name, "Ocean");
            window.invoke_request_delete_custom_theme(SharedString::from(dup_id.as_str()));
            assert_eq!(state.borrow().preferences.custom_themes.len(), 1);
        });
    }
}
