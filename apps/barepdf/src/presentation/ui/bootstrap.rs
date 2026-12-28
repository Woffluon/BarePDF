use super::document_open::{
    begin_open, ensure_welcome_document, persist_window_state_before_close, refresh_recent_files,
    should_open_welcome_document, snapshot_sessions,
};
use super::theme_i18n::{
    apply_active_theme, language_index, normalize_viewing_mode, persist_preferences,
    update_smartboard_scale, update_ui_strings, view_mode_index, view_mode_label,
};
use super::zoom_mode_index;
use super::zoom_percentage;
use crate::app_error::AppError;
use crate::application::PrintController;
use crate::diagnostics::{self, DiagnosticEvent};
use crate::infrastructure::platform::{
    ask_yes_no, detect_total_ram_mb, install_file_drop, reduce_visual_effects, show_fatal_error,
    system_ui_lcid, PlatformClipboard, PlatformFileDialogs,
};
use crate::infrastructure::{
    default_config_path, load, start_update_worker, PdfEngineHandle, UpdateCheckCanceller,
    UpdateCommand, UpdateEvent, CURRENT_VERSION,
};
use crate::presentation::state::AppState;
use crate::presentation::update_ui::{
    queue_update_check, render_update_ui, startup_update_check_should_run,
};
use barepdf_i18n::LanguageExt as _;
use barepdf_render::{RenderScheduler, SystemHardwareProfile};
use barepdf_ui::AppWindow;
use raw_window_handle::HasWindowHandle;
use slint::{ComponentHandle, LogicalSize, SharedString, Timer};
use std::cell::RefCell;
use std::env;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) struct CallbackWiringContext<'a> {
    pub(crate) window: &'a AppWindow,
    pub(crate) state: &'a Rc<RefCell<AppState>>,
    pub(crate) scheduler: &'a Rc<RenderScheduler>,
    pub(crate) dialogs: Arc<PlatformFileDialogs>,
    pub(crate) clipboard: Arc<PlatformClipboard>,
    pub(crate) preferences_path: &'a Path,
    pub(crate) update_sender: crossbeam_channel::Sender<UpdateCommand>,
    pub(crate) update_check_canceller: UpdateCheckCanceller,
    pub(crate) print_controller: Option<Rc<RefCell<PrintController>>>,
}

pub(crate) struct EventPumpChannels {
    pub(crate) update_receiver: crossbeam_channel::Receiver<UpdateEvent>,
    pub(crate) print_controller: Option<Rc<RefCell<PrintController>>>,
}

struct RuntimeHandles {
    window: AppWindow,
    state: Rc<RefCell<AppState>>,
    scheduler: Rc<RenderScheduler>,
    dialogs: Arc<PlatformFileDialogs>,
    clipboard: Arc<PlatformClipboard>,
    update_worker: crate::infrastructure::UpdateWorker,
    update_receiver: crossbeam_channel::Receiver<UpdateEvent>,
    print_controller: Option<Rc<RefCell<PrintController>>>,
    preferences_path: PathBuf,
}

impl RuntimeHandles {
    #[allow(
        clippy::cast_precision_loss,
        reason = "Window dimensions are clamped small UI extents that fit losslessly in f32"
    )]
    fn initialize() -> Result<Self, AppError> {
        let pdf_engine = match PdfEngineHandle::init() {
            Ok(engine) => engine,
            Err(error) => {
                show_fatal_error(
                    "BarePDF",
                    &format!("PDF engine could not be loaded.\n\n{error}"),
                );
                return Err(error.into());
            }
        };

        if cfg!(windows) {
            barepdf_i18n::set_system_language(barepdf_i18n::detect_system_language_from_lcid(
                system_ui_lcid(),
            ));
        }

        let preferences_path = default_config_path();
        let mut preferences = load(&preferences_path);
        if preferences.update_checks_enabled.is_none() {
            let language = preferences.language.resolve();
            preferences.update_checks_enabled = Some(ask_yes_no(
                barepdf_i18n::t(language, "updates.consent.title"),
                barepdf_i18n::t(language, "updates.consent.body"),
            ));
            persist_preferences(&preferences, &preferences_path, None);
        }
        preferences.viewing_mode = normalize_viewing_mode(preferences.viewing_mode);

        let hardware_profile =
            SystemHardwareProfile::detect_with_platform_ram(detect_total_ram_mb());
        let scheduler = Rc::new(pdf_engine.into_scheduler(&hardware_profile)?);
        let dialogs = Arc::new(PlatformFileDialogs);
        let clipboard = Arc::new(PlatformClipboard::new());
        let (update_worker, update_receiver) = start_update_worker()?;
        let window = AppWindow::new()?;
        window.window().set_size(LogicalSize::new(
            preferences.last_window_width.max(760) as f32,
            preferences.last_window_height.max(520) as f32,
        ));

        let state = Rc::new(RefCell::new(AppState::new(preferences)));
        scheduler.set_invert_colors(state.borrow().preferences.invert_colors);
        let print_controller = match crate::infrastructure::PrintWorker::spawn() {
            Ok(worker) => Some(Rc::new(RefCell::new(PrintController::new(Box::new(
                worker,
            ))))),
            Err(error) => {
                diagnostics::warn_redacted(DiagnosticEvent::PrintWorkerStart, &error);
                None
            }
        };

        Ok(Self {
            window,
            state,
            scheduler,
            dialogs,
            clipboard,
            update_worker,
            update_receiver,
            print_controller,
            preferences_path,
        })
    }
}

