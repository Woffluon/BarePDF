#![allow(deprecated)]

use super::{
    consume_ui_password,
    drawing::{erase_strokes_near, selection_to_highlight_quads},
    navigation::{is_safe_external_link_url, parse_zoom_percent},
    print::{parse_print_preview_pages, print_preview_dimensions, DeferredPrinterSink},
    tools::{selected_tool_pages, toggle_tool_page_selection, tool_drop_paths},
};
use crate::presentation::state::{PrintPreviewState, PRINT_PREVIEW_REQUEST_MASK};
use barepdf_core::page_range::PageRangeError;
use barepdf_core::{
    DocumentId, GlyphRect, InkColor, InkStroke, PageCount, PageIndex, PageTextGeometry, RequestId,
    Rotation, MAX_PASSWORD_BYTES,
};
use barepdf_platform::printing::{PrintError, PrintJobId, PrintPage, PrinterSink};
use barepdf_render::RenderGeneration;
use slint::SharedString;
use std::path::PathBuf;

fn page_count(value: u32) -> PageCount {
    PageCount::new(value).expect("test page count")
}

fn doc_id(raw: u64) -> DocumentId {
    DocumentId::new(raw).expect("non-zero test document id")
}

fn req_id(raw: u64) -> RequestId {
    RequestId::new(raw).expect("non-zero test request id")
}

fn gen(raw: u64) -> RenderGeneration {
    RenderGeneration::new(raw)
}

struct StubPdfDoc {
    pages: u32,
    dimensions: (f32, f32),
}

impl crate::infrastructure::pdf_runtime::PdfDocument for StubPdfDoc {
    fn page_count(&self) -> Result<PageCount, barepdf_core::PdfError> {
        Ok(page_count(self.pages))
    }
    fn page_dimensions(
        &self,
        _page_index: PageIndex,
    ) -> Result<(f32, f32), barepdf_core::PdfError> {
        Ok(self.dimensions)
    }
    fn render_page(
        &self,
        _page_index: PageIndex,
        _target_width: u32,
        _target_height: u32,
        _rotation: Rotation,
    ) -> Result<barepdf_core::RawBitmap, barepdf_core::PdfError> {
        barepdf_core::RawBitmap::new(1, 1, vec![0, 0, 0, 255])
            .map_err(|e| barepdf_core::PdfError::InvalidPdfReason(e.to_string()))
    }
    fn extract_text(&self, _page_index: PageIndex) -> Result<String, barepdf_core::PdfError> {
        Ok(String::new())
    }
    fn extract_text_spans(
        &self,
        _page_index: PageIndex,
    ) -> Result<Vec<crate::infrastructure::pdf_runtime::TextSpan>, barepdf_core::PdfError> {
        Ok(Vec::new())
    }
    fn get_page_text_geometry(
        &self,
        page_index: PageIndex,
    ) -> Result<PageTextGeometry, barepdf_core::PdfError> {
        Ok(PageTextGeometry {
            page_index,
            glyphs: Vec::new(),
            links: Vec::new(),
        })
    }
    fn get_outline(
        &self,
    ) -> Result<Vec<crate::infrastructure::pdf_runtime::OutlineNode>, barepdf_core::PdfError> {
        Ok(Vec::new())
    }
}

struct StubBackend {
    pages: u32,
    dimensions: (f32, f32),
}

impl StubBackend {
    fn new(pages: u32, dimensions: (f32, f32)) -> Self {
        Self { pages, dimensions }
    }
}

impl crate::infrastructure::pdf_runtime::PdfBackend for StubBackend {
    fn open_path(
        &self,
        _path: &std::path::Path,
        _password: Option<&str>,
    ) -> Result<Box<dyn crate::infrastructure::pdf_runtime::PdfDocument>, barepdf_core::PdfError>
    {
        Ok(Box::new(StubPdfDoc {
            pages: self.pages,
            dimensions: self.dimensions,
        }))
    }
    fn open_bytes(
        &self,
        _bytes: Vec<u8>,
        _password: Option<&str>,
    ) -> Result<Box<dyn crate::infrastructure::pdf_runtime::PdfDocument>, barepdf_core::PdfError>
    {
        Ok(Box::new(StubPdfDoc {
            pages: self.pages,
            dimensions: self.dimensions,
        }))
    }
}

fn page_stroke_profile(
    app: &crate::presentation::state::AppState,
    doc_id: DocumentId,
) -> (usize, usize) {
    app.drawing.annotations.get(&doc_id).map_or((0, 0), |ann| {
        (
            ann.strokes.iter().filter(|s| s.page.get() == 1).count(),
            ann.strokes
                .iter()
                .filter(|s| s.page.get() == 1)
                .map(|stroke| stroke.points.len())
                .sum::<usize>(),
        )
    })
}

#[test]
fn print_preview_initializes_duplex_to_single_sided() {
    let document = doc_id(7);
    let mut preview = PrintPreviewState::default();
    preview.open(document, gen(11), page_count(4), PageIndex::zero());
    assert_eq!(preview.duplex, 0);
}

#[test]
fn print_preview_accepts_only_the_latest_matching_render_once() {
    let document = doc_id(7);
    let mut preview = PrintPreviewState::default();
    preview.open(document, gen(11), page_count(4), PageIndex::zero());
    let first = req_id(PRINT_PREVIEW_REQUEST_MASK | 1);
    let latest = req_id(PRINT_PREVIEW_REQUEST_MASK | 2);
    preview.expect_render(first, PageIndex::zero());
    preview.step_next_page();
    preview.expect_render(latest, PageIndex::from_raw(1));

    assert!(!preview.accept_render(first, document, gen(11), PageIndex::zero()));
    assert!(!preview.accept_render(latest, doc_id(8), gen(11), PageIndex::from_raw(1)));
    assert!(!preview.accept_render(latest, document, gen(12), PageIndex::from_raw(1)));
    assert!(preview.accept_render(latest, document, gen(11), PageIndex::from_raw(1)));
    assert!(!preview.accept_render(latest, document, gen(11), PageIndex::from_raw(1)));
}

