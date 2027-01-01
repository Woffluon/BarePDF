mod download;
mod manifest;
mod transport;

use crate::infrastructure::platform::launch_installer;
use crossbeam_channel::{bounded, Receiver, RecvTimeoutError, Sender, TryRecvError, TrySendError};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub(crate) use manifest::{check_not_rollback, VerifiedUpdate};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
#[cfg(test)]
pub const AUTO_CHECK_INTERVAL_SECONDS: u64 = 24 * 60 * 60;

const COMMAND_CAPACITY: usize = 16;
const EVENT_CAPACITY: usize = 16;
const COMPLETION_CAPACITY: usize = 1;
const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_millis(250);
const SHUTDOWN_DROP_TOTAL_BUDGET: Duration = Duration::from_millis(400);

#[derive(Debug, thiserror::Error)]
pub(crate) enum UpdateFailure {
    #[error("Update operation was cancelled")]
    Cancelled,
    #[error("{0}")]
    Rejected(&'static str),
    #[error("{operation}: {source}")]
    Transport {
        operation: &'static str,
        #[source]
        source: Box<ureq::Error>,
    },
    #[error("{operation}: {source}")]
    Io {
        operation: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("{operation}: {source}")]
    Manifest {
        operation: &'static str,
        #[source]
        source: serde_json::Error,
    },
    #[error("{operation}: {source}")]
    Version {
        operation: &'static str,
        #[source]
        source: semver::Error,
    },
    #[error("{operation}: {source}")]
    Platform {
        operation: &'static str,
        #[source]
        source: barepdf_platform::PlatformError,
    },
    #[error("Update server returned HTTP {status}")]
    HttpStatus {
        status: u16,
        retry_after: Option<Duration>,
    },
}

impl UpdateFailure {
    /// Returns `true` when the failure is a transient network/IO condition, HTTP `429`
    /// (Too Many Requests), or HTTP `5xx` server error that warrants exponential backoff retry.
    /// Permanent `4xx` responses (`400`, `401`, `403`, `404`, `410`, etc.) are not retried.
    pub(crate) fn is_retryable_error(&self) -> bool {
        match self {
            Self::Io { .. } => true,
            Self::HttpStatus { status, .. } => *status == 429 || (500..=599).contains(status),
            Self::Transport { source, .. } => match source.as_ref() {
                ureq::Error::StatusCode(status) => *status == 429 || (500..=599).contains(status),
                ureq::Error::Http(_)
                | ureq::Error::BadUri(_)
                | ureq::Error::RequireHttpsOnly(_)
                | ureq::Error::InvalidProxyUrl => false,
                _ => true,
            },
            Self::Cancelled
            | Self::Rejected(_)
            | Self::Manifest { .. }
            | Self::Version { .. }
            | Self::Platform { .. } => false,
        }
    }

    fn retry_delay(&self, default_backoff: Duration) -> Duration {
        match self {
            Self::HttpStatus {
                retry_after: Some(delay),
                ..
            } => (*delay)
                .max(default_backoff)
                .min(transport::MAX_RETRY_AFTER),
            _ => default_backoff,
        }
    }
}

#[derive(Debug)]
pub(crate) enum UpdateCommand {
    Check {
        cancelled: Arc<AtomicBool>,
        last_seen_version: Option<String>,
    },
    Download(VerifiedUpdate),
    Install {
        path: PathBuf,
        update: VerifiedUpdate,
    },
    Shutdown,
}

#[derive(Debug)]
pub(crate) enum UpdateEvent {
    UpToDate,
    Available(VerifiedUpdate),
    DownloadProgress {
        downloaded: u64,
        total: u64,
        verifying: bool,
    },
    Downloaded {
        path: PathBuf,
        update: VerifiedUpdate,
    },
    InstallerStarted,
    Error(UpdateFailure),
}

pub(crate) struct UpdateWorker {
    commands: Sender<UpdateCommand>,
    cancelled: Arc<AtomicBool>,
    panicked: Arc<AtomicBool>,
    check_canceller: UpdateCheckCanceller,
    shutdown_tx: Option<Sender<()>>,
    completed: Receiver<()>,
    worker: Option<JoinHandle<()>>,
    shutdown_timed_out: bool,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum UpdateShutdownError {
    #[error("Update worker did not stop before the shutdown deadline")]
    TimedOut,
    #[error("Update worker panicked during shutdown")]
    Panicked,
}

struct CompletionSignal(Option<Sender<()>>);

#[derive(Clone, Default)]
pub(crate) struct UpdateCheckCanceller {
    active: Arc<Mutex<Option<Arc<AtomicBool>>>>,
}

impl UpdateCheckCanceller {
    pub(crate) fn begin_check(&self) -> Arc<AtomicBool> {
        let cancellation = Arc::new(AtomicBool::new(false));
        *lock_recovering_poison(&self.active) = Some(cancellation.clone());
        cancellation
    }

