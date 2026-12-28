use super::history::save_active_annotations;
use super::*;
use crate::application::{OpenTab, ReadyDocument};
use crate::infrastructure::pdf_runtime::{
    OutlineNode, PdfBackend, PdfDocument, TestPdfiumEngine as PdfiumEngine, TextSpan,
};
use barepdf_core::{
    DocumentId, FreeTextAnnotation, PageCount, PdfError, RawBitmap, Rotation, SecretPassword,
    UserPreferences,
};
use std::path::Path;
use std::time::{Duration, Instant};

fn decode_base64(value: &str) -> Vec<u8> {
    let mut output = Vec::with_capacity(value.len() * 3 / 4);
    let mut accumulator = 0_u32;
    let mut bits = 0_u8;
    for byte in value.bytes() {
        let chunk = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => continue,
        };
        accumulator = (accumulator << 6) | u32::from(chunk);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            let byte = u8::try_from((accumulator >> bits) & 0xFF).unwrap_or(0);
            output.push(byte);
            accumulator &= (1_u32 << bits) - 1;
        }
    }
    output
}

fn create_encrypted_test_pdf(path: &Path) {
    const PDF: &str = "JVBERi0xLjMKJeLjz9MKMSAwIG9iago8PAovUHJvZHVjZXIgPDhjOGU0MjU5ZDc+Cj4+CmVuZG9iagoyIDAgb2JqCjw8Ci9UeXBlIC9QYWdlcwovQ291bnQgMQovS2lkcyBbIDQgMCBSIF0KPj4KZW5kb2JqCjMgMCBvYmoKPDwKL1R5cGUgL0NhdGFsb2cKL1BhZ2VzIDIgMCBSCj4+CmVuZG9iago0IDAgb2JqCjw8Ci9UeXBlIC9QYWdlCi9SZXNvdXJjZXMgPDwKPj4KL01lZGlhQm94IFsgMC4wIDAuMCA3MiA3MiBdCi9QYXJlbnQgMiAwIFIKPj4KZW5kb2JqCjUgMCBvYmoKPDwKL1YgMgovUiAzCi9MZW5ndGggMTI4Ci9QIDQyOTQ5NjcyOTIKL0ZpbHRlciAvU3RhbmRhcmQKL08gPDBjYzhjMzkyODQ4YzY0NTA5YTc1Zjk2ZjkwOTQ0MDk4NTZiNWJmYTRlMjA2ZDM5ZjNkYTQ3NjZkMzVhNDQzZTA+Ci9VIDwwMWQ5M2FhOGRhODk2ZDdmNmFkYjJlNmVhYTNlZjlmMDI4YmY0ZTVlNGU3NThhNDE2NDAwNGU1NmZmZmEwMTA4Pgo+PgplbmRvYmoKeHJlZgowIDYKMDAwMDAwMDAwMCA2NTUzNSBmIAowMDAwMDAwMDE1IDAwMDAwIG4gCjAwMDAwMDAwNTkgMDAwMDAgbiAKMDAwMDAwMDExOCAwMDAwMCBuIAowMDAwMDAwMTY3IDAwMDAwIG4gCjAwMDAwMDAyNTkgMDAwMDAgbiAKdHJhaWxlcgo8PAovU2l6ZSA2Ci9Sb290IDMgMCBSCi9JbmZvIDEgMCBSCi9JRCBbIDw2NDY2NjM2MTY2MzUzNDMyMzczOTMwMzMzMjMwMzY2NDY0MzEzMTM0MzQzMTY0MzA2MjM1NjI2MTM5MzYzMTYyPiA8NjQ2NjM2MTY2MzUzNDMyMzczOTMwMzMzMjMwMzY2NDY0MzEzMTM0MzQzMTY0MzA2MjM1NjI2MTM5MzYzMTYyPiBdCi9FbmNyeXB0IDUgMCBSCj4+CnN0YXJ0eHJlZgo0NzQKJSVFT0YK";
    std::fs::write(path, decode_base64(PDF)).expect("write encrypted PDF fixture");
}