#[test]
fn closing_print_preview_rejects_an_in_flight_render() {
    let document = doc_id(7);
    let mut preview = PrintPreviewState::default();
    preview.open(document, gen(11), page_count(2), PageIndex::zero());
    let request = req_id(PRINT_PREVIEW_REQUEST_MASK | 3);
    preview.expect_render(request, PageIndex::zero());

    preview.close();

    assert!(!preview.accept_render(request, document, gen(11), PageIndex::zero()));
}

#[test]
fn test_parse_print_preview_pages() {
    let pages = page_count(10);
    // Valid single
    assert_eq!(
        parse_print_preview_pages("1", pages),
        Ok(vec![PageIndex::from_raw(0)])
    );
    // Valid range
    assert_eq!(
        parse_print_preview_pages("2-4", pages),
        Ok(vec![
            PageIndex::from_raw(1),
            PageIndex::from_raw(2),
            PageIndex::from_raw(3),
        ])
    );
    // Multi-range out of order with deduplication
    assert_eq!(
        parse_print_preview_pages("5, 1, 3, 2-4, 5", pages),
        Ok(vec![
            PageIndex::from_raw(0),
            PageIndex::from_raw(1),
            PageIndex::from_raw(2),
            PageIndex::from_raw(3),
            PageIndex::from_raw(4),
        ])
    );
    // Empty or whitespace input returns all pages
    assert_eq!(
        parse_print_preview_pages("", page_count(3)),
        Ok(vec![
            PageIndex::from_raw(0),
            PageIndex::from_raw(1),
            PageIndex::from_raw(2),
        ])
    );
    assert_eq!(
        parse_print_preview_pages("   ", page_count(2)),
        Ok(vec![PageIndex::from_raw(0), PageIndex::from_raw(1)])
    );
    // Whitespace within ranges and list
    assert_eq!(
        parse_print_preview_pages(" 1 - 3 ,  5 ", pages),
        Ok(vec![
            PageIndex::from_raw(0),
            PageIndex::from_raw(1),
            PageIndex::from_raw(2),
            PageIndex::from_raw(4),
        ])
    );
    // Upper boundary limits
    assert_eq!(
        parse_print_preview_pages("10", pages),
        Ok(vec![PageIndex::from_raw(9)])
    );
    assert_eq!(
        parse_print_preview_pages("9-10", pages),
        Ok(vec![PageIndex::from_raw(8), PageIndex::from_raw(9)])
    );
    // Single page document
    let single_page = page_count(1);
    assert_eq!(
        parse_print_preview_pages("1", single_page),
        Ok(vec![PageIndex::from_raw(0)])
    );
    assert!(matches!(
        parse_print_preview_pages("2", single_page),
        Err(PageRangeError::PageOutOfRange { .. })
    ));
    // Out of bounds
    assert!(matches!(
        parse_print_preview_pages("11", pages),
        Err(PageRangeError::PageOutOfRange { .. })
    ));
    assert!(matches!(
        parse_print_preview_pages("1-12", pages),
        Err(PageRangeError::PageOutOfRange { .. })
    ));
    assert!(matches!(
        parse_print_preview_pages("11-15", pages),
        Err(PageRangeError::PageOutOfRange { .. })
    ));
    assert_eq!(
        parse_print_preview_pages("0", pages),
        Err(PageRangeError::ZeroPageNumber)
    );
    assert_eq!(
        parse_print_preview_pages("0-3", pages),
        Err(PageRangeError::ZeroPageNumber)
    );
    // Invalid characters or formatting
    assert!(matches!(
        parse_print_preview_pages("abc", pages),
        Err(PageRangeError::InvalidSyntax(_))
    ));
    assert_eq!(
        parse_print_preview_pages("5-2", pages),
        Err(PageRangeError::InvalidRangeOrder { start: 5, end: 2 })
    );
    for bad in [
        "1--3", "1-", "-1", "-", "--", "1-3-5", ",,", ", 1", "1 ,", "1, , 2",
    ] {
        assert!(
            matches!(
                parse_print_preview_pages(bad, pages),
                Err(PageRangeError::InvalidSyntax(_))
            ),
            "expected InvalidSyntax for {bad:?}"
        );
    }
    // 64 KiB input limit and 10,000 segment limit enforced by PageRangeSelection::parse
    let oversized = format!("1{}", ",1".repeat(33_000));
    assert!(matches!(
        parse_print_preview_pages(&oversized, pages),
        Err(PageRangeError::InvalidSyntax(_))
    ));
    let too_many_segments = vec!["1"; 10_001].join(",");
    assert!(matches!(
        parse_print_preview_pages(&too_many_segments, pages),
        Err(PageRangeError::InvalidSyntax(_))
    ));
}

#[test]
fn print_preview_bitmap_fits_the_existing_thumbnail_budget() {
    let (width, height) = print_preview_dimensions((2_000.0, 1_000.0), Rotation::Degrees90);
    let bytes = u64::from(width) * u64::from(height) * 4;

    assert_eq!((width, height), (480, 960));
    assert!(bytes <= super::super::ui::THUMB_IMAGE_BUDGET as u64);
}

#[test]
fn parses_and_clamps_integer_zoom_percentages() {
    for (input, expected) in [
        ("125", Some(125)),
        (" 125% ", Some(125)),
        ("125 %", Some(125)),
        ("+125", Some(125)),
        ("0", Some(25)),
        ("-25", Some(25)),
        ("250", Some(250)),
        ("800", Some(800)),
        ("999", Some(800)),
    ] {
        assert_eq!(parse_zoom_percent(input), expected, "{input}");
    }
}

#[test]
fn rejects_non_integer_or_malformed_zoom_percentages() {
    for input in ["", "%", "125.0", "125%%", "abc", "+ 125"] {
        assert_eq!(parse_zoom_percent(input), None, "{input}");
    }
}

#[test]
fn tool_drop_uses_only_pdf_sources_without_opening_them() {
    assert_eq!(
        tool_drop_paths("C:/docs/one.pdf\nC:/docs/two.PDF\nC:/docs/note.txt"),
        vec![
            PathBuf::from("C:/docs/one.pdf"),
            PathBuf::from("C:/docs/two.PDF")
        ]
    );
}