fn restore_initial_documents(runtime: &RuntimeHandles) {
    let argument = env::args_os().nth(1);
    let has_saved_tabs = !runtime.state.borrow().preferences.open_tabs.is_empty();
    let welcome_seen = runtime.state.borrow().preferences.welcome_manifesto_seen;
    let should_open_welcome =
        should_open_welcome_document(argument.is_some(), has_saved_tabs, welcome_seen);
    if let Some(argument) = argument {
        let path = PathBuf::from(argument);
        if path.is_file() {
            begin_open(
                path,
                None,
                &runtime.state,
                &runtime.scheduler,
                &runtime.window,
            );
        }
    } else if has_saved_tabs {
        let saved_tabs = runtime.state.borrow().preferences.open_tabs.clone();
        let active_index = runtime.state.borrow().preferences.active_tab_index;
        let mut remapped_active_index = None;
        let mut opened_count = 0usize;
        for (original_index, session) in saved_tabs.into_iter().enumerate() {
            if session.path.is_file() {
                if original_index == active_index {
                    remapped_active_index = Some(opened_count);
                }
                begin_open(
                    session.path,
                    None,
                    &runtime.state,
                    &runtime.scheduler,
                    &runtime.window,
                );
                opened_count = opened_count.saturating_add(1);
            }
        }
        let tabs_len = runtime.state.borrow().application.tabs.tabs().len();
        if tabs_len > 0 {
            let target_index = remapped_active_index.unwrap_or(0).min(tabs_len - 1);
            let tab_id = runtime.state.borrow().application.tabs.tabs()[target_index].id;
            runtime.state.borrow_mut().application.tabs.activate(tab_id);
            crate::presentation::models::refresh_tab_model(
                &runtime.state.borrow(),
                &runtime.window,
            );
        }
    } else if should_open_welcome
        && !runtime.state.borrow_mut().spawn_background_io(|| {
            crate::presentation::state::BackgroundUiEvent::WelcomeDocumentReady(
                ensure_welcome_document(),
            )
        })
    {
        tracing::warn!("failed to schedule welcome document preparation in background I/O pool");
    }
}

struct PresentationShell {
    tick_timer: Rc<Timer>,
}

impl PresentationShell {
    fn start(
        window: &AppWindow,
        state: &Rc<RefCell<AppState>>,
        scheduler: &Rc<RenderScheduler>,
        preferences_path: &Path,
        channels: EventPumpChannels,
    ) -> Self {
        let tick_timer = Rc::new(Timer::default());
        crate::presentation::event_pump::start(
            &tick_timer,
            window,
            state,
            scheduler,
            preferences_path,
            None,
            channels,
        );
        Self { tick_timer }
    }
}

impl Drop for PresentationShell {
    fn drop(&mut self) {
        self.tick_timer.stop();
        crate::presentation::event_pump::register_tick_timer(None);
    }
}

fn shutdown_runtime(
    print_controller: Option<Rc<RefCell<PrintController>>>,
    scheduler: &RenderScheduler,
    update_worker: &mut crate::infrastructure::UpdateWorker,
    state: &Rc<RefCell<AppState>>,
) {
    if let Some(controller) = print_controller.as_ref() {
        controller.borrow_mut().request_shutdown();
    }
    scheduler.request_shutdown();
    update_worker.request_shutdown();
    {
        let mut app = state.borrow_mut();
        app.tool_controller.request_shutdown();
        app.request_background_io_shutdown();
    }

    let deadline = Instant::now() + Duration::from_millis(500);
    if let Err(error) = scheduler.shutdown_until(deadline) {
        diagnostics::warn_redacted(DiagnosticEvent::RenderShutdown, &error);
    }
    if let Err(error) = update_worker.shutdown_until(deadline) {
        diagnostics::warn_redacted(DiagnosticEvent::UpdaterShutdown, &error);
    }
    {
        let mut app = state.borrow_mut();
        if let Err(error) = app.tool_controller.shutdown_until(deadline) {
            tracing::warn!(%error, "Tool worker shutdown was incomplete");
        }
        app.shutdown_background_io_until(deadline);
    }
    if let Some(controller) = print_controller {
        if let Err(error) = controller.borrow_mut().shutdown_until(deadline) {
            diagnostics::warn_redacted(DiagnosticEvent::PrintShutdown, &error);
        }
    }
    let _ = crate::infrastructure::flush_preferences(Duration::from_millis(250));
}

