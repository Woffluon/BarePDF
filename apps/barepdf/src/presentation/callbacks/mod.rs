mod drawing;
mod features;
mod navigation;
mod print;
mod tabs;
mod themes;
mod tools;

#[cfg(test)]
mod tests;

pub(super) use self::drawing::handle_background_ui_event;
pub(crate) use self::drawing::record_profile_line;
pub(super) use self::print::{handle_print_event, requeue_print_preview_for_generation};
pub(super) use self::tabs::{clear_document_transients, restore_active_view, snapshot_active_view};
pub(super) use self::tools::{
    handle_tool_event, refresh_merge_files, selected_tool_pages, set_tool_source, sync_tools_i18n,
};

use crate::diagnostics::{self, DiagnosticEvent};
use crate::infrastructure::platform::{is_installed_build, open_url};
use crate::infrastructure::UpdateCommand;
use barepdf_core::{SecretPassword, MAX_PASSWORD_BYTES};
use barepdf_i18n::{t, Language, LanguageExt as _, ResolvedLanguage};
use barepdf_ui::{AppWindow, ToolsState};
use slint::{ComponentHandle, SharedString};
use std::path::{Path, PathBuf};

use super::models::{refresh_custom_theme_models, refresh_thumbnail_model};
use super::ui::{
    begin_open, parse_drop_paths, persist_preferences, show_banner, update_ui_strings,
    view_mode_label, CallbackWiringContext,
};
use super::update_ui::{queue_update_check, render_update_ui};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolKind {
    Merge,
    SingleSource,
}

impl ToolKind {
    #[must_use]
    pub(crate) fn from_slint_id(id: i32) -> Self {
        match id {
            0 => Self::Merge,
            _ => Self::SingleSource,
        }
    }
}

pub(super) fn sync_shell_i18n(window: &AppWindow, language: ResolvedLanguage) {
    window.set_text_capsule_dock_align(SharedString::from(t(language, "capsule.dock_align")));
    window.set_text_loading_short(SharedString::from(t(language, "status.loading")));
}

pub(super) fn wire_callbacks(ctx: CallbackWiringContext<'_>) {
    let CallbackWiringContext {
        window,
        state,
        scheduler,
        dialogs,
        clipboard,
        preferences_path,
        update_sender,
        update_check_canceller,
        print_controller,
    } = ctx;
    sync_shell_i18n(window, state.borrow().preferences.language.resolve());
    let weak = window.as_weak();
    let state_open = state.clone();
    let scheduler_open = scheduler.clone();
    let dialogs_open = dialogs.clone();
    window.on_request_open_file(move || {
        if let (Some(path), Some(window)) = (dialogs_open.pick_file(), weak.upgrade()) {
            begin_open(path, None, &state_open, &scheduler_open, &window);
        }
    });

    navigation::connect_navigation_callbacks(window, state, scheduler);
    navigation::connect_zoom_callbacks(window, state, scheduler);
    navigation::connect_view_callbacks(window, state, scheduler);
    navigation::connect_selection_callbacks(window, state, scheduler, clipboard.clone());
    tabs::connect_tab_callbacks(window, state, scheduler);
    print::connect_print_callbacks(window, state, scheduler, print_controller);
    tools::connect_tools_callbacks(window, state, scheduler, &dialogs);
    themes::connect_theme_callbacks(window, state, preferences_path, dialogs.clone(), clipboard);
    features::connect_niche_feature_callbacks(window, state, scheduler, preferences_path);
    drawing::connect_annotation_and_signature_callbacks(window, state, scheduler, dialogs);
    super::window_chrome::connect_window_chrome_callbacks(window);

    connect_password_callbacks(window, state, scheduler);
    connect_language_callback(window, state, preferences_path);
    connect_update_callbacks(
        window,
        state,
        preferences_path,
        update_sender,
        update_check_canceller,
    );
    connect_misc_shell_callbacks(window, state, scheduler);
}

