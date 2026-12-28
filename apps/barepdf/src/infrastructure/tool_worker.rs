use super::format_error_with_source;
use crate::infrastructure::platform::{PlatformImageDecoder, PlatformImageEncoder};
use barepdf_core::{
    CompressionMode, PageCount, PageIndex, PageRangeSelection, PdfError, Rotation, SecretPassword,
};
use barepdf_pdf::conversion::{
    convert_pdf_with_progress, CancellationToken, ConversionDpi, ConversionFormat,
    ConversionRequest, JobPassword,
};
use barepdf_pdf::{
    ImagePageSizing, OperationContext, PdfBackend, PdfOperationInput, PdfOperationProgress,
    PdfOperations, PdfiumEngine, ProgressCallback,
};
use crossbeam_channel::{bounded, Receiver, RecvTimeoutError, Sender, TryRecvError, TrySendError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const COMMAND_CAPACITY: usize = 1;
const EVENT_CAPACITY: usize = 16;
const SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(250);
const SHUTDOWN_RETRY_TIMEOUT: Duration = Duration::from_secs(1);

pub(crate) use crate::application::ports::{
    ToolEvent, ToolJobKey, ToolOperation, ToolOutcome, ToolRequest, ToolService,
    ToolServiceError as ToolWorkerError,
};

enum ToolCommand {
    Start(ToolRequest),
    ProvidePassword {
        key: ToolJobKey,
        source: PathBuf,
        password: SecretPassword,
    },
    Cancel(ToolJobKey),
    Shutdown,
}

enum ExecutionResult {
    Completed(ToolOutcome),
    PasswordRequired {
        source: PathBuf,
        wrong_password: bool,
    },
    Cancelled,
    Failed(String),
}

type ToolExecutor = Box<
    dyn FnMut(&mut ToolRequest, Option<ProgressCallback<'_>>) -> ExecutionResult + Send + 'static,
>;

pub(crate) struct ToolWorker {
    command_sender: Option<Sender<ToolCommand>>,
    progress_receiver: Receiver<ToolEvent>,
    terminal_receiver: Receiver<ToolEvent>,
    active: Arc<AtomicBool>,
    panicked: Arc<AtomicBool>,
    current_cancellation: Arc<Mutex<Option<CancellationToken>>>,
    shutdown: Arc<AtomicBool>,
    shutdown_tx: Option<Sender<()>>,
    done_receiver: Receiver<()>,
    handle: Option<JoinHandle<()>>,
    shutdown_timed_out: bool,
}

/// Locks a single-field mutex (`Option<T>`) while recovering from poisoning.
///
/// Soundness: callers only replace or read a single `Option<...>` slot with no cross-field
/// invariants and perform no fallible or panicking work while holding the guard.
fn lock_single_slot<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl ToolWorker {
    pub(crate) fn spawn() -> Result<Self, ToolWorkerError> {
        Self::spawn_with_progress_executor(execute_request)
    }

    #[cfg(test)]
    fn spawn_with_executor(
        mut executor: impl FnMut(&mut ToolRequest) -> ExecutionResult + Send + 'static,
    ) -> Result<Self, ToolWorkerError> {
        Self::spawn_with_progress_executor(move |request, _progress| executor(request))
    }

    fn spawn_with_progress_executor(
        executor: impl FnMut(&mut ToolRequest, Option<ProgressCallback<'_>>) -> ExecutionResult
            + Send
            + 'static,
    ) -> Result<Self, ToolWorkerError> {
        let (command_sender, command_receiver) = bounded(COMMAND_CAPACITY);
        let (progress_sender, progress_receiver) = bounded(EVENT_CAPACITY);
        let (terminal_sender, terminal_receiver) = bounded(EVENT_CAPACITY);
        let (done_sender, done_receiver) = bounded(1);
        let (shutdown_tx, shutdown_rx) = bounded(1);
        let active = Arc::new(AtomicBool::new(false));
        let panicked = Arc::new(AtomicBool::new(false));
        let current_cancellation = Arc::new(Mutex::new(None));
        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_active = active.clone();
        let worker_panicked = panicked.clone();
        let worker_cancellation = current_cancellation.clone();
        let worker_shutdown = shutdown.clone();
        let handle = std::thread::Builder::new()
            .name("barepdf-tools".into())
            .spawn(move || {
                let channels = ToolChannels {
                    progress: &progress_sender,
                    terminal: &terminal_sender,
                };
                worker_loop(
                    &command_receiver,
                    &channels,
                    Box::new(executor),
                    &worker_active,
                    &worker_panicked,
                    &worker_cancellation,
                    &worker_shutdown,
                    &shutdown_rx,
                );
                let _ = done_sender.try_send(());
            })
            .map_err(ToolWorkerError::Spawn)?;
        Ok(Self {
            command_sender: Some(command_sender),
            progress_receiver,
            terminal_receiver,
            active,
            panicked,
            current_cancellation,
            shutdown,
            shutdown_tx: Some(shutdown_tx),
            done_receiver,
            handle: Some(handle),
            shutdown_timed_out: false,
        })
    }

    #[must_use]
    pub(crate) fn is_panicked(&self) -> bool {
        self.panicked.load(Ordering::Acquire)
    }

    pub(crate) fn submit(
        &self,
        request: ToolRequest,
    ) -> Result<CancellationToken, ToolWorkerError> {
        if self.panicked.load(Ordering::Acquire) {
            return Err(ToolWorkerError::Panicked);
        }
        if self
            .active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(ToolWorkerError::Busy);
        }
        let cancellation = request.cancellation();
        let sender = self
            .command_sender
            .as_ref()
            .ok_or(ToolWorkerError::Disconnected);
        let result = sender.and_then(|sender| {
            sender
                .try_send(ToolCommand::Start(request))
                .map_err(|error| match error {
                    TrySendError::Full(_) => ToolWorkerError::Busy,
                    TrySendError::Disconnected(_) => {
                        if self.panicked.load(Ordering::Acquire) {
                            ToolWorkerError::Panicked
                        } else {
                            ToolWorkerError::Disconnected
                        }
                    }
                })
        });
        if result.is_err() {
            self.active.store(false, Ordering::Release);
        }
        result.map(|()| cancellation)
    }

    pub(crate) fn provide_password(
        &self,
        key: ToolJobKey,
        source: PathBuf,
        mut password: SecretPassword,
    ) -> Result<(), ToolWorkerError> {
        if self.panicked.load(Ordering::Acquire) {
            password.clear();
            return Err(ToolWorkerError::Panicked);
        }
        let Some(sender) = self.command_sender.as_ref() else {
            password.clear();
            return Err(ToolWorkerError::Disconnected);
        };
        sender
            .try_send(ToolCommand::ProvidePassword {
                key,
                source,
                password,
            })
            .map_err(|error| match error {
                TrySendError::Full(ToolCommand::ProvidePassword { password, .. }) => {
                    clear_rejected_password(password);
                    ToolWorkerError::Busy
                }
                TrySendError::Disconnected(ToolCommand::ProvidePassword { password, .. }) => {
                    clear_rejected_password(password);
                    if self.panicked.load(Ordering::Acquire) {
                        ToolWorkerError::Panicked
                    } else {
                        ToolWorkerError::Disconnected
                    }
                }
                TrySendError::Full(_) => ToolWorkerError::Busy,
                TrySendError::Disconnected(_) => ToolWorkerError::Disconnected,
            })
    }

    pub(crate) fn cancel(&self, key: ToolJobKey, cancellation: &CancellationToken) {
        cancellation.cancel();
        if let Some(sender) = self.command_sender.as_ref() {
            let _ = sender.try_send(ToolCommand::Cancel(key));
        }
    }

    pub(crate) fn try_recv_event(&self) -> Option<ToolEvent> {
        match self.progress_receiver.try_recv() {
            Ok(event) => return Some(event),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => {}
        }
        self.terminal_receiver.try_recv().ok()
    }

    /// Signals the worker to stop without blocking so multiple workers can shut down in parallel.
    pub(crate) fn request_shutdown(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        let guard = lock_single_slot(&self.current_cancellation);
        if let Some(cancellation) = guard.as_ref() {
            cancellation.cancel();
        }
        drop(guard);
        drop(self.shutdown_tx.take());
        if let Some(sender) = self.command_sender.take() {
            let _ = sender.try_send(ToolCommand::Shutdown);
        }
        while self.terminal_receiver.try_recv().is_ok() {}
        while self.progress_receiver.try_recv().is_ok() {}
    }

    /// Signals shutdown if needed and waits up to `deadline` for the worker thread to finish.
    pub(crate) fn shutdown_until(&mut self, deadline: Instant) -> Result<(), ToolWorkerError> {
        if self.handle.is_none() {
            return Ok(());
        }
        self.request_shutdown();
        let wait_timeout = deadline.saturating_duration_since(Instant::now());
        match self.done_receiver.recv_timeout(wait_timeout) {
            Ok(()) => self
                .handle
                .take()
                .ok_or(ToolWorkerError::Disconnected)?
                .join()
                .map_err(|_| ToolWorkerError::Panicked),
            Err(RecvTimeoutError::Timeout) => {
                while self.terminal_receiver.try_recv().is_ok() {}
                while self.progress_receiver.try_recv().is_ok() {}
                self.shutdown_timed_out = true;
                tracing::warn!(
                    worker = "barepdf-tools",
                    timeout_ms = wait_timeout.as_millis(),
                    "PDF tool worker did not stop before shutdown deadline"
                );
                Err(ToolWorkerError::ShutdownTimeout)
            }
            Err(RecvTimeoutError::Disconnected) => self
                .handle
                .take()
                .ok_or(ToolWorkerError::Disconnected)?
                .join()
                .map_err(|_| ToolWorkerError::Panicked),
        }
    }

    /// Signals the worker to stop and waits for a bounded duration (250 ms on the first call,
    /// 1 s on retry). If the worker remains blocked inside a native `PDFium` or filesystem call,
    /// [`ToolWorkerError::ShutdownTimeout`] is returned and dropping the worker detaches its thread.
    #[cfg(test)]
    pub(crate) fn shutdown(&mut self) -> Result<(), ToolWorkerError> {
        let wait_timeout = if self.shutdown_timed_out {
            SHUTDOWN_RETRY_TIMEOUT
        } else {
            SHUTDOWN_TIMEOUT
        };
        self.shutdown_until(Instant::now() + wait_timeout)
    }

    #[cfg(test)]
    fn submit_test_job(&self, key: ToolJobKey) -> Result<CancellationToken, ToolWorkerError> {
        self.submit(ToolRequest::new(key, ToolOperation::Test))
    }

    #[cfg(test)]
    fn recv_event_timeout(&self, timeout: Duration) -> Option<ToolEvent> {
        if let Ok(event) = self.progress_receiver.try_recv() {
            return Some(event);
        }
        if let Ok(event) = self.terminal_receiver.try_recv() {
            return Some(event);
        }
        crossbeam_channel::select! {
            recv(self.progress_receiver) -> msg => msg.ok(),
            recv(self.terminal_receiver) -> msg => msg.ok(),
            default(timeout) => None,
        }
    }

    #[cfg(test)]
    fn spawn_password_test_worker(source: PathBuf) -> Result<Self, ToolWorkerError> {
        Self::spawn_with_executor(move |request| match request.password_for(&source) {
            None => ExecutionResult::PasswordRequired {
                source: source.clone(),
                wrong_password: false,
            },
            Some("good") => ExecutionResult::Completed(ToolOutcome::Test),
            Some(_) => ExecutionResult::PasswordRequired {
                source: source.clone(),
                wrong_password: true,
            },
        })
    }
}

impl ToolService for ToolWorker {
    fn submit(&self, request: ToolRequest) -> Result<CancellationToken, ToolWorkerError> {
        Self::submit(self, request)
    }

    fn provide_password(
        &self,
        key: ToolJobKey,
        source: PathBuf,
        password: SecretPassword,
    ) -> Result<(), ToolWorkerError> {
        Self::provide_password(self, key, source, password)
    }

    fn cancel(&self, key: ToolJobKey, cancellation: &CancellationToken) {
        Self::cancel(self, key, cancellation);
    }

    fn try_recv_event(&self) -> Option<ToolEvent> {
        Self::try_recv_event(self)
    }

    fn request_shutdown(&mut self) {
        Self::request_shutdown(self);
    }

    fn shutdown_until(&mut self, deadline: Instant) -> Result<(), ToolWorkerError> {
        Self::shutdown_until(self, deadline)
    }

    #[cfg(test)]
    fn shutdown(&mut self) -> Result<(), ToolWorkerError> {
        Self::shutdown(self)
    }
}

impl Drop for ToolWorker {
    fn drop(&mut self) {
        let wait_timeout = if self.shutdown_timed_out {
            SHUTDOWN_RETRY_TIMEOUT
        } else {
            SHUTDOWN_TIMEOUT
        };
        if let Err(error) = self.shutdown_until(Instant::now() + wait_timeout) {
            tracing::warn!(
                worker = "barepdf-tools",
                timeout_ms = wait_timeout.as_millis(),
                %error,
                "Tool worker did not stop cleanly on drop; thread may remain detached"
            );
        }
    }
}

type ToolWorkerFactory = Box<dyn FnMut() -> Result<ToolWorker, ToolWorkerError> + Send>;

struct LazyToolState {
    worker: Option<ToolWorker>,
    factory: ToolWorkerFactory,
}

/// Lazily spawns [`ToolWorker`] on the first submitted job and automatically spawns a fresh
/// worker on the next job if the previous worker panicked.
pub(crate) struct LazyToolWorker {
    state: Mutex<LazyToolState>,
    shutting_down: AtomicBool,
}

impl Default for LazyToolWorker {
    fn default() -> Self {
        Self::new()
    }
}

impl LazyToolWorker {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::with_factory(Box::new(ToolWorker::spawn))
    }

    fn with_factory(factory: ToolWorkerFactory) -> Self {
        Self {
            state: Mutex::new(LazyToolState {
                worker: None,
                factory,
            }),
            shutting_down: AtomicBool::new(false),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, LazyToolState> {
        // Soundness: callers check/replace a single `Option<ToolWorker>` slot without
        // panicking under the lock; `ToolWorker` panics are isolated on the background thread.
        lock_single_slot(&self.state)
    }
}

impl ToolService for LazyToolWorker {
    fn submit(&self, request: ToolRequest) -> Result<CancellationToken, ToolWorkerError> {
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(ToolWorkerError::Disconnected);
        }
        let mut guard = self.lock_state();
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(ToolWorkerError::Disconnected);
        }
        if guard.worker.as_ref().is_some_and(ToolWorker::is_panicked) {
            guard.worker = None;
        }
        if guard.worker.is_none() {
            let created = (guard.factory)()?;
            guard.worker = Some(created);
        }
        guard
            .worker
            .as_ref()
            .ok_or(ToolWorkerError::Disconnected)?
            .submit(request)
    }

    fn provide_password(
        &self,
        key: ToolJobKey,
        source: PathBuf,
        mut password: SecretPassword,
    ) -> Result<(), ToolWorkerError> {
        let guard = self.lock_state();
        let Some(worker) = guard.worker.as_ref() else {
            password.clear();
            return Err(ToolWorkerError::Disconnected);
        };
        worker.provide_password(key, source, password)
    }

    fn cancel(&self, key: ToolJobKey, cancellation: &CancellationToken) {
        cancellation.cancel();
        let guard = self.lock_state();
        if let Some(worker) = guard.worker.as_ref() {
            worker.cancel(key, cancellation);
        }
    }

    fn try_recv_event(&self) -> Option<ToolEvent> {
        let guard = self.lock_state();
        guard.worker.as_ref().and_then(ToolWorker::try_recv_event)
    }

    fn request_shutdown(&mut self) {
        self.shutting_down.store(true, Ordering::Release);
        let mut guard = self.lock_state();
        if let Some(worker) = guard.worker.as_mut() {
            worker.request_shutdown();
        }
    }

    fn shutdown_until(&mut self, deadline: Instant) -> Result<(), ToolWorkerError> {
        self.shutting_down.store(true, Ordering::Release);
        let mut guard = self.lock_state();
        if let Some(worker) = guard.worker.as_mut() {
            worker.shutdown_until(deadline)
        } else {
            Ok(())
        }
    }

    #[cfg(test)]
    fn shutdown(&mut self) -> Result<(), ToolWorkerError> {
        self.shutting_down.store(true, Ordering::Release);
        let mut guard = self.lock_state();
        if let Some(worker) = guard.worker.as_mut() {
            worker.shutdown()
        } else {
            Ok(())
        }
    }
}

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

fn send_event(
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

struct ToolChannels<'a> {
    progress: &'a Sender<ToolEvent>,
    terminal: &'a Sender<ToolEvent>,
}

#[allow(clippy::too_many_arguments)]
fn worker_loop(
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

fn clear_rejected_password(mut password: SecretPassword) {
    password.clear();
}

fn execute_request(
    request: &mut ToolRequest,
    progress: Option<ProgressCallback<'_>>,
) -> ExecutionResult {
    if request.is_cancelled() {
        return ExecutionResult::Cancelled;
    }
    match execute_request_inner(request, progress) {
        Ok(outcome) if request.is_cancelled() => {
            drop(outcome);
            ExecutionResult::Cancelled
        }
        Ok(outcome) => ExecutionResult::Completed(outcome),
        Err(ToolFailure::PasswordRequired {
            source,
            wrong_password,
        }) => ExecutionResult::PasswordRequired {
            source,
            wrong_password,
        },
        Err(ToolFailure::Cancelled) => ExecutionResult::Cancelled,
        Err(ToolFailure::Failed(message)) => ExecutionResult::Failed(message),
    }
}

#[derive(Debug)]
enum ToolFailure {
    PasswordRequired {
        source: PathBuf,
        wrong_password: bool,
    },
    Cancelled,
    Failed(String),
}

fn run_with_ctx<T>(
    cancellation: &CancellationToken,
    mut progress: Option<ProgressCallback<'_>>,
    op: impl FnOnce(OperationContext<'_>) -> Result<T, PdfError>,
) -> Result<T, PdfError> {
    let has_progress = progress.is_some();
    let mut forward = |p| {
        if let Some(cb) = progress.as_deref_mut() {
            cb(p);
        }
    };
    let progress_cb: Option<ProgressCallback<'_>> =
        has_progress.then_some(&mut forward as ProgressCallback<'_>);
    op(OperationContext::new(Some(cancellation), progress_cb))
}

fn execute_request_inner(
    request: &ToolRequest,
    progress: Option<ProgressCallback<'_>>,
) -> Result<ToolOutcome, ToolFailure> {
    match request.operation() {
        ToolOperation::Merge { inputs, output } => execute_merge(request, inputs, output, progress),
        ToolOperation::Extract {
            source,
            range,
            output,
        } => execute_extract(request, source, range, output, progress),
        ToolOperation::SplitAll {
            source,
            output_parent,
            base_name,
        } => execute_split_all(request, source, output_parent, base_name, progress),
        ToolOperation::SplitByRanges {
            source,
            range_specs,
            output_parent,
            base_name,
        } => execute_split_ranges(
            request,
            source,
            range_specs,
            output_parent,
            base_name,
            progress,
        ),
        ToolOperation::ImagesToPdf {
            image_paths,
            output,
            sizing,
        } => execute_images_to_pdf(request, image_paths, output, *sizing, progress),
        ToolOperation::Delete {
            source,
            range,
            output,
        } => execute_delete(request, source, range, output, progress),
        ToolOperation::Rotate {
            source,
            range,
            rotation,
            output,
        } => execute_rotate(request, source, range, *rotation, output, progress),
        ToolOperation::Convert {
            source,
            output_parent,
            range,
            format,
            dpi,
        } => execute_convert(
            request,
            source,
            output_parent,
            range,
            *format,
            *dpi,
            progress,
        ),
        ToolOperation::Crop {
            source,
            crops,
            output,
        } => execute_crop(request, source, crops, output, progress),
        ToolOperation::Reorder {
            source,
            new_order,
            output,
        } => execute_reorder(request, source, new_order, output, progress),
        ToolOperation::Compress {
            source,
            mode,
            output,
        } => execute_compress(request, source, *mode, output, progress),
        #[cfg(test)]
        ToolOperation::Test => Ok(ToolOutcome::Test),
    }
}

fn execute_merge(
    request: &ToolRequest,
    inputs: &[PathBuf],
    output: &Path,
    progress: Option<ProgressCallback<'_>>,
) -> Result<ToolOutcome, ToolFailure> {
    let backend = new_backend()?;
    for source in inputs {
        preflight(&backend, source, request.password_for(source))?;
        check_cancel(request)?;
    }
    let staged = tempfile::NamedTempFile::new_in(parent_directory(output))
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))?;
    let entries = inputs
        .iter()
        .map(|source| PdfOperationInput::new(source, request.password_for(source)))
        .collect::<Vec<_>>();
    run_with_ctx(&request.cancellation(), progress, |ctx| {
        PdfOperations::merge_files_with_context(&entries, staged.path(), ctx)
    })
    .map_err(|error| operation_error(inputs.first().map(PathBuf::as_path), error))?;
    check_cancel(request)?;
    persist_file(staged, output)?;
    Ok(ToolOutcome::Pdf {
        output: output.to_path_buf(),
    })
}

fn execute_extract(
    request: &ToolRequest,
    source: &Path,
    range: &str,
    output: &Path,
    progress: Option<ProgressCallback<'_>>,
) -> Result<ToolOutcome, ToolFailure> {
    let backend = new_backend()?;
    let page_count = preflight(&backend, source, request.password_for(source))?;
    let pages = PageRangeSelection::parse(range, page_count)
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))?;
    let staged = tempfile::NamedTempFile::new_in(parent_directory(output))
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))?;
    run_with_ctx(&request.cancellation(), progress, |ctx| {
        PdfOperations::extract_pages_with_context(
            source,
            &pages,
            staged.path(),
            request.password_for(source),
            ctx,
        )
    })
    .map_err(|error| operation_error(Some(source), error))?;
    check_cancel(request)?;
    persist_file(staged, output)?;
    Ok(ToolOutcome::Pdf {
        output: output.to_path_buf(),
    })
}