struct MockPdfDoc;
impl PdfDocument for MockPdfDoc {
    fn page_count(&self) -> Result<PageCount, PdfError> {
        Ok(PageCount::ONE)
    }
    fn page_dimensions(&self, _page_index: PageIndex) -> Result<(f32, f32), PdfError> {
        Ok((72.0, 72.0))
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
    fn get_page_text_geometry(
        &self,
        page_index: PageIndex,
    ) -> Result<barepdf_core::PageTextGeometry, PdfError> {
        Ok(barepdf_core::PageTextGeometry {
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
fn save_active_annotations_uses_active_document_password_in_background() {
    crate::presentation::test_support::run_on_ui_thread(|| {
        let dir = tempfile::tempdir().expect("tempdir");
        let source = dir.path().join("encrypted_active.pdf");
        let output = dir.path().join("encrypted_active_annotated.pdf");
        create_encrypted_test_pdf(&source);

        let window = AppWindow::new().expect("window");
        let state = Rc::new(RefCell::new(AppState::new(UserPreferences::default())));
        let scheduler = Rc::new(
            RenderScheduler::spawn(MockBackend, barepdf_core::MemoryBudget::default())
                .expect("scheduler spawns"),
        );

        let OpenTab::Created(tab_id) = state
            .borrow_mut()
            .application
            .tabs
            .open(source.clone(), "encrypted_active.pdf".into())
        else {
            panic!("expected created tab");
        };
        let doc_id = DocumentId::new(tab_id.get()).expect("non-zero doc id");
        {
            let mut app = state.borrow_mut();
            if let Some(tab) = app.application.tabs.active_mut() {
                tab.document.active = Some(ReadyDocument::new(
                    doc_id,
                    source.clone(),
                    PageCount::ONE,
                    Instant::now(),
                ));
            }
            app.set_pending_document_password(
                doc_id,
                Some(SecretPassword::new("right-password".into())),
            );
            app.finalize_opened_document_password(doc_id);
            let ann = app.drawing.annotations.entry(doc_id).or_default();
            ann.free_texts.push(FreeTextAnnotation {
                id: uuid::Uuid::new_v4(),
                page_index: PageIndex::zero(),
                x: 4.0,
                y: 36.0,
                text: "SAVED-OK".into(),
                font_size: 6.0,
                color_rgba: [0, 0, 0, 255],
            });
        }

        save_active_annotations(&state, &scheduler, &window, Some(output.clone()));
        assert!(state.borrow().in_flight.annotation_save());

        let deadline = Instant::now() + Duration::from_secs(10);
        let event = loop {
            if let Some(ev) = state.borrow().try_recv_background_io() {
                break ev;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for background annotation save"
            );
            std::thread::sleep(Duration::from_millis(5));
        };

        let BackgroundUiEvent::AnnotationsSaved {
            doc_id: saved_doc_id,
            output_path,
            result,
        } = event
        else {
            panic!("unexpected background event");
        };
        assert_eq!(saved_doc_id, doc_id);
        assert_eq!(output_path, output);
        assert!(result.is_ok(), "unexpected error: {result:?}");

        handle_background_ui_event(
            BackgroundUiEvent::AnnotationsSaved {
                doc_id: saved_doc_id,
                output_path,
                result,
            },
            &window,
            &state,
            &scheduler,
        );
        assert!(!state.borrow().in_flight.annotation_save());
        // Save As opens the saved copy in a new tab while keeping the original source password
        // and seeding the pending password for the encrypted saved copy.
        assert_eq!(
            state
                .borrow()
                .document_password(doc_id)
                .map(SecretPassword::expose),
            Some("right-password")
        );
        assert_saved_encrypted_pdf_and_password(&state, doc_id, &output, &scheduler);
    });
}

fn assert_saved_encrypted_pdf_and_password(
    state: &Rc<RefCell<AppState>>,
    doc_id: DocumentId,
    output: &Path,
    scheduler: &Rc<RenderScheduler>,
) {
    let new_doc_id = DocumentId::new(
        state
            .borrow()
            .application
            .tabs
            .active_id()
            .expect("new tab")
            .get(),
    )
    .expect("non-zero doc id");
    assert_ne!(new_doc_id, doc_id);
    assert_eq!(
        state
            .borrow()
            .pending_document_password(new_doc_id)
            .map(SecretPassword::expose),
        Some("right-password")
    );

    let engine = PdfiumEngine::new().expect("pdfium engine");
    assert!(matches!(
        engine.open_path(output, None),
        Err(PdfError::PasswordRequired)
    ));
    let saved_doc = engine
        .open_path(output, Some("right-password"))
        .expect("open annotated output with password");
    let annots = saved_doc
        .annotations(PageIndex::zero())
        .expect("read native annotations");
    assert!(
        annots.iter().any(|record| matches!(
            record,
            barepdf_core::AnnotationRecord::FreeText { text, .. } if text == "SAVED-OK"
        )),
        "expected callback-saved native annotation text, got: {annots:?}"
    );

    let _ = scheduler.shutdown();
}

#[test]
fn profile_writer_serializes_lines_in_order_without_corruption() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("profile.jsonl");
    let (sender, receiver) = std::sync::mpsc::sync_channel::<String>(PROFILE_QUEUE_CAPACITY);
    let writer_path = path.clone();
    let handle = std::thread::Builder::new()
        .name("barepdf-profile-io-test".into())
        .spawn(move || {
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&writer_path)
                .expect("open profile file");
            let mut writer = std::io::BufWriter::new(file);
            write_profile_lines(&mut writer, &receiver);
        })
        .expect("spawn test writer");

    sender
        .try_send("{\"first_bitmap_ms\":12.34}\n".to_string())
        .expect("send first line");
    for i in 0..10u128 {
        sender
            .try_send(format!("{{\"pointer_move_frame_us\":{i}}}\n"))
            .expect("send frame line");
    }
    drop(sender);
    handle.join().expect("join test writer");

    let content = std::fs::read_to_string(&path).expect("read profile file");
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(lines.len(), 11);
    assert_eq!(lines[0], "{\"first_bitmap_ms\":12.34}");
    for i in 0..10 {
        assert_eq!(lines[i + 1], format!("{{\"pointer_move_frame_us\":{i}}}"));
    }
}