fn connect_password_callbacks(
    window: &AppWindow,
    state: &std::rc::Rc<std::cell::RefCell<super::state::AppState>>,
    scheduler: &std::rc::Rc<barepdf_render::RenderScheduler>,
) {
    let weak = window.as_weak();
    let state_password = state.clone();
    let scheduler_password = scheduler.clone();
    window.on_request_unlock_password(move |password| {
        if let Some(window) = weak.upgrade() {
            clear_document_password_ui(&window);
        }
        let Ok(mut password) = consume_ui_password(password.as_str()) else {
            let language = state_password.borrow().preferences.language.resolve();
            if let Some(window) = weak.upgrade() {
                window.set_password_error(SharedString::from(barepdf_i18n::t(
                    language,
                    "password.error.too_long",
                )));
                window.set_password_required(true);
            }
            return;
        };
        let path = state_password
            .borrow()
            .application
            .pending_path()
            .map(Path::to_path_buf);
        if let (Some(path), Some(window)) = (path, weak.upgrade()) {
            begin_open(
                path,
                Some(password),
                &state_password,
                &scheduler_password,
                &window,
            );
        } else {
            password.clear();
        }
    });

    let weak = window.as_weak();
    window.on_request_cancel_unlock_password(move || {
        if let Some(window) = weak.upgrade() {
            clear_document_password_ui(&window);
            window.set_password_error(SharedString::default());
            window.set_password_required(false);
        }
    });
}

fn connect_language_callback(
    window: &AppWindow,
    state: &std::rc::Rc<std::cell::RefCell<super::state::AppState>>,
    preferences_path: &Path,
) {
    let weak = window.as_weak();
    let state_language = state.clone();
    let preferences_path_language = preferences_path.to_path_buf();
    window.on_request_change_language(move |index| {
        let language = match index {
            1 => Language::English,
            2 => Language::Turkish,
            _ => Language::System,
        };
        let window = weak.upgrade();
        let viewing_mode = {
            let mut app = state_language.borrow_mut();
            app.preferences.language = language;
            persist_preferences(
                &app.preferences,
                &preferences_path_language,
                window.as_ref(),
            );
            if let Some(ref window) = window {
                refresh_thumbnail_model(&mut app, window);
                refresh_custom_theme_models(&app, window, false);
                let tools = window.global::<ToolsState>();
                if !tools.get_tools_running_in_background()
                    && tools.get_tools_background_output_path().is_empty()
                {
                    render_update_ui(window, &app);
                }
            }
            app.viewing_mode
        };
        if let Some(window) = window {
            let resolved = language.resolve();
            window.set_current_language(index);
            window.set_view_mode_label(SharedString::from(view_mode_label(viewing_mode, resolved)));
            update_ui_strings(&window, resolved);
            sync_tools_i18n(&window, resolved);
            features::sync_onboarding_i18n(&window, resolved);
            sync_shell_i18n(&window, resolved);
            super::hud_commands::refresh_command_palette_model(
                &window,
                resolved,
                window.get_command_palette_query().as_str(),
            );
            super::update_ui::sync_toast_i18n(&window, resolved);
        }
    });
}

fn connect_update_callbacks(
    window: &AppWindow,
    state: &std::rc::Rc<std::cell::RefCell<super::state::AppState>>,
    preferences_path: &Path,
    update_sender: crossbeam_channel::Sender<UpdateCommand>,
    update_check_canceller: crate::infrastructure::UpdateCheckCanceller,
) {
    let weak = window.as_weak();
    let state_update_consent = state.clone();
    let update_check_canceller_consent = update_check_canceller.clone();
    let preferences_path_updates = preferences_path.to_path_buf();
    window.on_request_change_update_checks(move |enabled| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        if !enabled {
            update_check_canceller_consent.cancel_pending_check();
        }
        {
            let mut app = state_update_consent.borrow_mut();
            app.preferences.update_checks_enabled = Some(enabled);
            persist_preferences(&app.preferences, &preferences_path_updates, Some(&window));
        }
        window.set_update_checks_enabled(enabled);
    });

    let weak = window.as_weak();
    let state_update_check = state.clone();
    let update_sender_check = update_sender.clone();
    let update_check_canceller_check = update_check_canceller;
    window.on_request_check_update(move || {
        if let Some(window) = weak.upgrade() {
            queue_update_check(
                &update_sender_check,
                &update_check_canceller_check,
                &state_update_check,
                &window,
            );
        }
    });

    let weak = window.as_weak();
    let state_update_action = state.clone();
    window.on_request_update_action(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let mut app = state_update_action.borrow_mut();
        if app.update.is_busy() {
            return;
        }
        if app.update.ui_state() == crate::application::UpdateUiState::Error {
            drop(app);
            window.invoke_request_check_update();
            return;
        }
        if let Some((path, update)) = app.update.begin_install() {
            app.wake_pump();
            render_update_ui(&window, &app);
            if update_sender
                .send(UpdateCommand::Install { path, update })
                .is_err()
            {
                app.update.mark_failed();
                render_update_ui(&window, &app);
            }
            return;
        }
        if !is_installed_build() {
            let Some(release_url) = app.update.release_url().map(str::to_owned) else {
                return;
            };
            if let Err(error) = open_url(&release_url) {
                diagnostics::warn_redacted(DiagnosticEvent::ReleasePageOpen, &error);
                app.update.mark_failed();
                render_update_ui(&window, &app);
            }
            return;
        }
        let Some(update) = app.update.begin_download() else {
            return;
        };
        app.wake_pump();
        render_update_ui(&window, &app);
        if update_sender.send(UpdateCommand::Download(update)).is_err() {
            app.update.mark_failed();
            render_update_ui(&window, &app);
        }
    });
}

