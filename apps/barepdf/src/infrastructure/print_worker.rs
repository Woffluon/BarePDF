use super::format_error_with_source;
use barepdf_core::{PdfError, Rotation, SecretPassword};
use barepdf_pdf::{PdfBackend, PdfiumEngine};
use barepdf_platform::printing::{
    Copies, PrintError, PrintJobId, PrintPage, PrintRange, PrinterSink,
};
use crossbeam_channel::{bounded, Receiver, RecvTimeoutError, Sender, TryRecvError, TrySendError};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

const COMMAND_CAPACITY: usize = 1;
const EVENT_CAPACITY: usize = 16;
const SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(250);
const SHUTDOWN_RETRY_TIMEOUT: Duration = Duration::from_secs(1);
const POINTS_PER_INCH: f64 = 72.0;
const MAX_TARGET_DPI: u16 = 600;
const MAX_PRINT_BITMAP_BYTES: u64 = 256 * 1024 * 1024;
const MAX_MULTI_COPY_CACHE_BYTES: usize = 128 * 1024 * 1024;

pub(crate) struct PrintRequest {
    pub(crate) id: PrintJobId,
    pub(crate) path: PathBuf,
    pub(crate) password: Option<SecretPassword>,
    pub(crate) title: String,
    pub(crate) range: PrintRange,
    pub(crate) copies: Copies,
    pub(crate) sink: Option<Box<dyn PrinterSink>>,
    pub(crate) cancel: Arc<AtomicBool>,
}