fn execute_split_all(
    request: &ToolRequest,
    source: &Path,
    output_parent: &Path,
    base_name: &str,
    progress: Option<ProgressCallback<'_>>,
) -> Result<ToolOutcome, ToolFailure> {
    let backend = new_backend()?;
    preflight(&backend, source, request.password_for(source))?;
    let staging = tempfile::Builder::new()
        .prefix(".barepdf-split-")
        .tempdir_in(output_parent)
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))?;
    let paths = run_with_ctx(&request.cancellation(), progress, |ctx| {
        PdfOperations::split_into_single_pages_with_context(
            source,
            staging.path(),
            base_name,
            request.password_for(source),
            ctx,
        )
    })
    .map_err(|error| operation_error(Some(source), error))?;
    check_cancel(request)?;
    let output_directory = move_staging_to_unique_dir(staging, output_parent, base_name)?;
    Ok(ToolOutcome::Split {
        output_directory,
        file_count: paths.len(),
    })
}

fn execute_split_ranges(
    request: &ToolRequest,
    source: &Path,
    range_specs: &[String],
    output_parent: &Path,
    base_name: &str,
    progress: Option<ProgressCallback<'_>>,
) -> Result<ToolOutcome, ToolFailure> {
    let backend = new_backend()?;
    preflight(&backend, source, request.password_for(source))?;
    let staging = tempfile::Builder::new()
        .prefix(".barepdf-split-ranges-")
        .tempdir_in(output_parent)
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))?;
    let spec_refs = range_specs.iter().map(String::as_str).collect::<Vec<_>>();
    let paths = run_with_ctx(&request.cancellation(), progress, |ctx| {
        PdfOperations::split_by_ranges_with_context(
            source,
            &spec_refs,
            staging.path(),
            base_name,
            request.password_for(source),
            ctx,
        )
    })
    .map_err(|error| operation_error(Some(source), error))?;
    check_cancel(request)?;
    let output_directory = move_staging_to_unique_dir(staging, output_parent, base_name)?;
    Ok(ToolOutcome::Split {
        output_directory,
        file_count: paths.len(),
    })
}