pub(crate) fn run() -> Result<(), AppError> {
    let mut runtime = RuntimeHandles::initialize()?;
    let update_sender = runtime.update_worker.command_sender();
    let update_check_canceller = runtime.update_worker.check_canceller();

    initialize_window(&runtime.window, &runtime.state.borrow());
    update_smartboard_scale(&runtime.window, None);
    apply_active_theme(&runtime.window, &runtime.state.borrow().preferences);
    update_ui_strings(
        &runtime.window,
        runtime.state.borrow().preferences.language.resolve(),
    );
    crate::presentation::models::refresh_custom_theme_models(
        &runtime.state.borrow(),
        &runtime.window,
        true,
    );
    refresh_recent_files(&mut runtime.state.borrow_mut(), &runtime.window);

    crate::presentation::callbacks::wire_callbacks(CallbackWiringContext {
        window: &runtime.window,
        state: &runtime.state,
        scheduler: &runtime.scheduler,
        dialogs: runtime.dialogs.clone(),
        clipboard: runtime.clipboard.clone(),
        preferences_path: &runtime.preferences_path,
        update_sender: update_sender.clone(),
        update_check_canceller: update_check_canceller.clone(),
        print_controller: runtime.print_controller.clone(),
    });
    crate::presentation::window_chrome::apply_initial_window_state(
        &runtime.window,
        &runtime.state.borrow().preferences,
    );

    {
        let weak = runtime.window.as_weak();
        let state_close = runtime.state.clone();
        let preferences_path_close = runtime.preferences_path.clone();
        runtime.window.window().on_close_requested(move || {
            if let Some(window) = weak.upgrade() {
                persist_window_state_before_close(&window, &state_close, &preferences_path_close);
            }
            slint::CloseRequestResponse::HideWindow
        });
    }

    if startup_update_check_should_run(&runtime.state.borrow()) {
        queue_update_check(
            &update_sender,
            &update_check_canceller,
            &runtime.state,
            &runtime.window,
        );
    }

    restore_initial_documents(&runtime);

    let shell = PresentationShell::start(
        &runtime.window,
        &runtime.state,
        &runtime.scheduler,
        &runtime.preferences_path,
        EventPumpChannels {
            update_receiver: runtime.update_receiver,
            print_controller: runtime.print_controller.clone(),
        },
    );
    let run_result = runtime.window.run();
    drop(shell);
    shutdown_runtime(
        runtime.print_controller,
        &runtime.scheduler,
        &mut runtime.update_worker,
        &runtime.state,
    );
    run_result?;

    let mut app = runtime.state.borrow_mut();
    let (sessions, active_index) = snapshot_sessions(&app);
    app.preferences.open_tabs = sessions;
    app.preferences.active_tab_index = active_index;
    persist_preferences(&app.preferences, &runtime.preferences_path, None);
    let _ = crate::infrastructure::flush_preferences(Duration::from_millis(250));
    app.clear_all_document_passwords();
    Ok(())
}

fn initialize_window(window: &AppWindow, state: &AppState) {
    window.set_paper_tint(i32::from(state.preferences.paper_tint));
    window.set_sidebar_visible(state.preferences.sidebar_visible);
    window.set_invert_page_colors(state.preferences.invert_colors);

    window.set_command_palette_open(false);
    window.set_command_palette_query(slint::SharedString::from(""));
    crate::presentation::hud_commands::refresh_command_palette_model(
        window,
        state.preferences.language.resolve(),
        "",
    );

    window.set_current_language(language_index(state.preferences.language));
    window.set_view_mode(view_mode_index(state.viewing_mode));
    window.set_view_mode_label(SharedString::from(view_mode_label(
        state.viewing_mode,
        state.preferences.language.resolve(),
    )));
    window.set_status_text(SharedString::from(barepdf_i18n::t(
        state.preferences.language.resolve(),
        "status.ready",
    )));
    window.set_current_version(SharedString::from(CURRENT_VERSION));
    window.set_update_checks_enabled(state.preferences.update_checks_enabled == Some(true));
    window.set_system_reduce_effects(reduce_visual_effects());
    window.set_zoom_mode(zoom_mode_index(state.zoom_mode()));
    window.set_zoom_str(SharedString::from(zoom_percentage(state.zoom_factor())));
    window.set_paper_tint(i32::from(state.preferences.paper_tint));
    render_update_ui(window, state);
}

pub(crate) fn install_native_file_drop(
    window: &AppWindow,
) -> Option<std::sync::mpsc::Receiver<Vec<PathBuf>>> {
    let window_handle = window.window().window_handle();
    install_file_drop(window_handle.window_handle().ok()?)
}
