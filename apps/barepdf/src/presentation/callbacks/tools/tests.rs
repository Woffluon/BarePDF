use super::crop_reorder::{
    compute_crop_boxes, format_byte_size, format_margin_value, format_reorder_sequence,
    margins_to_points, pt_to_px, px_to_pt,
};
use super::events::{append_tool_log, handle_tool_event, push_bounded_log, TOOL_LOG_LIMIT};
use crate::application::ActiveToolJob;
use crate::infrastructure::pdf_runtime::{OutlineNode, PdfBackend, PdfDocument, TextSpan};
use crate::infrastructure::{
    PdfOperationStage, ToolEvent, ToolJobKey, ToolOperation, ToolOutcome, ToolWorker,
};
use crate::presentation::state::AppState;
use barepdf_core::{
    PageCount, PageIndex, PageTextGeometry, PdfError, RawBitmap, Rotation, UserPreferences,
};
use barepdf_render::RenderScheduler;
use barepdf_ui::{AppWindow, ThumbnailItem, ToolLogItem, ToolsState};
use slint::{ComponentHandle, Model, SharedString};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

struct MockPdfDoc;
impl PdfDocument for MockPdfDoc {
    fn page_count(&self) -> Result<PageCount, PdfError> {
        Ok(PageCount::ONE)
    }
    fn page_dimensions(&self, _page_index: PageIndex) -> Result<(f32, f32), PdfError> {
        Ok((612.0, 792.0))
    }
    fn render_page(
        &self,
        _page_index: PageIndex,
        _target_width: u32,
        _target_height: u32,
        _rotation: Rotation,
    ) -> Result<RawBitmap, PdfError> {
        RawBitmap::new(1, 1, vec![0, 0, 0, 255])
            .map_err(|e| PdfError::InvalidPdfReason(e.to_string()))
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

struct MockBackend;
impl PdfBackend for MockBackend {
    fn open_path(
        &self,
        _path: &Path,
        _password: Option<&str>,
    ) -> Result<Box<dyn PdfDocument>, PdfError> {
        Ok(Box::new(MockPdfDoc))
    }
    fn open_bytes(
        &self,
        _bytes: Vec<u8>,
        _password: Option<&str>,
    ) -> Result<Box<dyn PdfDocument>, PdfError> {
        Ok(Box::new(MockPdfDoc))
    }
}

#[test]
fn format_byte_size_formats_bytes_kb_and_mb() {
    assert_eq!(format_byte_size(512), "512 B");
    assert_eq!(format_byte_size(1_536), "1.5 KB");
    assert_eq!(format_byte_size(2 * 1024 * 1024), "2.00 MB");
}

#[test]
fn compute_crop_boxes_converts_margins_against_page_dimensions() {
    let dims = vec![(612.0, 792.0), (595.0, 842.0)];
    let crops = compute_crop_boxes("", (18.0, 36.0, 18.0, 36.0), &dims, (612.0, 792.0), 2)
        .expect("valid margins produce crop boxes");
    assert_eq!(crops.len(), 2);
    assert_eq!(crops[0].left, 18.0);
    assert_eq!(crops[0].bottom, 36.0);
    assert_eq!(crops[0].right, 594.0);
    assert_eq!(crops[0].top, 756.0);
    assert_eq!(crops[1].right, 577.0);
    assert_eq!(crops[1].top, 806.0);

    assert!(compute_crop_boxes("1", (400.0, 36.0, 300.0, 36.0), &dims, (612.0, 792.0), 2).is_err());
}

#[test]
fn crop_pt_px_round_trip_and_formatting_are_exact() {
    assert!((pt_to_px(72.0) - 96.0).abs() < 1e-4);
    assert!((pt_to_px(36.0) - 48.0).abs() < 1e-4);
    assert!((px_to_pt(48.0) - 36.0).abs() < 1e-4);
    assert!((px_to_pt(24.0) - 18.0).abs() < 1e-4);
    assert_eq!(format_margin_value(36.0, false), "36");
    assert_eq!(format_margin_value(36.0, true), "48");
    assert_eq!(format_margin_value(18.0, true), "24");
}

#[test]
fn crop_boxes_convert_pixel_margins_to_points_when_px_unit_selected() {
    let dims = vec![(612.0, 792.0)];
    let margins_pt = margins_to_points((48.0, 48.0, 48.0, 48.0), true);
    let crops = compute_crop_boxes("1", margins_pt, &dims, (612.0, 792.0), 1)
        .expect("valid px margins produce crop boxes");
    assert_eq!(crops.len(), 1);
    assert!((crops[0].left - 36.0).abs() < 1e-4);
    assert!((crops[0].bottom - 36.0).abs() < 1e-4);
    assert!((crops[0].right - (612.0 - 36.0)).abs() < 1e-4);
    assert!((crops[0].top - (792.0 - 36.0)).abs() < 1e-4);

    let unchanged_pt = margins_to_points((48.0, 24.0, 48.0, 24.0), false);
    assert_eq!(unchanged_pt, (48.0, 24.0, 48.0, 24.0));
}

#[test]
fn crop_unit_px_round_trips_end_to_end_through_window_and_crop_boxes() {
    crate::presentation::test_support::run_on_ui_thread(|| {
        let window = AppWindow::new().expect("headless AppWindow constructs");
        window.set_crop_unit_px(true);
        let is_px = window.get_crop_unit_px();
        assert!(is_px);

        let displayed = format_margin_value(36.0, is_px);
        assert_eq!(displayed, "48");
        let parsed = displayed.parse::<f32>().expect("formatted px parses");
        let margins_pt = margins_to_points((parsed, parsed, parsed, parsed), is_px);
        let dims = vec![(612.0, 792.0)];
        let crops = compute_crop_boxes("1", margins_pt, &dims, (612.0, 792.0), 1)
            .expect("valid px margins produce crop boxes");
        assert_eq!(crops.len(), 1);
        assert!((crops[0].left - 36.0).abs() < 1e-4);
        assert!((crops[0].bottom - 36.0).abs() < 1e-4);
        assert!((crops[0].right - (612.0 - 36.0)).abs() < 1e-4);
        assert!((crops[0].top - (792.0 - 36.0)).abs() < 1e-4);
    });
}

#[test]
fn append_tool_log_mutates_vec_model_in_place_and_caps_entries() {
    use slint::{Model, VecModel};

    crate::presentation::test_support::run_on_ui_thread(|| {
        let window = AppWindow::new().expect("headless AppWindow constructs");
        append_tool_log(&window, 0, "line-0");
        let initial_ptr = window
            .global::<ToolsState>()
            .get_tools_logs()
            .as_any()
            .downcast_ref::<VecModel<ToolLogItem>>()
            .map(|m| std::ptr::from_ref(m) as usize);
        assert!(
            initial_ptr.is_some(),
            "first append must install a VecModel<ToolLogItem>"
        );

        for idx in 1..(TOOL_LOG_LIMIT + 45) {
            append_tool_log(&window, 0, format!("line-{idx}"));
        }

        let model = window.global::<ToolsState>().get_tools_logs();
        let after_ptr = model
            .as_any()
            .downcast_ref::<VecModel<ToolLogItem>>()
            .map(|m| std::ptr::from_ref(m) as usize);
        assert_eq!(
            after_ptr, initial_ptr,
            "subsequent appends must mutate the existing VecModel in place"
        );
        assert_eq!(model.row_count(), TOOL_LOG_LIMIT);
        assert_eq!(
            model.row_data(0).map(|e| e.message),
            Some(SharedString::from("line-45"))
        );
        assert_eq!(
            model.row_data(TOOL_LOG_LIMIT - 1).map(|e| e.message),
            Some(SharedString::from("line-544"))
        );
    });
}

#[test]
fn tool_log_ring_buffer_caps_at_500_entries() {
    let mut entries = Vec::new();
    for idx in 0..(TOOL_LOG_LIMIT + 45) {
        push_bounded_log(
            &mut entries,
            ToolLogItem {
                timestamp: SharedString::from("00:00:00"),
                level: 0,
                message: SharedString::from(format!("line-{idx}")),
            },
        );
    }
    assert_eq!(entries.len(), TOOL_LOG_LIMIT);
    assert_eq!(entries.first().map(|e| e.message.as_str()), Some("line-45"));
    assert_eq!(entries.last().map(|e| e.message.as_str()), Some("line-544"));
}

#[test]
fn tool_event_progress_updates_modal_and_background_completion_preserves_tab() {
    crate::presentation::test_support::run_on_ui_thread(|| {
        let window = AppWindow::new().expect("headless AppWindow constructs");
        let scheduler = Rc::new(
            RenderScheduler::spawn(MockBackend, barepdf_core::MemoryBudget::new(1024 * 1024))
                .expect("scheduler spawns"),
        );
        let state = Rc::new(RefCell::new(AppState::new(UserPreferences::default())));

        let key = {
            let mut app = state.borrow_mut();
            let worker = ToolWorker::spawn().expect("tool worker constructs");
            let key = ToolJobKey::new(1, app.generation.get(), app.tools.tool_source_token);
            let cancel = worker
                .submit(crate::infrastructure::ToolRequest::new(
                    key,
                    ToolOperation::Test,
                ))
                .expect("test op submits");
            app.tool_controller.install_worker_for_test(
                Box::new(worker),
                ActiveToolJob {
                    key,
                    cancellation: cancel,
                },
            );
            app.tools.tool_thumbnail_window = Some((0, 4));
            key
        };

        let tools = window.global::<ToolsState>();
        tools.set_tools_running_in_background(true);
        handle_tool_event(
            ToolEvent::Progress {
                key,
                stage: PdfOperationStage::ProcessingPage,
                current: 2,
                total: 4,
                detail: "Page 2".to_owned(),
            },
            &window,
            &state,
            &scheduler,
        );

        assert!((tools.get_tools_progress() - 0.5).abs() < 1e-4);
        assert!(window.get_toast_visible());
        assert!(window.get_toast_show_progress());
        assert!((window.get_toast_progress() - 0.5).abs() < 1e-4);
        assert_eq!(tools.get_tools_logs().row_count(), 1);

        handle_tool_event(
            ToolEvent::Completed {
                key,
                outcome: ToolOutcome::Pdf {
                    output: PathBuf::from("merged-bg.pdf"),
                },
            },
            &window,
            &state,
            &scheduler,
        );
        assert!(!tools.get_tools_working());
        assert!(!tools.get_tools_running_in_background());
        assert_eq!(state.borrow().tools.tool_thumbnail_window, None);
        assert_eq!(state.borrow().application.tabs.tabs().len(), 0);
        assert_eq!(
            tools.get_tools_background_output_path().as_str(),
            "merged-bg.pdf"
        );
        assert!(window.get_toast_visible());
        assert!(!window.get_toast_show_progress());
        assert!(window.get_toast_action_enabled());

        let _ = scheduler.shutdown();
    });
}

#[test]
fn format_reorder_sequence_builds_one_based_sequence() {
    let items = vec![
        ThumbnailItem {
            page_index: 2,
            ..Default::default()
        },
        ThumbnailItem {
            page_index: 0,
            ..Default::default()
        },
        ThumbnailItem {
            page_index: 1,
            ..Default::default()
        },
    ];
    assert_eq!(format_reorder_sequence(&items), "3, 1, 2");
}