fn connect_misc_shell_callbacks(
    window: &AppWindow,
    state: &std::rc::Rc<std::cell::RefCell<super::state::AppState>>,
    scheduler: &std::rc::Rc<barepdf_render::RenderScheduler>,
) {
    let weak = window.as_weak();
    let state_recent = state.clone();
    let scheduler_recent = scheduler.clone();
    window.on_request_open_recent(move |path| {
        if let Some(window) = weak.upgrade() {
            begin_open(
                PathBuf::from(path.as_str()),
                None,
                &state_recent,
                &scheduler_recent,
                &window,
            );
        }
    });

    let weak = window.as_weak();
    let state_drop = state.clone();
    let scheduler_drop = scheduler.clone();
    window.on_request_drop(move |transfer| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        match transfer
            .plain_text()
            .ok()
            .and_then(|text| parse_drop_paths(text.as_str()))
        {
            Some(Ok(path)) => begin_open(path, None, &state_drop, &scheduler_drop, &window),
            Some(Err(message)) => show_banner(&window, message, false),
            None => show_banner(&window, "The dropped item is not a PDF file.", false),
        }
    });

    let weak = window.as_weak();
    window.on_request_dismiss_banner(move || {
        if let Some(window) = weak.upgrade() {
            window.set_banner_visible(false);
            window.set_banner_update_action(false);
            window.set_banner_action_label(SharedString::default());
            window.set_banner_action_enabled(false);
        }
    });

    let weak = window.as_weak();
    window.on_request_dismiss_toast(move || {
        if let Some(window) = weak.upgrade() {
            window.set_toast_visible(false);
            window.set_toast_show_progress(false);
            let tools = window.global::<ToolsState>();
            if !tools.get_tools_running_in_background() {
                tools.set_tools_background_output_path(SharedString::default());
            }
        }
    });

    let weak = window.as_weak();
    let state_toast = state.clone();
    let scheduler_toast = scheduler.clone();
    window.on_request_toast_action(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let tools = window.global::<ToolsState>();
        if tools.get_tools_working() && tools.get_tools_running_in_background() {
            window.invoke_request_cancel_tools();
            return;
        }
        let bg_output = tools.get_tools_background_output_path().to_string();
        if !bg_output.is_empty() {
            tools.set_tools_background_output_path(SharedString::default());
            window.set_toast_visible(false);
            let output_path = PathBuf::from(&bg_output);
            if output_path.is_dir() {
                if let Err(error) = open_url(&bg_output) {
                    tracing::warn!(error = %error, "Failed to open background output directory");
                }
            } else {
                begin_open(output_path, None, &state_toast, &scheduler_toast, &window);
            }
            return;
        }
        window.invoke_request_update_action();
    });

    let weak = window.as_weak();
    let state_retry = state.clone();
    let scheduler_retry = scheduler.clone();
    window.on_request_retry(move || {
        let path = state_retry
            .borrow()
            .application
            .failed_path()
            .map(Path::to_path_buf);
        if let (Some(path), Some(window)) = (path, weak.upgrade()) {
            begin_open(path, None, &state_retry, &scheduler_retry, &window);
        }
    });
}

pub(super) fn window_language(window: &AppWindow) -> ResolvedLanguage {
    match window.get_current_language() {
        1 => Language::English.resolve(),
        2 => Language::Turkish.resolve(),
        _ => Language::System.resolve(),
    }
}

pub(super) fn consume_ui_password(raw: &str) -> Result<SecretPassword, ()> {
    // Reject oversized inputs before allocating an intermediate String.
    // Architectural boundary: Slint's `SharedString` is a refcounted immutable UTF-8 buffer
    // without `Zeroize` support, so `clear_document_password_ui` / `clear_tool_password_ui`
    // can only drop the UI property's handle reference.
    if raw.len() > MAX_PASSWORD_BYTES {
        return Err(());
    }
    Ok(SecretPassword::new(raw.to_owned()))
}

pub(super) fn clear_document_password_ui(window: &AppWindow) {
    window.set_document_password_input(SharedString::default());
}

pub(super) fn clear_tool_password_ui(window: &AppWindow) {
    window.set_tool_password_input(SharedString::default());
}
