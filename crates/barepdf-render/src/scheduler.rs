use crate::observability::RenderObservability;
use crate::protocol::RenderRequestKey;
use crate::worker::RenderWorker;
use crate::RenderError;
use barepdf_core::{DocumentId, MemoryBudget};
use barepdf_pdf::PdfBackend;
use crossbeam_channel::{bounded, Receiver, Sender, TryRecvError, TrySendError};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub use crate::protocol::{
    OpenDocumentCommand, PageRange, Priority, RenderCommand, RenderErrorEvent, RenderEvent,
    RenderJob, RenderKind, SearchDocumentCommand, SearchMatchRecord, SearchResultsEvent,
    TextExtractedEvent, TextGeometryFetchedEvent,
};

const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_millis(250);
const CONTROL_CMD_QUEUE_CAPACITY: usize = 8;
const VISIBLE_CMD_QUEUE_CAPACITY: usize = 32;
const LOW_CMD_QUEUE_CAPACITY: usize = 512;
const CRITICAL_EVENT_QUEUE_CAPACITY: usize = 32;
const EVENT_QUEUE_CAPACITY: usize = 512;

fn report_worker_terminated(critical_tx: &Sender<RenderEvent>, document_id: DocumentId) {
    match critical_tx.try_send(RenderEvent::Error(Box::new(RenderErrorEvent {
        request_id: None,
        document_id,
        generation: None,
        error: RenderError::WorkerTerminated,
    }))) {
        Ok(()) => {}
        Err(TrySendError::Full(_)) => {
            tracing::warn!(
                target: "barepdf_render::scheduler",
                document_id = document_id.get(),
                "critical event channel full; RenderWorker panic event dropped"
            );
        }
        Err(TrySendError::Disconnected(_)) => {
            tracing::warn!(
                target: "barepdf_render::scheduler",
                document_id = document_id.get(),
                "critical event channel disconnected; RenderWorker panic event dropped"
            );
        }
    }
}

pub struct RenderScheduler {
    worker: Mutex<Option<JoinHandle<()>>>,
    shutdown_sender: Sender<()>,
    shutdown_requested: Arc<AtomicBool>,
    worker_panicked: Arc<AtomicBool>,
    done_receiver: Receiver<()>,
    control_cmd_sender: Sender<RenderCommand>,
    visible_cmd_sender: Sender<RenderCommand>,
    low_cmd_sender: Sender<RenderCommand>,
    critical_event_receiver: Receiver<RenderEvent>,
    event_receiver: Receiver<RenderEvent>,
    current_generation: Arc<AtomicU64>,
    pending_renders: Arc<Mutex<HashSet<RenderRequestKey>>>,
    invert_colors: Arc<AtomicBool>,
    observability: RenderObservability,
}

