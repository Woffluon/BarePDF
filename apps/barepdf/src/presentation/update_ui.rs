use super::state::AppState;
use super::ui::{persist_preferences, show_banner};
use crate::application::UpdateUiState;
use crate::diagnostics::{self, DiagnosticEvent};
use crate::infrastructure::platform::is_installed_build;
use crate::infrastructure::{
    check_not_rollback, UpdateCheckCanceller, UpdateCommand, UpdateEvent, CURRENT_VERSION,
};
use barepdf_i18n::{LanguageExt as _, ResolvedLanguage};
use barepdf_ui::AppWindow;
use slint::SharedString;
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) fn queue_update_check(
    sender: &crossbeam_channel::Sender<UpdateCommand>,
    canceller: &UpdateCheckCanceller,
    state: &Rc<RefCell<AppState>>,
    window: &AppWindow,
) {
    let mut app = state.borrow_mut();
    if !app.update.begin_check() {
        return;
    }
    let cancellation = canceller.begin_check();
    let last_seen_version = app.preferences.last_seen_update_version.clone();
    app.wake_pump();
    render_update_ui(window, &app);
    if sender
        .send(UpdateCommand::Check {
            cancelled: cancellation,
            last_seen_version,
        })
        .is_err()
    {
        app.update.mark_failed();
        render_update_ui(window, &app);
    }
}

pub(crate) fn handle_update_event(
    event: UpdateEvent,
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    preferences_path: &Path,
) {
    let mut app = state.borrow_mut();
    match event {
        UpdateEvent::UpToDate => {
            app.preferences.last_update_check_unix = Some(unix_timestamp());
            persist_preferences(&app.preferences, preferences_path, Some(window));
            app.update.mark_current();
        }
        UpdateEvent::Available(update) => {
            match check_not_rollback(
                update.version(),
                app.preferences.last_seen_update_version.as_deref(),
            ) {
                Ok(candidate) => {
                    let should_advance = app
                        .preferences
                        .last_seen_update_version
                        .as_deref()
                        .and_then(|raw| semver::Version::parse(raw).ok())
                        .is_none_or(|last_seen| candidate > last_seen);
                    if should_advance {
                        app.preferences.last_seen_update_version =
                            Some(update.version().to_owned());
                    }
                    app.preferences.last_update_check_unix = Some(unix_timestamp());
                    persist_preferences(&app.preferences, preferences_path, Some(window));
                    app.update.mark_available(update);
                }
                Err(error) => {
                    diagnostics::warn_redacted(DiagnosticEvent::Update, &error);
                    app.update.mark_failed();
                    render_update_ui(window, &app);
                    show_banner(window, error.to_string(), false);
                    return;
                }
            }
        }
        UpdateEvent::DownloadProgress {
            downloaded,
            total,
            verifying,
        } => {
            if !app
                .update
                .update_download_progress(downloaded, total, verifying)
            {
                return;
            }
        }
        UpdateEvent::Downloaded { path, update } => app.update.mark_downloaded(path, update),
        UpdateEvent::InstallerStarted => {
            let _ = slint::quit_event_loop();
        }
        UpdateEvent::Error(error) => {
            diagnostics::warn_redacted(DiagnosticEvent::Update, &error);
            app.update.mark_failed();
        }
    }
    render_update_ui(window, &app);
}