#[test]
fn ctrl_selection_expands_existing_ranges_before_toggling_a_page() {
    assert_eq!(selected_tool_pages("1-3, 5", 5), vec![1, 2, 3, 5]);
    assert_eq!(selected_tool_pages("6", 5), Vec::<u32>::new());
}

#[test]
fn toggle_tool_page_selection_toggles_pages_without_ctrl() {
    assert_eq!(toggle_tool_page_selection("1, 3", 2, 5, false), "1, 2, 3");
    assert_eq!(toggle_tool_page_selection("", 1, 5, false), "1");
    assert_eq!(toggle_tool_page_selection("1-3", 5, 5, false), "1, 2, 3, 5");

    assert_eq!(toggle_tool_page_selection("1-3, 5", 2, 5, false), "1, 3, 5");
    assert_eq!(toggle_tool_page_selection("2", 2, 5, false), "");
}

#[test]
fn toggle_tool_page_selection_handles_shift_range_selection() {
    assert_eq!(toggle_tool_page_selection("2", 5, 5, true), "2-5");
    assert_eq!(toggle_tool_page_selection("5", 2, 5, true), "2-5");
    assert_eq!(toggle_tool_page_selection("2-4", 6, 10, true), "2-6");
    assert_eq!(toggle_tool_page_selection("", 3, 5, true), "3-3");
}

#[test]
fn external_link_url_scheme_validation_rejects_unsafe_schemes() {
    assert!(is_safe_external_link_url("https://example.com/doc"));
    assert!(is_safe_external_link_url("http://example.com"));
    assert!(is_safe_external_link_url("mailto:user@example.com"));
    assert!(!is_safe_external_link_url(
        "file:///C:/Windows/System32/cmd.exe"
    ));
    assert!(!is_safe_external_link_url("javascript:alert(1)"));
}

#[test]
fn selection_to_highlight_quads_merges_adjacent_glyphs_on_same_line() {
    let geom = PageTextGeometry {
        page_index: PageIndex::zero(),
        glyphs: vec![
            GlyphRect {
                ch: 'A',
                x: 10.0,
                y: 100.0,
                width: 8.0,
                height: 12.0,
            },
            GlyphRect {
                ch: 'B',
                x: 18.0,
                y: 100.0,
                width: 8.0,
                height: 12.0,
            },
        ],
        links: Vec::new(),
    };
    let quads = selection_to_highlight_quads(&geom, PageIndex::zero(), 0, 2, 200.0, 200.0);
    assert_eq!(quads.len(), 1);
    assert!((quads[0].x_norm - 0.05).abs() < 1e-4);
    assert!((quads[0].w_norm - 0.08).abs() < 1e-4);
}

#[test]
fn erase_strokes_near_removes_only_matching_page_stroke_within_radius() {
    let mut strokes = vec![
        InkStroke {
            page: PageIndex::zero(),
            points: vec![(0.2, 0.2), (0.3, 0.3)],
            color: InkColor::Black,
            width_pts: 4.0,
        },
        InkStroke {
            page: PageIndex::from_raw(1),
            points: vec![(0.2, 0.2)],
            color: InkColor::Red,
            width_pts: 4.0,
        },
    ];
    assert!(erase_strokes_near(
        &mut strokes,
        PageIndex::zero(),
        0.21,
        0.21,
        0.035
    ));
    assert_eq!(strokes.len(), 1);
    assert_eq!(strokes[0].page, PageIndex::from_raw(1));
}

#[test]
fn consume_ui_password_wraps_in_secret_and_rejects_oversized_inputs() {
    let mut valid = consume_ui_password("unlock-123").expect("valid password within byte limit");
    assert_eq!(valid.expose(), "unlock-123");
    valid.clear();
    assert_eq!(valid.bytes_for_test(), b"");

    let oversized = "x".repeat(MAX_PASSWORD_BYTES + 1);
    assert!(consume_ui_password(&oversized).is_err());
}

#[test]
fn deferred_printer_sink_defers_spooler_initialization_until_worker_begin() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    struct DummySink(PrintJobId);
    impl PrinterSink for DummySink {
        fn job_id(&self) -> PrintJobId {
            self.0
        }
        fn target_dpi(&self) -> u16 {
            300
        }
        fn begin(&mut self, _title: &str) -> Result<(), PrintError> {
            Ok(())
        }
        fn write_page(&mut self, _page: PrintPage<'_>) -> Result<(), PrintError> {
            Ok(())
        }
        fn finish(self: Box<Self>) -> Result<(), PrintError> {
            Ok(())
        }
    }

    let job_id = PrintJobId::new(42).expect("valid job id");
    let initialized = Arc::new(AtomicBool::new(false));
    let initialized_for_factory = initialized.clone();

    let mut sink: Box<dyn PrinterSink> =
        Box::new(DeferredPrinterSink::new(job_id, 300, move || {
            initialized_for_factory.store(true, Ordering::SeqCst);
            Ok(Box::new(DummySink(job_id)))
        }));

    assert!(!initialized.load(Ordering::SeqCst));
    assert_eq!(sink.job_id(), job_id);
    assert_eq!(sink.target_dpi(), 300);

    assert!(sink.begin("doc.pdf").is_ok());
    assert!(initialized.load(Ordering::SeqCst));
    assert!(sink.finish().is_ok());
}

#[test]
fn wave2_drawing_segment_eraser_removes_strokes_along_drag_path() {
    use crate::presentation::state::ERASER_RADII;
    use barepdf_core::{erase_ink_strokes_along_segment, InkColor, InkStroke, PageIndex};

    let page = PageIndex::zero();
    let mut strokes = vec![
        InkStroke {
            page,
            points: vec![(0.5, 0.1), (0.5, 0.9)],
            color: InkColor::Black,
            width_pts: 2.0,
        },
        InkStroke {
            page,
            points: vec![(0.1, 0.1), (0.2, 0.2)],
            color: InkColor::Red,
            width_pts: 2.0,
        },
    ];

    let radius = ERASER_RADII[1];
    let modified =
        erase_ink_strokes_along_segment(&mut strokes, page, (0.4, 0.5), (0.6, 0.5), radius, radius);

    assert!(modified);
    assert_eq!(strokes.len(), 3);
}