impl RenderScheduler {
    pub fn spawn<B: PdfBackend + 'static>(backend: B, budget: MemoryBudget) -> Self {
        // Control and visible work must never block the UI thread.
        let (control_tx, control_rx) = bounded::<RenderCommand>(CONTROL_CMD_QUEUE_CAPACITY);
        let (visible_tx, visible_rx) = bounded::<RenderCommand>(VISIBLE_CMD_QUEUE_CAPACITY);
        let (low_tx, low_rx) = bounded::<RenderCommand>(LOW_CMD_QUEUE_CAPACITY);
        let (shutdown_tx, shutdown_rx) = bounded::<()>(1);
        let (done_tx, done_rx) = bounded::<()>(1);
        let (critical_event_tx, critical_event_rx) =
            bounded::<RenderEvent>(CRITICAL_EVENT_QUEUE_CAPACITY);
        let (event_tx, event_rx) = bounded::<RenderEvent>(EVENT_QUEUE_CAPACITY);
        let current_generation = Arc::new(AtomicU64::new(1));
        let pending_renders = Arc::new(Mutex::new(HashSet::with_capacity(
            VISIBLE_CMD_QUEUE_CAPACITY,
        )));
        let invert_colors = Arc::new(AtomicBool::new(false));
        let shutdown_requested = Arc::new(AtomicBool::new(false));
        let worker_panicked = Arc::new(AtomicBool::new(false));
        let last_document_id = Arc::new(AtomicU64::new(0));
        let observability = RenderObservability::default();
        let worker = thread::spawn({
            let current_generation = current_generation.clone();
            let pending_renders = pending_renders.clone();
            let invert_colors = invert_colors.clone();
            let shutdown_requested = shutdown_requested.clone();
            let worker_panicked = worker_panicked.clone();
            let last_document_id = last_document_id.clone();
            move || {
                let panic_critical_tx = critical_event_tx.clone();
                let panic_pending = pending_renders.clone();
                let panic_doc_id = last_document_id.clone();
                let panic_flag = worker_panicked.clone();
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    RenderWorker::new(
                        backend,
                        budget,
                        current_generation,
                        pending_renders,
                        shutdown_rx,
                        critical_event_tx,
                        event_tx,
                    )
                    .with_invert_colors(invert_colors)
                    .with_shutdown_flag(shutdown_requested)
                    .with_last_document_id(last_document_id)
                    .run(&control_rx, &visible_rx, &low_rx);
                }));
                if result.is_err() {
                    panic_flag.store(true, Ordering::Release);
                    panic_pending
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clear();
                    let document_id = DocumentId::new(panic_doc_id.load(Ordering::Acquire));
                    tracing::error!(
                        target: "barepdf_render::scheduler",
                        document_id = document_id.get(),
                        "RenderWorker panicked; pending renders cleared and error emitted"
                    );
                    report_worker_terminated(&panic_critical_tx, document_id);
                }
                drop(panic_critical_tx);
                let _ = done_tx.try_send(());
            }
        });

        Self {
            worker: Mutex::new(Some(worker)),
            shutdown_sender: shutdown_tx,
            shutdown_requested,
            worker_panicked,
            done_receiver: done_rx,
            control_cmd_sender: control_tx,
            visible_cmd_sender: visible_tx,
            low_cmd_sender: low_tx,
            critical_event_receiver: critical_event_rx,
            event_receiver: event_rx,
            current_generation,
            pending_renders,
            invert_colors,
            observability,
        }
    }

    #[must_use]
    pub fn spawn_adaptive<B: PdfBackend + 'static>(
        backend: B,
        profile: &crate::memory_budget::SystemHardwareProfile,
    ) -> Self {
        let budget = crate::memory_budget::calculate_adaptive_memory_budget(profile);
        Self::spawn(backend, budget)
    }

    pub fn set_invert_colors(&self, invert: bool) {
        self.invert_colors.store(invert, Ordering::Release);
    }

    #[must_use]
    pub fn invert_colors(&self) -> bool {
        self.invert_colors.load(Ordering::Acquire)
    }

    fn signal_shutdown(&self) -> bool {
        self.shutdown_requested.store(true, Ordering::Release);
        !matches!(
            self.shutdown_sender.try_send(()),
            Err(TrySendError::Disconnected(()))
        )
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> Result<(), RenderError> {
        self.signal_shutdown();
        let has_worker = {
            let worker = self.worker.lock().unwrap_or_else(PoisonError::into_inner);
            worker.is_some()
        };
        if !has_worker {
            return Ok(());
        }
        match self.done_receiver.recv_timeout(timeout) {
            Ok(()) | Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                let handle = {
                    let mut worker = self.worker.lock().unwrap_or_else(PoisonError::into_inner);
                    worker.take()
                };
                let Some(handle) = handle else {
                    return Ok(());
                };
                let join_ok = handle.join().is_ok();
                if !join_ok || self.worker_panicked.load(Ordering::Acquire) {
                    Err(RenderError::WorkerTerminated)
                } else {
                    Ok(())
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                let still_running = self
                    .worker
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .is_some();
                if still_running {
                    Err(RenderError::WorkerTerminated)
                } else {
                    Ok(())
                }
            }
        }
    }

    /// Stops the worker and waits for it to release its active PDF document.
    ///
    /// # Errors
    ///
    /// Returns `RenderError::WorkerTerminated` when the worker panics or does not stop before the
    /// bounded shutdown deadline.
    pub fn shutdown(&self) -> Result<(), RenderError> {
        self.shutdown_with_timeout(SHUTDOWN_JOIN_TIMEOUT)
    }

    #[must_use]
    pub fn bump_generation(&self) -> u64 {
        let mut pending = self
            .pending_renders
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let generation = self.current_generation.fetch_add(1, Ordering::AcqRel) + 1;
        pending.retain(|key| key.generation == generation);
        generation
    }

    #[must_use]
    pub fn current_generation(&self) -> u64 {
        self.current_generation.load(Ordering::Acquire)
    }

    /// Queues work without blocking the caller. Returns false for duplicate work or a full
    /// background queue so the UI can remain responsive under load.
    #[must_use]
    pub fn send_command(&self, cmd: RenderCommand) -> bool {
        if matches!(cmd, RenderCommand::Shutdown) {
            return self.signal_shutdown();
        }
        if self.shutdown_requested.load(Ordering::Acquire) {
            return false;
        }
        let mut pending_guard = match &cmd {
            RenderCommand::RenderPage(job) => {
                let key = RenderRequestKey::from(job.as_ref());
                let pending = self
                    .pending_renders
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if pending.contains(&key) {
                    return false;
                }
                Some((pending, key))
            }
            _ => None,
        };

        let control_command = matches!(
            &cmd,
            RenderCommand::OpenDocument(_)
                | RenderCommand::CloseDocument(_)
                | RenderCommand::Shutdown
        );
        let visible_render = matches!(
            &cmd,
            RenderCommand::RenderPage(job) if matches!(job.priority, Priority::Visible)
        );

        let (queue, result) = if control_command {
            ("control", self.control_cmd_sender.try_send(cmd))
        } else if visible_render {
            ("visible", self.visible_cmd_sender.try_send(cmd))
        } else {
            ("low", self.low_cmd_sender.try_send(cmd))
        };

        match result {
            Ok(()) => {
                if let Some((ref mut pending, key)) = pending_guard {
                    pending.insert(key);
                }
                true
            }
            Err(TrySendError::Full(_)) => {
                drop(pending_guard);
                self.observability.queue_full(queue);
                false
            }
            Err(TrySendError::Disconnected(_)) => {
                drop(pending_guard);
                self.observability.queue_disconnected(queue);
                false
            }
        }
    }

    /// Returns `Ok(None)` while worker remains live without an event, and
    /// `RenderError::WorkerStopped` after worker event senders are disconnected.
    ///
    /// # Errors
    ///
    /// Returns `RenderError::WorkerStopped` when the worker has stopped and all queued events
    /// were already received.
    pub fn try_recv_event(&self) -> Result<Option<RenderEvent>, RenderError> {
        let critical_status = match self.critical_event_receiver.try_recv() {
            Ok(event) => return Ok(Some(event)),
            Err(status) => status,
        };
        match self.event_receiver.try_recv() {
            Ok(event) => Ok(Some(event)),
            Err(TryRecvError::Disconnected)
                if matches!(critical_status, TryRecvError::Disconnected) =>
            {
                Err(RenderError::WorkerStopped)
            }
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => Ok(None),
        }
    }
}

