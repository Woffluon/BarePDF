#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod i18n;
mod installer_runner;

use i18n::{copy_for, InstallerLanguage};
use installer_runner::{
    default_install_dir, detect_existing_installation, launch_installed_app,
    open_default_apps_settings, run_silent_passthrough, spawn_install_worker, InstallRequest,
    RunnerEvent,
};
use slint::{ComponentHandle, SharedString};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

#[allow(
    clippy::all,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unreachable
)]
mod generated {
    slint::include_modules!();
}
use generated::*;

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

struct CliOptions {
    payload_path: Option<PathBuf>,
    install_dir: Option<PathBuf>,
    lang_override: Option<InstallerLanguage>,
}

fn parse_cli_args() -> CliOptions {
    let mut payload_path = None;
    let mut install_dir = None;
    let mut lang_override = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--payload" => {
                if let Some(value) = args.next() {
                    payload_path = Some(PathBuf::from(value));
                }
            }
            "--install-dir" => {
                if let Some(value) = args.next() {
                    install_dir = Some(PathBuf::from(value));
                }
            }
            "--lang" => {
                if let Some(value) = args.next() {
                    lang_override = Some(InstallerLanguage::from_lang_tag(&value));
                }
            }
            _ => {}
        }
    }

    CliOptions {
        payload_path,
        install_dir,
        lang_override,
    }
}

fn apply_copy(window: &InstallerWindow, lang: InstallerLanguage, is_upgrade: bool) {
    let copy = copy_for(lang);
    window.set_lang_code(SharedString::from(lang.code()));
    window.set_window_title(SharedString::from(copy.window_title));
    window.set_step_welcome(SharedString::from(copy.step_welcome));
    window.set_step_preferences(SharedString::from(copy.step_preferences));
    window.set_step_install(SharedString::from(copy.step_install));
    window.set_step_done(SharedString::from(copy.step_done));
    window.set_upgrade_badge(SharedString::from(copy.upgrade_badge));
    window.set_welcome_title(SharedString::from(copy.welcome_title));
    window.set_welcome_body(SharedString::from(copy.welcome_body));
    window.set_welcome_meta(SharedString::from(copy.welcome_meta));
    window.set_upgrade_title(SharedString::from(copy.upgrade_title));
    window.set_upgrade_body(SharedString::from(copy.upgrade_body));
    window.set_upgrade_cta(SharedString::from(copy.upgrade_cta));
    window.set_btn_start(SharedString::from(copy.btn_start));
    window.set_btn_back(SharedString::from(copy.btn_back));
    window.set_btn_install(SharedString::from(copy.btn_install));
    window.set_btn_retry(SharedString::from(copy.btn_retry));
    window.set_btn_close(SharedString::from(copy.btn_close));
    window.set_btn_finish(SharedString::from(copy.btn_finish));
    window.set_prefs_title(SharedString::from(copy.prefs_title));
    window.set_prefs_subtitle(SharedString::from(copy.prefs_subtitle));
    window.set_prefs_dir_label(SharedString::from(copy.prefs_dir_label));
    window.set_prefs_desktop_icon(SharedString::from(copy.prefs_desktop_icon));
    window.set_prefs_desktop_hint(SharedString::from(copy.prefs_desktop_hint));
    window.set_prefs_default_reader(SharedString::from(copy.prefs_default_reader));
    window.set_prefs_default_hint(SharedString::from(copy.prefs_default_hint));
    window.set_install_title(SharedString::from(copy.install_title));
    window.set_install_status(SharedString::from(copy.install_status_preparing));
    window.set_story_title(SharedString::from(copy.story_titles[0]));
    window.set_story_body(SharedString::from(copy.story_bodies[0]));
    window.set_error_title(SharedString::from(copy.error_title));
    if is_upgrade {
        window.set_done_title(SharedString::from(copy.done_upgrade_title));
        window.set_done_body(SharedString::from(copy.done_upgrade_body));
    } else {
        window.set_done_title(SharedString::from(copy.done_title));
        window.set_done_body(SharedString::from(copy.done_body));
    }
    window.set_done_launch_label(SharedString::from(copy.done_launch_label));
    window.set_done_default_note(SharedString::from(copy.done_default_note));
}