impl Drop for PrintRequest {
    fn drop(&mut self) {
        if let Some(password) = self.password.as_mut() {
            password.clear();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PrintEvent {
    Progress {
        job_id: PrintJobId,
        completed: u32,
        total: u32,
    },
    Finished {
        job_id: PrintJobId,
    },
    Cancelled {
        job_id: PrintJobId,
    },
    Failed {
        job_id: PrintJobId,
        message: String,
    },
}

impl PrintEvent {
    #[must_use]
    pub(crate) const fn job_id(&self) -> PrintJobId {
        match self {
            Self::Progress { job_id, .. }
            | Self::Finished { job_id }
            | Self::Cancelled { job_id }
            | Self::Failed { job_id, .. } => *job_id,
        }
    }

    #[must_use]
    pub(crate) const fn is_terminal(&self) -> bool {
        !matches!(self, Self::Progress { .. })
    }
}

enum PrintCommand {
    Start(PrintRequest),
    Shutdown,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum PrintWorkerError {
    #[error("could not start print worker: {0}")]
    Spawn(#[source] std::io::Error),
    #[error("print worker command queue is busy")]
    Busy,
    #[error("print worker is unavailable")]
    Disconnected,
    #[error("print worker did not stop within 250 ms")]
    ShutdownTimeout,
    #[error("print worker panicked")]
    Panicked,
}

pub(crate) struct PrintWorker {
    command_sender: Option<Sender<PrintCommand>>,
    progress_receiver: Receiver<PrintEvent>,
    terminal_receiver: Receiver<PrintEvent>,
    shutdown: Arc<AtomicBool>,
    shutdown_tx: Option<Sender<()>>,
    done_receiver: Receiver<()>,
    handle: Option<JoinHandle<()>>,
    shutdown_timed_out: bool,
}

impl PrintWorker {
    pub(crate) fn spawn() -> Result<Self, PrintWorkerError> {
        Self::spawn_with_factory(|| PdfiumEngine::new().map_err(|error| error.to_string()))
    }

    fn spawn_with_factory<B, F>(factory: F) -> Result<Self, PrintWorkerError>
    where
        B: PdfBackend + 'static,
        F: FnMut() -> Result<B, String> + Send + 'static,
    {
        let (command_sender, command_receiver) = bounded(COMMAND_CAPACITY);
        let (progress_sender, progress_receiver) = bounded(EVENT_CAPACITY);
        let (terminal_sender, terminal_receiver) = bounded(EVENT_CAPACITY);
        let (done_sender, done_receiver) = bounded(1);
        let (shutdown_tx, shutdown_rx) = bounded(1);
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
            shutdown,
            shutdown_tx: Some(shutdown_tx),
            done_receiver,
            handle: Some(handle),
            shutdown_timed_out: false,
        })
    }

    pub(crate) fn submit(&self, request: PrintRequest) -> Result<(), PrintWorkerError> {
        let sender = self
            .command_sender
            .as_ref()
            .ok_or(PrintWorkerError::Disconnected)?;
        sender
            .try_send(PrintCommand::Start(request))
            .map_err(|error| match error {
                TrySendError::Full(_) => PrintWorkerError::Busy,
                TrySendError::Disconnected(_) => PrintWorkerError::Disconnected,
            })
    }

    pub(crate) fn try_recv_event(&self) -> Option<PrintEvent> {
        match self.terminal_receiver.try_recv() {
            Ok(event) => return Some(event),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => {}
        }
        self.progress_receiver.try_recv().ok()
    }

    /// Signals the worker to stop and waits for a bounded duration (250 ms on the first call,
    /// 1 s on retry). If the worker remains blocked inside a native `PDFium` or spooler call,
    /// [`PrintWorkerError::ShutdownTimeout`] is returned and dropping the worker detaches its thread.
    pub(crate) fn shutdown(&mut self) -> Result<(), PrintWorkerError> {
        let Some(_) = self.handle.as_ref() else {
            return Ok(());
        };
        self.shutdown.store(true, Ordering::Release);
        drop(self.shutdown_tx.take());
        if let Some(sender) = self.command_sender.take() {
            let _ = sender.try_send(PrintCommand::Shutdown);
        }
        while self.terminal_receiver.try_recv().is_ok() {}
        while self.progress_receiver.try_recv().is_ok() {}
        let wait_timeout = if self.shutdown_timed_out {
            SHUTDOWN_RETRY_TIMEOUT
        } else {
            SHUTDOWN_TIMEOUT
        };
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

    #[cfg(test)]
    pub(crate) fn spawn_fake_idle() -> Result<Self, PrintWorkerError> {
        Self::spawn_with_factory(|| -> Result<PdfiumEngine, String> {
            Err("unused fake backend".into())
        })
    }
}

impl Drop for PrintWorker {
    fn drop(&mut self) {
        if let Err(error) = self.shutdown() {
            tracing::warn!(%error, "Print worker did not stop cleanly on drop; thread may remain detached");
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
    shutdown: &AtomicBool,
    shutdown_rx: &Receiver<()>,
) where
    B: PdfBackend,
    F: FnMut() -> Result<B, String>,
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
                            Err(message) => {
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
                let event = if let Ok(event) = outcome {
                    event
                } else {
                    // Drop the potentially corrupted backend so the next job recreates it.
                    backend = None;
                    let message = "print worker panicked during execution".to_string();
                    tracing::error!(
                        job_id = %job_id.get(),
                        error = %message,
                        "Print job failed"
                    );
                    PrintEvent::Failed { job_id, message }
                };
                send_terminal_event(terminal, event, shutdown, shutdown_rx);
            }
            PrintCommand::Shutdown => break,
        }
    }
}

enum JobFailure {
    Cancelled,
    Failed(String),
}

fn run_job<B: PdfBackend>(
    backend: &B,
    mut request: PrintRequest,
    progress: &Sender<PrintEvent>,
    shutdown: &AtomicBool,
) -> PrintEvent {
    let job_id = request.id;
    match execute_job(backend, &mut request, progress, shutdown) {
        Ok(()) => {
            tracing::info!(job_id = %job_id.get(), "Print job completed successfully");
            PrintEvent::Finished { job_id }
        }
        Err(JobFailure::Cancelled) => {
            tracing::info!(job_id = %job_id.get(), "Print job cancelled by user");
            PrintEvent::Cancelled { job_id }
        }
        Err(JobFailure::Failed(message)) => {
            let redacted = crate::diagnostics::redact_sensitive_info(&message);
            tracing::error!(job_id = %job_id.get(), error = %redacted, "Print job failed");
            PrintEvent::Failed { job_id, message }
        }
    }
}

fn execute_job<B: PdfBackend>(
    backend: &B,
    request: &mut PrintRequest,
    progress: &Sender<PrintEvent>,
    shutdown: &AtomicBool,
) -> Result<(), JobFailure> {
    execute_job_with_cache_budget(
        backend,
        request,
        progress,
        shutdown,
        MAX_MULTI_COPY_CACHE_BYTES,
    )
}

fn spool_page(
    sink: &mut dyn PrinterSink,
    job_id: PrintJobId,
    page_index: barepdf_core::PageIndex,
    width: u32,
    height: u32,
    pixels: &[u8],
) -> Result<(), JobFailure> {
    let page = PrintPage::new(width, height, pixels).map_err(|error| print_failure(&error))?;
    let spool_start = std::time::Instant::now();
    sink.write_page(page)
        .map_err(|error| print_failure(&error))?;
    let spool_duration = spool_start.elapsed();
    tracing::info!(
        job_id = %job_id.get(),
        page = page_index.get() + 1,
        duration_ms = spool_duration.as_millis(),
        "Spooled page to printer sink"
    );
    Ok(())
}

fn render_print_page_pixels(
    document: &dyn barepdf_pdf::PdfDocument,
    job_id: PrintJobId,
    page_index: barepdf_core::PageIndex,
    dpi: u16,
) -> Result<(u32, u32, Vec<u8>), JobFailure> {
    let (width_points, height_points) = document
        .page_dimensions(page_index)
        .map_err(|error| pdf_failure(&error))?;
    let (target_width, target_height) = raster_dimensions(width_points, height_points, dpi)?;

    let render_start = std::time::Instant::now();
    let bitmap = document
        .render_page_background(page_index, target_width, target_height, Rotation::Degrees0)
        .map_err(|error| pdf_failure(&error))?;
    let (width, height, mut pixels) = bitmap.into_parts();
    rgba_to_bgra(&mut pixels);
    let render_duration = render_start.elapsed();
    tracing::info!(
        job_id = %job_id.get(),
        page = page_index.get() + 1,
        duration_ms = render_duration.as_millis(),
        "Rendered print page"
    );
    Ok((width, height, pixels))
}

fn execute_job_with_cache_budget<B: PdfBackend>(
    backend: &B,
    request: &mut PrintRequest,
    progress: &Sender<PrintEvent>,
    shutdown: &AtomicBool,
    cache_budget_bytes: usize,
) -> Result<(), JobFailure> {
    check_cancel(request, shutdown)?;
    let open_result = backend.open_path(
        &request.path,
        request.password.as_ref().map(SecretPassword::expose),
    );
    if let Some(mut password) = request.password.take() {
        password.clear();
    }
    let document = open_result.map_err(|error| pdf_failure(&error))?;
    let page_count = document.page_count().map_err(|error| pdf_failure(&error))?;
    if request.range.is_empty()
        || request
            .range
            .pages()
            .any(|page| page.get() >= page_count.get())
    {
        return Err(print_failure(&PrintError::InvalidRange));
    }
    let pages_per_copy = u32::try_from(request.range.len())
        .map_err(|_| JobFailure::Failed("print page count overflow".into()))?;
    let total = pages_per_copy
        .checked_mul(u32::from(request.copies.get()))
        .ok_or_else(|| JobFailure::Failed("print page count overflow".into()))?;

    tracing::info!(
        job_id = %request.id.get(),
        path = "[redacted]",
        copies = request.copies.get(),
        total_pages = total,
        "Starting print job"
    );

    let mut sink = request
        .sink
        .take()
        .ok_or_else(|| JobFailure::Failed("print sink is unavailable".into()))?;
    let dpi = sink.target_dpi();
    if dpi == 0 || dpi > MAX_TARGET_DPI {
        return Err(print_failure(&PrintError::InvalidDpi(dpi)));
    }
    sink.begin(&request.title)
        .map_err(|error| print_failure(&error))?;

    let copies = request.copies.get();
    let cache_enabled = copies > 1 && cache_budget_bytes > 0;
    let mut page_cache: Vec<Option<(u32, u32, Vec<u8>)>> = if cache_enabled {
        let mut cache = Vec::with_capacity(request.range.len());
        cache.resize_with(request.range.len(), || None);
        cache
    } else {
        Vec::new()
    };
    let mut cached_bytes = 0_usize;

    let mut completed = 0_u32;
    for copy_index in 0..copies {
        let is_last_copy = copy_index + 1 == copies;
        for (slot, page_index) in request.range.pages().enumerate() {
            check_cancel(request, shutdown)?;

            if cache_enabled && page_cache[slot].is_some() {
                if is_last_copy {
                    if let Some((width, height, pixels)) = page_cache[slot].take() {
                        cached_bytes = cached_bytes.saturating_sub(pixels.len());
                        spool_page(&mut *sink, request.id, page_index, width, height, &pixels)?;
                    }
                } else if let Some((width, height, pixels)) = page_cache[slot].as_ref() {
                    spool_page(&mut *sink, request.id, page_index, *width, *height, pixels)?;
                }
            } else {
                let (width, height, pixels) =
                    render_print_page_pixels(&*document, request.id, page_index, dpi)?;
                spool_page(&mut *sink, request.id, page_index, width, height, &pixels)?;

                if cache_enabled
                    && !is_last_copy
                    && cached_bytes
                        .checked_add(pixels.len())
                        .is_some_and(|next_bytes| next_bytes <= cache_budget_bytes)
                {
                    cached_bytes += pixels.len();
                    page_cache[slot] = Some((width, height, pixels));
                }
            }

            completed = completed.saturating_add(1);
            let _ = progress.try_send(PrintEvent::Progress {
                job_id: request.id,
                completed,
                total,
            });
            check_cancel(request, shutdown)?;
        }
    }
    sink.finish().map_err(|error| print_failure(&error))
}

fn check_cancel(request: &PrintRequest, shutdown: &AtomicBool) -> Result<(), JobFailure> {
    if request.cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
        Err(JobFailure::Cancelled)
    } else {
        Ok(())
    }
}

fn raster_dimensions(width: f32, height: f32, dpi: u16) -> Result<(u32, u32), JobFailure> {
    fn pixels(points: f32, dpi: u16) -> Option<u32> {
        let value = f64::from(points) * f64::from(dpi) / POINTS_PER_INCH;
        if !value.is_finite() || value <= 0.0 || value > f64::from(u32::MAX) {
            return None;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let pixels = value.ceil() as u32;
        Some(pixels)
    }

    let width = pixels(width, dpi)
        .ok_or_else(|| JobFailure::Failed("invalid PDF page width for printing".into()))?;
    let height = pixels(height, dpi)
        .ok_or_else(|| JobFailure::Failed("invalid PDF page height for printing".into()))?;
    let bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| JobFailure::Failed("print bitmap size overflow".into()))?;
    if bytes > MAX_PRINT_BITMAP_BYTES {
        return Err(JobFailure::Failed(
            "print bitmap exceeds the 256 MiB page limit".into(),
        ));
    }
    Ok((width, height))
}

fn rgba_to_bgra(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
}

fn pdf_failure(error: &PdfError) -> JobFailure {
    JobFailure::Failed(format_error_with_source(error))
}

fn print_failure(error: &PrintError) -> JobFailure {
    JobFailure::Failed(format_error_with_source(error))
}

#[cfg(test)]
#[allow(deprecated)]
mod tests {
    use super::*;
    use barepdf_core::{PageCount, PageIndex, PageTextGeometry, Rotation};
    use barepdf_pdf::{OutlineNode, PdfDocument, RawBitmap, TextSpan};
    use std::path::Path;
    use std::sync::Mutex;
    use std::time::Instant;

    #[derive(Default)]
    struct FakeState {
        rendered: Vec<u32>,
        spooled: Vec<u8>,
        render_pointers: Vec<usize>,
        spool_pointers: Vec<usize>,
        began: usize,
        finished: usize,
        opened_password: Option<String>,
    }

    struct FakeBackend {
        state: Arc<Mutex<FakeState>>,
        page_count: PageCount,
    }

    impl PdfBackend for FakeBackend {
        fn open_path(
            &self,
            _path: &Path,
            password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            self.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .opened_password = password.map(str::to_string);
            Ok(Box::new(FakeDocument {
                state: self.state.clone(),
                page_count: self.page_count,
            }))
        }

        fn open_bytes(
            &self,
            _bytes: Vec<u8>,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            Err(PdfError::InvalidPdfReason("unused fake path".into()))
        }
    }

    struct FakeDocument {
        state: Arc<Mutex<FakeState>>,
        page_count: PageCount,
    }

    impl PdfDocument for FakeDocument {
        fn page_count(&self) -> Result<PageCount, PdfError> {
            Ok(self.page_count)
        }

        fn page_dimensions(&self, _page_index: PageIndex) -> Result<(f32, f32), PdfError> {
            Ok((0.24, 0.24))
        }

        fn render_page(
            &self,
            page_index: PageIndex,
            _target_width: u32,
            _target_height: u32,
            _rotation: Rotation,
        ) -> Result<RawBitmap, PdfError> {
            let page = u8::try_from(page_index.get()).map_err(|_| PdfError::RenderingFailed {
                page_index: page_index.get(),
                reason: "fake page index exceeds u8".into(),
            })?;
            let pixels = vec![page, 2, 3, 255];
            let pointer = pixels.as_ptr() as usize;
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.rendered.push(page_index.get());
            state.render_pointers.push(pointer);
            drop(state);
            RawBitmap::new(1, 1, pixels)
                .map_err(|error| PdfError::InvalidPdfReason(error.to_string()))
        }

        fn extract_text(&self, _page_index: PageIndex) -> Result<String, PdfError> {
            Ok(String::new())
        }

        fn extract_text_spans(&self, _page_index: PageIndex) -> Result<Vec<TextSpan>, PdfError> {
            Ok(Vec::new())
        }

        fn get_page_text_geometry(
            &self,
            page_index: PageIndex,
        ) -> Result<PageTextGeometry, PdfError> {
            Ok(PageTextGeometry {
                page_index,
                glyphs: Vec::new(),
                links: Vec::new(),
            })
        }

        fn get_outline(&self) -> Result<Vec<OutlineNode>, PdfError> {
            Ok(Vec::new())
        }
    }

    struct FakeSink {
        id: PrintJobId,
        dpi: u16,
        state: Arc<Mutex<FakeState>>,
        fail_begin: bool,
        cancel_after_write: Option<Arc<AtomicBool>>,
    }

    impl PrinterSink for FakeSink {
        fn job_id(&self) -> PrintJobId {
            self.id
        }

        fn target_dpi(&self) -> u16 {
            self.dpi
        }

        fn begin(&mut self, _title: &str) -> Result<(), PrintError> {
            if self.fail_begin {
                return Err(PrintError::Platform {
                    operation: "fake begin",
                    code: 5,
                });
            }
            self.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .began += 1;
            Ok(())
        }

        fn write_page(&mut self, page: PrintPage<'_>) -> Result<(), PrintError> {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.spooled.push(page.bgra()[2]);
            state.spool_pointers.push(page.bgra().as_ptr() as usize);
            drop(state);
            if let Some(cancel) = self.cancel_after_write.as_ref() {
                cancel.store(true, Ordering::Release);
            }
            Ok(())
        }

        fn finish(self: Box<Self>) -> Result<(), PrintError> {
            self.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .finished += 1;
            Ok(())
        }
    }

    fn id() -> PrintJobId {
        PrintJobId::new(1).expect("test print job ID")
    }

    fn count(value: u32) -> PageCount {
        PageCount::new(value).expect("test page count")
    }

    fn request(
        state: Arc<Mutex<FakeState>>,
        range: PrintRange,
        copies: Copies,
        cancel: Arc<AtomicBool>,
    ) -> PrintRequest {
        PrintRequest {
            id: id(),
            path: PathBuf::from("fake.pdf"),
            password: None,
            title: "fake".into(),
            range,
            copies,
            sink: Some(Box::new(FakeSink {
                id: id(),
                dpi: 300,
                state,
                fail_begin: false,
                cancel_after_write: None,
            })),
            cancel,
        }
    }

    #[test]
    fn range_copies_progress_and_single_allocation_flow_are_preserved() {
        let state = Arc::new(Mutex::new(FakeState::default()));
        let backend = FakeBackend {
            state: state.clone(),
            page_count: count(3),
        };
        let range = PrintRange::new(PageIndex::from_raw(1), PageIndex::from_raw(2), count(3))
            .expect("valid range");
        let mut request = request(
            state.clone(),
            range,
            Copies::new(2).expect("valid copies"),
            Arc::new(AtomicBool::new(false)),
        );
        let (progress_sender, progress_receiver) = bounded(8);

        assert!(execute_job(
            &backend,
            &mut request,
            &progress_sender,
            &AtomicBool::new(false)
        )
        .is_ok());
        let state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(state.rendered, vec![1, 2]);
        assert_eq!(state.spooled, vec![1, 2, 1, 2]);
        assert_eq!(
            state.spool_pointers,
            vec![
                state.render_pointers[0],
                state.render_pointers[1],
                state.render_pointers[0],
                state.render_pointers[1],
            ]
        );
        assert_eq!((state.began, state.finished), (1, 1));
        drop(state);
        let progress = progress_receiver.try_iter().collect::<Vec<_>>();
        assert_eq!(progress.len(), 4);
        assert!(matches!(
            progress.last(),
            Some(PrintEvent::Progress {
                completed: 4,
                total: 4,
                ..
            })
        ));
    }

    #[test]
    fn multi_copy_print_renders_each_page_once_for_three_copies_two_pages() {
        let state = Arc::new(Mutex::new(FakeState::default()));
        let backend = FakeBackend {
            state: state.clone(),
            page_count: count(2),
        };
        let mut request = request(
            state.clone(),
            PrintRange::all(count(2)),
            Copies::new(3).expect("valid copies"),
            Arc::new(AtomicBool::new(false)),
        );
        let (progress_sender, progress_receiver) = bounded(8);

        assert!(execute_job(
            &backend,
            &mut request,
            &progress_sender,
            &AtomicBool::new(false)
        )
        .is_ok());
        let state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(state.rendered, vec![0, 1]);
        assert_eq!(state.spooled, vec![0, 1, 0, 1, 0, 1]);
        assert_eq!(
            state.spool_pointers,
            vec![
                state.render_pointers[0],
                state.render_pointers[1],
                state.render_pointers[0],
                state.render_pointers[1],
                state.render_pointers[0],
                state.render_pointers[1],
            ]
        );
        assert_eq!((state.began, state.finished), (1, 1));
        drop(state);
        let progress = progress_receiver.try_iter().collect::<Vec<_>>();
        assert_eq!(progress.len(), 6);
        assert!(matches!(
            progress.last(),
            Some(PrintEvent::Progress {
                completed: 6,
                total: 6,
                ..
            })
        ));
    }

    #[test]
    fn multi_copy_print_respects_cache_memory_budget() {
        let state = Arc::new(Mutex::new(FakeState::default()));
        let backend = FakeBackend {
            state: state.clone(),
            page_count: count(2),
        };
        let mut request = request(
            state.clone(),
            PrintRange::all(count(2)),
            Copies::new(3).expect("valid copies"),
            Arc::new(AtomicBool::new(false)),
        );
        let (progress_sender, _progress_receiver) = bounded(8);

        // Each 1x1 fake RGBA page is 4 bytes; budget of 4 caches only page 0.
        assert!(execute_job_with_cache_budget(
            &backend,
            &mut request,
            &progress_sender,
            &AtomicBool::new(false),
            4,
        )
        .is_ok());
        let state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(state.rendered, vec![0, 1, 1, 1]);
        assert_eq!(state.spooled, vec![0, 1, 0, 1, 0, 1]);
        assert_eq!(state.spool_pointers[0], state.render_pointers[0]);
        assert_eq!(state.spool_pointers[2], state.render_pointers[0]);
        assert_eq!(state.spool_pointers[4], state.render_pointers[0]);
    }

    #[test]
    fn multi_copy_print_with_zero_budget_falls_back_to_rerendering() {
        let state = Arc::new(Mutex::new(FakeState::default()));
        let backend = FakeBackend {
            state: state.clone(),
            page_count: count(2),
        };
        let mut request = request(
            state.clone(),
            PrintRange::all(count(2)),
            Copies::new(3).expect("valid copies"),
            Arc::new(AtomicBool::new(false)),
        );
        let (progress_sender, _progress_receiver) = bounded(8);

        assert!(execute_job_with_cache_budget(
            &backend,
            &mut request,
            &progress_sender,
            &AtomicBool::new(false),
            0,
        )
        .is_ok());
        let state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(state.rendered, vec![0, 1, 0, 1, 0, 1]);
        assert_eq!(state.spooled, vec![0, 1, 0, 1, 0, 1]);
    }

    #[test]
    fn invalid_dpi_and_sink_start_failure_do_not_render() {
        let state = Arc::new(Mutex::new(FakeState::default()));
        let backend = FakeBackend {
            state: state.clone(),
            page_count: count(1),
        };
        let range = PrintRange::all(count(1));
        let cancel = Arc::new(AtomicBool::new(false));
        let (progress_sender, _progress_receiver) = bounded(1);
        let mut invalid = request(
            state.clone(),
            range.clone(),
            Copies::default(),
            cancel.clone(),
        );
        invalid.sink = Some(Box::new(FakeSink {
            id: id(),
            dpi: 601,
            state: state.clone(),
            fail_begin: false,
            cancel_after_write: None,
        }));
        assert!(matches!(
            execute_job(
                &backend,
                &mut invalid,
                &progress_sender,
                &AtomicBool::new(false)
            ),
            Err(JobFailure::Failed(_))
        ));

        let mut start_failure = request(state.clone(), range, Copies::default(), cancel);
        start_failure.sink = Some(Box::new(FakeSink {
            id: id(),
            dpi: 300,
            state: state.clone(),
            fail_begin: true,
            cancel_after_write: None,
        }));
        assert!(matches!(
            execute_job(
                &backend,
                &mut start_failure,
                &progress_sender,
                &AtomicBool::new(false)
            ),
            Err(JobFailure::Failed(_))
        ));
        assert_eq!(
            state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .rendered,
            [0_u32; 0]
        );
    }

    #[test]
    fn cancellation_on_a_five_hundred_page_document_stops_at_page_boundary() {
        let state = Arc::new(Mutex::new(FakeState::default()));
        let backend = FakeBackend {
            state: state.clone(),
            page_count: count(500),
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let mut request = request(
            state.clone(),
            PrintRange::all(count(500)),
            Copies::default(),
            cancel.clone(),
        );
        request.sink = Some(Box::new(FakeSink {
            id: id(),
            dpi: 300,
            state: state.clone(),
            fail_begin: false,
            cancel_after_write: Some(cancel),
        }));
        let (progress_sender, _progress_receiver) = bounded(2);

        assert!(matches!(
            execute_job(
                &backend,
                &mut request,
                &progress_sender,
                &AtomicBool::new(false)
            ),
            Err(JobFailure::Cancelled)
        ));
        let state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(state.rendered, vec![0]);
        assert_eq!(state.spooled, vec![0]);
        assert_eq!(state.finished, 0);
    }

    struct BlockingSink {
        id: PrintJobId,
        entered: Option<Sender<()>>,
    }

    impl PrinterSink for BlockingSink {
        fn job_id(&self) -> PrintJobId {
            self.id
        }

        fn target_dpi(&self) -> u16 {
            300
        }

        fn begin(&mut self, _title: &str) -> Result<(), PrintError> {
            Ok(())
        }

        fn write_page(&mut self, _page: PrintPage<'_>) -> Result<(), PrintError> {
            if let Some(entered) = self.entered.take() {
                let _ = entered.try_send(());
            }
            std::thread::sleep(Duration::from_millis(500));
            Ok(())
        }

        fn finish(self: Box<Self>) -> Result<(), PrintError> {
            Ok(())
        }
    }

    #[test]
    fn active_native_call_has_bounded_shutdown_wait() {
        let state = Arc::new(Mutex::new(FakeState::default()));
        let backend_state = state.clone();
        let mut worker = PrintWorker::spawn_with_factory(move || {
            Ok(FakeBackend {
                state: backend_state.clone(),
                page_count: count(1),
            })
        })
        .expect("test worker should start");
        let (entered_sender, entered_receiver) = bounded(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let request = PrintRequest {
            id: id(),
            path: PathBuf::from("fake.pdf"),
            password: None,
            title: "fake".into(),
            range: PrintRange::all(count(1)),
            copies: Copies::default(),
            sink: Some(Box::new(BlockingSink {
                id: id(),
                entered: Some(entered_sender),
            })),
            cancel,
        };
        worker.submit(request).expect("job should queue");
        entered_receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("fake spool call should start");

        let started = Instant::now();
        assert!(matches!(
            worker.shutdown(),
            Err(PrintWorkerError::ShutdownTimeout)
        ));
        assert!(started.elapsed() < Duration::from_millis(400));
        assert!(worker.shutdown().is_ok());
    }

    #[test]
    fn backend_is_not_created_until_a_print_job_is_submitted() {
        let factory_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = factory_calls.clone();
        let mut worker = PrintWorker::spawn_with_factory(move || {
            calls.fetch_add(1, Ordering::AcqRel);
            Err::<FakeBackend, _>("unused fake backend".into())
        })
        .expect("test worker should start");

        assert_eq!(factory_calls.load(Ordering::Acquire), 0);
        assert!(worker.shutdown().is_ok());
        assert_eq!(factory_calls.load(Ordering::Acquire), 0);
    }

    #[test]
    fn print_worker_recovers_from_panic_and_accepts_next_job() {
        use std::sync::atomic::AtomicUsize;

        struct PanickingBackend {
            state: Arc<Mutex<FakeState>>,
            panics: Arc<AtomicUsize>,
        }
        impl PdfBackend for PanickingBackend {
            fn open_path(
                &self,
                _path: &Path,
                _password: Option<&str>,
            ) -> Result<Box<dyn PdfDocument>, PdfError> {
                assert_ne!(
                    self.panics.fetch_add(1, Ordering::SeqCst),
                    0,
                    "intentional print backend panic"
                );
                Ok(Box::new(FakeDocument {
                    state: self.state.clone(),
                    page_count: count(1),
                }))
            }
            fn open_bytes(
                &self,
                _bytes: Vec<u8>,
                _password: Option<&str>,
            ) -> Result<Box<dyn PdfDocument>, PdfError> {
                Err(PdfError::InvalidPdfReason("unused".into()))
            }
        }

        let panic_count = Arc::new(AtomicUsize::new(0));
        let worker_panics = panic_count.clone();
        let state = Arc::new(Mutex::new(FakeState::default()));
        let backend_state = state.clone();

        let mut worker = PrintWorker::spawn_with_factory(move || {
            Ok(PanickingBackend {
                state: backend_state.clone(),
                panics: worker_panics.clone(),
            })
        })
        .expect("test worker should start");

        let job1_id = PrintJobId::new(10).unwrap();
        let request1 = PrintRequest {
            id: job1_id,
            path: PathBuf::from("job1.pdf"),
            password: None,
            title: "job1".into(),
            range: PrintRange::all(count(1)),
            copies: Copies::default(),
            sink: Some(Box::new(FakeSink {
                id: job1_id,
                dpi: 300,
                state: state.clone(),
                fail_begin: false,
                cancel_after_write: None,
            })),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        worker.submit(request1).expect("first job queues");
        let event1 = worker
            .terminal_receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("event received");
        assert!(matches!(
            event1,
            PrintEvent::Failed { job_id, ref message }
                if job_id == job1_id && message.contains("panicked")
        ));

        // Submit second job to prove worker is not dead/zombie and can process subsequent jobs
        let job2_id = PrintJobId::new(11).unwrap();
        let request2 = PrintRequest {
            id: job2_id,
            path: PathBuf::from("job2.pdf"),
            password: None,
            title: "job2".into(),
            range: PrintRange::all(count(1)),
            copies: Copies::default(),
            sink: Some(Box::new(FakeSink {
                id: job2_id,
                dpi: 300,
                state: state.clone(),
                fail_begin: false,
                cancel_after_write: None,
            })),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        worker.submit(request2).expect("second job queues");
        let event2 = worker
            .terminal_receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("event received");
        assert!(matches!(
            event2,
            PrintEvent::Finished { job_id } if job_id == job2_id
        ));

        assert!(worker.shutdown().is_ok());
    }

    #[test]
    fn print_worker_passes_password_to_backend_open_path() {
        let state = Arc::new(Mutex::new(FakeState::default()));
        let backend_state = state.clone();
        let mut worker = PrintWorker::spawn_with_factory(move || {
            Ok(FakeBackend {
                state: backend_state.clone(),
                page_count: count(1),
            })
        })
        .expect("test worker starts");

        let job_id = PrintJobId::new(20).unwrap();
        let request = PrintRequest {
            id: job_id,
            path: PathBuf::from("protected.pdf"),
            password: Some(SecretPassword::new("secret123".to_string())),
            title: "protected".into(),
            range: PrintRange::all(count(1)),
            copies: Copies::default(),
            sink: Some(Box::new(FakeSink {
                id: job_id,
                dpi: 300,
                state: state.clone(),
                fail_begin: false,
                cancel_after_write: None,
            })),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        worker.submit(request).expect("job queues");
        let event = worker
            .terminal_receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("terminal event");
        assert!(matches!(event, PrintEvent::Finished { job_id: id } if id == job_id));
        assert_eq!(
            state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .opened_password
                .as_deref(),
            Some("secret123")
        );

        assert!(worker.shutdown().is_ok());
    }

    #[test]
    fn print_worker_shutdown_does_not_deadlock_when_event_channel_is_full() {
        let state = Arc::new(Mutex::new(FakeState::default()));
        let backend_state = state.clone();
        let mut worker = PrintWorker::spawn_with_factory(move || {
            Ok(FakeBackend {
                state: backend_state.clone(),
                page_count: count(1),
            })
        })
        .expect("test worker starts");

        let job_id = PrintJobId::new(30).unwrap();
        let request = PrintRequest {
            id: job_id,
            path: PathBuf::from("unconsumed.pdf"),
            password: None,
            title: "unconsumed".into(),
            range: PrintRange::all(count(1)),
            copies: Copies::default(),
            sink: Some(Box::new(FakeSink {
                id: job_id,
                dpi: 300,
                state: state.clone(),
                fail_begin: false,
                cancel_after_write: None,
            })),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        worker.submit(request).expect("job queues");
        // Give time for job to finish and push event into terminal channel
        std::thread::sleep(Duration::from_millis(50));
        // Do NOT read terminal_receiver; immediately shut down
        assert!(worker.shutdown().is_ok());
    }

    #[test]
    fn send_terminal_event_unblocks_immediately_on_shutdown_when_channel_is_full() {
        let (terminal_tx, _terminal_rx) = bounded(1);
        let (shutdown_tx, shutdown_rx) = bounded(1);
        let shutdown = Arc::new(AtomicBool::new(false));
        terminal_tx
            .try_send(PrintEvent::Finished { job_id: id() })
            .expect("channel fills to capacity");

        let sender_shutdown = shutdown.clone();
        let started = Instant::now();
        let handle = std::thread::spawn(move || {
            send_terminal_event(
                &terminal_tx,
                PrintEvent::Finished { job_id: id() },
                &sender_shutdown,
                &shutdown_rx,
            );
        });
        std::thread::sleep(Duration::from_millis(5));
        shutdown.store(true, Ordering::Release);
        drop(shutdown_tx);
        assert!(handle.join().is_ok());
        assert!(
            started.elapsed() < Duration::from_millis(50),
            "send_terminal_event took {:?} on full channel shutdown",
            started.elapsed()
        );
    }

    #[test]
    fn shutdown_unblocks_worker_when_event_channel_is_full() {
        let state = Arc::new(Mutex::new(FakeState::default()));
        let backend_state = state.clone();
        let mut worker = PrintWorker::spawn_with_factory(move || {
            Ok(FakeBackend {
                state: backend_state.clone(),
                page_count: count(1),
            })
        })
        .expect("test worker starts");

        for seq in 1..=(EVENT_CAPACITY as u64 + 1) {
            let job_id = PrintJobId::new(100 + seq).expect("job id");
            let req = PrintRequest {
                id: job_id,
                path: PathBuf::from("full.pdf"),
                password: None,
                title: "full".into(),
                range: PrintRange::all(count(1)),
                copies: Copies::default(),
                sink: Some(Box::new(FakeSink {
                    id: job_id,
                    dpi: 300,
                    state: state.clone(),
                    fail_begin: false,
                    cancel_after_write: None,
                })),
                cancel: Arc::new(AtomicBool::new(false)),
            };
            worker.submit(req).expect("job queues");
            let seq_usize = usize::try_from(seq).expect("seq fits in usize");
            while worker.terminal_receiver.len() < seq_usize.min(EVENT_CAPACITY) {
                std::thread::yield_now();
            }
        }
        // Let the 17th job enter send_terminal_event on the full channel
        while state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .finished
            <= EVENT_CAPACITY
        {
            std::thread::yield_now();
        }
        std::thread::sleep(Duration::from_millis(5));

        let started = Instant::now();
        assert!(worker.shutdown().is_ok());
        assert!(
            started.elapsed() < Duration::from_millis(50),
            "PrintWorker::shutdown took {:?} when terminal channel was full",
            started.elapsed()
        );
    }

    #[test]
    fn execute_job_clears_secret_password_after_open() {
        let state = Arc::new(Mutex::new(FakeState::default()));
        let backend = FakeBackend {
            state: state.clone(),
            page_count: count(1),
        };
        let mut req = request(
            state.clone(),
            PrintRange::all(count(1)),
            Copies::default(),
            Arc::new(AtomicBool::new(false)),
        );
        req.password = Some(SecretPassword::new("print-secret".into()));
        let (progress_sender, _progress_receiver) = bounded(4);

        assert!(execute_job(
            &backend,
            &mut req,
            &progress_sender,
            &AtomicBool::new(false)
        )
        .is_ok());
        assert!(req.password.is_none());
        assert_eq!(
            state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .opened_password
                .as_deref(),
            Some("print-secret")
        );
    }

    #[derive(Clone, Default)]
    struct BufWriter(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for BufWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for BufWriter {
        type Writer = Self;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    #[test]
    fn execute_job_redacts_document_path_in_tracing_logs() {
        let state = Arc::new(Mutex::new(FakeState::default()));
        let backend = FakeBackend {
            state: state.clone(),
            page_count: count(1),
        };
        let mut req = request(
            state,
            PrintRange::all(count(1)),
            Copies::default(),
            Arc::new(AtomicBool::new(false)),
        );
        req.path = PathBuf::from(r"C:\Users\SecretPerson\Confidential Report.pdf");
        let (progress_sender, _progress_receiver) = bounded(4);
        let log_buf = BufWriter::default();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(log_buf.clone())
            .finish();

        tracing::subscriber::with_default(subscriber, || {
            assert!(execute_job(
                &backend,
                &mut req,
                &progress_sender,
                &AtomicBool::new(false)
            )
            .is_ok());
        });

        let logs = String::from_utf8(
            log_buf
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        )
        .expect("utf8 logs");
        assert!(
            logs.contains("[redacted]"),
            "missing [redacted] in:\n{logs}"
        );
        assert!(
            !logs.contains("SecretPerson"),
            "leaked username in:\n{logs}"
        );
        assert!(
            !logs.contains("Confidential"),
            "leaked filename in:\n{logs}"
        );
    }

    #[test]
    fn print_worker_resets_backend_after_panic() {
        use std::sync::atomic::AtomicUsize;

        struct PanicOnceBackend {
            attempt: usize,
            state: Arc<Mutex<FakeState>>,
        }
        impl PdfBackend for PanicOnceBackend {
            fn open_path(
                &self,
                _path: &Path,
                _password: Option<&str>,
            ) -> Result<Box<dyn PdfDocument>, PdfError> {
                assert_ne!(self.attempt, 0, "first backend panics");
                Ok(Box::new(FakeDocument {
                    state: self.state.clone(),
                    page_count: count(1),
                }))
            }
            fn open_bytes(
                &self,
                _bytes: Vec<u8>,
                _password: Option<&str>,
            ) -> Result<Box<dyn PdfDocument>, PdfError> {
                Err(PdfError::InvalidPdfReason("unused".into()))
            }
        }

        let factory_calls = Arc::new(AtomicUsize::new(0));
        let calls_for_factory = factory_calls.clone();
        let state = Arc::new(Mutex::new(FakeState::default()));
        let state_for_factory = state.clone();

        let worker = PrintWorker::spawn_with_factory(move || {
            let attempt = calls_for_factory.fetch_add(1, Ordering::AcqRel);
            Ok(PanicOnceBackend {
                attempt,
                state: state_for_factory.clone(),
            })
        })
        .expect("worker starts");

        let job1 = PrintJobId::new(201).expect("job1 id");
        worker
            .submit(PrintRequest {
                id: job1,
                path: PathBuf::from("a.pdf"),
                password: None,
                title: "a".into(),
                range: PrintRange::all(count(1)),
                copies: Copies::default(),
                sink: Some(Box::new(FakeSink {
                    id: job1,
                    dpi: 300,
                    state: state.clone(),
                    fail_begin: false,
                    cancel_after_write: None,
                })),
                cancel: Arc::new(AtomicBool::new(false)),
            })
            .expect("submit job1");
        assert!(matches!(
            worker.terminal_receiver.recv_timeout(Duration::from_secs(1)),
            Ok(PrintEvent::Failed { job_id, .. }) if job_id == job1
        ));

        let job2 = PrintJobId::new(202).expect("job2 id");
        worker
            .submit(PrintRequest {
                id: job2,
                path: PathBuf::from("b.pdf"),
                password: None,
                title: "b".into(),
                range: PrintRange::all(count(1)),
                copies: Copies::default(),
                sink: Some(Box::new(FakeSink {
                    id: job2,
                    dpi: 300,
                    state,
                    fail_begin: false,
                    cancel_after_write: None,
                })),
                cancel: Arc::new(AtomicBool::new(false)),
            })
            .expect("submit job2");
        assert!(matches!(
            worker.terminal_receiver.recv_timeout(Duration::from_secs(1)),
            Ok(PrintEvent::Finished { job_id }) if job_id == job2
        ));
        assert_eq!(factory_calls.load(Ordering::Acquire), 2);
    }

    #[test]
    fn print_worker_redacts_failure_logs() {
        struct FailingOpenBackend;
        impl PdfBackend for FailingOpenBackend {
            fn open_path(
                &self,
                path: &Path,
                _password: Option<&str>,
            ) -> Result<Box<dyn PdfDocument>, PdfError> {
                Err(PdfError::InvalidPdfReason(format!(
                    "failed to read {}",
                    path.display()
                )))
            }
            fn open_bytes(
                &self,
                _bytes: Vec<u8>,
                _password: Option<&str>,
            ) -> Result<Box<dyn PdfDocument>, PdfError> {
                Err(PdfError::InvalidPdfReason("unused".into()))
            }
        }

        let state = Arc::new(Mutex::new(FakeState::default()));
        let mut req = request(
            state,
            PrintRange::all(count(1)),
            Copies::default(),
            Arc::new(AtomicBool::new(false)),
        );
        req.path = PathBuf::from(r"C:\Users\SecretOwner\Private\taxes.pdf");
        let (progress_sender, _progress_receiver) = bounded(4);
        let log_buf = BufWriter::default();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::ERROR)
            .with_ansi(false)
            .with_writer(log_buf.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            let event = run_job(
                &FailingOpenBackend,
                req,
                &progress_sender,
                &AtomicBool::new(false),
            );
            assert!(matches!(event, PrintEvent::Failed { .. }));
        });
        let logs = String::from_utf8(
            log_buf
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        )
        .expect("utf8 logs");
        assert!(logs.contains("[path]"), "missing [path] in:\n{logs}");
        assert!(!logs.contains("SecretOwner"), "leaked username in:\n{logs}");
        assert!(!logs.contains("taxes.pdf"), "leaked filename in:\n{logs}");
    }

    #[test]
    fn send_terminal_event_waits_past_500ms_without_dropping() {
        let (terminal_tx, terminal_rx) = bounded(1);
        let (_shutdown_tx, shutdown_rx) = bounded(1);
        let shutdown = Arc::new(AtomicBool::new(false));
        let first_id = PrintJobId::new(301).expect("first id");
        let second_id = PrintJobId::new(302).expect("second id");
        terminal_tx
            .try_send(PrintEvent::Finished { job_id: first_id })
            .expect("fill channel");

        let sender_tx = terminal_tx.clone();
        let sender_shutdown = shutdown.clone();
        let handle = std::thread::spawn(move || {
            send_terminal_event(
                &sender_tx,
                PrintEvent::Finished { job_id: second_id },
                &sender_shutdown,
                &shutdown_rx,
            );
        });

        std::thread::sleep(Duration::from_millis(600));
        assert!(matches!(
            terminal_rx.try_recv(),
            Ok(PrintEvent::Finished { job_id }) if job_id == first_id
        ));
        assert!(matches!(
            terminal_rx.recv_timeout(Duration::from_secs(1)),
            Ok(PrintEvent::Finished { job_id }) if job_id == second_id
        ));
        assert!(handle.join().is_ok());
    }
}
