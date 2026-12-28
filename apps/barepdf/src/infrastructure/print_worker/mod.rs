mod spooler;

#[cfg(test)]
#[allow(deprecated)]
mod tests;

use self::spooler::run_job;
use super::format_error_with_source;
use barepdf_core::PdfError;
use barepdf_pdf::{PdfBackend, PdfiumEngine};
use crossbeam_channel::{bounded, Receiver, RecvTimeoutError, Sender, TryRecvError, TrySendError};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const COMMAND_CAPACITY: usize = 1;
const EVENT_CAPACITY: usize = 16;
const SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(250);
const SHUTDOWN_RETRY_TIMEOUT: Duration = Duration::from_secs(1);

pub(crate) use crate::application::ports::{
    PrintJobEvent as PrintEvent, PrintJobRequest as PrintRequest, PrintService,
    PrintServiceError as PrintWorkerError,
};

enum PrintCommand {
    Start(PrintRequest),
    Shutdown,
}

pub(crate) struct PrintWorker {
    command_sender: Option<Sender<PrintCommand>>,
    progress_receiver: Receiver<PrintEvent>,
    terminal_receiver: Receiver<PrintEvent>,
    panicked: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    shutdown_tx: Option<Sender<()>>,
    done_receiver: Receiver<()>,
    handle: Option<JoinHandle<()>>,
    shutdown_timed_out: bool,
}

impl PrintWorker {
    pub(crate) fn spawn() -> Result<Self, PrintWorkerError> {
        Self::spawn_with_factory(PdfiumEngine::new)
    }