fn execute_images_to_pdf(
    request: &ToolRequest,
    image_paths: &[PathBuf],
    output: &Path,
    sizing: ImagePageSizing,
    progress: Option<ProgressCallback<'_>>,
) -> Result<ToolOutcome, ToolFailure> {
    check_cancel(request)?;
    let staged = tempfile::NamedTempFile::new_in(parent_directory(output))
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))?;
    let decoder = PlatformImageDecoder;
    run_with_ctx(&request.cancellation(), progress, |ctx| {
        PdfOperations::images_to_pdf_with_context(
            image_paths,
            staged.path(),
            sizing,
            Some(&decoder),
            ctx,
        )
    })
    .map_err(|error| operation_error(image_paths.first().map(PathBuf::as_path), error))?;
    check_cancel(request)?;
    persist_file(staged, output)?;
    Ok(ToolOutcome::Pdf {
        output: output.to_path_buf(),
    })
}

fn execute_delete(
    request: &ToolRequest,
    source: &Path,
    range: &str,
    output: &Path,
    progress: Option<ProgressCallback<'_>>,
) -> Result<ToolOutcome, ToolFailure> {
    let backend = new_backend()?;
    let page_count = preflight(&backend, source, request.password_for(source))?;
    let pages = PageRangeSelection::parse(range, page_count)
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))?;
    let staged = tempfile::NamedTempFile::new_in(parent_directory(output))
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))?;
    run_with_ctx(&request.cancellation(), progress, |ctx| {
        PdfOperations::delete_pages_with_context(
            source,
            &pages,
            staged.path(),
            request.password_for(source),
            ctx,
        )
    })
    .map_err(|error| operation_error(Some(source), error))?;
    check_cancel(request)?;
    persist_file(staged, output)?;
    Ok(ToolOutcome::Pdf {
        output: output.to_path_buf(),
    })
}