pub(crate) fn render_update_ui(window: &AppWindow, app: &AppState) {
    let language = app.preferences.language.resolve();
    let (status, action, enabled, show_banner) = match app.update.ui_state() {
        UpdateUiState::Ready => (
            barepdf_i18n::t(language, "updates.status.ready").to_string(),
            "",
            false,
            false,
        ),
        UpdateUiState::Checking => (
            barepdf_i18n::t(language, "updates.status.checking").to_string(),
            "",
            false,
            false,
        ),
        UpdateUiState::Current => (
            barepdf_i18n::t(language, "updates.status.current").to_string(),
            "",
            false,
            false,
        ),
        UpdateUiState::Downloading => {
            let (status, progress_value, version_diff, title) =
                downloading_update_ui(app, language);
            window.set_update_status(SharedString::from(status.as_str()));
            window.set_update_action_label(SharedString::default());
            window.set_update_action_enabled(false);
            if window.get_banner_update_action() {
                window.set_banner_update_action(false);
                window.set_banner_action_label(SharedString::default());
                window.set_banner_action_enabled(false);
                window.set_banner_visible(false);
            }
            window.set_toast_title(SharedString::from(title));
            window.set_toast_version_diff(SharedString::from(version_diff.as_str()));
            window.set_toast_kind(1);
            window.set_toast_message(SharedString::from(status.as_str()));
            window.set_toast_action_label(SharedString::default());
            window.set_toast_action_enabled(false);
            window.set_toast_progress(progress_value);
            window.set_toast_show_progress(true);
            window.set_toast_visible(true);
            return;
        }
        UpdateUiState::Installing => (
            barepdf_i18n::t(language, "updates.status.installing").to_string(),
            "",
            false,
            false,
        ),
        UpdateUiState::Verified => (
            barepdf_i18n::t(language, "updates.status.verified").to_string(),
            barepdf_i18n::t(language, "updates.action.install"),
            true,
            true,
        ),
        UpdateUiState::Error => (
            barepdf_i18n::t(language, "updates.status.error").to_string(),
            "",
            false,
            false,
        ),
        UpdateUiState::Available => {
            let Some((status, action)) = available_update_ui(app, language) else {
                return;
            };
            (status, action, true, true)
        }
    };
    window.set_update_status(SharedString::from(status.as_str()));
    window.set_update_action_label(SharedString::from(action));
    window.set_update_action_enabled(enabled);
    if window.get_toast_show_progress() {
        window.set_toast_visible(false);
        window.set_toast_title(SharedString::default());
        window.set_toast_message(SharedString::default());
        window.set_toast_version_diff(SharedString::default());
        window.set_toast_action_label(SharedString::default());
        window.set_toast_action_enabled(true);
    }
    window.set_toast_show_progress(false);
    window.set_toast_progress(0.0);
    if show_banner {
        window.set_banner_text(SharedString::from(status.as_str()));
        window.set_banner_can_retry(false);
        window.set_banner_update_action(true);
        window.set_banner_action_label(SharedString::from(action));
        window.set_banner_action_enabled(enabled);
        window.set_banner_visible(true);
    } else if window.get_banner_update_action() {
        window.set_banner_update_action(false);
        window.set_banner_action_label(SharedString::default());
        window.set_banner_action_enabled(false);
        window.set_banner_visible(false);
    }
}

fn available_update_ui(
    app: &AppState,
    language: barepdf_i18n::ResolvedLanguage,
) -> Option<(String, &'static str)> {
    let update = app.update.available_update()?;
    let note = update
        .release_notes()
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(160)
        .collect::<String>();
    let status = if note.is_empty() {
        format!(
            "{} v{}",
            barepdf_i18n::t(language, "updates.status.available"),
            update.version()
        )
    } else {
        format!(
            "{} v{}: {}",
            barepdf_i18n::t(language, "updates.status.available"),
            update.version(),
            note
        )
    };
    let action = barepdf_i18n::t(
        language,
        if is_installed_build() {
            "updates.action.download"
        } else {
            "updates.action.release"
        },
    );
    Some((status, action))
}