    pub(crate) fn cancel_pending_check(&self) {
        if let Some(cancellation) = lock_recovering_poison(&self.active).as_ref() {
            cancellation.store(true, Ordering::Release);
        }
    }
}

/// Recovers a poisoned single-field mutex (`Option<Arc<AtomicBool>>`).
///
/// Soundness: `UpdateCheckCanceller` holds only a single `Option<Arc<AtomicBool>>` slot with no
/// cross-field invariants, and callers only read or overwrite that slot without panicking work
/// while the guard is held.
fn lock_recovering_poison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

impl Drop for CompletionSignal {
    fn drop(&mut self) {
        if let Some(sender) = self.0.take() {
            let _ = sender.try_send(());
        }
    }
}

impl UpdateWorker {
    pub(crate) fn command_sender(&self) -> Sender<UpdateCommand> {
        self.commands.clone()
    }

    pub(crate) fn check_canceller(&self) -> UpdateCheckCanceller {
        self.check_canceller.clone()
    }

    #[must_use]
    pub(crate) fn is_panicked(&self) -> bool {
        self.panicked.load(Ordering::Acquire)
    }

    /// Signals the worker to stop without blocking so multiple workers can shut down in parallel.
    pub(crate) fn request_shutdown(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        self.check_canceller.cancel_pending_check();
        drop(self.shutdown_tx.take());
        let _ = self.commands.try_send(UpdateCommand::Shutdown);
    }

    /// Signals shutdown if needed and waits up to `deadline` for the worker thread to stop.
    pub(crate) fn shutdown_until(&mut self, deadline: Instant) -> Result<(), UpdateShutdownError> {
        self.request_shutdown();
        if self.worker.is_none() {
            return Ok(());
        }
        let wait_timeout = deadline.saturating_duration_since(Instant::now());
        match self.completed.recv_timeout(wait_timeout) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => {}
            Err(RecvTimeoutError::Timeout) => {
                self.shutdown_timed_out = true;
                tracing::warn!(
                    worker = "barepdf-update",
                    timeout_ms = wait_timeout.as_millis(),
                    "Update worker did not exit before shutdown deadline"
                );
                return Err(UpdateShutdownError::TimedOut);
            }
        }
        let Some(worker) = self.worker.take() else {
            return Ok(());
        };
        worker.join().map_err(|_| UpdateShutdownError::Panicked)
    }

