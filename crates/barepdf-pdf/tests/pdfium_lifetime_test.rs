use barepdf_core::PdfError;
use barepdf_pdf::pdfium_lifetime::{
    pdfium_ffi_lock, resolve_pdfium_library_path_with_policy, yield_ffi_between_pages, FfiPriority,
    PriorityFfiGate,
};
use std::fs;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::tempdir;

#[test]
fn priority_ffi_gate_synchronizes_and_fails_closed_on_poison() {
    let gate = Arc::new(PriorityFfiGate::new());

    // 1. Basic lock acquisition on an isolated gate (never poisons global PDFIUM_FFI_GATE)
    {
        let _guard = gate.acquire(FfiPriority::Background).expect("acquire");
    }

    // 2. Poison the isolated gate in a child thread
    let panic_gate = Arc::clone(&gate);
    let handle = std::thread::spawn(move || {
        let _guard = panic_gate
            .acquire(FfiPriority::Background)
            .expect("acquire");
        panic!("simulated worker thread panic while holding gate");
    });
    let join_result = handle.join();
    assert!(join_result.is_err(), "thread should have panicked");

    // 3. Verify fail-closed behavior after poison
    assert!(gate.is_poisoned());
    assert!(matches!(
        gate.acquire(FfiPriority::Background),
        Err(PdfError::PlatformError(_))
    ));
    assert!(matches!(
        gate.acquire(FfiPriority::Interactive),
        Err(PdfError::PlatformError(_))
    ));
}

#[test]
fn pdfium_library_resolution_rejects_cwd_and_fallbacks_when_disabled() {
    let dir = tempdir().expect("tempdir");
    let fake_bin_dir = dir.path().join("bin");
    fs::create_dir_all(&fake_bin_dir).expect("create fake bin dir");
    let fake_exe = fake_bin_dir.join("barepdf.exe");
    fs::write(&fake_exe, b"MZfakeexe").expect("write fake exe");

    let dll_name = "pdfium.dll";

    // Scenario A: No sibling DLL exists, fallbacks disabled (Release mode policy)
    let resolved = resolve_pdfium_library_path_with_policy(&fake_exe, dll_name, false);
    assert!(
        resolved.is_none(),
        "When fallbacks are disabled, non-sibling paths must be rejected"
    );

    // Scenario B: Sibling DLL exists next to the exe -> Accepted in both modes
    let sibling_dll = fake_bin_dir.join(dll_name);
    fs::write(&sibling_dll, b"fake dll content").expect("write fake sibling dll");

    let resolved_release = resolve_pdfium_library_path_with_policy(&fake_exe, dll_name, false);
    assert_eq!(
        resolved_release,
        Some(sibling_dll.clone()),
        "Sibling DLL must be accepted when fallbacks are disabled"
    );

    // Scenario C: No sibling DLL in bin, but DLL exists in exe.parent().parent()
    let other_dir = tempdir().expect("tempdir");
    let nested_bin = other_dir.path().join("sub").join("bin");
    fs::create_dir_all(&nested_bin).expect("create nested bin");
    let nested_exe = nested_bin.join("barepdf.exe");
    fs::write(&nested_exe, b"MZfakeexe").expect("write fake exe");
    let parent_parent_dll = other_dir.path().join("sub").join(dll_name);
    fs::write(&parent_parent_dll, b"fake parent-parent dll").expect("write parent parent dll");

    let resolved_release_c = resolve_pdfium_library_path_with_policy(&nested_exe, dll_name, false);
    assert!(
        resolved_release_c.is_none(),
        "Release policy must reject parent-parent DLL fallback"
    );

    let resolved_debug_c = resolve_pdfium_library_path_with_policy(&nested_exe, dll_name, true);
    assert_eq!(
        resolved_debug_c,
        Some(parent_parent_dll),
        "Debug policy should accept parent-parent DLL fallback"
    );
}

#[test]
fn interactive_priority_acquires_ahead_of_waiting_background_tasks() {
    let gate = Arc::new(PriorityFfiGate::new());
    let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let (bg_entering_tx, bg_entering_rx) = mpsc::channel();

    let initial_guard = gate.acquire(FfiPriority::Background).expect("acquire");

    let bg_gate = Arc::clone(&gate);
    let bg_order = Arc::clone(&order);
    let bg_handle = std::thread::spawn(move || {
        bg_entering_tx.send(()).expect("signal background start");
        let _guard = bg_gate.acquire(FfiPriority::Background).expect("acquire");
        bg_order.lock().expect("lock order").push("background");
    });

    bg_entering_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("background thread started");
    std::thread::sleep(Duration::from_millis(20));

    let interactive_gate = Arc::clone(&gate);
    let interactive_order = Arc::clone(&order);
    let interactive_handle = std::thread::spawn(move || {
        let _guard = interactive_gate
            .acquire(FfiPriority::Interactive)
            .expect("acquire");
        interactive_order
            .lock()
            .expect("lock order")
            .push("interactive");
    });

    let deadline = Instant::now() + Duration::from_secs(2);
    while !gate.has_interactive_waiters() {
        assert!(
            Instant::now() < deadline,
            "interactive waiter did not register in time"
        );
        std::thread::yield_now();
    }

    drop(initial_guard);

    interactive_handle.join().expect("interactive join");
    bg_handle.join().expect("background join");

    assert!(!gate.has_interactive_waiters());
    assert_eq!(
        *order.lock().expect("lock order"),
        vec!["interactive", "background"]
    );
}