#[test]
fn wave2_smooth_ink_points_subdivides_strokes() {
    use barepdf_core::smooth_ink_points;

    let points = vec![(0.0, 0.0), (0.5, 0.5), (1.0, 0.0)];
    let smoothed = smooth_ink_points(&points);
    assert!(smoothed.len() > points.len());
    assert_eq!(smoothed.first().copied(), Some((0.0, 0.0)));
    assert_eq!(smoothed.last().copied(), Some((1.0, 0.0)));
}

#[test]
fn add_free_text_annotation_adds_to_document_annotations() {
    use crate::application::ReadyDocument;
    use crate::presentation::callbacks::drawing::add_free_text_annotation;
    use crate::presentation::state::AppState;
    use barepdf_core::{PageCount, UserPreferences};
    use std::time::Instant;

    let mut app = AppState::new(UserPreferences::default());
    let doc_id = doc_id(1);
    app.application
        .tabs
        .open(PathBuf::from("test.pdf"), "test.pdf".to_string());
    if let Some(tab) = app.application.tabs.active_mut() {
        tab.document.active = Some(ReadyDocument::new(
            doc_id,
            PathBuf::from("test.pdf"),
            PageCount::new(1).unwrap(),
            Instant::now(),
        ));
    }
    app.set_first_page_dimensions((600.0, 800.0));
    app.set_page_dimensions(std::sync::Arc::new(vec![(600.0, 800.0)]));

    add_free_text_annotation(
        &mut app,
        0,
        0.1,
        0.2,
        "Hello Typewriter".to_string(),
        14.0,
        [0, 0, 0, 255],
    );

    let ann = app
        .drawing
        .annotations
        .get(&doc_id)
        .expect("annotations exist");
    assert_eq!(ann.free_texts.len(), 1);
    let ft = &ann.free_texts[0];
    assert_eq!(ft.text, "Hello Typewriter");
    assert_eq!(ft.page_index, PageIndex::zero());
    assert!((ft.x - 60.0).abs() < 1.0);
    assert!((ft.y - 640.0).abs() < 1.0);
}

#[test]
fn app_state_file_watcher_lifecycle_and_channel() {
    use crate::presentation::state::AppState;
    use barepdf_core::UserPreferences;

    let mut app = AppState::new(UserPreferences::default());
    assert!(app.file_watcher.is_none());

    let temp_file = tempfile::NamedTempFile::new().expect("temp file");
    app.start_file_watcher(temp_file.path());
    assert!(app.file_watcher.is_some());

    app.notify_file_changed(temp_file.path().to_path_buf());
    assert_eq!(
        app.try_recv_file_change(),
        Some(temp_file.path().to_path_buf())
    );

    app.stop_file_watcher();
    assert!(app.file_watcher.is_none());
}

#[test]
fn drawing_tool_selection_is_mutually_exclusive() {
    crate::presentation::test_support::run_on_ui_thread(|| {
        use crate::presentation::callbacks::drawing::sync_drawing_tool_ui;
        use crate::presentation::state::{AppState, DrawingTool};
        use barepdf_core::UserPreferences;

        let mut app = AppState::new(UserPreferences::default());
        let window = barepdf_ui::AppWindow::new().expect("slint app window");

        // Initially pan_mode is true
        assert!(app.drawing.is_pan());
        assert!(!app.drawing.is_eraser());
        assert!(!app.drawing.is_typewriter());
        sync_drawing_tool_ui(&app, &window);
        assert!(window.get_pan_mode_active());
        assert!(!window.get_drawing_eraser_active());
        assert!(!window.get_drawing_typewriter_active());

        // Activate Pen -> Pan/Eraser/Typewriter false
        app.activate_drawing_tool(DrawingTool::Pen);
        assert!(!app.drawing.is_pan());
        assert!(!app.drawing.is_eraser());
        assert!(!app.drawing.is_typewriter());
        sync_drawing_tool_ui(&app, &window);
        assert!(!window.get_pan_mode_active());
        assert!(!window.get_drawing_eraser_active());
        assert!(!window.get_drawing_typewriter_active());

        // Activate Eraser -> Eraser true, Pan/Typewriter false
        app.activate_drawing_tool(DrawingTool::Eraser);
        assert!(!app.drawing.is_pan());
        assert!(app.drawing.is_eraser());
        assert!(!app.drawing.is_typewriter());
        sync_drawing_tool_ui(&app, &window);
        assert!(!window.get_pan_mode_active());
        assert!(window.get_drawing_eraser_active());
        assert!(!window.get_drawing_typewriter_active());

        // Activate Typewriter -> Typewriter true, Pan/Eraser false
        app.activate_drawing_tool(DrawingTool::Typewriter);
        assert!(!app.drawing.is_pan());
        assert!(!app.drawing.is_eraser());
        assert!(app.drawing.is_typewriter());
        sync_drawing_tool_ui(&app, &window);
        assert!(!window.get_pan_mode_active());
        assert!(!window.get_drawing_eraser_active());
        assert!(window.get_drawing_typewriter_active());

        // Activate Pan -> Pan true, Eraser/Typewriter false
        app.activate_drawing_tool(DrawingTool::Pan);
        assert!(app.drawing.is_pan());
        assert!(!app.drawing.is_eraser());
        assert!(!app.drawing.is_typewriter());
        sync_drawing_tool_ui(&app, &window);
        assert!(window.get_pan_mode_active());
        assert!(!window.get_drawing_eraser_active());
        assert!(!window.get_drawing_typewriter_active());
    });
}