    /// Requests worker shutdown and waits up to the bounded join timeout.
    ///
    /// Note: synchronous `ureq::Agent::call` header waits cannot be force-interrupted
    /// by the atomic cancellation flag and remain bounded by `transport` timeouts.
    #[cfg(test)]
    pub(crate) fn shutdown(&mut self) -> Result<(), UpdateShutdownError> {
        let timeout = if self.shutdown_timed_out {
            SHUTDOWN_DROP_TOTAL_BUDGET.saturating_sub(SHUTDOWN_JOIN_TIMEOUT)
        } else {
            SHUTDOWN_JOIN_TIMEOUT
        };
        self.shutdown_until(Instant::now() + timeout)
    }
}

impl Drop for UpdateWorker {
    fn drop(&mut self) {
        let timeout = if self.shutdown_timed_out {
            SHUTDOWN_DROP_TOTAL_BUDGET.saturating_sub(SHUTDOWN_JOIN_TIMEOUT)
        } else {
            SHUTDOWN_DROP_TOTAL_BUDGET
        };
        if self.is_panicked() {
            tracing::warn!(
                worker = "barepdf-update",
                "Update worker exited after panic"
            );
        }
        if let Err(UpdateShutdownError::TimedOut) = self.shutdown_until(Instant::now() + timeout) {
            // Bounded shutdown budget reached (<= 400 ms): detach worker so app exit stays <= 500 ms.
            // Any in-flight synchronous `ureq` header wait exits once its transport timeout fires.
            let _detached = self.worker.take();
            tracing::warn!(
                worker = "barepdf-update",
                timeout_ms = timeout.as_millis(),
                "Update worker did not exit within bounded drop deadline; detaching thread"
            );
        }
    }
}

pub(crate) fn start_worker() -> Result<(UpdateWorker, Receiver<UpdateEvent>), std::io::Error> {
    let (command_sender, command_receiver) = bounded(COMMAND_CAPACITY);
    let (event_sender, event_receiver) = bounded(EVENT_CAPACITY);
    let (completed_sender, completed_receiver) = bounded(COMPLETION_CAPACITY);
    let (shutdown_tx, shutdown_rx) = bounded(1);
    let cancelled = Arc::new(AtomicBool::new(false));
    let panicked = Arc::new(AtomicBool::new(false));
    let check_canceller = UpdateCheckCanceller::default();
    let worker_cancelled = cancelled.clone();
    let worker_panicked = panicked.clone();
    let worker = std::thread::Builder::new()
        .name("barepdf-update".into())
        .spawn(move || {
            let _completion = CompletionSignal(Some(completed_sender));
            run_worker(
                &command_receiver,
                &event_sender,
                &worker_cancelled,
                &worker_panicked,
                &shutdown_rx,
            );
        })?;
    Ok((
        UpdateWorker {
            commands: command_sender,
            cancelled,
            panicked,
            check_canceller,
            shutdown_tx: Some(shutdown_tx),
            completed: completed_receiver,
            worker: Some(worker),
            shutdown_timed_out: false,
        },
        event_receiver,
    ))
}

pub(crate) const CHECK_BACKOFF_SCHEDULE: [Duration; 3] = [
    Duration::from_millis(500),
    Duration::from_millis(1000),
    Duration::from_millis(2000),
];

fn sleep_with_cancellation(
    duration: Duration,
    worker_cancelled: &AtomicBool,
    check_cancelled: &AtomicBool,
    shutdown_rx: &Receiver<()>,
) -> bool {
    let start = std::time::Instant::now();
    while start.elapsed() < duration {
        if worker_cancelled.load(Ordering::Acquire) || check_cancelled.load(Ordering::Acquire) {
            return false;
        }
        let remaining = duration.saturating_sub(start.elapsed());
        let step = remaining.min(Duration::from_millis(25));
        crossbeam_channel::select! {
            recv(shutdown_rx) -> _ => return false,
            default(step) => {}
        }
    }
    !worker_cancelled.load(Ordering::Acquire) && !check_cancelled.load(Ordering::Acquire)
}

fn check_with_retry<F>(
    mut check: F,
    check_cancelled: &AtomicBool,
    worker_cancelled: &AtomicBool,
    shutdown_rx: &Receiver<()>,
    backoff_schedule: &[Duration],
) -> Result<Option<VerifiedUpdate>, UpdateFailure>
where
    F: FnMut() -> Result<Option<VerifiedUpdate>, UpdateFailure>,
{
    let mut attempt = 0;
    loop {
        if worker_cancelled.load(Ordering::Acquire) || check_cancelled.load(Ordering::Acquire) {
            return Err(UpdateFailure::Cancelled);
        }
        match check() {
            Ok(result) => return Ok(result),
            Err(error) => {
                if worker_cancelled.load(Ordering::Acquire)
                    || check_cancelled.load(Ordering::Acquire)
                {
                    return Err(UpdateFailure::Cancelled);
                }
                if error.is_retryable_error() && attempt < backoff_schedule.len() {
                    crate::diagnostics::warn_redacted(
                        crate::diagnostics::DiagnosticEvent::Update,
                        &error,
                    );
                    let backoff = error.retry_delay(backoff_schedule[attempt]);
                    attempt += 1;
                    if !sleep_with_cancellation(
                        backoff,
                        worker_cancelled,
                        check_cancelled,
                        shutdown_rx,
                    ) {
                        return Err(UpdateFailure::Cancelled);
                    }
                } else {
                    return Err(error);
                }
            }
        }
    }
}

fn execute_command_catching_panic(
    f: impl FnOnce() -> UpdateEvent,
) -> Result<UpdateEvent, UpdateEvent> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|_| {
        tracing::error!(
            event = "update_worker_panic",
            "Update worker panicked while handling command"
        );
        UpdateEvent::Error(UpdateFailure::Rejected("Update worker panicked"))
    })
}

fn send_progress_with_headroom(
    events: &Sender<UpdateEvent>,
    downloaded: u64,
    total: u64,
    verifying: bool,
) {
    if events
        .capacity()
        .is_some_and(|cap| cap > 1 && events.len().saturating_add(1) >= cap)
    {
        return;
    }
    let _ = events.try_send(UpdateEvent::DownloadProgress {
        downloaded,
        total,
        verifying,
    });
}