impl Drop for RenderScheduler {
    fn drop(&mut self) {
        if let Err(err) = self.shutdown_with_timeout(SHUTDOWN_JOIN_TIMEOUT) {
            let still_running = self
                .worker
                .get_mut()
                .unwrap_or_else(PoisonError::into_inner)
                .is_some();
            if still_running {
                if let Err(retry_err) = self.shutdown_with_timeout(SHUTDOWN_JOIN_TIMEOUT) {
                    tracing::warn!(
                        target: "barepdf_render::scheduler",
                        error = %retry_err,
                        "RenderWorker did not exit before bounded shutdown timeout; detaching thread"
                    );
                }
            } else {
                tracing::warn!(
                    target: "barepdf_render::scheduler",
                    error = %err,
                    "RenderWorker terminated with an error during scheduler drop"
                );
            }
        }
    }
}

#[cfg(test)]
#[allow(deprecated)]
mod tests {
    use super::*;
    use crate::worker::emit_critical;
    use barepdf_core::{PageCount, PageIndex, PageTextGeometry, PdfError, RequestId, Rotation};
    use barepdf_pdf::{OutlineNode, PdfBackend, PdfDocument, RawBitmap, TextSpan};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    struct MockBackend {
        render_started: Option<Sender<()>>,
        render_release: Option<Receiver<()>>,
    }

    struct MockDocument {
        render_started: Option<Sender<()>>,
        render_release: Option<Receiver<()>>,
    }

    impl PdfBackend for MockBackend {
        fn open_path(
            &self,
            _path: &Path,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            Ok(Box::new(MockDocument {
                render_started: self.render_started.clone(),
                render_release: self.render_release.clone(),
            }))
        }

        fn open_bytes(
            &self,
            _bytes: Vec<u8>,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            self.open_path(Path::new("mock.pdf"), None)
        }
    }

    impl PdfDocument for MockDocument {
        fn page_count(&self) -> Result<PageCount, PdfError> {
            Ok(PageCount::new(4).expect("non-zero"))
        }

        fn page_dimensions(&self, _page_index: PageIndex) -> Result<(f32, f32), PdfError> {
            Ok((600.0, 800.0))
        }

        fn render_page(
            &self,
            page_index: PageIndex,
            _target_width: u32,
            _target_height: u32,
            _rotation: Rotation,
        ) -> Result<RawBitmap, PdfError> {
            if let Some(started) = &self.render_started {
                let _ = started.try_send(());
            }
            if let Some(release) = &self.render_release {
                let _ = release.recv_timeout(Duration::from_secs(5));
            }
            RawBitmap::new(1, 1, vec![0; 4]).map_err(|_| PdfError::RenderingFailed {
                page_index,
                reason: "mock bitmap layout is invalid".into(),
            })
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

        fn annotations(
            &self,
            _page: PageIndex,
        ) -> Result<Vec<barepdf_pdf::AnnotationRecord>, PdfError> {
            Ok(Vec::new())
        }
    }

    fn job(generation: u64, kind: RenderKind) -> RenderJob {
        RenderJob {
            request_id: RequestId::new(1),
            generation,
            document_id: DocumentId::new(7),
            page_index: PageIndex::from_raw(2),
            target_width: 800,
            target_height: 1000,
            rotation: Rotation::Degrees0,
            priority: Priority::Visible,
            kind,
        }
    }

    fn scheduler() -> RenderScheduler {
        RenderScheduler::spawn(
            MockBackend {
                render_started: None,
                render_release: None,
            },
            MemoryBudget::new(1024 * 1024),
        )
    }

    fn recv_event_timeout(
        scheduler: &RenderScheduler,
        timeout: Duration,
    ) -> Result<RenderEvent, RenderError> {
        if let Ok(event) = scheduler.critical_event_receiver.try_recv() {
            return Ok(event);
        }
        crossbeam_channel::select! {
            recv(scheduler.critical_event_receiver) -> res => {
                res.or_else(|_| scheduler.event_receiver.recv().map_err(|_| RenderError::WorkerStopped))
            }
            recv(scheduler.event_receiver) -> res => {
                res.or_else(|_| scheduler.critical_event_receiver.recv().map_err(|_| RenderError::WorkerStopped))
            }
            default(timeout) => Err(RenderError::WorkerTerminated),
        }
    }

    fn open_document(scheduler: &RenderScheduler, id: DocumentId) {
        assert!(scheduler.send_command(RenderCommand::OpenDocument(Box::new(
            OpenDocumentCommand {
                document_id: id,
                path: PathBuf::from("mock.pdf"),
                password: None,
            }
        ))));
        match recv_event_timeout(scheduler, Duration::from_secs(1)) {
            Ok(RenderEvent::DocumentOpened { document_id, .. }) if document_id == id => {}
            other => panic!("document did not open: {other:?}"),
        }
    }