fn execute_rotate(
    request: &ToolRequest,
    source: &Path,
    range: &str,
    rotation: Rotation,
    output: &Path,
    progress: Option<ProgressCallback<'_>>,
) -> Result<ToolOutcome, ToolFailure> {
    let backend = new_backend()?;
    let page_count = preflight(&backend, source, request.password_for(source))?;
    let pages = parse_pages_or_all(range, page_count)?;
    let rotations = pages
        .into_iter()
        .map(|page| (page, rotation))
        .collect::<Vec<_>>();
    let staged = tempfile::NamedTempFile::new_in(parent_directory(output))
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))?;
    run_with_ctx(&request.cancellation(), progress, |ctx| {
        PdfOperations::rotate_pages_with_context(
            source,
            &rotations,
            staged.path(),
            request.password_for(source),
            ctx,
        )
    })
    .map_err(|error| operation_error(Some(source), error))?;
    check_cancel(request)?;
    persist_file(staged, output)?;
    Ok(ToolOutcome::Pdf {
        output: output.to_path_buf(),
    })
}

fn execute_convert(
    request: &ToolRequest,
    source: &Path,
    output_parent: &Path,
    range: &str,
    format: ConversionFormat,
    dpi: ConversionDpi,
    progress: Option<ProgressCallback<'_>>,
) -> Result<ToolOutcome, ToolFailure> {
    let backend = new_backend()?;
    let page_count = preflight(&backend, source, request.password_for(source))?;
    let pages = parse_pages_or_all(range, page_count)?;
    let mut conversion = ConversionRequest::new(
        source.to_path_buf(),
        output_parent.to_path_buf(),
        pages,
        format,
    )
    .with_dpi(dpi)
    .with_cancellation(request.cancellation());
    if let Some(password) = request.password_for(source) {
        conversion = conversion.with_password(JobPassword::new(password.to_owned()));
    }
    convert_pdf_with_progress(&backend, Some(&PlatformImageEncoder), conversion, progress)
        .map(ToolOutcome::Conversion)
        .map_err(|error| match error {
            barepdf_pdf::conversion::ConversionError::Pdf(pdf_error) => {
                operation_error(Some(source), pdf_error)
            }
            barepdf_pdf::conversion::ConversionError::OcrNotSupported { pages } => {
                operation_error(Some(source), PdfError::OcrNotSupported { pages })
            }
            barepdf_pdf::conversion::ConversionError::Cancelled => ToolFailure::Cancelled,
            other => ToolFailure::Failed(format_error_with_source(&other)),
        })
}

fn execute_crop(
    request: &ToolRequest,
    source: &Path,
    crops: &[barepdf_core::PageCropRect],
    output: &Path,
    progress: Option<ProgressCallback<'_>>,
) -> Result<ToolOutcome, ToolFailure> {
    let backend = new_backend()?;
    preflight(&backend, source, request.password_for(source))?;
    let staged = tempfile::NamedTempFile::new_in(parent_directory(output))
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))?;
    run_with_ctx(&request.cancellation(), progress, |ctx| {
        PdfOperations::crop_pages_with_context(
            source,
            crops,
            staged.path(),
            request.password_for(source),
            ctx,
        )
    })
    .map_err(|error| operation_error(Some(source), error))?;
    check_cancel(request)?;
    persist_file(staged, output)?;
    Ok(ToolOutcome::Pdf {
        output: output.to_path_buf(),
    })
}