    fn spawn_with_factory<B, F>(factory: F) -> Result<Self, PrintWorkerError>
    where
        B: PdfBackend + 'static,
        F: FnMut() -> Result<B, PdfError> + Send + 'static,
    {
        let (command_sender, command_receiver) = bounded(COMMAND_CAPACITY);
        let (progress_sender, progress_receiver) = bounded(EVENT_CAPACITY);
        let (terminal_sender, terminal_receiver) = bounded(EVENT_CAPACITY);
        let (done_sender, done_receiver) = bounded(1);
        let (shutdown_tx, shutdown_rx) = bounded(1);
        let panicked = Arc::new(AtomicBool::new(false));
        let worker_panicked = panicked.clone();
        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_shutdown = shutdown.clone();
        let handle = std::thread::Builder::new()
            .name("barepdf-print".into())
            .spawn(move || {
                worker_loop(
                    factory,
                    &command_receiver,
                    &progress_sender,
                    &terminal_sender,
                    &worker_panicked,
                    &worker_shutdown,
                    &shutdown_rx,
                );
                let _ = done_sender.try_send(());
            })
            .map_err(PrintWorkerError::Spawn)?;
        Ok(Self {
            command_sender: Some(command_sender),
            progress_receiver,
            terminal_receiver,
            panicked,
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

    pub(crate) fn submit(&self, request: PrintRequest) -> Result<(), PrintWorkerError> {
        if self.is_panicked() {
            return Err(PrintWorkerError::Panicked);
        }
        let sender = self
            .command_sender
            .as_ref()
            .ok_or(PrintWorkerError::Disconnected)?;
        sender
            .try_send(PrintCommand::Start(request))
            .map_err(|error| match error {
                TrySendError::Full(_) => PrintWorkerError::Busy,
                TrySendError::Disconnected(_) => {
                    if self.panicked.load(Ordering::Acquire) {
                        PrintWorkerError::Panicked
                    } else {
                        PrintWorkerError::Disconnected
                    }
                }
            })
    }

    pub(crate) fn try_recv_event(&self) -> Option<PrintEvent> {
        match self.terminal_receiver.try_recv() {
            Ok(event) => return Some(event),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => {}
        }
        self.progress_receiver.try_recv().ok()
    }

    /// Signals the worker to stop without blocking so multiple workers can shut down in parallel.
    pub(crate) fn request_shutdown(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        drop(self.shutdown_tx.take());
        if let Some(sender) = self.command_sender.take() {
            let _ = sender.try_send(PrintCommand::Shutdown);
        }
        while self.terminal_receiver.try_recv().is_ok() {}
        while self.progress_receiver.try_recv().is_ok() {}
    }

    /// Signals shutdown if needed and waits up to `deadline` for the worker thread to finish.
    pub(crate) fn shutdown_until(&mut self, deadline: Instant) -> Result<(), PrintWorkerError> {
        if self.handle.is_none() {
            return Ok(());
        }
        self.request_shutdown();
        let wait_timeout = deadline.saturating_duration_since(Instant::now());
        match self.done_receiver.recv_timeout(wait_timeout) {
            Ok(()) => self
                .handle
                .take()
                .ok_or(PrintWorkerError::Disconnected)?
                .join()
                .map_err(|_| PrintWorkerError::Panicked),
            Err(RecvTimeoutError::Timeout) => {
                while self.terminal_receiver.try_recv().is_ok() {}
                while self.progress_receiver.try_recv().is_ok() {}
                self.shutdown_timed_out = true;
                tracing::warn!(
                    worker = "barepdf-print",
                    timeout_ms = wait_timeout.as_millis(),
                    "Print worker did not stop before shutdown deadline"
                );
                Err(PrintWorkerError::ShutdownTimeout)
            }
            Err(RecvTimeoutError::Disconnected) => {
                let Some(handle) = self.handle.take() else {
                    return Ok(());
                };
                handle.join().map_err(|_| PrintWorkerError::Panicked)
            }
        }
    }

    /// Signals the worker to stop and waits for a bounded duration (250 ms on the first call,
    /// 1 s on retry). If the worker remains blocked inside a native `PDFium` or spooler call,
    /// [`PrintWorkerError::ShutdownTimeout`] is returned and dropping the worker detaches its thread.
    #[cfg(test)]
    pub(crate) fn shutdown(&mut self) -> Result<(), PrintWorkerError> {
        let wait_timeout = if self.shutdown_timed_out {
            SHUTDOWN_RETRY_TIMEOUT
        } else {
            SHUTDOWN_TIMEOUT
        };
        self.shutdown_until(Instant::now() + wait_timeout)
    }

    #[cfg(test)]
    pub(crate) fn spawn_fake_idle() -> Result<Self, PrintWorkerError> {
        Self::spawn_with_factory(|| -> Result<PdfiumEngine, PdfError> {
            Err(PdfError::InvalidPdfReason("unused fake backend".into()))
        })
    }
}

impl PrintService for PrintWorker {
    fn submit(&self, request: PrintRequest) -> Result<(), PrintWorkerError> {
        Self::submit(self, request)
    }

    fn try_recv_event(&mut self) -> Option<PrintEvent> {
        Self::try_recv_event(self)
    }

    fn request_shutdown(&mut self) {
        Self::request_shutdown(self);
    }

    fn shutdown_until(&mut self, deadline: Instant) -> Result<(), PrintWorkerError> {
        Self::shutdown_until(self, deadline)
    }

    #[cfg(test)]
    fn shutdown(&mut self) -> Result<(), PrintWorkerError> {
        Self::shutdown(self)
    }
}

impl Drop for PrintWorker {
    fn drop(&mut self) {
        let wait_timeout = if self.shutdown_timed_out {
            SHUTDOWN_RETRY_TIMEOUT
        } else {
            SHUTDOWN_TIMEOUT
        };
        if let Err(error) = self.shutdown_until(Instant::now() + wait_timeout) {
            tracing::warn!(
                worker = "barepdf-print",
                timeout_ms = wait_timeout.as_millis(),
                %error,
                "Print worker did not stop cleanly on drop; thread may remain detached"
            );
        }
    }
}

fn send_terminal_event(
    terminal: &Sender<PrintEvent>,
    event: PrintEvent,
    shutdown: &AtomicBool,
    shutdown_rx: &Receiver<()>,
) {
    if shutdown.load(Ordering::Acquire)
        || !matches!(shutdown_rx.try_recv(), Err(TryRecvError::Empty))
    {
        let _ = terminal.try_send(event);
        return;
    }
    match terminal.try_send(event) {
        Ok(()) | Err(TrySendError::Disconnected(_)) => {}
        Err(TrySendError::Full(event)) => {
            crossbeam_channel::select! {
                send(terminal, event) -> _ => {}
                recv(shutdown_rx) -> _ => {}
            }
        }
    }
}

fn worker_loop<B, F>(
    mut factory: F,
    commands: &Receiver<PrintCommand>,
    progress: &Sender<PrintEvent>,
    terminal: &Sender<PrintEvent>,
    panicked: &AtomicBool,
    shutdown: &AtomicBool,
    shutdown_rx: &Receiver<()>,
) where
    B: PdfBackend,
    F: FnMut() -> Result<B, PdfError>,
{
    let mut backend: Option<B> = None;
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
            PrintCommand::Start(request) => {
                let job_id = request.id;
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if let Some(backend) = backend.as_ref() {
                        run_job(backend, request, progress, shutdown)
                    } else {
                        match factory() {
                            Ok(created_backend) => {
                                let active = backend.insert(created_backend);
                                run_job(active, request, progress, shutdown)
                            }
                            Err(error) => {
                                let message = format_error_with_source(&error);
                                let redacted = crate::diagnostics::redact_sensitive_info(&message);
                                tracing::error!(
                                    job_id = %job_id.get(),
                                    error = %redacted,
                                    "Print job failed"
                                );
                                PrintEvent::Failed { job_id, message }
                            }
                        }
                    }
                }));
                if let Ok(event) = outcome {
                    send_terminal_event(terminal, event, shutdown, shutdown_rx);
                } else {
                    // Fail-fast: mark panicked, emit failure, and exit the loop so the caller
                    // can spawn a clean worker for subsequent jobs.
                    backend = None;
                    drop(backend);
                    panicked.store(true, Ordering::Release);
                    let message = "print worker panicked during execution".to_string();
                    tracing::error!(
                        job_id = %job_id.get(),
                        error = %message,
                        "Print job failed"
                    );
                    send_terminal_event(
                        terminal,
                        PrintEvent::Failed { job_id, message },
                        shutdown,
                        shutdown_rx,
                    );
                    break;
                }
            }
            PrintCommand::Shutdown => break,
        }
    }
}