fn downloading_update_ui(
    app: &AppState,
    language: ResolvedLanguage,
) -> (String, f32, String, &'static str) {
    const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;
    let title = match language {
        ResolvedLanguage::Turkish => "Güncelleme",
        ResolvedLanguage::English => "Update",
    };
    let Some((update, progress)) = app.update.downloading_progress() else {
        let msg = barepdf_i18n::t(language, "updates.status.downloading").to_string();
        return (msg, 0.0, String::new(), title);
    };
    let version_diff = format!("v{CURRENT_VERSION} → v{}", update.version());
    if progress.verifying {
        let msg = match language {
            ResolvedLanguage::Turkish => "Bütünlük doğrulanıyor...",
            ResolvedLanguage::English => "Verifying integrity...",
        };
        return (msg.to_string(), 1.0, version_diff, title);
    }
    if progress.total > 0 {
        #[allow(clippy::cast_precision_loss)]
        let downloaded_mb = progress.downloaded as f64 / BYTES_PER_MIB;
        #[allow(clippy::cast_precision_loss)]
        let total_mb = progress.total as f64 / BYTES_PER_MIB;
        let pct = u32::try_from(
            u128::from(progress.downloaded)
                .saturating_mul(100)
                .saturating_add(u128::from(progress.total) / 2)
                .checked_div(u128::from(progress.total))
                .unwrap_or(0)
                .min(100),
        )
        .unwrap_or(100);
        let msg = match language {
            ResolvedLanguage::Turkish => {
                format!("İndiriliyor... {downloaded_mb:.1} / {total_mb:.1} MB ({pct}%)")
            }
            ResolvedLanguage::English => {
                format!("Downloading... {downloaded_mb:.1} / {total_mb:.1} MB ({pct}%)")
            }
        };
        return (msg, progress.fraction(), version_diff, title);
    }
    let msg = match language {
        ResolvedLanguage::Turkish => "İndiriliyor...",
        ResolvedLanguage::English => "Downloading...",
    };
    (msg.to_string(), 0.0, version_diff, title)
}

pub(crate) fn startup_update_check_should_run(app: &AppState) -> bool {
    app.update
        .allows_automatic_checks(app.preferences.update_checks_enabled)
}

