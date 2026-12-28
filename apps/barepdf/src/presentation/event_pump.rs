use super::callbacks::{
    handle_background_ui_event, handle_print_event, handle_tool_event, refresh_merge_files,
    set_tool_source, snapshot_active_view,
};
use super::state::AppState;
use super::ui::{
    begin_open, handle_render_event, install_native_file_drop, is_pdf_path, process_view_changes,
    show_banner, EventPumpChannels,
};
use super::update_ui::handle_update_event;
use barepdf_i18n::LanguageExt as _;
use barepdf_render::RenderScheduler;
use barepdf_ui::{AppWindow, ToolsState};
use slint::{ComponentHandle, SharedString, Timer, TimerMode};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

pub(super) const ACTIVE_INTERVAL: Duration = Duration::from_millis(16);
const IDLE_INTERVAL: Duration = Duration::from_millis(250);
const TICK_BUDGET: Duration = Duration::from_millis(8);
const MAX_DROP_INSTALL_ATTEMPTS: u8 = 5;

thread_local! {
    static TICK_TIMER: RefCell<Option<Weak<Timer>>> = const { RefCell::new(None) };
}

pub(super) fn register_tick_timer(timer: Option<&Rc<Timer>>) {
    TICK_TIMER.with(|slot| {
        *slot.borrow_mut() = timer.map(Rc::downgrade);
    });
}

pub(crate) fn wake_tick_timer() {
    TICK_TIMER.with(|slot| {
        if let Some(timer) = slot.borrow().as_ref().and_then(Weak::upgrade) {
            timer.set_interval(ACTIVE_INTERVAL);
        }
    });
}

fn should_attempt_drop_install(has_receiver: bool, attempts: &mut u8) -> bool {
    if has_receiver || *attempts >= MAX_DROP_INSTALL_ATTEMPTS {
        return false;
    }
    *attempts += 1;
    true
}