#[test]
fn select_drawing_tool_callback_switches_all_tools() {
    crate::presentation::test_support::run_on_ui_thread(|| {
        use crate::presentation::callbacks::drawing::sync_drawing_tool_ui;
        use crate::presentation::state::{AppState, DrawingTool};
        use barepdf_core::UserPreferences;
        use slint::ComponentHandle;

        let state = std::rc::Rc::new(std::cell::RefCell::new(AppState::new(
            UserPreferences::default(),
        )));
        let window = barepdf_ui::AppWindow::new().expect("slint app window");

        let weak = window.as_weak();
        let state_tool = state.clone();
        window.on_select_drawing_tool(move |tool_id| {
            let mut app = state_tool.borrow_mut();
            match tool_id {
                0 => app.activate_drawing_tool(DrawingTool::Pan),
                2 => app.activate_drawing_tool(DrawingTool::Eraser),
                3 => app.activate_drawing_tool(DrawingTool::Typewriter),
                _ => app.activate_drawing_tool(DrawingTool::Pen),
            }
            if let Some(window) = weak.upgrade() {
                sync_drawing_tool_ui(&app, &window);
            }
        });

        // Select Pan (0)
        window.invoke_select_drawing_tool(0);
        assert!(window.get_pan_mode_active());
        assert!(!window.get_drawing_eraser_active());
        assert!(!window.get_drawing_typewriter_active());

        // Select Pen (1)
        window.invoke_select_drawing_tool(1);
        assert!(!window.get_pan_mode_active());
        assert!(!window.get_drawing_eraser_active());
        assert!(!window.get_drawing_typewriter_active());

        // Select Eraser (2)
        window.invoke_select_drawing_tool(2);
        assert!(!window.get_pan_mode_active());
        assert!(window.get_drawing_eraser_active());
        assert!(!window.get_drawing_typewriter_active());

        // Select Typewriter (3)
        window.invoke_select_drawing_tool(3);
        assert!(!window.get_pan_mode_active());
        assert!(!window.get_drawing_eraser_active());
        assert!(window.get_drawing_typewriter_active());
    });
}

#[test]
fn typewriter_pointer_down_opens_dialog_and_custom_text_note_inserts() {
    use crate::application::ReadyDocument;
    use crate::presentation::callbacks::drawing::sync_drawing_tool_ui;
    use crate::presentation::state::{AppState, DrawingTool};
    use barepdf_core::{InkColor, PageCount, PageIndex, UserPreferences};
    use std::path::PathBuf;
    use std::time::Instant;

    crate::presentation::test_support::run_on_ui_thread(|| {
        let state = std::rc::Rc::new(std::cell::RefCell::new(AppState::new(
            UserPreferences::default(),
        )));
        let doc_id = doc_id(42);
        {
            let mut app = state.borrow_mut();
            app.application
                .tabs
                .open(PathBuf::from("doc.pdf"), "doc.pdf".to_string());
            if let Some(tab) = app.application.tabs.active_mut() {
                tab.document.active = Some(ReadyDocument::new(
                    doc_id,
                    PathBuf::from("doc.pdf"),
                    PageCount::new(2).unwrap(),
                    Instant::now(),
                ));
            }
            app.set_first_page_dimensions((600.0, 800.0));
            app.set_page_dimensions(std::sync::Arc::new(vec![(600.0, 800.0), (600.0, 800.0)]));
            app.activate_drawing_tool(DrawingTool::Typewriter);
            app.drawing.drawing_color = InkColor::Blue;
        }
        let window = barepdf_ui::AppWindow::new().expect("slint app window");
        sync_drawing_tool_ui(&state.borrow(), &window);
        assert!(window.get_drawing_typewriter_active());
        wire_typewriter_test_callbacks(&window, &state);
        assert!(!window.get_text_note_dialog_open());
        window.invoke_drawing_pointer_down(1, 0.25, 0.40);
        assert!(window.get_text_note_dialog_open());
        assert_eq!(window.get_text_note_page_index(), 1);
        assert!((window.get_text_note_norm_x() - 0.25).abs() < 1e-4);
        assert!((window.get_text_note_norm_y() - 0.40).abs() < 1e-4);
        assert_eq!(window.get_text_note_color_index(), 2);
        assert!(!state.borrow().drawing.annotations.contains_key(&doc_id));
        window.invoke_request_add_free_text(1, 0.25, 0.40, "Custom Reviewed Text".into(), 18.0, 2);
        let app = state.borrow();
        let ann = app
            .drawing
            .annotations
            .get(&doc_id)
            .expect("annotations exist");
        assert_eq!(ann.free_texts.len(), 1);
        let ft = &ann.free_texts[0];
        assert_eq!(ft.page_index, PageIndex::from_raw(1));
        assert_eq!(ft.text, "Custom Reviewed Text");
        assert!((ft.font_size - 18.0).abs() < 1e-4);
        assert_eq!(ft.color_rgba, [30, 100, 220, 255]);
    });
}

fn wire_typewriter_test_callbacks(
    window: &barepdf_ui::AppWindow,
    state: &std::rc::Rc<std::cell::RefCell<crate::presentation::state::AppState>>,
) {
    use crate::presentation::callbacks::drawing::{add_free_text_annotation, sync_drawing_tool_ui};
    use crate::presentation::state::DrawingTool;
    use slint::ComponentHandle;

    let weak = window.as_weak();
    let state_draw_down = state.clone();
    window.on_drawing_pointer_down(move |page, nx, ny| {
        if page < 0 {
            return;
        }
        let Some(window) = weak.upgrade() else {
            return;
        };
        let app = state_draw_down.borrow();
        let Some(_doc_id) = app.active_document() else {
            return;
        };
        let page_idx = PageIndex::from_raw(u32::try_from(page).unwrap_or(0));
        let pt = (nx.clamp(0.0, 1.0), ny.clamp(0.0, 1.0));
        if app.drawing.is_pan() {
            return;
        }
        if app.drawing.is_typewriter() {
            let color_index = match app.drawing.drawing_color {
                barepdf_core::InkColor::Black => 0,
                barepdf_core::InkColor::Red => 1,
                barepdf_core::InkColor::Blue => 2,
                barepdf_core::InkColor::Yellow => 3,
            };
            window.set_text_note_page_index(i32::try_from(page_idx.get()).unwrap_or(0));
            window.set_text_note_norm_x(pt.0);
            window.set_text_note_norm_y(pt.1);
            window.set_text_note_content("".into());
            window.set_text_note_color_index(color_index);
            window.set_text_note_dialog_open(true);
        }
    });
    let weak = window.as_weak();
    let state_free_text = state.clone();
    window.on_request_add_free_text(move |page_idx, nx, ny, text, font_size, color_index| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        if text.trim().is_empty() {
            return;
        }
        let mut app = state_free_text.borrow_mut();
        app.activate_drawing_tool(DrawingTool::Typewriter);
        sync_drawing_tool_ui(&app, &window);
        let color = match color_index {
            1 => [230, 50, 50, 255],
            2 => [30, 100, 220, 255],
            3 => [220, 180, 20, 255],
            _ => [0, 0, 0, 255],
        };
        add_free_text_annotation(
            &mut app,
            usize::try_from(page_idx).unwrap_or(0),
            nx,
            ny,
            text.to_string(),
            font_size,
            color,
        );
    });
}