#[test]
fn yield_ffi_between_pages_hands_off_to_waiting_interactive_and_resumes_background() {
    let gate = Arc::new(PriorityFfiGate::new());
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let (page0_done_tx, page0_done_rx) = mpsc::channel();

    let bg_gate = Arc::clone(&gate);
    let bg_events = Arc::clone(&events);
    let bg_handle = std::thread::spawn(move || {
        let mut guard = Some(bg_gate.acquire(FfiPriority::Background).expect("acquire"));
        for page in 0..4_u32 {
            bg_events
                .lock()
                .expect("lock events")
                .push(format!("bg-page-{page}"));
            if page == 0 {
                page0_done_tx.send(()).expect("signal page 0 complete");
                let deadline = Instant::now() + Duration::from_secs(2);
                while !bg_gate.has_interactive_waiters() {
                    assert!(
                        Instant::now() < deadline,
                        "interactive task did not start waiting"
                    );
                    std::thread::yield_now();
                }
            }
            yield_ffi_between_pages(&bg_gate, &mut guard).expect("yield succeeds");
            assert!(
                guard.is_some(),
                "background guard must be re-acquired after yielding"
            );
        }
    });

    page0_done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("background completed page 0");

    let interactive_gate = Arc::clone(&gate);
    let interactive_events = Arc::clone(&events);
    let interactive_handle = std::thread::spawn(move || {
        let _guard = interactive_gate
            .acquire(FfiPriority::Interactive)
            .expect("acquire");
        interactive_events
            .lock()
            .expect("lock events")
            .push("interactive".to_string());
    });

    interactive_handle.join().expect("interactive join");
    bg_handle.join().expect("background join");

    assert_eq!(
        *events.lock().expect("lock events"),
        vec![
            "bg-page-0",
            "interactive",
            "bg-page-1",
            "bg-page-2",
            "bg-page-3",
        ]
    );
}

#[test]
fn yield_ffi_between_pages_keeps_guard_when_no_interactive_waiter() {
    let gate = PriorityFfiGate::new();
    let mut guard = Some(gate.acquire(FfiPriority::Background).expect("acquire"));
    assert!(!gate.has_interactive_waiters());

    yield_ffi_between_pages(&gate, &mut guard).expect("yield succeeds");
    assert!(guard.is_some());
}

#[test]
fn priority_ffi_gate_fails_closed_after_panic_while_holding_interactive_guard() {
    let gate = Arc::new(PriorityFfiGate::new());
    let panic_gate = Arc::clone(&gate);

    let handle = std::thread::spawn(move || {
        let _guard = panic_gate
            .acquire(FfiPriority::Interactive)
            .expect("acquire");
        panic!("simulated panic while holding interactive guard");
    });
    assert!(handle.join().is_err());

    assert!(!gate.has_interactive_waiters());
    assert!(gate.is_poisoned());
    assert!(matches!(
        gate.acquire(FfiPriority::Background),
        Err(PdfError::PlatformError(_))
    ));
    assert!(matches!(
        gate.acquire(FfiPriority::Interactive),
        Err(PdfError::PlatformError(_))
    ));
}

#[test]
fn background_batch_and_interactive_render_contention_completes_within_bounds() {
    use barepdf_core::{PageIndex, Rotation};
    use barepdf_pdf::{
        OperationContext, PdfBackend, PdfOperationInput, PdfOperations, PdfiumEngine,
    };
    use pdfium_render::prelude::{PdfPagePaperSize, Pdfium};

    let dir = tempdir().expect("tempdir");
    let source = dir.path().join("synthetic_50p.pdf");
    let merged = dir.path().join("merged_50p.pdf");

    {
        let _lock = pdfium_ffi_lock().expect("acquire pdfium ffi lock");
        let _engine = PdfiumEngine::new().expect("PDFium engine initializes");
        let pdfium = Pdfium::default();
        let mut doc = pdfium.create_new_pdf().expect("create pdf");
        for _ in 0..50 {
            doc.pages_mut()
                .create_page_at_end(PdfPagePaperSize::a4())
                .expect("create page");
        }
        doc.save_to_file(&source).expect("save synthetic 50p pdf");
    }

    let engine = PdfiumEngine::new().expect("PDFium engine initializes");
    let interactive_doc = engine.open_path(&source, None).expect("open synthetic pdf");

    let bg_source = source.clone();
    let bg_merged = merged.clone();
    let bg_handle = std::thread::spawn(move || {
        PdfOperations::merge_files_with_context(
            &[PdfOperationInput::new(&bg_source, None)],
            &bg_merged,
            OperationContext::default(),
        )
    });

    let mut interactive_latencies = Vec::with_capacity(10);
    for _ in 0..10 {
        let start = Instant::now();
        let bitmap = interactive_doc
            .render_page(PageIndex::zero(), 200, 280, Rotation::Degrees0)
            .expect("interactive render succeeds during background merge");
        assert_eq!(bitmap.width(), 200);
        interactive_latencies.push(start.elapsed());
        std::thread::sleep(Duration::from_millis(2));
    }

    bg_handle
        .join()
        .expect("background merge thread must not panic")
        .expect("background merge succeeds");
    assert!(merged.is_file());

    interactive_latencies.sort();
    let max_latency = interactive_latencies.last().copied().unwrap_or_default();
    assert!(
        max_latency < Duration::from_secs(2),
        "interactive render under background contention took too long: {max_latency:?}"
    );
}
