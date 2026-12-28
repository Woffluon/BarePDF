mod operations;
mod runner;
mod staging;

#[cfg(test)]
mod tests;

use self::operations::execute_request;
use self::runner::{worker_loop, ToolChannels};
use barepdf_core::SecretPassword;
use barepdf_pdf::conversion::CancellationToken;
use barepdf_pdf::ProgressCallback;
use crossbeam_channel::{bounded, Receiver, RecvTimeoutError, Sender, TryRecvError, TrySendError};
use std::path::PathBuf;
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

pub(super) enum ToolCommand {
    Start(ToolRequest),
    ProvidePassword {
        key: ToolJobKey,
        source: PathBuf,
        password: SecretPassword,
    },
    Cancel(ToolJobKey),
    Shutdown,
}

pub(super) enum ExecutionResult {
    Completed(ToolOutcome),
    PasswordRequired {
        source: PathBuf,
        wrong_password: bool,
    },
    Cancelled,
    Failed(String),
}

pub(super) type ToolExecutor = Box<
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
pub(super) fn lock_single_slot<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(super) fn clear_rejected_password(mut password: SecretPassword) {
    password.clear();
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