#[test]
fn tab_close_prompts_for_unsaved_annotations_and_confirms_or_cancels() {
    crate::presentation::test_support::run_on_ui_thread(|| {
        let state = std::rc::Rc::new(std::cell::RefCell::new(
            crate::presentation::state::AppState::new(barepdf_core::UserPreferences::default()),
        ));
        let window = barepdf_ui::AppWindow::new().expect("slint app window");
        let scheduler = std::rc::Rc::new(
            barepdf_render::RenderScheduler::spawn(
                StubBackend::new(1, (600.0, 800.0)),
                barepdf_core::MemoryBudget::new(1024 * 1024),
            )
            .expect("scheduler spawns"),
        );
        crate::presentation::callbacks::tabs::connect_tab_callbacks(&window, &state, &scheduler);

        let doc_id = doc_id(10);
        let tab_id = state
            .borrow_mut()
            .application
            .tabs
            .open(std::path::PathBuf::from("test.pdf"), "test".into());
        let raw_id = match tab_id {
            crate::application::OpenTab::Created(id)
            | crate::application::OpenTab::Existing(id) => id.to_slint_id().unwrap_or(i32::MAX),
            crate::application::OpenTab::Full => panic!("tab creation failed"),
        };

        // Put doc in ready state and add an annotation
        if let Some(tab) = state.borrow_mut().application.tabs.active_mut() {
            tab.document.active = Some(crate::application::ReadyDocument::new(
                doc_id,
                std::path::PathBuf::from("test.pdf"),
                barepdf_core::PageCount::ONE,
                std::time::Instant::now(),
            ));
        }
        let mut ann = barepdf_core::DocumentAnnotations::default();
        ann.free_texts.push(barepdf_core::FreeTextAnnotation {
            id: uuid::Uuid::new_v4(),
            page_index: PageIndex::zero(),
            x: 0.1,
            y: 0.1,
            text: "Unsaved".into(),
            font_size: 14.0,
            color_rgba: [0, 0, 0, 255],
        });
        state.borrow_mut().drawing.annotations.insert(doc_id, ann);

        // Attempt closing tab -> should open unsaved drawings dialog
        window.invoke_request_close_tab(raw_id);
        assert!(window.get_unsaved_drawings_dialog_open());
        assert_eq!(state.borrow().pending_close_tab_id, Some(doc_id));

        // Cancel close
        window.invoke_cancel_close_tab();
        assert!(!window.get_unsaved_drawings_dialog_open());
        assert_eq!(state.borrow().pending_close_tab_id, None);
        assert!(state.borrow().drawing.annotations.contains_key(&doc_id));

        // Attempt closing tab again and confirm close
        window.invoke_request_close_tab(raw_id);
        assert!(window.get_unsaved_drawings_dialog_open());
        assert_eq!(state.borrow().pending_close_tab_id, Some(doc_id));

        window.invoke_confirm_close_tab();
        assert!(!window.get_unsaved_drawings_dialog_open());
        assert_eq!(state.borrow().pending_close_tab_id, None);
        assert!(!state.borrow().drawing.annotations.contains_key(&doc_id));
    });
}

#[test]
fn numpad_submit_page_valid_and_invalid() {
    crate::presentation::test_support::run_on_ui_thread(|| {
        let state = std::rc::Rc::new(std::cell::RefCell::new(
            crate::presentation::state::AppState::new(barepdf_core::UserPreferences::default()),
        ));
        let window = barepdf_ui::AppWindow::new().expect("slint app window");
        let scheduler = std::rc::Rc::new(
            barepdf_render::RenderScheduler::spawn(
                StubBackend::new(10, (600.0, 800.0)),
                barepdf_core::MemoryBudget::new(1024 * 1024),
            )
            .expect("scheduler spawns"),
        );
        crate::presentation::callbacks::navigation::connect_navigation_callbacks(
            &window, &state, &scheduler,
        );

        let doc_id = doc_id(1);
        state
            .borrow_mut()
            .application
            .tabs
            .open(std::path::PathBuf::from("test.pdf"), "test".into());

        if let Some(tab) = state.borrow_mut().application.tabs.active_mut() {
            tab.document.active = Some(crate::application::ReadyDocument::new(
                doc_id,
                std::path::PathBuf::from("test.pdf"),
                PageCount::new(10).unwrap(),
                std::time::Instant::now(),
            ));
        }

        assert_eq!(state.borrow().current_page().get(), 0);

        // Valid submit: target page 5 (1-based -> 0-based page index 4)
        window.invoke_submit_numpad_page(SharedString::from(" 5 "));
        assert_eq!(state.borrow().current_page().get(), 4);

        // Valid submit: target page 10
        window.invoke_submit_numpad_page(SharedString::from("10"));
        assert_eq!(state.borrow().current_page().get(), 9);

        // Invalid submit: out of bounds (15 > 10) -> stays at 9
        window.invoke_submit_numpad_page(SharedString::from("15"));
        assert_eq!(state.borrow().current_page().get(), 9);

        // Invalid submit: page 0 (0 < 1) -> stays at 9
        window.invoke_submit_numpad_page(SharedString::from("0"));
        assert_eq!(state.borrow().current_page().get(), 9);

        // Invalid submit: non-numeric string -> stays at 9
        window.invoke_submit_numpad_page(SharedString::from("abc"));
        assert_eq!(state.borrow().current_page().get(), 9);

        // Valid submit back to page 1 -> 0
        window.invoke_submit_numpad_page(SharedString::from("1"));
        assert_eq!(state.borrow().current_page().get(), 0);
    });
}

