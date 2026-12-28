use super::operations::{operation_error, ToolFailure};
use super::runner::send_event;
use super::staging::{move_staging_to_unique_dir, persist_file};
use super::{
    bounded, ExecutionResult, LazyToolWorker, SecretPassword, ToolEvent, ToolJobKey, ToolOperation,
    ToolOutcome, ToolRequest, ToolService, ToolWorker, ToolWorkerError, EVENT_CAPACITY,
};
use barepdf_core::{PageIndex, PdfError};
use barepdf_pdf::{PdfOperationProgress, PdfOperationStage};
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
    let mut request = ToolRequest::new(key, ToolOperation::Test);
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
        ExecutionResult::Cancelled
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
            ExecutionResult::Completed(ToolOutcome::Test)
        })
    }));

    let k1 = ToolJobKey::new(103, 1, 1);
    let _ = lazy
        .submit(ToolRequest::new(k1, ToolOperation::Test))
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
        .submit(ToolRequest::new(k2, ToolOperation::Test))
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
    let worker =
        ToolWorker::spawn_with_executor(|_request| ExecutionResult::Completed(ToolOutcome::Test))
            .expect("test worker starts");

    let key = ToolJobKey::new(201, 1, 1);
    let _ = worker.submit_test_job(key).expect("job queues");
    // We do NOT drain the event here; immediately shut down
    let mut worker = worker;
    assert!(worker.shutdown().is_ok());
}

#[test]
fn send_event_unblocks_immediately_on_shutdown_when_channel_is_full() {
    let (event_tx, _event_rx) = bounded(1);
    let (shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown = Arc::new(AtomicBool::new(false));
    let key = ToolJobKey::new(202, 1, 1);
    event_tx
        .try_send(ToolEvent::Cancelled { key })
        .expect("channel fills to capacity");

    let sender_shutdown = shutdown.clone();
    let started = Instant::now();
    let handle = std::thread::spawn(move || {
        send_event(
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
        ExecutionResult::Completed(ToolOutcome::Test)
    })
    .expect("test worker starts");

    for seq in 1..=(EVENT_CAPACITY as u64 + 1) {
        let key = ToolJobKey::new(300 + seq, 1, 1);
        loop {
            match worker.submit_test_job(key) {
                Ok(_) => break,
                Err(ToolWorkerError::Busy) => std::thread::yield_now(),
                Err(err) => panic!("unexpected submit error: {err}"),
            }
        }
        let seq_usize = usize::try_from(seq).expect("seq fits in usize");
        while worker.terminal_receiver.len() < seq_usize.min(EVENT_CAPACITY) {
            std::thread::yield_now();
        }
    }
    while executed.load(Ordering::Acquire) <= EVENT_CAPACITY {
        std::thread::yield_now();
    }
    std::thread::sleep(Duration::from_millis(5));

    let started = Instant::now();
    assert!(worker.shutdown().is_ok());
    assert!(
        started.elapsed() < Duration::from_millis(50),
        "ToolWorker::shutdown took {:?} when event channel was full",
        started.elapsed()
    );
}

#[test]
fn tool_operation_supports_crop_and_reorder() {
    use barepdf_core::{CompressionMode, PageCropRect};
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
        outcome: ToolOutcome::Test,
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
            cb(PdfOperationProgress {
                stage: PdfOperationStage::Preparing,
                current: 0,
                total: 2,
                detail: "preparing".into(),
            });
            cb(PdfOperationProgress {
                stage: PdfOperationStage::ProcessingPage,
                current: 1,
                total: 2,
                detail: "page 1".into(),
            });
            cb(PdfOperationProgress {
                stage: PdfOperationStage::ProcessingPage,
                current: 2,
                total: 2,
                detail: "page 2".into(),
            });
            cb(PdfOperationProgress {
                stage: PdfOperationStage::Finalizing,
                current: 2,
                total: 2,
                detail: "done".into(),
            });
        }
        ExecutionResult::Completed(ToolOutcome::Test)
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
                u32::try_from(EVENT_CAPACITY * 4).expect("event capacity fits in u32");
            for step in 1..=total_steps {
                cb(PdfOperationProgress {
                    stage: PdfOperationStage::ProcessingPage,
                    current: step,
                    total: total_steps,
                    detail: format!("step {step}"),
                });
            }
        }
        ExecutionResult::Completed(ToolOutcome::Test)
    })
    .expect("worker starts");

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

    assert!(progress_count > 0 && progress_count < EVENT_CAPACITY);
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
    pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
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
    fs::write(&source, pdf).expect("write 200-page PDF");

    let worker = ToolWorker::spawn().expect("tool worker spawns");
    let key = ToolJobKey::new(900, 1, 1);
    let token = worker
        .submit(ToolRequest::new(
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
    let tmp_entries: Vec<_> = fs::read_dir(dir.path())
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

    let moved =
        move_staging_to_unique_dir(staging, dir.path(), "report").expect("move staging directory");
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
    let (tx, rx) = bounded(1);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown = Arc::new(AtomicBool::new(false));
    let key1 = ToolJobKey::new(401, 1, 1);
    let key2 = ToolJobKey::new(402, 1, 1);
    tx.try_send(ToolEvent::Cancelled { key: key1 })
        .expect("fill channel");

    let sender_tx = tx.clone();
    let sender_shutdown = shutdown.clone();
    let handle = std::thread::spawn(move || {
        send_event(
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
                u32::try_from(EVENT_CAPACITY * 2).expect("event capacity fits in u32");
            for i in 0..total_steps {
                cb(PdfOperationProgress {
                    stage: PdfOperationStage::EncodingOutput,
                    current: i,
                    total: total_steps,
                    detail: String::new(),
                });
            }
        }
        let _ = request;
        ExecutionResult::Completed(ToolOutcome::Test)
    })
    .expect("worker starts");

    let key = ToolJobKey::new(501, 1, 1);
    worker.submit_test_job(key).expect("submit job");
    let terminal = worker
        .terminal_receiver
        .recv_timeout(Duration::from_secs(1))
        .expect("terminal event must arrive without dropping");
    assert!(matches!(terminal, ToolEvent::Completed { key: k, .. } if k == key));
    assert_eq!(worker.progress_receiver.len(), EVENT_CAPACITY - 1);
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