    #[test]
    fn disconnected_event_channels_report_worker_termination() {
        let (shutdown_sender, _shutdown_receiver) = bounded(1);
        let (_done_sender, done_receiver) = bounded(1);
        let (control_sender, _control_receiver) = bounded(1);
        let (visible_sender, _visible_receiver) = bounded(1);
        let (low_sender, _low_receiver) = bounded(1);
        let (critical_sender, critical_receiver) = bounded(1);
        let (event_sender, event_receiver) = bounded(1);
        drop(critical_sender);

        let scheduler = RenderScheduler {
            worker: Mutex::new(None),
            shutdown_sender,
            shutdown_requested: Arc::new(AtomicBool::new(false)),
            worker_panicked: Arc::new(AtomicBool::new(false)),
            done_receiver,
            control_cmd_sender: control_sender,
            visible_cmd_sender: visible_sender,
            low_cmd_sender: low_sender,
            critical_event_receiver: critical_receiver,
            event_receiver,
            current_generation: Arc::new(AtomicU64::new(1)),
            pending_renders: Arc::new(Mutex::new(HashSet::new())),
            invert_colors: Arc::new(AtomicBool::new(false)),
            observability: RenderObservability::default(),
        };

        assert!(matches!(scheduler.try_recv_event(), Ok(None)));
        drop(event_sender);
        assert!(matches!(
            scheduler.try_recv_event(),
            Err(RenderError::WorkerStopped)
        ));
    }