#[test]
fn drawing_palm_rejection_discards_short_accidental_taps() {
    use crate::application::ReadyDocument;
    use crate::presentation::callbacks::drawing::connect_annotation_and_signature_callbacks;
    use crate::presentation::state::{AppState, DrawingTool};
    use barepdf_core::{PageCount, UserPreferences};
    use std::path::PathBuf;
    use std::time::Instant;

    crate::presentation::test_support::run_on_ui_thread(|| {
        let state = std::rc::Rc::new(std::cell::RefCell::new(AppState::new(
            UserPreferences::default(),
        )));
        let doc_id = doc_id(42);
        {
            let mut app = state.borrow_mut();
            app.application
                .tabs
                .open(PathBuf::from("doc.pdf"), "doc.pdf".to_string());
            if let Some(tab) = app.application.tabs.active_mut() {
                tab.document.active = Some(ReadyDocument::new(
                    doc_id,
                    PathBuf::from("doc.pdf"),
                    PageCount::new(1).unwrap(),
                    Instant::now(),
                ));
            }
            app.set_first_page_dimensions((600.0, 800.0));
            app.set_page_dimensions(std::sync::Arc::new(vec![(600.0, 800.0)]));
            app.activate_drawing_tool(DrawingTool::Pen);
        }

        let window = barepdf_ui::AppWindow::new().expect("slint app window");
        let scheduler = std::rc::Rc::new(
            barepdf_render::RenderScheduler::spawn(
                StubBackend::new(1, (600.0, 800.0)),
                barepdf_core::MemoryBudget::new(1024 * 1024),
            )
            .expect("scheduler spawns"),
        );
        let dialogs = std::sync::Arc::new(crate::infrastructure::platform::PlatformFileDialogs);

        connect_annotation_and_signature_callbacks(&window, &state, &scheduler, dialogs);

        // Case 1: Accidental palm touch: immediate down and up (<50ms, movement < 0.003, points <= 1)
        window.invoke_drawing_pointer_down(0, 0.200, 0.200);
        window.invoke_drawing_pointer_up(0, 0.201, 0.201); // movement ~ 0.0014 < 0.003

        {
            let app = state.borrow();
            let ann = app.drawing.annotations.get(&doc_id);
            assert!(
                ann.is_none_or(|a| a.strokes.is_empty()),
                "Accidental palm tap should be discarded"
            );
            assert!(app.drawing.active_stroke.is_none());
        }

        // Case 2: Intentional stroke with drag movement > 0.003 and multiple points
        window.invoke_drawing_pointer_down(0, 0.200, 0.200);
        window.invoke_drawing_pointer_move(0, 0.250, 0.250);
        window.invoke_drawing_pointer_move(0, 0.300, 0.300);
        window.invoke_drawing_pointer_up(0, 0.300, 0.300);

        {
            let app = state.borrow();
            let ann = app
                .drawing
                .annotations
                .get(&doc_id)
                .expect("annotations exist");
            assert_eq!(
                ann.strokes.len(),
                1,
                "Intentional stroke should be preserved"
            );
            assert!(app.drawing.active_stroke.is_none());
        }
    });
}

#[test]
fn eraser_modification_invalidates_only_the_erased_page_overlay_cache() {
    use crate::application::ReadyDocument;
    use crate::presentation::callbacks::drawing::connect_annotation_and_signature_callbacks;
    use crate::presentation::state::{AppState, DrawingTool};
    use barepdf_core::{UserPreferences, ViewingMode};
    use std::time::Instant;

    crate::presentation::test_support::run_on_ui_thread(|| {
        let state = std::rc::Rc::new(std::cell::RefCell::new(AppState::new(
            UserPreferences::default(),
        )));
        let doc_id = doc_id(7);
        {
            let mut app = state.borrow_mut();
            app.application
                .tabs
                .open(PathBuf::from("doc.pdf"), "doc.pdf".to_string());
            if let Some(tab) = app.application.tabs.active_mut() {
                tab.document.active = Some(ReadyDocument::new(
                    doc_id,
                    PathBuf::from("doc.pdf"),
                    barepdf_core::PageCount::new(500).expect("page count"),
                    Instant::now(),
                ));
            }
            app.viewport_width = 1200;
            app.viewport_height = 900;
            app.set_first_page_dimensions((600.0, 800.0));
            app.set_page_dimensions(std::sync::Arc::new(vec![(600.0, 800.0); 500]));
            app.viewing_mode = ViewingMode::ContinuousVertical;
            app.set_zoom_mode(barepdf_core::ZoomMode::Custom(
                barepdf_core::ZoomFactor::default(),
            ));
            app.set_current_page(PageIndex::zero());
            app.activate_drawing_tool(DrawingTool::Eraser);
            let annotations = app.drawing.annotations.entry(doc_id).or_default();
            for page_index in [0u32, 1u32, 2u32] {
                annotations.strokes.push(InkStroke {
                    page: PageIndex::from_raw(page_index),
                    points: vec![(0.3, 0.3), (0.7, 0.7)],
                    color: InkColor::Black,
                    width_pts: 2.0,
                });
            }
        }

        let window = barepdf_ui::AppWindow::new().expect("slint app window");
        let scheduler = std::rc::Rc::new(
            barepdf_render::RenderScheduler::spawn(
                StubBackend::new(500, (600.0, 800.0)),
                barepdf_core::MemoryBudget::new(1024 * 1024),
            )
            .expect("scheduler spawns"),
        );
        let dialogs = std::sync::Arc::new(crate::infrastructure::platform::PlatformFileDialogs);
        connect_annotation_and_signature_callbacks(&window, &state, &scheduler, dialogs);
        crate::presentation::models::refresh_page_model(&mut state.borrow_mut(), &window);

        let (warmup_misses, page_1_before) = {
            let app = state.borrow();
            (
                app.drawing.page_overlay_cache.misses,
                page_stroke_profile(&app, doc_id),
            )
        };
        assert!(warmup_misses > 0, "warm-up must have rendered overlays");

        // Erase across the page-1 stroke: exactly the page-1 overlay changes.
        window.invoke_drawing_pointer_move(1, 0.65, 0.65);
        window.invoke_drawing_pointer_move(1, 0.35, 0.35);
        window.invoke_drawing_pointer_up(1, 0.35, 0.35);

        let (hits, misses, page_1_after) = {
            let app = state.borrow();
            (
                app.drawing.page_overlay_cache.hits,
                app.drawing.page_overlay_cache.misses,
                page_stroke_profile(&app, doc_id),
            )
        };
        assert_ne!(
            page_1_after, page_1_before,
            "erase must have modified the page-1 strokes (split, clip, or delete)"
        );
        assert!(
            hits >= 1,
            "unchanged visible touched page (2) must be served from cache"
        );
        assert!(
            misses > warmup_misses,
            "erased page must be re-rendered after invalidation, not served stale"
        );
    });
}

