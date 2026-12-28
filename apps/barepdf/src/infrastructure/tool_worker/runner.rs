use super::{
    clear_rejected_password, lock_single_slot, ExecutionResult, ToolCommand, ToolEvent,
    ToolExecutor, ToolJobKey, ToolRequest,
};
use barepdf_pdf::conversion::CancellationToken;
use barepdf_pdf::PdfOperationProgress;
use crossbeam_channel::{Receiver, Sender, TryRecvError, TrySendError};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

fn send_progress(
    events: &Sender<ToolEvent>,
    shutdown: &AtomicBool,
    key: ToolJobKey,
    progress: PdfOperationProgress,
) {
    if shutdown.load(Ordering::Acquire) {
        return;
    }
    if events
        .capacity()
        .is_some_and(|cap| cap > 1 && events.len().saturating_add(1) >= cap)
    {
        return;
    }
    let _ = events.try_send(ToolEvent::Progress {
        key,
        stage: progress.stage,
        current: progress.current,
        total: progress.total,
        detail: progress.detail,
    });
}

pub(super) fn send_event(
    events: &Sender<ToolEvent>,
    event: ToolEvent,
    shutdown: &AtomicBool,
    shutdown_rx: &Receiver<()>,
) -> Result<(), ()> {
    if shutdown.load(Ordering::Acquire)
        || !matches!(shutdown_rx.try_recv(), Err(TryRecvError::Empty))
    {
        let _ = events.try_send(event);
        return Err(());
    }
    match events.try_send(event) {
        Ok(()) => Ok(()),
        Err(TrySendError::Disconnected(_)) => Err(()),
        Err(TrySendError::Full(event)) => crossbeam_channel::select! {
            send(events, event) -> res => res.map_err(|_| ()),
            recv(shutdown_rx) -> _ => Err(()),
        },
    }
}

pub(super) struct ToolChannels<'a> {
    pub(super) progress: &'a Sender<ToolEvent>,
    pub(super) terminal: &'a Sender<ToolEvent>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn worker_loop(
    commands: &Receiver<ToolCommand>,
    channels: &ToolChannels<'_>,
    mut executor: ToolExecutor,
    active: &AtomicBool,
    panicked: &AtomicBool,
    current_cancellation: &Mutex<Option<CancellationToken>>,
    shutdown: &AtomicBool,
    shutdown_rx: &Receiver<()>,
) {
    let mut pending: Option<(ToolRequest, PathBuf, bool)> = None;
    while !shutdown.load(Ordering::Acquire) {
        let command = crossbeam_channel::select! {
            recv(commands) -> msg => match msg {
                Ok(cmd) => cmd,
                Err(_) => break,
            },
            recv(shutdown_rx) -> _ => break,
        };
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        match command {
            ToolCommand::Start(request) => {
                if !run_and_emit(
                    request,
                    channels,
                    &mut executor,
                    active,
                    panicked,
                    current_cancellation,
                    &mut pending,
                    shutdown,
                    shutdown_rx,
                ) {
                    break;
                }
            }
            ToolCommand::ProvidePassword {
                key,
                source,
                password,
            } => {
                let Some((mut request, awaited_source, wrong_password)) = pending.take() else {
                    clear_rejected_password(password);
                    continue;
                };
                if request.key != key || awaited_source != source {
                    clear_rejected_password(password);
                    let event = ToolEvent::PasswordRequired {
                        key: request.key,
                        source: awaited_source.clone(),
                        wrong_password,
                    };
                    pending = Some((request, awaited_source, wrong_password));
                    if send_event(channels.terminal, event, shutdown, shutdown_rx).is_err() {
                        break;
                    }
                    continue;
                }
                request.replace_password(source, password);
                if !run_and_emit(
                    request,
                    channels,
                    &mut executor,
                    active,
                    panicked,
                    current_cancellation,
                    &mut pending,
                    shutdown,
                    shutdown_rx,
                ) {
                    break;
                }
            }
            ToolCommand::Cancel(key) => {
                if pending
                    .as_ref()
                    .is_some_and(|(request, _, _)| request.key == key)
                {
                    pending = None;
                    let send_res = send_event(
                        channels.terminal,
                        ToolEvent::Cancelled { key },
                        shutdown,
                        shutdown_rx,
                    );
                    active.store(false, Ordering::Release);
                    clear_current_cancellation(current_cancellation);
                    if send_res.is_err() {
                        break;
                    }
                }
            }
            ToolCommand::Shutdown => break,
        }
    }
    pending = None;
    drop(pending);
    active.store(false, Ordering::Release);
    clear_current_cancellation(current_cancellation);
}

#[allow(clippy::too_many_arguments)]
fn run_and_emit(
    mut request: ToolRequest,
    channels: &ToolChannels<'_>,
    executor: &mut ToolExecutor,
    active: &AtomicBool,
    panicked: &AtomicBool,
    current_cancellation: &Mutex<Option<CancellationToken>>,
    pending: &mut Option<(ToolRequest, PathBuf, bool)>,
    shutdown: &AtomicBool,
    shutdown_rx: &Receiver<()>,
) -> bool {
    let mut guard = lock_single_slot(current_cancellation);
    *guard = Some(request.cancellation());
    drop(guard);
    let key = request.key;
    let mut emit = |progress: PdfOperationProgress| {
        send_progress(channels.progress, shutdown, key, progress);
    };
    let execution_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        executor(&mut request, Some(&mut emit))
    }));
    let Ok(execution) = execution_result else {
        // Fail-fast: mark panicked, notify the caller, and exit the loop so `LazyToolWorker`
        // spawns a clean worker on the next job.
        request.clear_passwords();
        *pending = None;
        panicked.store(true, Ordering::Release);
        tracing::error!(key = ?key, "PDF tool worker panicked during execution");
        let _ = send_event(
            channels.terminal,
            ToolEvent::Failed {
                key,
                message: "PDF tool worker panicked during execution".to_string(),
            },
            shutdown,
            shutdown_rx,
        );
        active.store(false, Ordering::Release);
        clear_current_cancellation(current_cancellation);
        return false;
    };
    let event = match execution {
        ExecutionResult::Completed(outcome) => {
            request.clear_passwords();
            ToolEvent::Completed { key, outcome }
        }
        ExecutionResult::PasswordRequired {
            source,
            wrong_password,
        } => {
            if wrong_password {
                request.clear_password_for(&source);
            }
            let event = ToolEvent::PasswordRequired {
                key,
                source: source.clone(),
                wrong_password,
            };
            *pending = Some((request, source, wrong_password));
            if send_event(channels.terminal, event, shutdown, shutdown_rx).is_err() {
                *pending = None;
            }
            return true;
        }
        ExecutionResult::Cancelled => {
            request.clear_passwords();
            ToolEvent::Cancelled { key }
        }
        ExecutionResult::Failed(message) => {
            request.clear_passwords();
            ToolEvent::Failed { key, message }
        }
    };
    let _ = send_event(channels.terminal, event, shutdown, shutdown_rx);
    active.store(false, Ordering::Release);
    clear_current_cancellation(current_cancellation);
    true
}

fn clear_current_cancellation(current: &Mutex<Option<CancellationToken>>) {
    let mut guard = lock_single_slot(current);
    *guard = None;
}