    #[test]
    fn duplicate_render_is_only_queued_once() {
        let (started_tx, started_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        let scheduler = RenderScheduler::spawn(
            MockBackend {
                render_started: Some(started_tx),
                render_release: Some(release_rx),
            },
            MemoryBudget::new(1024 * 1024),
        );
        open_document(&scheduler, DocumentId::new(7));
        let request = job(scheduler.current_generation(), RenderKind::Page);
        assert!(scheduler.send_command(RenderCommand::RenderPage(Box::new(request.clone()))));
        started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("first render starts");
        assert!(!scheduler.send_command(RenderCommand::RenderPage(Box::new(request))));
        let _ = release_tx.try_send(());
    }

    #[test]
    fn metadata_events_use_the_critical_channel() {
        let scheduler = scheduler();
        let document_id = DocumentId::new(7);
        open_document(&scheduler, document_id);
        assert!(
            scheduler.send_command(RenderCommand::RenderPage(Box::new(job(
                scheduler.current_generation(),
                RenderKind::Page,
            ))))
        );
        let rendered = scheduler
            .event_receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("rendered event arrives on event_receiver");
        assert!(matches!(
            rendered,
            RenderEvent::PageRendered { document_id: event_id, .. } if event_id == document_id
        ));

        assert!(scheduler.send_command(RenderCommand::FetchOutline { document_id }));
        let outline_event = scheduler
            .critical_event_receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("outline event arrives on critical_event_receiver");
        assert!(matches!(
            outline_event,
            RenderEvent::OutlineFetched { document_id: event_id, .. } if event_id == document_id
        ));

        assert!(scheduler.send_command(RenderCommand::FetchPageDimensions {
            document_id,
            start: 0,
            count: 1,
        }));
        let dims_event = scheduler
            .critical_event_receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("dimensions event arrives on critical_event_receiver");
        assert!(matches!(
            dims_event,
            RenderEvent::PageDimensionsFetched { document_id: event_id, .. } if event_id == document_id
        ));
    }

    #[test]
    fn shutdown_joins_after_worker_sends_done_signal_and_rejects_new_commands() {
        let scheduler = scheduler();
        assert!(scheduler.shutdown().is_ok());
        assert!(scheduler.shutdown().is_ok());
        assert!(
            !scheduler.send_command(RenderCommand::OpenDocument(Box::new(OpenDocumentCommand {
                document_id: DocumentId::new(7),
                path: PathBuf::from("mock.pdf"),
                password: None,
            })))
        );
    }

    #[test]
    fn shutdown_unblocks_worker_when_critical_event_channel_is_full() {
        let (shutdown_sender, shutdown_receiver) = bounded(1);
        let (done_sender, done_receiver) = bounded(1);
        let (control_sender, _control_receiver) = bounded(1);
        let (visible_sender, _visible_receiver) = bounded(1);
        let (low_sender, _low_receiver) = bounded(1);
        let (critical_sender, critical_receiver) = bounded(1);
        let (_event_sender, event_receiver) = bounded(1);
        critical_sender
            .try_send(RenderEvent::OutlineFetched {
                document_id: DocumentId::new(7),
                outline: Vec::new(),
            })
            .expect("critical event channel has one free slot");
        let worker = thread::spawn(move || {
            emit_critical(
                &shutdown_receiver,
                &critical_sender,
                RenderEvent::OutlineFetched {
                    document_id: DocumentId::new(7),
                    outline: Vec::new(),
                },
            );
            let _ = done_sender.try_send(());
        });
        let scheduler = RenderScheduler {
            worker: Mutex::new(Some(worker)),
            shutdown_sender,
            shutdown_requested: Arc::new(AtomicBool::new(false)),
            worker_panicked: Arc::new(AtomicBool::new(false)),
            done_receiver,
            control_cmd_sender: control_sender,
            visible_cmd_sender: visible_sender,
            low_cmd_sender: low_sender,
            critical_event_receiver: critical_receiver,
            event_receiver,
            current_generation: Arc::new(AtomicU64::new(1)),
            pending_renders: Arc::new(Mutex::new(HashSet::new())),
            invert_colors: Arc::new(AtomicBool::new(false)),
            observability: RenderObservability::default(),
        };

        let start = Instant::now();
        assert!(scheduler.shutdown().is_ok());
        assert!(start.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn worker_panic_is_returned_as_structured_shutdown_error() {
        let (shutdown_sender, _shutdown_receiver) = bounded(1);
        let (done_sender, done_receiver) = bounded(1);
        let (control_sender, _control_receiver) = bounded(1);
        let (visible_sender, _visible_receiver) = bounded(1);
        let (low_sender, _low_receiver) = bounded(1);
        let (_critical_sender, critical_event_receiver) = bounded(1);
        let (_event_sender, event_receiver) = bounded(1);
        drop(done_sender);
        let scheduler = RenderScheduler {
            worker: Mutex::new(Some(thread::spawn(|| panic!("worker test panic")))),
            shutdown_sender,
            shutdown_requested: Arc::new(AtomicBool::new(false)),
            worker_panicked: Arc::new(AtomicBool::new(false)),
            done_receiver,
            control_cmd_sender: control_sender,
            visible_cmd_sender: visible_sender,
            low_cmd_sender: low_sender,
            critical_event_receiver,
            event_receiver,
            current_generation: Arc::new(AtomicU64::new(1)),
            pending_renders: Arc::new(Mutex::new(HashSet::new())),
            invert_colors: Arc::new(AtomicBool::new(false)),
            observability: RenderObservability::default(),
        };

        assert!(matches!(
            scheduler.shutdown(),
            Err(RenderError::WorkerTerminated)
        ));
        assert!(scheduler.shutdown().is_ok());
    }

    #[test]
    fn shutdown_retains_blocking_render_and_joins_it_on_retry() {
        let (started_sender, started_receiver) = bounded(1);
        let (release_sender, release_receiver) = bounded(1);
        let scheduler = RenderScheduler::spawn(
            MockBackend {
                render_started: Some(started_sender),
                render_release: Some(release_receiver),
            },
            MemoryBudget::new(1024 * 1024),
        );
        open_document(&scheduler, DocumentId::new(7));
        assert!(
            scheduler.send_command(RenderCommand::RenderPage(Box::new(job(
                scheduler.current_generation(),
                RenderKind::Page,
            ))))
        );
        started_receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("mock render starts before shutdown");

        let started = Instant::now();
        assert!(matches!(
            scheduler.shutdown(),
            Err(RenderError::WorkerTerminated)
        ));
        assert!(started.elapsed() < Duration::from_millis(500));
        assert!(scheduler.worker.lock().is_ok_and(|worker| worker.is_some()));

        release_sender
            .send(())
            .expect("release blocked mock render");

        loop {
            match recv_event_timeout(&scheduler, Duration::from_secs(1)) {
                Ok(RenderEvent::PageRendered { .. }) => {
                    panic!("cancelled render emitted a bitmap")
                }
                Err(RenderError::WorkerStopped) => break,
                Ok(_) => {}
                Err(error) => panic!("unexpected render event error: {error}"),
            }
        }
        assert!(scheduler.shutdown().is_ok());
        assert!(scheduler.worker.lock().is_ok_and(|worker| worker.is_none()));
    }

    #[test]
    fn stale_generation_is_rejected_for_visible_work() {
        let scheduler = scheduler();
        let document_id = DocumentId::new(7);
        open_document(&scheduler, document_id);
        let stale_generation = scheduler.current_generation();
        let fresh_generation = scheduler.bump_generation();
        assert!(
            scheduler.send_command(RenderCommand::RenderPage(Box::new(job(
                stale_generation,
                RenderKind::Page,
            ))))
        );
        let mut fresh_job = job(fresh_generation, RenderKind::Page);
        fresh_job.request_id = RequestId::new(2);
        assert!(scheduler.send_command(RenderCommand::RenderPage(Box::new(fresh_job))));
        match recv_event_timeout(&scheduler, Duration::from_secs(1)) {
            Ok(RenderEvent::PageRendered {
                request_id,
                generation,
                ..
            }) => {
                assert_eq!(request_id, RequestId::new(2));
                assert_eq!(generation, fresh_generation);
            }
            other => panic!("expected fresh PageRendered event, got {other:?}"),
        }
    }

    #[test]
    fn render_for_closed_document_is_ignored() {
        let scheduler = scheduler();
        open_document(&scheduler, DocumentId::new(7));
        assert!(scheduler.send_command(RenderCommand::CloseDocument(DocumentId::new(7))));
        let mut request = job(scheduler.current_generation(), RenderKind::Page);
        request.document_id = DocumentId::new(7);
        assert!(scheduler.send_command(RenderCommand::RenderPage(Box::new(request))));

        open_document(&scheduler, DocumentId::new(8));
        assert!(!matches!(
            scheduler.try_recv_event(),
            Ok(Some(RenderEvent::PageRendered { .. }))
        ));
    }

    #[test]
    fn full_background_queue_does_not_block_and_high_priority_stays_available() {
        let (started_tx, started_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        let scheduler = RenderScheduler::spawn(
            MockBackend {
                render_started: Some(started_tx),
                render_release: Some(release_rx),
            },
            MemoryBudget::new(1024 * 1024),
        );
        open_document(&scheduler, DocumentId::new(7));
        assert!(
            scheduler.send_command(RenderCommand::RenderPage(Box::new(job(
                scheduler.current_generation(),
                RenderKind::Page,
            ))))
        );
        started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("render started before saturating low-priority queue");

        let start = Instant::now();
        let mut accepted = 0;
        let mut rejected = 0;
        let total = u32::try_from(LOW_CMD_QUEUE_CAPACITY + 128).expect("queue probe fits u32");
        for index in 0..total {
            if scheduler.send_command(RenderCommand::FetchTextGeometry {
                document_id: DocumentId::new(7),
                generation: scheduler.current_generation(),
                page_index: PageIndex::from_raw(index % 4),
            }) {
                accepted += 1;
            } else {
                rejected += 1;
            }
        }
        assert_eq!(accepted, LOW_CMD_QUEUE_CAPACITY);
        assert_eq!(rejected, 128);
        assert!(start.elapsed() < Duration::from_millis(100));
        let mut visible_job = job(scheduler.current_generation(), RenderKind::Page);
        visible_job.page_index = PageIndex::from_raw(3);
        assert!(scheduler.send_command(RenderCommand::RenderPage(Box::new(visible_job))));
        assert!(scheduler.send_command(RenderCommand::CloseDocument(DocumentId::new(7))));
        let _ = release_tx.try_send(());
    }

    #[test]
    fn bump_generation_and_send_command_recover_from_poison_and_remain_consistent() {
        let scheduler = Arc::new(scheduler());
        open_document(&scheduler, DocumentId::new(7));

        let pending_clone = Arc::clone(&scheduler.pending_renders);
        let poison_handle = thread::spawn(move || {
            let _guard = pending_clone.lock().unwrap();
            panic!("poison pending_renders mutex");
        });
        assert!(poison_handle.join().is_err());

        let mut handles = Vec::new();
        for _ in 0..4 {
            let sched = Arc::clone(&scheduler);
            handles.push(thread::spawn(move || {
                // Keep total queued Visible commands (4 * 7 + 1 final = 29) below the
                // bounded(32) visible/critical channel capacity so CI worker scheduling
                // delays cannot cause a spurious TrySendError::Full failure.
                for _ in 0..7 {
                    let gen = sched.bump_generation();
                    let _ = sched.send_command(RenderCommand::RenderPage(Box::new(job(
                        gen,
                        RenderKind::Page,
                    ))));
                }
            }));
        }
        for handle in handles {
            handle.join().expect("concurrent bump/send thread succeeds");
        }
        while let Ok(Some(_)) = scheduler.try_recv_event() {}

        let final_gen = scheduler.bump_generation();
        assert!(
            scheduler.send_command(RenderCommand::RenderPage(Box::new(job(
                final_gen,
                RenderKind::Page
            )))),
            "final generation render must not be blocked by stale pending entries"
        );
    }

    #[test]
    fn scheduler_invert_colors_toggles_worker_pixel_inversion() {
        let scheduler = scheduler();
        assert!(!scheduler.invert_colors());
        open_document(&scheduler, DocumentId::new(7));

        scheduler.set_invert_colors(true);
        assert!(scheduler.invert_colors());

        assert!(
            scheduler.send_command(RenderCommand::RenderPage(Box::new(job(
                scheduler.current_generation(),
                RenderKind::Page,
            ))))
        );
        match recv_event_timeout(&scheduler, Duration::from_secs(1)) {
            Ok(RenderEvent::PageRendered { bitmap, .. }) => {
                assert_eq!(bitmap.pixels(), &[255, 255, 255, 0]);
            }
            other => panic!("expected inverted PageRendered event, got {other:?}"),
        }
    }

    #[test]
    fn scheduler_accepts_trim_cache_command() {
        let scheduler = scheduler();
        open_document(&scheduler, DocumentId::new(7));

        assert!(scheduler.send_command(RenderCommand::TrimCache {
            document_id: DocumentId::new(7),
            keep_start: 0,
            keep_end: 4,
            evict_inactive_documents: true,
        }));
    }

    #[test]
    fn thumbnail_burst_beyond_128_pages_delivers_all_pages_without_dropping() {
        let scheduler = scheduler();
        let document_id = DocumentId::new(7);
        open_document(&scheduler, document_id);
        let generation = scheduler.current_generation();

        let page_total = 200u32;
        for page in 0..page_total {
            assert!(
                scheduler.send_command(RenderCommand::RenderPage(Box::new(RenderJob {
                    request_id: RequestId::new(u64::from(page) + 1),
                    generation,
                    document_id,
                    page_index: PageIndex::from_raw(page),
                    target_width: 140,
                    target_height: 200,
                    rotation: Rotation::Degrees0,
                    priority: Priority::Thumbnail,
                    kind: RenderKind::Thumbnail,
                }))),
                "thumbnail command for page {page} must not be rejected by low queue"
            );
        }

        // FetchOutline rides the same FIFO low queue and replies on critical_event_receiver,
        // proving all 200 thumbnail events were emitted into event_receiver before draining starts.
        assert!(scheduler.send_command(RenderCommand::FetchOutline { document_id }));
        let sentinel = scheduler
            .critical_event_receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("outline sentinel arrives after all 200 thumbnails");
        assert!(matches!(
            sentinel,
            RenderEvent::OutlineFetched { document_id: id, .. } if id == document_id
        ));

        let mut received_pages = HashSet::new();
        while let Ok(Some(event)) = scheduler.try_recv_event() {
            if let RenderEvent::PageRendered {
                document_id: id,
                page_index,
                kind: RenderKind::Thumbnail,
                ..
            } = event
            {
                assert_eq!(id, document_id);
                received_pages.insert(page_index.get());
            }
        }

        assert_eq!(received_pages.len(), page_total as usize);
        for page in 139..=156 {
            assert!(
                received_pages.contains(&page),
                "scrolled thumbnail page {page} must arrive without silent drop"
            );
        }
    }

    struct GateOnceBackend {
        gate: Arc<AtomicBool>,
        render_started: Sender<()>,
        render_release: Receiver<()>,
    }
    struct GateOnceDocument {
        gate: Arc<AtomicBool>,
        render_started: Sender<()>,
        render_release: Receiver<()>,
    }
    impl PdfBackend for GateOnceBackend {
        fn open_path(
            &self,
            _path: &Path,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            Ok(Box::new(GateOnceDocument {
                gate: Arc::clone(&self.gate),
                render_started: self.render_started.clone(),
                render_release: self.render_release.clone(),
            }))
        }
        fn open_bytes(
            &self,
            _bytes: Vec<u8>,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            self.open_path(Path::new("gate.pdf"), None)
        }
    }
    impl PdfDocument for GateOnceDocument {
        fn page_count(&self) -> Result<PageCount, PdfError> {
            Ok(PageCount::new(256).expect("non-zero"))
        }
        fn page_dimensions(&self, _page_index: PageIndex) -> Result<(f32, f32), PdfError> {
            Ok((600.0, 800.0))
        }
        fn render_page(
            &self,
            page_index: PageIndex,
            _target_width: u32,
            _target_height: u32,
            _rotation: Rotation,
        ) -> Result<RawBitmap, PdfError> {
            if self.gate.swap(false, Ordering::AcqRel) {
                let _ = self.render_started.try_send(());
                let _ = self.render_release.recv_timeout(Duration::from_secs(5));
            }
            RawBitmap::new(1, 1, vec![0; 4]).map_err(|_| PdfError::RenderingFailed {
                page_index,
                reason: "mock bitmap layout is invalid".into(),
            })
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
        fn annotations(
            &self,
            _page: PageIndex,
        ) -> Result<Vec<barepdf_pdf::AnnotationRecord>, PdfError> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn visible_page_is_prioritized_ahead_of_queued_thumbnail_burst() {
        let (started_tx, started_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        let scheduler = RenderScheduler::spawn(
            GateOnceBackend {
                gate: Arc::new(AtomicBool::new(true)),
                render_started: started_tx,
                render_release: release_rx,
            },
            MemoryBudget::new(1024 * 1024),
        );
        let document_id = DocumentId::new(7);
        open_document(&scheduler, document_id);
        let generation = scheduler.current_generation();

        // Block the worker inside an initial render while queuing both thumbnails and a visible page.
        assert!(
            scheduler.send_command(RenderCommand::RenderPage(Box::new(job(
                generation,
                RenderKind::Page,
            ))))
        );
        started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("initial render started");

        for page in 0..256u32 {
            assert!(
                scheduler.send_command(RenderCommand::RenderPage(Box::new(RenderJob {
                    request_id: RequestId::new(u64::from(page) + 10),
                    generation,
                    document_id,
                    page_index: PageIndex::from_raw(page),
                    target_width: 140,
                    target_height: 200,
                    rotation: Rotation::Degrees0,
                    priority: Priority::Thumbnail,
                    kind: RenderKind::Thumbnail,
                })))
            );
        }

        let mut visible_job = job(generation, RenderKind::Page);
        visible_job.request_id = RequestId::new(999);
        visible_job.page_index = PageIndex::from_raw(3);
        assert!(scheduler.send_command(RenderCommand::RenderPage(Box::new(visible_job))));

        release_tx.send(()).expect("release initial render");

        let first = recv_event_timeout(&scheduler, Duration::from_secs(1))
            .expect("initial render event arrives");
        assert!(matches!(
            first,
            RenderEvent::PageRendered { request_id, .. } if request_id == RequestId::new(1)
        ));

        let second = recv_event_timeout(&scheduler, Duration::from_secs(1))
            .expect("visible page event arrives immediately after initial render");
        assert!(
            matches!(
                second,
                RenderEvent::PageRendered {
                    request_id,
                    kind: RenderKind::Page,
                    ..
                } if request_id == RequestId::new(999)
            ),
            "expected prioritized visible page ahead of queued thumbnails, got {second:?}"
        );
    }

    #[test]
    fn shutdown_command_succeeds_even_when_control_queue_is_full() {
        let (started_tx, started_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        let scheduler = RenderScheduler::spawn(
            MockBackend {
                render_started: Some(started_tx),
                render_release: Some(release_rx),
            },
            MemoryBudget::new(1024 * 1024),
        );
        let document_id = DocumentId::new(7);
        open_document(&scheduler, document_id);
        assert!(
            scheduler.send_command(RenderCommand::RenderPage(Box::new(job(
                scheduler.current_generation(),
                RenderKind::Page,
            ))))
        );
        started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("render started before saturating control queue");

        for _ in 0..CONTROL_CMD_QUEUE_CAPACITY {
            assert!(scheduler.send_command(RenderCommand::CloseDocument(document_id)));
        }
        assert!(!scheduler.send_command(RenderCommand::CloseDocument(document_id)));

        assert!(
            scheduler.send_command(RenderCommand::Shutdown),
            "Shutdown must bypass a full control command queue"
        );
        assert!(!scheduler.send_command(RenderCommand::CloseDocument(document_id)));

        release_tx.send(()).expect("release blocked mock render");
        assert!(scheduler.shutdown().is_ok());
    }

    #[test]
    fn shutdown_timeout_does_not_hold_worker_mutex() {
        let (started_tx, started_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        let scheduler = Arc::new(RenderScheduler::spawn(
            MockBackend {
                render_started: Some(started_tx),
                render_release: Some(release_rx),
            },
            MemoryBudget::new(1024 * 1024),
        ));
        open_document(&scheduler, DocumentId::new(7));
        assert!(
            scheduler.send_command(RenderCommand::RenderPage(Box::new(job(
                scheduler.current_generation(),
                RenderKind::Page,
            ))))
        );
        started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("render started before shutdown");

        let sched_clone = Arc::clone(&scheduler);
        let shutdown_thread = thread::spawn(move || sched_clone.shutdown());

        // Wait until shutdown has set the flag and entered recv_timeout.
        let deadline = Instant::now() + Duration::from_millis(200);
        while !scheduler.shutdown_requested.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::yield_now();
        }
        assert!(scheduler.shutdown_requested.load(Ordering::Acquire));
        thread::sleep(Duration::from_millis(30));

        assert!(
            scheduler.worker.try_lock().is_ok(),
            "worker mutex must not be held while waiting on done_receiver"
        );

        release_tx.send(()).expect("release blocked mock render");
        assert!(shutdown_thread
            .join()
            .expect("shutdown thread completes")
            .is_ok());
        assert!(scheduler.worker.lock().is_ok_and(|worker| worker.is_none()));
    }

    #[test]
    fn panicking_backend_emits_worker_terminated_clears_pending_and_signals_done() {
        struct PanickingBackend;
        struct PanickingDocument;

        impl PdfBackend for PanickingBackend {
            fn open_path(
                &self,
                _path: &Path,
                _password: Option<&str>,
            ) -> Result<Box<dyn PdfDocument>, PdfError> {
                Ok(Box::new(PanickingDocument))
            }

            fn open_bytes(
                &self,
                _bytes: Vec<u8>,
                _password: Option<&str>,
            ) -> Result<Box<dyn PdfDocument>, PdfError> {
                Ok(Box::new(PanickingDocument))
            }
        }

        impl PdfDocument for PanickingDocument {
            fn page_count(&self) -> Result<PageCount, PdfError> {
                Ok(PageCount::new(1).expect("non-zero"))
            }

            fn page_dimensions(&self, _page_index: PageIndex) -> Result<(f32, f32), PdfError> {
                Ok((600.0, 800.0))
            }

            fn render_page(
                &self,
                _page_index: PageIndex,
                _target_width: u32,
                _target_height: u32,
                _rotation: Rotation,
            ) -> Result<RawBitmap, PdfError> {
                panic!("simulated pdfium panic");
            }

            fn extract_text(&self, _page_index: PageIndex) -> Result<String, PdfError> {
                Ok(String::new())
            }

            fn extract_text_spans(
                &self,
                _page_index: PageIndex,
            ) -> Result<Vec<TextSpan>, PdfError> {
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

            fn annotations(
                &self,
                _page: PageIndex,
            ) -> Result<Vec<barepdf_pdf::AnnotationRecord>, PdfError> {
                Ok(Vec::new())
            }
        }

        let scheduler = RenderScheduler::spawn(PanickingBackend, MemoryBudget::new(1024 * 1024));
        let document_id = DocumentId::new(7);
        open_document(&scheduler, document_id);

        assert!(
            scheduler.send_command(RenderCommand::RenderPage(Box::new(job(
                scheduler.current_generation(),
                RenderKind::Page,
            ))))
        );

        match recv_event_timeout(&scheduler, Duration::from_secs(1)) {
            Ok(RenderEvent::Error(err))
                if err.request_id.is_none()
                    && err.generation.is_none()
                    && matches!(err.error, RenderError::WorkerTerminated) =>
            {
                assert_eq!(err.document_id, document_id);
            }
            other => panic!("expected WorkerTerminated error event, got {other:?}"),
        }

        assert!(scheduler
            .pending_renders
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty());
        assert!(matches!(
            scheduler.done_receiver.recv_timeout(Duration::from_secs(1)),
            Ok(()) | Err(crossbeam_channel::RecvTimeoutError::Disconnected)
        ));
        assert!(matches!(
            scheduler.try_recv_event(),
            Err(RenderError::WorkerStopped)
        ));
        assert!(matches!(
            scheduler.shutdown(),
            Err(RenderError::WorkerTerminated)
        ));
        assert!(scheduler.shutdown().is_ok());
    }
}