fn run_worker(
    commands: &Receiver<UpdateCommand>,
    events: &Sender<UpdateEvent>,
    cancelled: &AtomicBool,
    panicked: &AtomicBool,
    shutdown_rx: &Receiver<()>,
) {
    let agent = transport::new_agent();
    while !cancelled.load(Ordering::Acquire) {
        let command = crossbeam_channel::select! {
            recv(commands) -> msg => match msg {
                Ok(cmd) => cmd,
                Err(_) => break,
            },
            recv(shutdown_rx) -> _ => break,
        };
        if cancelled.load(Ordering::Acquire) {
            break;
        }
        if matches!(command, UpdateCommand::Shutdown) {
            break;
        }
        let result = execute_command_catching_panic(|| match command {
            UpdateCommand::Check {
                cancelled: check_cancelled,
                last_seen_version,
            } => {
                match check_with_retry(
                    || {
                        manifest::check_for_update(
                            &agent,
                            &check_cancelled,
                            last_seen_version.as_deref(),
                        )
                    },
                    &check_cancelled,
                    cancelled,
                    shutdown_rx,
                    &CHECK_BACKOFF_SCHEDULE,
                ) {
                    Ok(Some(update)) => UpdateEvent::Available(update),
                    Ok(None) => UpdateEvent::UpToDate,
                    Err(error) => UpdateEvent::Error(error),
                }
            }
            UpdateCommand::Download(update) => {
                crate::diagnostics::ensure_update_logging();
                match download::download_update(
                    &agent,
                    &update,
                    cancelled,
                    |downloaded, total, verifying| {
                        send_progress_with_headroom(events, downloaded, total, verifying);
                    },
                ) {
                    Ok(path) => UpdateEvent::Downloaded { path, update },
                    Err(error) => UpdateEvent::Error(error),
                }
            }
            UpdateCommand::Install { path, update } => {
                crate::diagnostics::ensure_update_logging();
                let file = download::safe_file_label(&path);
                tracing::info!(
                    event = "update_install_started",
                    version = %update.version(),
                    file,
                    "Starting verified update installer launch"
                );
                match download::verify_download(&path, &update).and_then(|()| {
                    transport::check_cancelled(cancelled)?;
                    launch_installer(&path).map_err(|source| UpdateFailure::Platform {
                        operation: "Could not launch verified update",
                        source,
                    })
                }) {
                    Ok(()) => {
                        tracing::info!(
                            event = "update_installer_launched",
                            version = %update.version(),
                            file,
                            "Verified update installer launched successfully"
                        );
                        UpdateEvent::InstallerStarted
                    }
                    Err(error) => {
                        let reason = crate::diagnostics::redact_sensitive_info(&error.to_string());
                        tracing::warn!(
                            event = "update_install_failed",
                            version = %update.version(),
                            file,
                            reason = %reason,
                            "Verified update installer launch failed"
                        );
                        UpdateEvent::Error(error)
                    }
                }
            }
            UpdateCommand::Shutdown => UpdateEvent::Error(UpdateFailure::Cancelled),
        });
        if cancelled.load(Ordering::Acquire) {
            break;
        }
        match result {
            Ok(event) => {
                if send_event_with_backpressure(events, event, cancelled, shutdown_rx).is_err() {
                    break;
                }
            }
            Err(panic_event) => {
                panicked.store(true, Ordering::Release);
                let _ = send_event_with_backpressure(events, panic_event, cancelled, shutdown_rx);
                break;
            }
        }
    }
}