fn start_install_flow(
    window: &InstallerWindow,
    install_dir: &Path,
    payload_path: &Option<PathBuf>,
    lang: InstallerLanguage,
) {
    window.set_has_error(false);
    window.set_error_message(SharedString::default());
    window.set_progress(0.06);
    window.set_scene(2);

    let request = InstallRequest {
        payload_path: payload_path.clone(),
        install_dir: install_dir.to_path_buf(),
        create_desktop_icon: window.get_opt_desktop_icon(),
    };

    let weak = window.as_weak();
    spawn_install_worker(request, APP_VERSION, move |event| {
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(win) = weak.upgrade() else {
                return;
            };
            let copy = copy_for(lang);
            match event {
                RunnerEvent::Progress { percent, stage } => {
                    win.set_progress(percent);
                    let status = match stage {
                        0 => copy.install_status_preparing,
                        1 => copy.install_status_copying,
                        2 => copy.install_status_registering,
                        _ => copy.install_status_finishing,
                    };
                    win.set_install_status(SharedString::from(status));
                }
                RunnerEvent::StoryStep { index } => {
                    let i = index % copy.story_titles.len();
                    win.set_story_title(SharedString::from(copy.story_titles[i]));
                    win.set_story_body(SharedString::from(copy.story_bodies[i]));
                }
                RunnerEvent::Finished => {
                    win.set_progress(1.0);
                    win.set_scene(3);
                }
                RunnerEvent::PayloadMissing => {
                    win.set_has_error(true);
                    win.set_error_message(SharedString::from(copy.error_payload_missing));
                }
                RunnerEvent::SpawnFailed { message } => {
                    win.set_has_error(true);
                    win.set_error_message(SharedString::from(format!(
                        "{} {message}",
                        copy.error_spawn_prefix
                    )));
                }
                RunnerEvent::ExitFailed { code } => {
                    win.set_has_error(true);
                    win.set_error_message(SharedString::from(format!(
                        "{} {code}",
                        copy.error_exit_prefix
                    )));
                }
            }
        });
    });
}

fn is_silent_inno_invocation(args: &[String]) -> bool {
    args.iter().any(|arg| {
        let lower = arg.to_ascii_lowercase();
        lower == "/verysilent" || lower == "/silent"
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if is_silent_inno_invocation(&raw_args) {
        let code = run_silent_passthrough(&raw_args, APP_VERSION);
        std::process::exit(code);
    }

    let options = parse_cli_args();
    let install_dir = options.install_dir.unwrap_or_else(default_install_dir);
    let existing = detect_existing_installation(&install_dir);
    let is_upgrade = existing.is_upgrade();

    let current_lang = Rc::new(Cell::new(
        options
            .lang_override
            .unwrap_or_else(InstallerLanguage::detect_system),
    ));

    let window = InstallerWindow::new()?;
    window.set_app_version(SharedString::from(APP_VERSION));
    window.set_is_upgrade(is_upgrade);
    window.set_install_dir(SharedString::from(install_dir.to_string_lossy().as_ref()));
    apply_copy(&window, current_lang.get(), is_upgrade);

    {
        let weak = window.as_weak();
        let current_lang = Rc::clone(&current_lang);
        window.on_toggle_language(move || {
            let next = current_lang.get().next_toggle();
            current_lang.set(next);
            if let Some(win) = weak.upgrade() {
                apply_copy(&win, next, is_upgrade);
            }
        });
    }

    {
        let weak = window.as_weak();
        let install_dir = install_dir.clone();
        let payload_path = options.payload_path.clone();
        let current_lang = Rc::clone(&current_lang);
        window.on_start_install(move || {
            if let Some(win) = weak.upgrade() {
                start_install_flow(&win, &install_dir, &payload_path, current_lang.get());
            }
        });
    }

    {
        let weak = window.as_weak();
        let install_dir = install_dir.clone();
        let payload_path = options.payload_path.clone();
        let current_lang = Rc::clone(&current_lang);
        window.on_retry_install(move || {
            if let Some(win) = weak.upgrade() {
                start_install_flow(&win, &install_dir, &payload_path, current_lang.get());
            }
        });
    }

    {
        let weak = window.as_weak();
        window.on_close_clicked(move || {
            if let Some(win) = weak.upgrade() {
                let _ = win.hide();
            }
        });
    }

    {
        let weak = window.as_weak();
        let install_dir = install_dir.clone();
        window.on_finish_clicked(move || {
            if let Some(win) = weak.upgrade() {
                if win.get_opt_launch_after() {
                    launch_installed_app(&install_dir);
                }
                if win.get_opt_default_reader() {
                    open_default_apps_settings();
                }
                let _ = win.hide();
            }
        });
    }

    window.run()?;
    Ok(())
}
