use super::spooler::{
    execute_job, execute_job_with_cache_budget, open_and_clear_password, run_job, JobFailure,
};
use super::*;
use barepdf_core::{PageCount, PageIndex, PageTextGeometry, Rotation, SecretPassword};
use barepdf_pdf::{OutlineNode, PdfDocument, RawBitmap, TextSpan};
use barepdf_platform::printing::{
    Copies, PrintError, PrintJobId, PrintPage, PrintRange, PrinterSink,
};
use std::path::{Path, PathBuf};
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
            page_index,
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
        RawBitmap::new(1, 1, pixels).map_err(|error| PdfError::InvalidPdfReason(error.to_string()))
    }

    fn extract_text(&self, _page_index: PageIndex) -> Result<String, PdfError> {
        Ok(String::new())
    }

    fn extract_text_spans(&self, _page_index: PageIndex) -> Result<Vec<TextSpan>, PdfError> {
        Ok(Vec::new())
    }

    fn get_page_text_geometry(&self, page_index: PageIndex) -> Result<PageTextGeometry, PdfError> {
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
        sink: Box::new(FakeSink {
            id: id(),
            dpi: 300,
            state,
            fail_begin: false,
            cancel_after_write: None,
        }),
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
    let request = request(
        state.clone(),
        range,
        Copies::new(2).expect("valid copies"),
        Arc::new(AtomicBool::new(false)),
    );
    let (progress_sender, progress_receiver) = bounded(8);

    assert!(execute_job(&backend, request, &progress_sender, &AtomicBool::new(false)).is_ok());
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
    let request = request(
        state.clone(),
        PrintRange::all(count(2)),
        Copies::new(3).expect("valid copies"),
        Arc::new(AtomicBool::new(false)),
    );
    let (progress_sender, progress_receiver) = bounded(8);

    assert!(execute_job(&backend, request, &progress_sender, &AtomicBool::new(false)).is_ok());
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
    let request = request(
        state.clone(),
        PrintRange::all(count(2)),
        Copies::new(3).expect("valid copies"),
        Arc::new(AtomicBool::new(false)),
    );
    let (progress_sender, _progress_receiver) = bounded(8);

    // Each 1x1 fake RGBA page is 4 bytes; budget of 4 caches only page 0.
    assert!(execute_job_with_cache_budget(
        &backend,
        request,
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
    let request = request(
        state.clone(),
        PrintRange::all(count(2)),
        Copies::new(3).expect("valid copies"),
        Arc::new(AtomicBool::new(false)),
    );
    let (progress_sender, _progress_receiver) = bounded(8);

    assert!(execute_job_with_cache_budget(
        &backend,
        request,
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
    invalid.sink = Box::new(FakeSink {
        id: id(),
        dpi: 601,
        state: state.clone(),
        fail_begin: false,
        cancel_after_write: None,
    });
    assert!(matches!(
        execute_job(&backend, invalid, &progress_sender, &AtomicBool::new(false)),
        Err(JobFailure::Failed(_))
    ));

    let mut start_failure = request(state.clone(), range, Copies::default(), cancel);
    start_failure.sink = Box::new(FakeSink {
        id: id(),
        dpi: 300,
        state: state.clone(),
        fail_begin: true,
        cancel_after_write: None,
    });
    assert!(matches!(
        execute_job(
            &backend,
            start_failure,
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
    request.sink = Box::new(FakeSink {
        id: id(),
        dpi: 300,
        state: state.clone(),
        fail_begin: false,
        cancel_after_write: Some(cancel),
    });
    let (progress_sender, _progress_receiver) = bounded(2);

    assert!(matches!(
        execute_job(&backend, request, &progress_sender, &AtomicBool::new(false)),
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
        sink: Box::new(BlockingSink {
            id: id(),
            entered: Some(entered_sender),
        }),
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
        Err::<FakeBackend, _>(PdfError::InvalidPdfReason("unused fake backend".into()))
    })
    .expect("test worker should start");

    assert_eq!(factory_calls.load(Ordering::Acquire), 0);
    assert!(worker.shutdown().is_ok());
    assert_eq!(factory_calls.load(Ordering::Acquire), 0);
}

#[test]
fn print_worker_fails_fast_on_panic_and_new_worker_succeeds() {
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
        sink: Box::new(FakeSink {
            id: job1_id,
            dpi: 300,
            state: state.clone(),
            fail_begin: false,
            cancel_after_write: None,
        }),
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

    // Wait for the fail-fast worker loop to exit and reject further submissions.
    while !worker.is_panicked() {
        std::thread::yield_now();
    }
    let job2_id = PrintJobId::new(11).unwrap();
    let request2 = PrintRequest {
        id: job2_id,
        path: PathBuf::from("job2.pdf"),
        password: None,
        title: "job2".into(),
        range: PrintRange::all(count(1)),
        copies: Copies::default(),
        sink: Box::new(FakeSink {
            id: job2_id,
            dpi: 300,
            state: state.clone(),
            fail_begin: false,
            cancel_after_write: None,
        }),
        cancel: Arc::new(AtomicBool::new(false)),
    };
    assert!(matches!(
        worker.submit(request2),
        Err(PrintWorkerError::Panicked)
    ));
    assert!(worker.shutdown().is_ok());

    // A freshly spawned worker processes the next job cleanly.
    let fresh_state = state.clone();
    let fresh_panics = panic_count.clone();
    let mut fresh_worker = PrintWorker::spawn_with_factory(move || {
        Ok(PanickingBackend {
            state: fresh_state.clone(),
            panics: fresh_panics.clone(),
        })
    })
    .expect("fresh worker should start");
    let job3_id = PrintJobId::new(12).unwrap();
    let request3 = PrintRequest {
        id: job3_id,
        path: PathBuf::from("job3.pdf"),
        password: None,
        title: "job3".into(),
        range: PrintRange::all(count(1)),
        copies: Copies::default(),
        sink: Box::new(FakeSink {
            id: job3_id,
            dpi: 300,
            state,
            fail_begin: false,
            cancel_after_write: None,
        }),
        cancel: Arc::new(AtomicBool::new(false)),
    };
    fresh_worker.submit(request3).expect("fresh job queues");
    let event3 = fresh_worker
        .terminal_receiver
        .recv_timeout(Duration::from_secs(1))
        .expect("event received");
    assert!(matches!(
        event3,
        PrintEvent::Finished { job_id } if job_id == job3_id
    ));
    assert!(fresh_worker.shutdown().is_ok());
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
        sink: Box::new(FakeSink {
            id: job_id,
            dpi: 300,
            state: state.clone(),
            fail_begin: false,
            cancel_after_write: None,
        }),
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
        sink: Box::new(FakeSink {
            id: job_id,
            dpi: 300,
            state: state.clone(),
            fail_begin: false,
            cancel_after_write: None,
        }),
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
            sink: Box::new(FakeSink {
                id: job_id,
                dpi: 300,
                state: state.clone(),
                fail_begin: false,
                cancel_after_write: None,
            }),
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

    assert!(open_and_clear_password(&backend, &mut req).is_ok());
    assert!(req.password.is_none());
    assert_eq!(
        state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .opened_password
            .as_deref(),
        Some("print-secret")
    );

    let (progress_sender, _progress_receiver) = bounded(4);
    assert!(execute_job(&backend, req, &progress_sender, &AtomicBool::new(false)).is_ok());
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
        assert!(execute_job(&backend, req, &progress_sender, &AtomicBool::new(false)).is_ok());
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
fn print_worker_request_shutdown_and_shutdown_until_respects_deadline() {
    let mut worker = PrintWorker::spawn_fake_idle().expect("worker starts");
    worker.request_shutdown();
    assert!(worker
        .shutdown_until(Instant::now() + Duration::from_millis(250))
        .is_ok());
    assert!(worker
        .shutdown_until(Instant::now() + Duration::from_millis(10))
        .is_ok());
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