#[test]
fn profile_pointer_move_frame_us_observes_sketched_500_page_continuous_document() {
    use crate::application::ReadyDocument;
    use crate::presentation::callbacks::drawing::connect_annotation_and_signature_callbacks;
    use crate::presentation::state::{AppState, DrawingTool};
    use barepdf_core::{UserPreferences, ViewingMode};
    use std::time::Instant;

    crate::presentation::test_support::run_on_ui_thread(|| {
        let Some(profile_path) = std::env::var_os("BAREPDF_PROFILE_FILE") else {
            return;
        };

        let state = std::rc::Rc::new(std::cell::RefCell::new(AppState::new(
            UserPreferences::default(),
        )));
        let doc_id = doc_id(99);
        {
            let mut app = state.borrow_mut();
            app.application
                .tabs
                .open(PathBuf::from("sketch.pdf"), "sketch.pdf".to_string());
            if let Some(tab) = app.application.tabs.active_mut() {
                tab.document.active = Some(ReadyDocument::new(
                    doc_id,
                    PathBuf::from("sketch.pdf"),
                    PageCount::new(500).expect("measurement page count"),
                    Instant::now(),
                ));
            }
            app.viewport_width = 1200;
            app.viewport_height = 900;
            app.set_first_page_dimensions((600.0, 800.0));
            app.set_page_dimensions(std::sync::Arc::new(vec![(600.0, 800.0); 500]));
            app.viewing_mode = ViewingMode::ContinuousVertical;
            app.set_current_page(PageIndex::zero());
            app.activate_drawing_tool(DrawingTool::Pen);
            let annotations = app.drawing.annotations.entry(doc_id).or_default();
            for page_index in [0u32, 1, 2, 3, 499u32] {
                annotations.strokes.push(InkStroke {
                    page: PageIndex::from_raw(page_index),
                    points: vec![(0.3, 0.3), (0.7, 0.7)],
                    color: InkColor::Black,
                    width_pts: 2.0,
                });
            }
        }

        let window = barepdf_ui::AppWindow::new().expect("slint app window");
        let scheduler = std::rc::Rc::new(
            barepdf_render::RenderScheduler::spawn(
                StubBackend::new(500, (600.0, 800.0)),
                barepdf_core::MemoryBudget::new(1024 * 1024),
            )
            .expect("scheduler spawns"),
        );
        let dialogs = std::sync::Arc::new(crate::infrastructure::platform::PlatformFileDialogs);
        connect_annotation_and_signature_callbacks(&window, &state, &scheduler, dialogs);
        crate::presentation::models::refresh_page_model(&mut state.borrow_mut(), &window);

        let before = std::fs::read_to_string(&profile_path).unwrap_or_default();
        let baseline_count = before
            .lines()
            .filter(|line| line.contains("pointer_move_frame_us"))
            .count();

        let (pen_wall_us, pen_recorded, erase_wall_us, recorded) = run_pointer_move_profile_pass(
            &window,
            &state,
            std::path::Path::new(&profile_path),
            baseline_count,
        );
        assert!(
            recorded >= baseline_count + 60,
            "expected at least 60 pointer_move_frame_us profile lines, got {recorded}"
        );
        println!(
            "D0-MEASURE baseline_lines={baseline_count} pen_records={pen_recorded} recorded_lines={recorded} pen_wall_us={pen_wall_us} erase_wall_us={erase_wall_us}"
        );
    });
}

fn run_pointer_move_profile_pass(
    window: &barepdf_ui::AppWindow,
    state: &std::rc::Rc<std::cell::RefCell<crate::presentation::state::AppState>>,
    profile_path: &std::path::Path,
    baseline_count: usize,
) -> (u128, usize, u128, usize) {
    use crate::presentation::state::DrawingTool;
    use std::time::Instant;

    const PEN_MOVES: u16 = 60;
    const ERASE_MOVES: u16 = 60;
    window.invoke_drawing_pointer_down(0, 0.200, 0.200);
    let pen_started = Instant::now();
    for step in 0..PEN_MOVES {
        let s = f32::from(step);
        window.invoke_drawing_pointer_move(
            0,
            (0.2 + 0.0009 * s).clamp(0.0, 1.0),
            (0.3 + 0.0007 * s).clamp(0.0, 1.0),
        );
    }
    let pen_wall_us = pen_started.elapsed().as_micros();
    window.invoke_drawing_pointer_up(0, 0.400, 0.500);
    let pen_recorded = poll_profile_count(profile_path, baseline_count + 20, pen_started);

    state
        .borrow_mut()
        .activate_drawing_tool(DrawingTool::Eraser);
    window.invoke_drawing_pointer_down(0, 0.650, 0.650);
    let erase_started = Instant::now();
    for step in 0..ERASE_MOVES {
        let x = 0.65 - 0.0081 * f32::from(step);
        window.invoke_drawing_pointer_move(0, x.clamp(0.0, 1.0), x);
    }
    let erase_wall_us = erase_started.elapsed().as_micros();
    window.invoke_drawing_pointer_up(0, 0.160, 0.160);
    let recorded = poll_profile_count(
        profile_path,
        baseline_count + usize::from(PEN_MOVES),
        Instant::now(),
    );
    (pen_wall_us, pen_recorded, erase_wall_us, recorded)
}

fn poll_profile_count(
    profile_path: &std::path::Path,
    target: usize,
    started: std::time::Instant,
) -> usize {
    loop {
        let count = std::fs::read_to_string(profile_path)
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains("pointer_move_frame_us"))
            .count();
        if count >= target || started.elapsed() > std::time::Duration::from_secs(5) {
            return count;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}