fn send_event_with_backpressure(
    events: &Sender<UpdateEvent>,
    event: UpdateEvent,
    cancelled: &AtomicBool,
    shutdown_rx: &Receiver<()>,
) -> Result<(), ()> {
    if cancelled.load(Ordering::Acquire)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn updater_failures_keep_their_source_chain() {
        let error = UpdateFailure::Platform {
            operation: "Could not inspect update",
            source: barepdf_platform::PlatformError::InvalidData {
                operation: "Could not read Windows file version metadata",
                reason: "metadata is truncated",
            },
        };

        assert!(std::error::Error::source(&error).is_some());
    }

    #[test]
    fn worker_shutdown_is_idempotent() {
        let (mut worker, events) = start_worker().expect("update worker should start");
        drop(events);

        assert!(worker.shutdown().is_ok());
        assert!(worker.shutdown().is_ok());
    }

    #[test]
    fn shutdown_cancels_an_active_check_before_joining() {
        let (mut worker, events) = start_worker().expect("update worker should start");
        drop(events);
        let cancellation = worker.check_canceller().begin_check();

        assert!(worker.shutdown().is_ok());
        assert!(matches!(
            transport::check_cancelled(&cancellation),
            Err(UpdateFailure::Cancelled)
        ));
    }

    #[test]
    fn worker_shutdown_retains_active_work_and_joins_on_retry() {
        let (commands, _command_receiver) = bounded(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let (completed_sender, completed) = bounded(COMPLETION_CAPACITY);
        let (release_sender, release_receiver) = bounded(1);
        let (shutdown_tx, _shutdown_rx) = bounded(1);
        let worker_thread = std::thread::spawn(move || {
            let _completion = CompletionSignal(Some(completed_sender));
            let _ = release_receiver.recv();
        });
        let mut worker = UpdateWorker {
            commands,
            cancelled,
            panicked: Arc::new(AtomicBool::new(false)),
            check_canceller: UpdateCheckCanceller::default(),
            shutdown_tx: Some(shutdown_tx),
            completed,
            worker: Some(worker_thread),
            shutdown_timed_out: false,
        };

        let started = Instant::now();
        assert!(matches!(
            worker.shutdown(),
            Err(UpdateShutdownError::TimedOut)
        ));
        assert!(started.elapsed() < Duration::from_millis(500));
        assert!(worker.worker.is_some());
        assert!(release_sender.send(()).is_ok());
        assert!(worker.shutdown().is_ok());
        assert!(worker.worker.is_none());
    }

    #[test]
    fn worker_panic_after_timeout_is_reported_on_retry() {
        let (commands, _command_receiver) = bounded(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let (completed_sender, completed) = bounded(COMPLETION_CAPACITY);
        let (release_sender, release_receiver) = bounded(1);
        let (shutdown_tx, _shutdown_rx) = bounded(1);
        let worker_thread = std::thread::spawn(move || {
            let _completion = CompletionSignal(Some(completed_sender));
            let _ = release_receiver.recv();
            panic!("update worker test panic");
        });
        let mut worker = UpdateWorker {
            commands,
            cancelled,
            panicked: Arc::new(AtomicBool::new(false)),
            check_canceller: UpdateCheckCanceller::default(),
            shutdown_tx: Some(shutdown_tx),
            completed,
            worker: Some(worker_thread),
            shutdown_timed_out: false,
        };

        assert!(matches!(
            worker.shutdown(),
            Err(UpdateShutdownError::TimedOut)
        ));
        assert!(release_sender.send(()).is_ok());
        assert!(matches!(
            worker.shutdown(),
            Err(UpdateShutdownError::Panicked)
        ));
        assert!(worker.worker.is_none());
    }

    #[test]
    fn cancelling_a_check_stops_queued_work_before_a_request() {
        let canceller = UpdateCheckCanceller::default();
        let cancellation = canceller.begin_check();
        canceller.cancel_pending_check();

        assert!(matches!(
            transport::check_cancelled(&cancellation),
            Err(UpdateFailure::Cancelled)
        ));

        let next_check = canceller.begin_check();
        assert!(transport::check_cancelled(&next_check).is_ok());
    }

    #[test]
    fn queued_cancelled_check_is_reported_without_starting_a_request() {
        let (command_sender, command_receiver) = bounded(COMMAND_CAPACITY);
        let (event_sender, event_receiver) = bounded(EVENT_CAPACITY);
        let (_shutdown_tx, shutdown_rx) = bounded(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let panicked = Arc::new(AtomicBool::new(false));
        let check_cancelled = Arc::new(AtomicBool::new(true));
        assert!(command_sender
            .send(UpdateCommand::Check {
                cancelled: check_cancelled,
                last_seen_version: None,
            })
            .is_ok());
        assert!(command_sender.send(UpdateCommand::Shutdown).is_ok());

        let worker_panicked = panicked.clone();
        let worker = std::thread::spawn(move || {
            run_worker(
                &command_receiver,
                &event_sender,
                &cancelled,
                &worker_panicked,
                &shutdown_rx,
            );
        });
        assert!(matches!(
            event_receiver.recv_timeout(Duration::from_secs(1)),
            Ok(UpdateEvent::Error(UpdateFailure::Cancelled))
        ));
        assert!(worker.join().is_ok());
        assert!(!panicked.load(Ordering::Acquire));
    }

    #[test]
    fn worker_drop_without_explicit_shutdown_joins_thread_cleanly() {
        let (worker, _events) = start_worker().expect("update worker should start");
        // Dropping worker must coordinate shutdown and join thread without leaving it orphaned
        drop(worker);
    }

    #[test]
    fn worker_drop_detaches_blocked_reader_within_bounded_budget() {
        let (commands, _command_receiver) = bounded(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let (completed_sender, completed) = bounded(COMPLETION_CAPACITY);
        let (release_sender, release_receiver) = bounded(1);
        let (shutdown_tx, _shutdown_rx) = bounded(1);
        let worker_thread = std::thread::spawn(move || {
            let _completion = CompletionSignal(Some(completed_sender));
            // Simulate a blocked network/TLS reader ignoring cancellation.
            let _ = release_receiver.recv();
        });
        let worker = UpdateWorker {
            commands,
            cancelled,
            panicked: Arc::new(AtomicBool::new(false)),
            check_canceller: UpdateCheckCanceller::default(),
            shutdown_tx: Some(shutdown_tx),
            completed,
            worker: Some(worker_thread),
            shutdown_timed_out: false,
        };

        let started = Instant::now();
        drop(worker);
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(450),
            "UpdateWorker::drop exceeded bounded deadline: {elapsed:?}"
        );

        // Unblock the detached test thread so it exits cleanly.
        let _ = release_sender.send(());
    }

    #[test]
    fn bounded_channel_backpressure_does_not_deadlock_on_cancel() {
        let (event_sender, _event_receiver) = bounded(1);
        let (shutdown_tx, shutdown_rx) = bounded(1);
        let cancelled = Arc::new(AtomicBool::new(false));

        // Fill channel to capacity
        assert!(event_sender.try_send(UpdateEvent::UpToDate).is_ok());

        // Worker attempts to send next event in thread while channel is full
        let sender_cancelled = cancelled.clone();
        let started = Instant::now();
        let handle = std::thread::spawn(move || {
            send_event_with_backpressure(
                &event_sender,
                UpdateEvent::UpToDate,
                &sender_cancelled,
                &shutdown_rx,
            )
        });

        // Cancel while sender is waiting on full channel
        std::thread::sleep(Duration::from_millis(5));
        cancelled.store(true, Ordering::Release);
        drop(shutdown_tx);

        // Sender must unblock promptly due to cancellation without deadlocking
        assert!(matches!(handle.join(), Ok(Err(()))));
        assert!(
            started.elapsed() < Duration::from_millis(50),
            "send_event_with_backpressure took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn shutdown_unblocks_worker_when_event_channel_is_full() {
        let (command_sender, command_receiver) = bounded(COMMAND_CAPACITY);
        let (event_sender, event_receiver) = bounded(1);
        let (completed_sender, completed_receiver) = bounded(COMPLETION_CAPACITY);
        let (shutdown_tx, shutdown_rx) = bounded(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        assert!(event_sender.try_send(UpdateEvent::UpToDate).is_ok());

        let worker_cancelled = cancelled.clone();
        let worker_panicked = Arc::new(AtomicBool::new(false));
        let worker_thread = std::thread::spawn(move || {
            let _completion = CompletionSignal(Some(completed_sender));
            run_worker(
                &command_receiver,
                &event_sender,
                &worker_cancelled,
                &worker_panicked,
                &shutdown_rx,
            );
        });
        let mut worker = UpdateWorker {
            commands: command_sender.clone(),
            cancelled,
            panicked: Arc::new(AtomicBool::new(false)),
            check_canceller: UpdateCheckCanceller::default(),
            shutdown_tx: Some(shutdown_tx),
            completed: completed_receiver,
            worker: Some(worker_thread),
            shutdown_timed_out: false,
        };
        assert!(command_sender
            .send(UpdateCommand::Check {
                cancelled: Arc::new(AtomicBool::new(true)),
                last_seen_version: None,
            })
            .is_ok());
        std::thread::sleep(Duration::from_millis(10));

        let started = Instant::now();
        assert!(worker.shutdown().is_ok());
        assert!(
            started.elapsed() < Duration::from_millis(50),
            "UpdateWorker::shutdown took {:?} when event channel was full",
            started.elapsed()
        );
        drop(event_receiver);
    }

    #[test]
    fn default_backoff_schedule_has_three_exponential_intervals() {
        assert_eq!(CHECK_BACKOFF_SCHEDULE.len(), 3);
        assert!(CHECK_BACKOFF_SCHEDULE[0] < CHECK_BACKOFF_SCHEDULE[1]);
        assert!(CHECK_BACKOFF_SCHEDULE[1] < CHECK_BACKOFF_SCHEDULE[2]);
    }

    #[test]
    fn check_with_retry_succeeds_without_retries_on_first_try() {
        let check_cancelled = AtomicBool::new(false);
        let worker_cancelled = AtomicBool::new(false);
        let (_shutdown_tx, shutdown_rx) = bounded(1);
        let mut attempts = 0;
        let schedule = [
            Duration::from_millis(1),
            Duration::from_millis(2),
            Duration::from_millis(3),
        ];

        let result = check_with_retry(
            || {
                attempts += 1;
                Ok(Some(VerifiedUpdate::for_test(
                    "2.0.0",
                    "a".repeat(64),
                    1024,
                )))
            },
            &check_cancelled,
            &worker_cancelled,
            &shutdown_rx,
            &schedule,
        );

        assert_eq!(attempts, 1);
        assert!(matches!(result, Ok(Some(update)) if update.version() == "2.0.0"));
    }

    #[test]
    fn check_with_retry_retries_on_transient_network_error_and_succeeds() {
        let check_cancelled = AtomicBool::new(false);
        let worker_cancelled = AtomicBool::new(false);
        let (_shutdown_tx, shutdown_rx) = bounded(1);
        let mut attempts = 0;
        let schedule = [
            Duration::from_millis(1),
            Duration::from_millis(2),
            Duration::from_millis(3),
        ];

        let result = check_with_retry(
            || {
                attempts += 1;
                if attempts < 3 {
                    Err(UpdateFailure::Io {
                        operation: "test transient error",
                        source: std::io::Error::other("connection reset"),
                    })
                } else {
                    Ok(None)
                }
            },
            &check_cancelled,
            &worker_cancelled,
            &shutdown_rx,
            &schedule,
        );

        assert_eq!(attempts, 3);
        assert!(matches!(result, Ok(None)));
    }

    #[test]
    fn check_with_retry_exhausts_retries_on_persistent_network_error() {
        let check_cancelled = AtomicBool::new(false);
        let worker_cancelled = AtomicBool::new(false);
        let (_shutdown_tx, shutdown_rx) = bounded(1);
        let mut attempts = 0;
        let schedule = [
            Duration::from_millis(1),
            Duration::from_millis(2),
            Duration::from_millis(3),
        ];

        let result = check_with_retry(
            || {
                attempts += 1;
                Err(UpdateFailure::Io {
                    operation: "test persistent error",
                    source: std::io::Error::other("host unreachable"),
                })
            },
            &check_cancelled,
            &worker_cancelled,
            &shutdown_rx,
            &schedule,
        );

        // 1 initial attempt + 3 retries = 4 attempts total
        assert_eq!(attempts, 4);
        assert!(matches!(result, Err(UpdateFailure::Io { .. })));
    }

    #[test]
    fn check_with_retry_does_not_retry_on_non_network_error() {
        let check_cancelled = AtomicBool::new(false);
        let worker_cancelled = AtomicBool::new(false);
        let (_shutdown_tx, shutdown_rx) = bounded(1);
        let mut attempts = 0;
        let schedule = [
            Duration::from_millis(1),
            Duration::from_millis(2),
            Duration::from_millis(3),
        ];

        let result = check_with_retry(
            || {
                attempts += 1;
                Err(UpdateFailure::Rejected("invalid signature"))
            },
            &check_cancelled,
            &worker_cancelled,
            &shutdown_rx,
            &schedule,
        );

        assert_eq!(attempts, 1);
        assert!(matches!(result, Err(UpdateFailure::Rejected(_))));
    }

    #[test]
    fn check_with_retry_aborts_promptly_when_cancelled_during_backoff() {
        let check_cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::new(AtomicBool::new(false));
        let (_shutdown_tx, shutdown_rx) = bounded(1);
        let schedule = [Duration::from_millis(500)];

        let canceller = check_cancelled.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            canceller.store(true, Ordering::Release);
        });

        let start = Instant::now();
        let result = check_with_retry(
            || {
                Err(UpdateFailure::Io {
                    operation: "test abort error",
                    source: std::io::Error::other("offline"),
                })
            },
            &check_cancelled,
            &worker_cancelled,
            &shutdown_rx,
            &schedule,
        );

        assert!(matches!(result, Err(UpdateFailure::Cancelled)));
        assert!(start.elapsed() < Duration::from_millis(250));
    }

    #[test]
    fn panic_during_update_command_is_converted_to_error_event() {
        let result = execute_command_catching_panic(|| panic!("simulated update panic"));
        assert!(matches!(
            result,
            Err(UpdateEvent::Error(UpdateFailure::Rejected(
                "Update worker panicked"
            )))
        ));
    }

    #[test]
    fn is_retryable_error_excludes_permanent_4xx_and_retries_429_5xx_and_io() {
        for status in [400_u16, 401, 403, 404, 410] {
            let http_err = UpdateFailure::HttpStatus {
                status,
                retry_after: None,
            };
            assert!(
                !http_err.is_retryable_error(),
                "HTTP {status} must not be retried"
            );
            let transport_err = UpdateFailure::Transport {
                operation: "test",
                source: Box::new(ureq::Error::StatusCode(status)),
            };
            assert!(
                !transport_err.is_retryable_error(),
                "ureq StatusCode({status}) must not be retried"
            );
        }

        for status in [429_u16, 500, 502, 503, 504] {
            let http_err = UpdateFailure::HttpStatus {
                status,
                retry_after: Some(Duration::from_secs(2)),
            };
            assert!(
                http_err.is_retryable_error(),
                "HTTP {status} should be retried"
            );
            let transport_err = UpdateFailure::Transport {
                operation: "test",
                source: Box::new(ureq::Error::StatusCode(status)),
            };
            assert!(
                transport_err.is_retryable_error(),
                "ureq StatusCode({status}) should be retried"
            );
        }
    }

    #[test]
    fn check_with_retry_does_not_retry_permanent_4xx_statuses() {
        let check_cancelled = AtomicBool::new(false);
        let worker_cancelled = AtomicBool::new(false);
        let (_shutdown_tx, shutdown_rx) = bounded(1);
        let schedule = [
            Duration::from_millis(1),
            Duration::from_millis(2),
            Duration::from_millis(3),
        ];

        for status in [400_u16, 401, 403, 404, 410] {
            let mut attempts = 0;
            let result = check_with_retry(
                || {
                    attempts += 1;
                    Err(UpdateFailure::HttpStatus {
                        status,
                        retry_after: None,
                    })
                },
                &check_cancelled,
                &worker_cancelled,
                &shutdown_rx,
                &schedule,
            );
            assert_eq!(attempts, 1, "HTTP {status} retried unexpectedly");
            assert!(matches!(
                result,
                Err(UpdateFailure::HttpStatus { status: s, .. }) if s == status
            ));
        }
    }

    #[test]
    fn check_with_retry_retries_429_and_5xx_and_respects_retry_after() {
        let check_cancelled = AtomicBool::new(false);
        let worker_cancelled = AtomicBool::new(false);
        let (_shutdown_tx, shutdown_rx) = bounded(1);
        let schedule = [Duration::from_millis(1), Duration::from_millis(2)];
        let mut attempts = 0;

        let start = Instant::now();
        let result = check_with_retry(
            || {
                attempts += 1;
                if attempts == 1 {
                    Err(UpdateFailure::HttpStatus {
                        status: 429,
                        retry_after: Some(Duration::from_millis(40)),
                    })
                } else if attempts == 2 {
                    Err(UpdateFailure::HttpStatus {
                        status: 503,
                        retry_after: None,
                    })
                } else {
                    Ok(None)
                }
            },
            &check_cancelled,
            &worker_cancelled,
            &shutdown_rx,
            &schedule,
        );
        assert_eq!(attempts, 3);
        assert!(matches!(result, Ok(None)));
        assert!(start.elapsed() >= Duration::from_millis(30));
    }

    #[test]
    fn update_worker_request_shutdown_and_shutdown_until_succeeds() {
        let (mut worker, events) = start_worker().expect("update worker should start");
        drop(events);
        worker.request_shutdown();
        assert!(worker
            .shutdown_until(Instant::now() + Duration::from_millis(250))
            .is_ok());
        assert!(!worker.is_panicked());
    }

    #[test]
    fn download_progress_reserves_slot_for_terminal_event() {
        let (tx, rx) = bounded(2);
        send_progress_with_headroom(&tx, 10, 100, false);
        send_progress_with_headroom(&tx, 20, 100, false);
        assert_eq!(rx.len(), 1);
        assert!(tx.try_send(UpdateEvent::InstallerStarted).is_ok());
        assert_eq!(rx.len(), 2);
    }

    #[test]
    fn send_event_with_backpressure_waits_past_500ms_without_dropping() {
        let (tx, rx) = bounded(1);
        let (_shutdown_tx, shutdown_rx) = bounded(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        assert!(tx.try_send(UpdateEvent::UpToDate).is_ok());

        let tx_worker = tx.clone();
        let cancel_worker = cancelled.clone();
        let handle = std::thread::spawn(move || {
            send_event_with_backpressure(
                &tx_worker,
                UpdateEvent::InstallerStarted,
                &cancel_worker,
                &shutdown_rx,
            )
        });

        std::thread::sleep(Duration::from_millis(600));
        assert!(matches!(rx.try_recv(), Ok(UpdateEvent::UpToDate)));
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(1)),
            Ok(UpdateEvent::InstallerStarted)
        ));
        assert!(matches!(handle.join(), Ok(Ok(()))));
    }

    #[test]
    fn update_enum_and_verified_update_sizes_stay_compact() {
        let verified_size = std::mem::size_of::<VerifiedUpdate>();
        let event_size = std::mem::size_of::<UpdateEvent>();
        let command_size = std::mem::size_of::<UpdateCommand>();
        let failure_size = std::mem::size_of::<UpdateFailure>();
        let ureq_err_size = std::mem::size_of::<ureq::Error>();
        let io_err_size = std::mem::size_of::<std::io::Error>();
        let json_err_size = std::mem::size_of::<serde_json::Error>();
        let semver_err_size = std::mem::size_of::<semver::Error>();
        let platform_err_size = std::mem::size_of::<barepdf_platform::PlatformError>();
        println!(
            "SIZEOF VerifiedUpdate={verified_size} UpdateEvent={event_size} UpdateCommand={command_size} UpdateFailure={failure_size} ureq={ureq_err_size} io={io_err_size} json={json_err_size} semver={semver_err_size} platform={platform_err_size}"
        );
        assert_eq!(verified_size, std::mem::size_of::<Arc<()>>());
        assert!(event_size <= 56, "UpdateEvent grew to {event_size} bytes");
        assert!(
            command_size <= 40,
            "UpdateCommand grew to {command_size} bytes"
        );
        assert!(
            failure_size <= 56,
            "UpdateFailure grew to {failure_size} bytes"
        );
    }
}