fn execute_reorder(
    request: &ToolRequest,
    source: &Path,
    new_order: &[PageIndex],
    output: &Path,
    progress: Option<ProgressCallback<'_>>,
) -> Result<ToolOutcome, ToolFailure> {
    let backend = new_backend()?;
    preflight(&backend, source, request.password_for(source))?;
    let staged = tempfile::NamedTempFile::new_in(parent_directory(output))
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))?;
    run_with_ctx(&request.cancellation(), progress, |ctx| {
        PdfOperations::reorder_pages_with_context(
            source,
            new_order,
            staged.path(),
            request.password_for(source),
            ctx,
        )
    })
    .map_err(|error| operation_error(Some(source), error))?;
    check_cancel(request)?;
    persist_file(staged, output)?;
    Ok(ToolOutcome::Pdf {
        output: output.to_path_buf(),
    })
}

fn execute_compress(
    request: &ToolRequest,
    source: &Path,
    mode: CompressionMode,
    output: &Path,
    progress: Option<ProgressCallback<'_>>,
) -> Result<ToolOutcome, ToolFailure> {
    let backend = new_backend()?;
    preflight(&backend, source, request.password_for(source))?;
    check_cancel(request)?;
    let staged = tempfile::NamedTempFile::new_in(parent_directory(output))
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))?;
    let report = run_with_ctx(&request.cancellation(), progress, |ctx| {
        PdfOperations::compress_pdf_with_context(
            source,
            mode,
            staged.path(),
            request.password_for(source),
            ctx,
        )
    })
    .map_err(|error| operation_error(Some(source), error))?;
    check_cancel(request)?;
    persist_file(staged, output)?;
    Ok(ToolOutcome::Compress {
        output: output.to_path_buf(),
        report,
    })
}

fn new_backend() -> Result<PdfiumEngine, ToolFailure> {
    PdfiumEngine::new().map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))
}

fn preflight(
    backend: &dyn PdfBackend,
    source: &Path,
    password: Option<&str>,
) -> Result<PageCount, ToolFailure> {
    backend
        .open_path(source, password)
        .and_then(|document| document.page_count())
        .map_err(|error| operation_error(Some(source), error))
}

fn operation_error(source: Option<&Path>, error: PdfError) -> ToolFailure {
    match error {
        PdfError::Cancelled => ToolFailure::Cancelled,
        PdfError::PasswordRequired => ToolFailure::PasswordRequired {
            source: source.map_or_else(PathBuf::new, Path::to_path_buf),
            wrong_password: false,
        },
        PdfError::IncorrectPassword => ToolFailure::PasswordRequired {
            source: source.map_or_else(PathBuf::new, Path::to_path_buf),
            wrong_password: true,
        },
        PdfError::OcrNotSupported { pages } => {
            ToolFailure::Failed(format_ocr_not_supported_message(&pages))
        }
        other => ToolFailure::Failed(format_error_with_source(&other)),
    }
}

fn format_ocr_not_supported_message(pages: &[PageIndex]) -> String {
    if pages.is_empty() {
        return "Selected pages contain no embedded text; OCR conversion is not supported for scanned PDFs.".to_owned();
    }
    let page_list = pages
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "No embedded text found on page(s) {page_list}. OCR conversion is not supported for scanned PDFs."
    )
}

fn check_cancel(request: &ToolRequest) -> Result<(), ToolFailure> {
    if request.is_cancelled() {
        Err(ToolFailure::Cancelled)
    } else {
        Ok(())
    }
}

fn parse_pages_or_all(range: &str, page_count: PageCount) -> Result<Vec<PageIndex>, ToolFailure> {
    if range.trim().is_empty() || matches!(range.trim(), "all" | "*") {
        (0..page_count.get())
            .map(PageIndex::try_from_raw)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))
    } else {
        PageRangeSelection::parse(range, page_count)
            .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))
    }
}

fn parent_directory(path: &Path) -> &Path {
    path.parent().unwrap_or_else(|| Path::new("."))
}

fn persist_file(staged: tempfile::NamedTempFile, output: &Path) -> Result<(), ToolFailure> {
    staged
        .persist_noclobber(output)
        .map(|_| ())
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error.error)))
}

fn rollback_moved_entries(moved: Vec<(PathBuf, PathBuf)>, candidate: &Path) {
    for (dst, src) in moved.into_iter().rev() {
        if let Err(error) = std::fs::rename(&dst, &src) {
            tracing::warn!(
                error = %crate::diagnostics::redact_sensitive_info(&error.to_string()),
                "Failed to roll back moved split file"
            );
        }
    }
    if let Err(error) = std::fs::remove_dir(candidate) {
        tracing::warn!(
            error = %crate::diagnostics::redact_sensitive_info(&error.to_string()),
            "Failed to remove split output directory during rollback"
        );
    }
}