fn drain_file_changes_for_tick(
    mut try_recv: impl FnMut() -> Option<PathBuf>,
    active_path: Option<&Path>,
    mut now: impl FnMut() -> Instant,
    deadline: Instant,
) -> (bool, Option<PathBuf>, bool) {
    let mut had_activity = false;
    let mut reload_target: Option<PathBuf> = None;
    while now() < deadline {
        let Some(changed_path) = try_recv() else {
            return (had_activity, reload_target, false);
        };
        had_activity = true;
        if active_path.is_some_and(|path| path == changed_path.as_path()) {
            reload_target = Some(changed_path);
        }
    }
    (had_activity, reload_target, true)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum DropRoutingOutcome {
    OpenDocument(PathBuf),
    Banner(&'static str),
    ToolsMerge(Vec<PathBuf>),
    ToolsSingleSource(PathBuf),
    ToolsError(&'static str),
}

pub(super) fn route_dropped_paths(
    paths: &[PathBuf],
    tools_open: bool,
    current_tool: i32,
) -> DropRoutingOutcome {
    if tools_open && current_tool >= 0 {
        let pdf_paths: Vec<PathBuf> = paths.iter().filter(|p| is_pdf_path(p)).cloned().collect();
        if pdf_paths.is_empty() {
            DropRoutingOutcome::ToolsError("tools.error.drop_pdf")
        } else if current_tool == 0 {
            DropRoutingOutcome::ToolsMerge(pdf_paths)
        } else if pdf_paths.len() == 1 {
            DropRoutingOutcome::ToolsSingleSource(pdf_paths[0].clone())
        } else {
            DropRoutingOutcome::ToolsError("tools.error.single_source")
        }
    } else {
        match paths {
            [path] if is_pdf_path(path) => DropRoutingOutcome::OpenDocument(path.clone()),
            [_] => DropRoutingOutcome::Banner("Only PDF files are supported."),
            _ => DropRoutingOutcome::Banner("Drop exactly one PDF file."),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PumpMode {
    Active,
    Idle,
}

impl PumpMode {
    const fn select(had_activity: bool, work_pending: bool) -> Self {
        if had_activity || work_pending {
            Self::Active
        } else {
            Self::Idle
        }
    }

    const fn interval(self) -> Duration {
        match self {
            Self::Active => ACTIVE_INTERVAL,
            Self::Idle => IDLE_INTERVAL,
        }
    }
}

fn process_native_drops(
    receiver: &std::sync::mpsc::Receiver<Vec<PathBuf>>,
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
    deadline: Instant,
) -> (bool, bool) {
    let mut had_activity = false;
    while Instant::now() < deadline {
        let Ok(paths) = receiver.try_recv() else {
            return (had_activity, false);
        };
        had_activity = true;
        let tools = window.global::<ToolsState>();
        let tools_open = tools.get_tools_open();
        let current_tool = window.get_current_tool();
        match route_dropped_paths(&paths, tools_open, current_tool) {
            DropRoutingOutcome::OpenDocument(path) => {
                begin_open(path, None, state, scheduler, window);
            }
            DropRoutingOutcome::Banner(message) => {
                show_banner(window, message, false);
            }
            DropRoutingOutcome::ToolsMerge(files) => {
                let mut app = state.borrow_mut();
                app.tools.tools_merge_files.extend(files);
                refresh_merge_files(window, &mut app);
                tools.set_tools_error(SharedString::default());
            }
            DropRoutingOutcome::ToolsSingleSource(path) => {
                let mut app = state.borrow_mut();
                set_tool_source(&mut app, path);
                super::ui::sync_crop_preview_after_source_change(&mut app, scheduler, window);
                tools.set_tools_error(SharedString::default());
            }
            DropRoutingOutcome::ToolsError(error_key) => {
                let lang = state.borrow().preferences.language.resolve();
                tools.set_tools_error(SharedString::from(barepdf_i18n::t(lang, error_key)));
            }
        }
    }
    (had_activity, true)
}

fn process_worker_events(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
    preferences_path: &Path,
    update_receiver: &crossbeam_channel::Receiver<crate::infrastructure::UpdateEvent>,
    print_controller: Option<&Rc<RefCell<crate::application::PrintController>>>,
    deadline: Instant,
) -> (bool, bool) {
    let mut had_activity = false;
    while Instant::now() < deadline {
        let Ok(event) = update_receiver.try_recv() else {
            break;
        };
        had_activity = true;
        handle_update_event(event, window, state, preferences_path);
    }
    if Instant::now() >= deadline {
        return (had_activity, true);
    }
    if let Some(controller) = print_controller {
        while Instant::now() < deadline {
            let Some(event) = controller.borrow_mut().try_recv_event() else {
                break;
            };
            had_activity = true;
            handle_print_event(event, window);
        }
        if Instant::now() >= deadline {
            return (had_activity, true);
        }
    }
    while Instant::now() < deadline {
        let event = state.borrow().tool_controller.try_recv_event();
        let Some(event) = event else {
            break;
        };
        had_activity = true;
        handle_tool_event(event, window, state, scheduler);
    }
    if Instant::now() >= deadline {
        return (had_activity, true);
    }
    while Instant::now() < deadline {
        let Some(event) = state.borrow().try_recv_background_io() else {
            return (had_activity, false);
        };
        had_activity = true;
        handle_background_ui_event(event, window, state, scheduler);
    }
    (had_activity, true)
}

fn process_file_events(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
    deadline: Instant,
) -> (bool, bool) {
    let (had_activity, reload_target, more_pending) = {
        let app = state.borrow();
        let active_path = app
            .application
            .ready_document()
            .map(crate::application::ReadyDocument::path);
        drain_file_changes_for_tick(
            || app.try_recv_file_change(),
            active_path,
            Instant::now,
            deadline,
        )
    };
    if let Some(changed_path) = reload_target {
        snapshot_active_view(&mut state.borrow_mut(), window);
        begin_open(changed_path, None, state, scheduler, window);
        let lang = state.borrow().preferences.language.resolve();
        let status_msg = barepdf_i18n::t(lang, "status.reloaded");
        window.set_status_text(SharedString::from(status_msg));
        show_banner(window, status_msg, false);
    }
    (had_activity, more_pending)
}

fn process_render_events(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
    preferences_path: &Path,
    worker_terminated: &mut bool,
    deadline: Instant,
) -> (bool, bool) {
    let mut had_activity = false;
    while Instant::now() < deadline {
        match scheduler.try_recv_event() {
            Ok(Some(event)) => {
                had_activity = true;
                handle_render_event(event, window, state, scheduler, preferences_path);
            }
            Ok(None) => return (had_activity, false),
            Err(_) => {
                *worker_terminated = true;
                show_banner(window, "PDF worker stopped unexpectedly.", true);
                return (had_activity, false);
            }
        }
    }
    (had_activity, true)
}

pub(super) fn start(
    timer: &Rc<Timer>,
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
    preferences_path: &Path,
    mut native_drop_receiver: Option<std::sync::mpsc::Receiver<Vec<PathBuf>>>,
    channels: EventPumpChannels,
) {
    let EventPumpChannels {
        update_receiver,
        print_controller,
    } = channels;
    let weak = window.as_weak();
    let state = state.clone();
    let scheduler = scheduler.clone();
    let preferences_path = preferences_path.to_path_buf();
    register_tick_timer(Some(timer));
    let callback_timer = timer.clone();
    let mut worker_terminated = false;
    let mut drop_install_attempts: u8 = if native_drop_receiver.is_some() {
        MAX_DROP_INSTALL_ATTEMPTS
    } else {
        0
    };
    timer.start(TimerMode::Repeated, ACTIVE_INTERVAL, move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let _ = state.borrow().take_pump_wake_requested();
        if should_attempt_drop_install(native_drop_receiver.is_some(), &mut drop_install_attempts) {
            native_drop_receiver = install_native_file_drop(&window);
        }
        let tick_deadline = Instant::now() + TICK_BUDGET;

        // Prioritize UI input and view updates before background worker/render queues.
        let (mut had_activity, mut work_pending) =
            native_drop_receiver.as_ref().map_or((false, false), |rx| {
                process_native_drops(rx, &window, &state, &scheduler, tick_deadline)
            });
        process_view_changes(&window, &state, &scheduler);

        let (file_activity, more_files) =
            process_file_events(&window, &state, &scheduler, tick_deadline);
        had_activity |= file_activity;
        work_pending |= more_files;

        let (worker_activity, more_worker) = process_worker_events(
            &window,
            &state,
            &scheduler,
            &preferences_path,
            &update_receiver,
            print_controller.as_ref(),
            tick_deadline,
        );
        had_activity |= worker_activity;
        work_pending |= more_worker;

        if !worker_terminated {
            let (render_activity, more_render) = process_render_events(
                &window,
                &state,
                &scheduler,
                &preferences_path,
                &mut worker_terminated,
                tick_deadline,
            );
            had_activity |= render_activity;
            work_pending |= more_render;
        }

        let print_active = print_controller
            .as_ref()
            .is_some_and(|controller| controller.borrow().is_active());
        let mode = PumpMode::select(
            had_activity,
            work_pending || print_active || state.borrow().pump_requires_active(Instant::now()),
        );
        callback_timer.set_interval(mode.interval());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_and_pending_work_keep_pump_active() {
        assert_eq!(PumpMode::select(true, false), PumpMode::Active);
        assert_eq!(PumpMode::select(false, true), PumpMode::Active);
        assert_eq!(PumpMode::Active.interval(), Duration::from_millis(16));
    }

    #[test]
    fn quiescent_pump_uses_idle_interval() {
        assert_eq!(PumpMode::select(false, false), PumpMode::Idle);
        assert_eq!(PumpMode::Idle.interval(), Duration::from_millis(250));
    }

    #[test]
    fn routes_dropped_paths_when_tools_is_open() {
        let pdf1 = PathBuf::from("doc1.pdf");
        let pdf2 = PathBuf::from("doc2.pdf");
        let txt = PathBuf::from("note.txt");

        // Merge tool (tool 0) accepts multiple PDFs
        assert_eq!(
            route_dropped_paths(&[pdf1.clone(), pdf2.clone()], true, 0),
            DropRoutingOutcome::ToolsMerge(vec![pdf1.clone(), pdf2.clone()])
        );

        // Split tool (tool 1) accepts 1 PDF
        assert_eq!(
            route_dropped_paths(std::slice::from_ref(&pdf1), true, 1),
            DropRoutingOutcome::ToolsSingleSource(pdf1.clone())
        );

        // Split tool rejects multiple PDFs
        assert_eq!(
            route_dropped_paths(&[pdf1.clone(), pdf2.clone()], true, 1),
            DropRoutingOutcome::ToolsError("tools.error.single_source")
        );

        // Convert tool (tool 4) accepts 1 PDF
        assert_eq!(
            route_dropped_paths(std::slice::from_ref(&pdf1), true, 4),
            DropRoutingOutcome::ToolsSingleSource(pdf1.clone())
        );

        // Non-PDF dropped into tools
        assert_eq!(
            route_dropped_paths(std::slice::from_ref(&txt), true, 2),
            DropRoutingOutcome::ToolsError("tools.error.drop_pdf")
        );
    }

    #[test]
    fn routes_dropped_paths_when_tools_is_closed() {
        let pdf1 = PathBuf::from("doc1.pdf");
        let pdf2 = PathBuf::from("doc2.pdf");
        let txt = PathBuf::from("note.txt");

        // Single PDF opens document
        assert_eq!(
            route_dropped_paths(std::slice::from_ref(&pdf1), false, -1),
            DropRoutingOutcome::OpenDocument(pdf1.clone())
        );

        // Non-PDF shows error banner
        assert_eq!(
            route_dropped_paths(std::slice::from_ref(&txt), false, -1),
            DropRoutingOutcome::Banner("Only PDF files are supported.")
        );

        // Multiple files show error banner
        assert_eq!(
            route_dropped_paths(&[pdf1, pdf2], false, -1),
            DropRoutingOutcome::Banner("Drop exactly one PDF file.")
        );
    }

    #[test]
    fn drain_file_changes_respects_time_budget_and_coalesces_active_reload() {
        let active = PathBuf::from("active.pdf");
        let other = PathBuf::from("other.pdf");
        let mut queue = std::collections::VecDeque::from(vec![
            active.clone(),
            other,
            active.clone(),
            active.clone(),
            active.clone(),
            active.clone(),
        ]);

        let start = Instant::now();
        let deadline = start + Duration::from_millis(8);
        let mut step = 0u64;
        let (had_activity, reload_target, more_pending) = drain_file_changes_for_tick(
            || queue.pop_front(),
            Some(active.as_path()),
            || {
                let current = start + Duration::from_millis(step * 3);
                step += 1;
                current
            },
            deadline,
        );
        assert!(had_activity);
        assert!(
            more_pending,
            "drain must report pending items when budget expires"
        );
        assert_eq!(reload_target, Some(active.clone()));
        assert_eq!(
            queue.len(),
            3,
            "drain must stop once time budget is exhausted"
        );

        let (had_rest, reload_rest, more_rest) = drain_file_changes_for_tick(
            || queue.pop_front(),
            Some(active.as_path()),
            || start,
            deadline,
        );
        assert!(had_rest);
        assert_eq!(reload_rest, Some(active));
        assert!(!more_rest, "draining to empty clears pending flag");
        assert!(queue.is_empty());
    }

    #[test]
    fn drop_install_attempts_are_bounded() {
        let mut attempts = 0;
        for _ in 0..MAX_DROP_INSTALL_ATTEMPTS {
            assert!(should_attempt_drop_install(false, &mut attempts));
        }
        assert!(!should_attempt_drop_install(false, &mut attempts));

        let mut fresh_attempts = 0;
        assert!(!should_attempt_drop_install(true, &mut fresh_attempts));
        assert_eq!(fresh_attempts, 0);
    }
}