pub(crate) fn unix_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::{UpdateFailure, VerifiedUpdate, AUTO_CHECK_INTERVAL_SECONDS};
    use barepdf_core::UserPreferences;

    fn update_check_is_due(preferences: &UserPreferences, now: u64) -> bool {
        preferences
            .last_update_check_unix
            .is_none_or(|last| last > now || now - last >= AUTO_CHECK_INTERVAL_SECONDS)
    }

    #[test]
    fn startup_update_check_runs_when_enabled_regardless_of_last_check_timestamp() {
        // Even if checked 1 second ago (or right now), startup check runs if enabled
        let preferences = UserPreferences {
            last_update_check_unix: Some(100_000),
            update_checks_enabled: Some(true),
            ..Default::default()
        };

        let mut app = AppState::new(preferences);
        assert!(startup_update_check_should_run(&app));

        // When busy (e.g. check already in progress), it does not start another check
        assert!(app.update.begin_check());
        assert!(!startup_update_check_should_run(&app));
    }

    #[test]
    fn startup_update_check_does_not_run_when_disabled_or_unset() {
        let preferences = UserPreferences {
            update_checks_enabled: Some(false),
            ..Default::default()
        };
        let app = AppState::new(preferences);
        assert!(!startup_update_check_should_run(&app));

        let preferences_unset = UserPreferences {
            update_checks_enabled: None,
            ..Default::default()
        };
        let app_unset = AppState::new(preferences_unset);
        assert!(!startup_update_check_should_run(&app_unset));
    }

    #[test]
    fn update_check_is_due_respects_throttle_interval() {
        let mut preferences = UserPreferences::default();
        assert!(update_check_is_due(&preferences, 100_000));
        preferences.last_update_check_unix = Some(100_000);
        assert!(!update_check_is_due(&preferences, 100_001));
        assert!(update_check_is_due(&preferences, 99_999));
        assert!(update_check_is_due(
            &preferences,
            100_000 + AUTO_CHECK_INTERVAL_SECONDS
        ));
    }

    #[test]
    fn queue_update_check_does_not_record_timestamp() {
        crate::presentation::test_support::run_on_ui_thread(|| {
            let window = AppWindow::new().expect("slint app window");
            let (sender, _receiver) = crossbeam_channel::bounded(4);
            let canceller = UpdateCheckCanceller::default();
            let preferences = UserPreferences::default();
            let state = Rc::new(RefCell::new(AppState::new(preferences)));

            queue_update_check(&sender, &canceller, &state, &window);

            assert_eq!(state.borrow().preferences.last_update_check_unix, None);
            assert_eq!(state.borrow().update.ui_state(), UpdateUiState::Checking);
        });
    }

    #[test]
    fn handle_update_event_only_records_timestamp_on_success() {
        crate::presentation::test_support::run_on_ui_thread(|| {
            let window = AppWindow::new().expect("slint app window");
            let temp_dir = tempfile::tempdir().expect("temp dir");
            let prefs_path = temp_dir.path().join("preferences.json");
            let preferences = UserPreferences::default();
            let state = Rc::new(RefCell::new(AppState::new(preferences)));

            // 1. Error does NOT record timestamp
            assert!(state.borrow_mut().update.begin_check());
            let err = UpdateFailure::Rejected("test failure");
            handle_update_event(UpdateEvent::Error(err), &window, &state, &prefs_path);
            assert_eq!(state.borrow().preferences.last_update_check_unix, None);
            assert_eq!(state.borrow().update.ui_state(), UpdateUiState::Error);

            // 2. UpToDate records timestamp
            assert!(state.borrow_mut().update.begin_check());
            handle_update_event(UpdateEvent::UpToDate, &window, &state, &prefs_path);
            let first_ts = state.borrow().preferences.last_update_check_unix;
            assert!(first_ts.is_some());
            assert_eq!(state.borrow().update.ui_state(), UpdateUiState::Current);

            // 3. Error afterwards does not erase or overwrite the timestamp
            assert!(state.borrow_mut().update.begin_check());
            let err2 = UpdateFailure::Rejected("subsequent failure");
            handle_update_event(UpdateEvent::Error(err2), &window, &state, &prefs_path);
            assert_eq!(state.borrow().preferences.last_update_check_unix, first_ts);
            assert_eq!(state.borrow().update.ui_state(), UpdateUiState::Error);

            // 4. Available records new timestamp
            assert!(state.borrow_mut().update.begin_check());
            let update = VerifiedUpdate::for_test("2.0.0", "a".repeat(64), 1024);
            handle_update_event(
                UpdateEvent::Available(update.clone()),
                &window,
                &state,
                &prefs_path,
            );
            assert!(state.borrow().preferences.last_update_check_unix.is_some());
            assert_eq!(state.borrow().update.ui_state(), UpdateUiState::Available);

            // 5. Downloaded transitions to Verified state
            assert!(state.borrow_mut().update.begin_download().is_some());
            let path = std::path::PathBuf::from("/tmp/barepdf_2.0.0_amd64.deb");
            let lang = state.borrow().preferences.language.resolve();
            handle_update_event(
                UpdateEvent::Downloaded { path, update },
                &window,
                &state,
                &prefs_path,
            );
            assert_eq!(state.borrow().update.ui_state(), UpdateUiState::Verified);
            assert_eq!(
                window.get_update_action_label().as_str(),
                barepdf_i18n::t(lang, "updates.action.install")
            );
            assert!(window.get_update_action_enabled());
        });
    }

    #[test]
    fn handle_update_event_updates_live_download_progress_toast() {
        crate::presentation::test_support::run_on_ui_thread(|| {
            let window = AppWindow::new().expect("slint app window");
            let temp_dir = tempfile::tempdir().expect("temp dir");
            let prefs_path = temp_dir.path().join("preferences.json");
            let preferences = UserPreferences {
                language: barepdf_i18n::Language::English,
                ..Default::default()
            };
            let state = Rc::new(RefCell::new(AppState::new(preferences)));

            assert!(state.borrow_mut().update.begin_check());
            let update = VerifiedUpdate::for_test("2.0.0", "a".repeat(64), 10 * 1024 * 1024);
            handle_update_event(
                UpdateEvent::Available(update.clone()),
                &window,
                &state,
                &prefs_path,
            );
            assert!(state.borrow_mut().update.begin_download().is_some());
            render_update_ui(&window, &state.borrow());
            assert!(window.get_toast_visible());
            assert!(window.get_toast_show_progress());
            assert!((window.get_toast_progress() - 0.0).abs() < 1e-6);
            assert!(window
                .get_toast_message()
                .as_str()
                .contains("Downloading..."));

            handle_update_event(
                UpdateEvent::DownloadProgress {
                    downloaded: 5 * 1024 * 1024,
                    total: 10 * 1024 * 1024,
                    verifying: false,
                },
                &window,
                &state,
                &prefs_path,
            );
            assert!(window.get_toast_show_progress());
            assert!((window.get_toast_progress() - 0.5).abs() < 1e-3);
            assert!(window
                .get_toast_message()
                .as_str()
                .contains("5.0 / 10.0 MB (50%)"));

            handle_update_event(
                UpdateEvent::DownloadProgress {
                    downloaded: 10 * 1024 * 1024,
                    total: 10 * 1024 * 1024,
                    verifying: true,
                },
                &window,
                &state,
                &prefs_path,
            );
            assert!(window.get_toast_show_progress());
            assert!((window.get_toast_progress() - 1.0).abs() < 1e-6);
            assert_eq!(
                window.get_toast_message().as_str(),
                "Verifying integrity..."
            );

            handle_update_event(
                UpdateEvent::Downloaded {
                    path: std::path::PathBuf::from("/tmp/BarePDF-Setup.exe"),
                    update,
                },
                &window,
                &state,
                &prefs_path,
            );
            assert!(!window.get_toast_show_progress());
            assert!(!window.get_toast_visible());
            assert!((window.get_toast_progress() - 0.0).abs() < 1e-6);
            assert!(window.get_banner_visible());
        });
    }

    #[test]
    fn handle_update_event_enforces_anti_rollback_and_advances_high_water_mark() {
        crate::presentation::test_support::run_on_ui_thread(|| {
            let window = AppWindow::new().expect("slint app window");
            let temp_dir = tempfile::tempdir().expect("temp dir");
            let prefs_path = temp_dir.path().join("preferences.json");
            let preferences = UserPreferences {
                last_seen_update_version: Some("2.0.0".to_owned()),
                ..Default::default()
            };
            let state = Rc::new(RefCell::new(AppState::new(preferences)));

            // Downgrade must be rejected without lowering last_seen_update_version.
            assert!(state.borrow_mut().update.begin_check());
            let older = VerifiedUpdate::for_test("1.9.0", "a".repeat(64), 1024);
            handle_update_event(UpdateEvent::Available(older), &window, &state, &prefs_path);
            assert_eq!(state.borrow().update.ui_state(), UpdateUiState::Error);
            assert_eq!(
                state
                    .borrow()
                    .preferences
                    .last_seen_update_version
                    .as_deref(),
                Some("2.0.0")
            );
            assert!(window.get_banner_visible());
            assert!(window.get_banner_text().as_str().contains("rollback"));

            // Equal version is accepted without changing the high-water mark.
            assert!(state.borrow_mut().update.begin_check());
            let equal = VerifiedUpdate::for_test("2.0.0", "b".repeat(64), 1024);
            handle_update_event(UpdateEvent::Available(equal), &window, &state, &prefs_path);
            assert_eq!(state.borrow().update.ui_state(), UpdateUiState::Available);
            assert_eq!(
                state
                    .borrow()
                    .preferences
                    .last_seen_update_version
                    .as_deref(),
                Some("2.0.0")
            );

            // Newer version advances the high-water mark.
            assert!(state.borrow_mut().update.begin_check());
            let newer = VerifiedUpdate::for_test("2.1.0", "c".repeat(64), 1024);
            handle_update_event(UpdateEvent::Available(newer), &window, &state, &prefs_path);
            assert_eq!(state.borrow().update.ui_state(), UpdateUiState::Available);
            assert_eq!(
                state
                    .borrow()
                    .preferences
                    .last_seen_update_version
                    .as_deref(),
                Some("2.1.0")
            );
        });
    }
}