fn move_staging_to_unique_dir(
    staging: tempfile::TempDir,
    parent: &Path,
    base_name: &str,
) -> Result<PathBuf, ToolFailure> {
    for suffix in 1..=10_000_u32 {
        let name = if suffix == 1 {
            format!("{base_name}_pages")
        } else {
            format!("{base_name}_pages_{suffix}")
        };
        let candidate = parent.join(name);
        // Atomically claim the destination directory name so neither empty nor
        // non-empty existing directories can be overwritten.
        match std::fs::create_dir(&candidate) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(ToolFailure::Failed(format_error_with_source(&error))),
        }
        let entries = match std::fs::read_dir(staging.path()) {
            Ok(entries) => entries,
            Err(error) => {
                if let Err(rm_err) = std::fs::remove_dir(&candidate) {
                    tracing::warn!(
                        error = %crate::diagnostics::redact_sensitive_info(&rm_err.to_string()),
                        "Failed to remove empty split output directory after read_dir failure"
                    );
                }
                return Err(ToolFailure::Failed(format_error_with_source(&error)));
            }
        };
        let mut moved = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    rollback_moved_entries(moved, &candidate);
                    return Err(ToolFailure::Failed(format_error_with_source(&error)));
                }
            };
            let src = entry.path();
            let dst = candidate.join(entry.file_name());
            if let Err(error) = std::fs::rename(&src, &dst) {
                rollback_moved_entries(moved, &candidate);
                return Err(ToolFailure::Failed(format_error_with_source(&error)));
            }
            moved.push((dst, src));
        }
        if let Err(error) = staging.close() {
            tracing::warn!(
                error = %crate::diagnostics::redact_sensitive_info(&error.to_string()),
                "Failed to remove split staging directory"
            );
        }
        return Ok(candidate);
    }
    Err(ToolFailure::Failed(
        "could not allocate a unique split output directory".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::{
        operation_error, persist_file, ExecutionResult, LazyToolWorker, PageIndex, PdfError,
        SecretPassword, ToolEvent, ToolFailure, ToolJobKey, ToolOperation, ToolService, ToolWorker,
        ToolWorkerError,
    };
    use barepdf_pdf::PdfOperationStage;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    #[test]
    fn persist_file_never_overwrites_an_existing_destination() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let destination = directory.path().join("output.pdf");
        fs::write(&destination, b"original").expect("existing destination");
        let staged = tempfile::NamedTempFile::new_in(directory.path()).expect("staged file");
        fs::write(staged.path(), b"replacement").expect("staged contents");

        assert!(persist_file(staged, &destination).is_err());
        assert_eq!(
            fs::read(&destination).expect("destination remains"),
            b"original"
        );
    }

    #[test]
    fn worker_allows_only_one_active_or_queued_job() {
        let release = Arc::new(AtomicBool::new(false));
        let worker_release = release.clone();
        let worker = ToolWorker::spawn_with_executor(move |request| {
            while !worker_release.load(Ordering::Acquire) && !request.is_cancelled() {
                std::thread::yield_now();
            }
            ExecutionResult::Cancelled
        })
        .expect("test worker starts");
        let first = ToolJobKey::new(1, 7, 11);
        let second = ToolJobKey::new(2, 7, 11);

        let cancellation = worker.submit_test_job(first).expect("first job queues");
        assert!(matches!(
            worker.submit_test_job(second),
            Err(ToolWorkerError::Busy)
        ));

        cancellation.cancel();
        release.store(true, Ordering::Release);
        assert!(matches!(
            worker.recv_event_timeout(Duration::from_secs(1)),
            Some(ToolEvent::Cancelled { key }) if key == first
        ));
    }

    #[test]
    fn password_is_redacted_and_zeroized_when_cleared() {
        let mut password = SecretPassword::new("not-for-logs".to_owned());

        assert_eq!(format!("{password:?}"), "SecretPassword([REDACTED])");
        password.clear();
        assert!(password.bytes_for_test().iter().all(|byte| *byte == 0));
    }

    #[test]
    fn job_key_rejects_stale_generation_and_source_tokens() {
        let key = ToolJobKey::new(3, 19, 23);

        assert!(key.is_current(19, 23));
        assert!(!key.is_current(20, 23));
        assert!(!key.is_current(19, 24));
    }

    #[test]
    fn password_retry_stays_on_the_same_job_and_source() {
        let worker = ToolWorker::spawn_password_test_worker(PathBuf::from("protected.pdf"))
            .expect("test worker starts");
        let key = ToolJobKey::new(4, 29, 31);
        worker.submit_test_job(key).expect("job queues");
        assert!(matches!(
            worker.recv_event_timeout(Duration::from_secs(1)),
            Some(ToolEvent::PasswordRequired { key: event_key, ref source, wrong_password: false })
                if event_key == key && source == &PathBuf::from("protected.pdf")
        ));

        worker
            .provide_password(
                key,
                PathBuf::from("other.pdf"),
                SecretPassword::new("wrong-target".to_owned()),
            )
            .expect("response command queues");
        assert!(matches!(
            worker.recv_event_timeout(Duration::from_secs(1)),
            Some(ToolEvent::PasswordRequired { key: event_key, ref source, wrong_password: false })
                if event_key == key && source == &PathBuf::from("protected.pdf")
        ));

        worker
            .provide_password(
                key,
                PathBuf::from("protected.pdf"),
                SecretPassword::new("bad".to_owned()),
            )
            .expect("password command queues");
        assert!(matches!(
            worker.recv_event_timeout(Duration::from_secs(1)),
            Some(ToolEvent::PasswordRequired { key: event_key, ref source, wrong_password: true })
                if event_key == key && source == &PathBuf::from("protected.pdf")
        ));
    }

    #[test]
    fn tool_request_replaces_and_zeroizes_passwords_per_source() {
        let key = ToolJobKey::new(7, 1, 1);
        let mut request = super::ToolRequest::new(key, super::ToolOperation::Test);
        let source = PathBuf::from("secret.pdf");

        request.replace_password(source.clone(), SecretPassword::new("first-pass".to_owned()));
        assert_eq!(request.password_for(&source), Some("first-pass"));

        request.replace_password(
            source.clone(),
            SecretPassword::new("second-pass".to_owned()),
        );
        assert_eq!(request.password_for(&source), Some("second-pass"));

        request.clear_password_for(&source);
        assert_eq!(request.password_for(&source), None);

        request.replace_password(source.clone(), SecretPassword::new("third-pass".to_owned()));
        request.clear_passwords();
        assert_eq!(request.password_for(&source), None);
    }

    #[test]
    fn panic_in_executor_fails_fast_and_lazy_worker_spawns_fresh_worker_for_next_job() {
        use std::sync::atomic::AtomicUsize;

        let counter = Arc::new(AtomicUsize::new(0));
        let worker_counter = counter.clone();
        let worker = ToolWorker::spawn_with_executor(move |_request| {
            let attempt = worker_counter.fetch_add(1, Ordering::SeqCst);
            assert_ne!(attempt, 0, "intentional tool worker panic");
            ExecutionResult::Completed(super::ToolOutcome::Test)
        })
        .expect("test worker starts");

        let first = ToolJobKey::new(101, 1, 1);
        let _ = worker.submit_test_job(first).expect("first job queues");
        let event = worker
            .recv_event_timeout(Duration::from_secs(1))
            .expect("event received");
        assert!(matches!(
            event,
            ToolEvent::Failed { key, ref message }
                if key == first && message.contains("panicked")
        ));

        while !worker.is_panicked() {
            std::thread::yield_now();
        }
        let second = ToolJobKey::new(102, 1, 1);
        assert!(matches!(
            worker.submit_test_job(second),
            Err(ToolWorkerError::Panicked)
        ));

        // LazyToolWorker spawns on first submit and replaces a panicked worker on the next job.
        let lazy_counter = Arc::new(AtomicUsize::new(0));
        let lazy_factory_counter = lazy_counter.clone();
        let mut lazy = LazyToolWorker::with_factory(Box::new(move || {
            let worker_counter = lazy_factory_counter.clone();
            ToolWorker::spawn_with_executor(move |_request| {
                let attempt = worker_counter.fetch_add(1, Ordering::SeqCst);
                assert_ne!(attempt, 0, "intentional lazy tool worker panic");
                ExecutionResult::Completed(super::ToolOutcome::Test)
            })
        }));

        let k1 = ToolJobKey::new(103, 1, 1);
        let _ = lazy
            .submit(super::ToolRequest::new(k1, ToolOperation::Test))
            .expect("first lazy job submits");
        let mut ev1 = None;
        for _ in 0..100 {
            if let Some(ev) = lazy.try_recv_event() {
                ev1 = Some(ev);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(matches!(
            ev1,
            Some(ToolEvent::Failed { key, ref message })
                if key == k1 && message.contains("panicked")
        ));

        let k2 = ToolJobKey::new(104, 1, 1);
        let _ = lazy
            .submit(super::ToolRequest::new(k2, ToolOperation::Test))
            .expect("second lazy job respawns fresh worker");
        let mut ev2 = None;
        for _ in 0..100 {
            if let Some(ev) = lazy.try_recv_event() {
                ev2 = Some(ev);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(matches!(
            ev2,
            Some(ToolEvent::Completed { key, .. }) if key == k2
        ));
        assert!(lazy
            .shutdown_until(Instant::now() + Duration::from_millis(250))
            .is_ok());
    }

    #[test]
    fn shutdown_does_not_deadlock_when_event_channel_is_unconsumed() {
        let worker = ToolWorker::spawn_with_executor(|_request| {
            ExecutionResult::Completed(super::ToolOutcome::Test)
        })
        .expect("test worker starts");

        let key = ToolJobKey::new(201, 1, 1);
        let _ = worker.submit_test_job(key).expect("job queues");
        // We do NOT drain the event here; immediately shut down
        let mut worker = worker;
        assert!(worker.shutdown().is_ok());
    }

    #[test]
    fn send_event_unblocks_immediately_on_shutdown_when_channel_is_full() {
        let (event_tx, _event_rx) = super::bounded(1);
        let (shutdown_tx, shutdown_rx) = super::bounded(1);
        let shutdown = Arc::new(AtomicBool::new(false));
        let key = ToolJobKey::new(202, 1, 1);
        event_tx
            .try_send(ToolEvent::Cancelled { key })
            .expect("channel fills to capacity");

        let sender_shutdown = shutdown.clone();
        let started = std::time::Instant::now();
        let handle = std::thread::spawn(move || {
            super::send_event(
                &event_tx,
                ToolEvent::Cancelled { key },
                &sender_shutdown,
                &shutdown_rx,
            )
        });
        std::thread::sleep(Duration::from_millis(5));
        shutdown.store(true, Ordering::Release);
        drop(shutdown_tx);
        let result = handle.join().expect("sender thread joins cleanly");
        assert!(result.is_err());
        assert!(
            started.elapsed() < Duration::from_millis(50),
            "send_event took {:?} on full channel shutdown",
            started.elapsed()
        );
    }

    #[test]
    fn shutdown_unblocks_worker_when_event_channel_is_full() {
        use std::sync::atomic::AtomicUsize;

        let executed = Arc::new(AtomicUsize::new(0));
        let worker_executed = executed.clone();
        let mut worker = ToolWorker::spawn_with_executor(move |_request| {
            worker_executed.fetch_add(1, Ordering::AcqRel);
            ExecutionResult::Completed(super::ToolOutcome::Test)
        })
        .expect("test worker starts");

        for seq in 1..=(super::EVENT_CAPACITY as u64 + 1) {
            let key = ToolJobKey::new(300 + seq, 1, 1);
            loop {
                match worker.submit_test_job(key) {
                    Ok(_) => break,
                    Err(ToolWorkerError::Busy) => std::thread::yield_now(),
                    Err(err) => panic!("unexpected submit error: {err}"),
                }
            }
            let seq_usize = usize::try_from(seq).expect("seq fits in usize");
            while worker.terminal_receiver.len() < seq_usize.min(super::EVENT_CAPACITY) {
                std::thread::yield_now();
            }
        }
        while executed.load(Ordering::Acquire) <= super::EVENT_CAPACITY {
            std::thread::yield_now();
        }
        std::thread::sleep(Duration::from_millis(5));

        let started = std::time::Instant::now();
        assert!(worker.shutdown().is_ok());
        assert!(
            started.elapsed() < Duration::from_millis(50),
            "ToolWorker::shutdown took {:?} when event channel was full",
            started.elapsed()
        );
    }

    #[test]
    fn tool_operation_supports_crop_and_reorder() {
        use barepdf_core::{CompressionMode, PageCropRect, PageIndex};
        let crop_op = ToolOperation::Crop {
            source: PathBuf::from("in.pdf"),
            crops: vec![PageCropRect {
                page_index: PageIndex::zero(),
                left: 10.0,
                bottom: 10.0,
                right: 100.0,
                top: 100.0,
            }],
            output: PathBuf::from("crop.pdf"),
        };
        assert!(matches!(crop_op, ToolOperation::Crop { .. }));

        let reorder_op = ToolOperation::Reorder {
            source: PathBuf::from("in.pdf"),
            new_order: vec![
                PageIndex::try_from_raw(1).expect("valid page index"),
                PageIndex::zero(),
            ],
            output: PathBuf::from("reorder.pdf"),
        };
        assert!(matches!(reorder_op, ToolOperation::Reorder { .. }));

        let compress_op = ToolOperation::Compress {
            source: PathBuf::from("in.pdf"),
            mode: CompressionMode::Balanced,
            output: PathBuf::from("compressed.pdf"),
        };
        assert!(matches!(compress_op, ToolOperation::Compress { .. }));
    }

    #[test]
    fn progress_event_reports_key_and_is_not_terminal() {
        let key = ToolJobKey::new(9, 2, 5);
        let progress = ToolEvent::Progress {
            key,
            stage: PdfOperationStage::ProcessingPage,
            current: 2,
            total: 4,
            detail: "page 2/4".into(),
        };
        assert_eq!(progress.key(), key);
        assert!(!progress.is_terminal());

        let password_required = ToolEvent::PasswordRequired {
            key,
            source: PathBuf::from("locked.pdf"),
            wrong_password: false,
        };
        assert!(!password_required.is_terminal());

        assert!(ToolEvent::Completed {
            key,
            outcome: super::ToolOutcome::Test,
        }
        .is_terminal());
        assert!(ToolEvent::Cancelled { key }.is_terminal());
        assert!(ToolEvent::Failed {
            key,
            message: "boom".into(),
        }
        .is_terminal());
    }

    #[test]
    fn worker_streams_progress_events_and_completes() {
        let worker = ToolWorker::spawn_with_progress_executor(|_request, mut progress| {
            if let Some(cb) = progress.as_mut() {
                cb(super::PdfOperationProgress {
                    stage: PdfOperationStage::Preparing,
                    current: 0,
                    total: 2,
                    detail: "preparing".into(),
                });
                cb(super::PdfOperationProgress {
                    stage: PdfOperationStage::ProcessingPage,
                    current: 1,
                    total: 2,
                    detail: "page 1".into(),
                });
                cb(super::PdfOperationProgress {
                    stage: PdfOperationStage::ProcessingPage,
                    current: 2,
                    total: 2,
                    detail: "page 2".into(),
                });
                cb(super::PdfOperationProgress {
                    stage: PdfOperationStage::Finalizing,
                    current: 2,
                    total: 2,
                    detail: "done".into(),
                });
            }
            ExecutionResult::Completed(super::ToolOutcome::Test)
        })
        .expect("test worker starts");

        let key = ToolJobKey::new(42, 1, 1);
        worker.submit_test_job(key).expect("job queues");

        let mut received = Vec::new();
        loop {
            let event = worker
                .recv_event_timeout(Duration::from_secs(1))
                .expect("expected worker event");
            let terminal = event.is_terminal();
            received.push(event);
            if terminal {
                break;
            }
        }

        assert_eq!(received.len(), 5);
        assert!(matches!(
            &received[0],
            ToolEvent::Progress {
                key: k,
                stage: PdfOperationStage::Preparing,
                current: 0,
                total: 2,
                detail,
            } if *k == key && detail == "preparing"
        ));
        assert!(matches!(
            &received[1],
            ToolEvent::Progress {
                stage: PdfOperationStage::ProcessingPage,
                current: 1,
                total: 2,
                ..
            }
        ));
        assert!(matches!(
            &received[2],
            ToolEvent::Progress {
                stage: PdfOperationStage::ProcessingPage,
                current: 2,
                total: 2,
                ..
            }
        ));
        assert!(matches!(
            &received[3],
            ToolEvent::Progress {
                stage: PdfOperationStage::Finalizing,
                current: 2,
                total: 2,
                ..
            }
        ));
        assert!(matches!(
            &received[4],
            ToolEvent::Completed { key: k, .. } if *k == key
        ));
    }

    #[test]
    fn progress_burst_never_blocks_and_preserves_terminal_event() {
        let worker = ToolWorker::spawn_with_progress_executor(|_request, mut progress| {
            if let Some(cb) = progress.as_mut() {
                let total_steps =
                    u32::try_from(super::EVENT_CAPACITY * 4).expect("event capacity fits in u32");
                for step in 1..=total_steps {
                    cb(super::PdfOperationProgress {
                        stage: PdfOperationStage::ProcessingPage,
                        current: step,
                        total: total_steps,
                        detail: format!("step {step}"),
                    });
                }
            }
            ExecutionResult::Completed(super::ToolOutcome::Test)
        })
        .expect("test worker starts");

        let key = ToolJobKey::new(77, 1, 1);
        worker.submit_test_job(key).expect("job queues");

        // Wait briefly without draining to ensure the burst doesn't deadlock or drop Completed.
        std::thread::sleep(Duration::from_millis(50));

        let mut progress_count = 0usize;
        let mut saw_completed = false;
        while let Some(event) = worker.recv_event_timeout(Duration::from_millis(200)) {
            match event {
                ToolEvent::Progress { key: k, .. } => {
                    assert_eq!(k, key);
                    progress_count += 1;
                }
                ToolEvent::Completed { key: k, .. } => {
                    assert_eq!(k, key);
                    saw_completed = true;
                    break;
                }
                other => panic!("unexpected event: {other:?}"),
            }
        }

        assert!(progress_count > 0 && progress_count < super::EVENT_CAPACITY);
        assert!(saw_completed);
    }

    #[test]
    fn cancelling_200_page_tool_operation_completes_under_100_ms_with_no_tmp_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let source = dir.path().join("synthetic_200.pdf");
        let output = dir.path().join("merged_out.pdf");

        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.4\n");
        let mut offsets = Vec::with_capacity(203);
        offsets.push(0_usize);
        offsets.push(pdf.len());
        pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
        offsets.push(pdf.len());
        let kids = (3..=202)
            .map(|id| format!("{id} 0 R"))
            .collect::<Vec<_>>()
            .join(" ");
        pdf.extend_from_slice(
            format!("2 0 obj\n<< /Type /Pages /Count 200 /Kids [ {kids} ] >>\nendobj\n").as_bytes(),
        );
        for id in 3..=202 {
            offsets.push(pdf.len());
            pdf.extend_from_slice(
                format!(
                    "{id} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>\nendobj\n"
                )
                .as_bytes(),
            );
        }
        let xref_pos = pdf.len();
        pdf.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes(),
        );
        for off in offsets.iter().skip(1) {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
                offsets.len()
            )
            .as_bytes(),
        );
        std::fs::write(&source, pdf).expect("write 200-page PDF");

        let worker = ToolWorker::spawn().expect("tool worker spawns");
        let key = ToolJobKey::new(900, 1, 1);
        let token = worker
            .submit(super::ToolRequest::new(
                key,
                ToolOperation::Merge {
                    inputs: vec![source.clone(), source],
                    output: output.clone(),
                },
            ))
            .expect("submit 200-page merge");

        let mut saw_progress = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(ToolEvent::Progress {
                stage: PdfOperationStage::ProcessingPage,
                ..
            }) = worker.recv_event_timeout(Duration::from_millis(20))
            {
                saw_progress = true;
                break;
            }
        }
        assert!(saw_progress, "expected merge to reach page processing");

        let cancel_started = Instant::now();
        worker.cancel(key, &token);
        let mut saw_cancelled = false;
        while cancel_started.elapsed() < Duration::from_secs(2) {
            if let Some(event) = worker.recv_event_timeout(Duration::from_millis(20)) {
                if matches!(event, ToolEvent::Cancelled { key: k } if k == key) {
                    saw_cancelled = true;
                    break;
                }
            }
        }
        let cancel_elapsed = cancel_started.elapsed();
        assert!(saw_cancelled, "expected ToolEvent::Cancelled");
        assert!(
            cancel_elapsed < Duration::from_millis(100),
            "cancellation took {cancel_elapsed:?} (>= 100 ms SLO)"
        );
        assert!(!output.exists(), "cancelled merge must not create output");
        let tmp_entries: Vec<_> = std::fs::read_dir(dir.path())
            .expect("read temp dir")
            .filter_map(Result::ok)
            .filter(|e| {
                let name = e.file_name();
                let s = name.to_string_lossy();
                s.starts_with(".tmp") || s.ends_with(".tmp")
            })
            .collect();
        assert!(
            tmp_entries.is_empty(),
            "unexpected leftover temp files after cancel: {tmp_entries:?}"
        );
    }

    #[test]
    fn move_staging_to_unique_dir_skips_collision_and_keeps_moved_dir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let existing = dir.path().join("report_pages");
        fs::create_dir(&existing).expect("create colliding non-empty dir");
        fs::write(existing.join("keep.txt"), b"original").expect("seed existing dir");
        let existing_empty = dir.path().join("report_pages_2");
        fs::create_dir(&existing_empty).expect("create colliding empty dir");

        let staging = tempfile::Builder::new()
            .prefix(".barepdf-split-test-")
            .tempdir_in(dir.path())
            .expect("create staging dir");
        fs::write(staging.path().join("page_1.pdf"), b"pdf-data").expect("write staged file");

        let moved = super::move_staging_to_unique_dir(staging, dir.path(), "report")
            .expect("move staging directory");
        assert_eq!(moved, dir.path().join("report_pages_3"));
        assert_eq!(
            fs::read(moved.join("page_1.pdf")).expect("read moved file"),
            b"pdf-data"
        );
        assert_eq!(
            fs::read(existing.join("keep.txt")).expect("existing dir untouched"),
            b"original"
        );
    }

    #[test]
    fn send_event_waits_past_500ms_without_dropping() {
        let (tx, rx) = super::bounded(1);
        let (_shutdown_tx, shutdown_rx) = super::bounded(1);
        let shutdown = Arc::new(AtomicBool::new(false));
        let key1 = ToolJobKey::new(401, 1, 1);
        let key2 = ToolJobKey::new(402, 1, 1);
        tx.try_send(ToolEvent::Cancelled { key: key1 })
            .expect("fill channel");

        let sender_tx = tx.clone();
        let sender_shutdown = shutdown.clone();
        let handle = std::thread::spawn(move || {
            super::send_event(
                &sender_tx,
                ToolEvent::Cancelled { key: key2 },
                &sender_shutdown,
                &shutdown_rx,
            )
        });

        std::thread::sleep(Duration::from_millis(600));
        assert!(matches!(
            rx.try_recv(),
            Ok(ToolEvent::Cancelled { key }) if key == key1
        ));
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(1)),
            Ok(ToolEvent::Cancelled { key }) if key == key2
        ));
        assert!(matches!(handle.join(), Ok(Ok(()))));
    }

    #[test]
    fn full_progress_channel_does_not_drop_terminal_event() {
        let worker = ToolWorker::spawn_with_progress_executor(|request, progress| {
            if let Some(cb) = progress {
                let total_steps =
                    u32::try_from(super::EVENT_CAPACITY * 2).expect("event capacity fits in u32");
                for i in 0..total_steps {
                    cb(barepdf_pdf::PdfOperationProgress {
                        stage: barepdf_pdf::PdfOperationStage::EncodingOutput,
                        current: i,
                        total: total_steps,
                        detail: String::new(),
                    });
                }
            }
            let _ = request;
            ExecutionResult::Completed(super::ToolOutcome::Test)
        })
        .expect("worker starts");

        let key = ToolJobKey::new(501, 1, 1);
        worker.submit_test_job(key).expect("submit job");
        let terminal = worker
            .terminal_receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("terminal event must arrive without dropping");
        assert!(matches!(terminal, ToolEvent::Completed { key: k, .. } if k == key));
        assert_eq!(worker.progress_receiver.len(), super::EVENT_CAPACITY - 1);
    }

    #[test]
    fn operation_error_formats_ocr_not_supported_with_page_numbers() {
        let err = PdfError::OcrNotSupported {
            pages: vec![
                PageIndex::zero(),
                PageIndex::try_from_raw(2).expect("valid page index"),
            ],
        };
        let failure = operation_error(None, err);
        assert!(matches!(
            failure,
            ToolFailure::Failed(message)
                if message.contains("1, 3") && message.contains("OCR")
        ));
    }

    #[test]
    fn tool_operation_size_is_reported() {
        let op_size = std::mem::size_of::<ToolOperation>();
        println!("SIZEOF ToolOperation={op_size}");
        assert!(op_size <= 128, "ToolOperation grew to {op_size} bytes");
    }
}
