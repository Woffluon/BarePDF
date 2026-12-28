#![allow(deprecated)]

use std::path::Path;

use barepdf_core::limits::{MAX_DOCUMENT_PAGES, MAX_SAFE_RENDER_DIMENSION};
use barepdf_core::{CompressionMode, PageCropRect, PageIndex, PdfError, Rotation};
use pdfium_render::prelude::*;

use crate::pdfium_lifetime::{process_pdfium, FfiPriority};
use crate::{OperationContext, PdfOperationStage};

use super::helpers::{
    map_pdfium_error, map_pdfium_load_error, save_pdf_doc_atomically, to_pdfium_page_index,
    to_pdfium_raw_page_index, validate_operation_page_count, validate_signature_image,
};
use super::page_edit::to_pdfium_rotation;
use super::{PdfOperationInput, PdfOperations};

#[test]
fn test_to_pdfium_rotation_mapping() {
    assert_eq!(
        to_pdfium_rotation(Rotation::Degrees0),
        PdfPageRenderRotation::None
    );
    assert_eq!(
        to_pdfium_rotation(Rotation::Degrees90),
        PdfPageRenderRotation::Degrees90
    );
    assert_eq!(
        to_pdfium_rotation(Rotation::Degrees180),
        PdfPageRenderRotation::Degrees180
    );
    assert_eq!(
        to_pdfium_rotation(Rotation::Degrees270),
        PdfPageRenderRotation::Degrees270
    );
}

#[test]
fn test_to_pdfium_page_index_bounds() {
    assert_eq!(to_pdfium_page_index(PageIndex::zero()).unwrap(), 0);
    assert_eq!(to_pdfium_page_index(PageIndex::from_raw(100)).unwrap(), 100);
    // PageIndex::clamped_from_raw clamps to MAX_DOCUMENT_PAGES - 1, while raw conversion rejects >= MAX_DOCUMENT_PAGES
    let clamped_index = PageIndex::clamped_from_raw(u32::MAX);
    assert_eq!(clamped_index.get(), MAX_DOCUMENT_PAGES - 1);
    assert!(to_pdfium_page_index(clamped_index).is_ok());
    assert!(to_pdfium_raw_page_index(MAX_DOCUMENT_PAGES).is_err());
    assert!(to_pdfium_raw_page_index(u32::MAX).is_err());
}

#[test]
fn validate_operation_page_count_enforces_max_document_pages() {
    assert!(validate_operation_page_count(0, "empty").is_err());
    let max_valid = PdfPageIndex::try_from(MAX_DOCUMENT_PAGES).expect("fits in PdfPageIndex");
    assert_eq!(
        validate_operation_page_count(max_valid, "empty")
            .expect("at limit")
            .get(),
        MAX_DOCUMENT_PAGES
    );
    let over_limit = PdfPageIndex::try_from(MAX_DOCUMENT_PAGES + 1).expect("fits in PdfPageIndex");
    assert!(validate_operation_page_count(over_limit, "empty").is_err());
}

#[test]
fn validate_signature_image_rejects_zero_oversized_or_mismatched_buffers() {
    assert!(validate_signature_image(0, 2, &[0; 8]).is_err());
    assert!(validate_signature_image(2, 0, &[0; 8]).is_err());
    assert!(validate_signature_image(MAX_SAFE_RENDER_DIMENSION + 1, 1, &[0; 4]).is_err());
    assert!(validate_signature_image(1, MAX_SAFE_RENDER_DIMENSION + 1, &[0; 4]).is_err());
    assert!(validate_signature_image(2, 2, &[0; 12]).is_err());
    assert!(validate_signature_image(2, 2, &[0; 20]).is_err());
    assert_eq!(
        validate_signature_image(2, 3, &[0; 24]).expect("valid 2x3 RGBA"),
        (2, 3)
    );
}

#[test]
fn test_map_pdfium_error_password() {
    let err = PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::PasswordError);
    assert!(matches!(map_pdfium_error(err), PdfError::PasswordRequired));
}

#[test]
fn supplied_password_maps_pdfium_password_error_to_incorrect_password() {
    let err = PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::PasswordError);
    assert!(matches!(
        map_pdfium_load_error(err, true),
        PdfError::IncorrectPassword
    ));
}

fn create_sample_pdf(path: &Path, page_count: usize) {
    let _lock = crate::pdfium_ffi_lock().expect("acquire pdfium ffi lock");
    let _engine = crate::PdfiumEngine::new().expect("PDFium engine initializes");
    let pdfium = Pdfium::default();
    let mut doc = pdfium.create_new_pdf().expect("create new pdf");
    for i in 0..page_count {
        let scale = f32::from(u16::try_from(i).expect("page index fits in u16")) + 1.0;
        let width = PdfPoints::new(100.0 * scale);
        let height = PdfPoints::new(200.0 * scale);
        doc.pages_mut()
            .create_page_at_end(PdfPagePaperSize::Custom(width, height))
            .expect("create page");
    }
    doc.save_to_file(path).expect("save pdf");
}

fn assert_progress_invariants(
    events: &[crate::PdfOperationProgress],
    expected_stages: &[PdfOperationStage],
) {
    assert_ne!(events.len(), 0);
    for expected in expected_stages {
        assert!(
            events.iter().any(|e| e.stage == *expected),
            "missing stage {expected:?} in {events:?}"
        );
    }
    let mut prev_ratio = 0.0_f64;
    for event in events {
        assert!(!event.detail.is_empty(), "empty detail in {event:?}");
        if event.total > 0 {
            assert!(
                event.current <= event.total,
                "current exceeds total: {event:?}"
            );
            let ratio = f64::from(event.current) / f64::from(event.total);
            assert!(
                ratio + f64::EPSILON >= prev_ratio,
                "progress ratio decreased from {prev_ratio} to {ratio} in {event:?}"
            );
            prev_ratio = ratio;
        }
    }
}

#[test]
fn all_pdf_operations_emit_monotone_progress_events() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pdf_a = dir.path().join("a.pdf");
    let pdf_b = dir.path().join("b.pdf");
    create_sample_pdf(&pdf_a, 3);
    create_sample_pdf(&pdf_b, 2);

    // 1. Merge (multi-file)
    let mut merge_events = Vec::new();
    let mut merge_cb = |p| merge_events.push(p);
    PdfOperations::merge_files_with_context(
        &[
            PdfOperationInput::new(&pdf_a, None),
            PdfOperationInput::new(&pdf_b, None),
        ],
        &dir.path().join("merged.pdf"),
        OperationContext::new(None, Some(&mut merge_cb)),
    )
    .expect("merge succeeds");
    assert_progress_invariants(
        &merge_events,
        &[
            PdfOperationStage::Preparing,
            PdfOperationStage::ReadingSource,
            PdfOperationStage::ProcessingPage,
            PdfOperationStage::EncodingOutput,
            PdfOperationStage::Finalizing,
        ],
    );
    assert_eq!(
        merge_events
            .iter()
            .filter(|e| e.stage == PdfOperationStage::ProcessingPage)
            .count(),
        5
    );

    // 2. Extract
    let mut extract_events = Vec::new();
    let mut extract_cb = |p| extract_events.push(p);
    PdfOperations::extract_pages_with_context(
        &pdf_a,
        &[PageIndex::from_raw(0), PageIndex::from_raw(2)],
        &dir.path().join("extracted.pdf"),
        None,
        OperationContext::new(None, Some(&mut extract_cb)),
    )
    .expect("extract succeeds");
    assert_progress_invariants(
        &extract_events,
        &[
            PdfOperationStage::Preparing,
            PdfOperationStage::ReadingSource,
            PdfOperationStage::ProcessingPage,
            PdfOperationStage::EncodingOutput,
            PdfOperationStage::Finalizing,
        ],
    );
    assert_eq!(
        extract_events
            .iter()
            .filter(|e| e.stage == PdfOperationStage::ProcessingPage)
            .map(|e| (e.current, e.total))
            .collect::<Vec<_>>(),
        vec![(1, 2), (2, 2)]
    );

    // 3. Split & 4. Delete
    assert_split_and_delete_progress(dir.path(), &pdf_a);

    // 5. Rotate & 6. Reorder
    assert_rotate_and_reorder_progress(dir.path(), &pdf_b);

    // 7. Crop & 8. Compress
    assert_crop_and_compress_progress(dir.path(), &pdf_b);
}

fn assert_split_and_delete_progress(base_dir: &Path, pdf_a: &Path) {
    // 3. Split
    let split_dir = base_dir.join("split_out");
    std::fs::create_dir(&split_dir).expect("create split dir");
    let mut split_events = Vec::new();
    let mut split_cb = |p| split_events.push(p);
    let split_paths = PdfOperations::split_into_single_pages_with_context(
        pdf_a,
        &split_dir,
        "part",
        None,
        OperationContext::new(None, Some(&mut split_cb)),
    )
    .expect("split succeeds");
    assert_eq!(split_paths.len(), 3);
    assert_progress_invariants(
        &split_events,
        &[
            PdfOperationStage::Preparing,
            PdfOperationStage::ReadingSource,
            PdfOperationStage::ProcessingPage,
            PdfOperationStage::Finalizing,
        ],
    );
    assert_eq!(
        split_events
            .iter()
            .filter(|e| e.stage == PdfOperationStage::ProcessingPage)
            .map(|e| (e.current, e.total))
            .collect::<Vec<_>>(),
        vec![(1, 3), (2, 3), (3, 3)]
    );

    // 4. Delete
    let mut delete_events = Vec::new();
    let mut delete_cb = |p| delete_events.push(p);
    PdfOperations::delete_pages_with_context(
        pdf_a,
        &[PageIndex::from_raw(1)],
        &base_dir.join("deleted.pdf"),
        None,
        OperationContext::new(None, Some(&mut delete_cb)),
    )
    .expect("delete succeeds");
    assert_progress_invariants(
        &delete_events,
        &[
            PdfOperationStage::Preparing,
            PdfOperationStage::ReadingSource,
            PdfOperationStage::ProcessingPage,
            PdfOperationStage::EncodingOutput,
            PdfOperationStage::Finalizing,
        ],
    );
    assert_eq!(
        delete_events
            .iter()
            .filter(|e| e.stage == PdfOperationStage::ProcessingPage)
            .map(|e| (e.current, e.total))
            .collect::<Vec<_>>(),
        vec![(1, 2), (2, 2)]
    );
}

fn assert_rotate_and_reorder_progress(base_dir: &Path, pdf_b: &Path) {
    // 5. Rotate
    let mut rotate_events = Vec::new();
    let mut rotate_cb = |p| rotate_events.push(p);
    PdfOperations::rotate_pages_with_context(
        pdf_b,
        &[(PageIndex::from_raw(0), Rotation::Degrees90)],
        &base_dir.join("rotated.pdf"),
        None,
        OperationContext::new(None, Some(&mut rotate_cb)),
    )
    .expect("rotate succeeds");
    assert_progress_invariants(
        &rotate_events,
        &[
            PdfOperationStage::Preparing,
            PdfOperationStage::ReadingSource,
            PdfOperationStage::ProcessingPage,
            PdfOperationStage::EncodingOutput,
            PdfOperationStage::Finalizing,
        ],
    );
    assert_eq!(
        rotate_events
            .iter()
            .filter(|e| e.stage == PdfOperationStage::ProcessingPage)
            .map(|e| (e.current, e.total))
            .collect::<Vec<_>>(),
        vec![(1, 3), (2, 3), (3, 3)]
    );

    // 6. Reorder
    let mut reorder_events = Vec::new();
    let mut reorder_cb = |p| reorder_events.push(p);
    PdfOperations::reorder_pages_with_context(
        pdf_b,
        &[PageIndex::from_raw(1), PageIndex::from_raw(0)],
        &base_dir.join("reordered.pdf"),
        None,
        OperationContext::new(None, Some(&mut reorder_cb)),
    )
    .expect("reorder succeeds");
    assert_progress_invariants(
        &reorder_events,
        &[
            PdfOperationStage::Preparing,
            PdfOperationStage::ReadingSource,
            PdfOperationStage::ProcessingPage,
            PdfOperationStage::EncodingOutput,
            PdfOperationStage::Finalizing,
        ],
    );
    assert_eq!(
        reorder_events
            .iter()
            .filter(|e| e.stage == PdfOperationStage::ProcessingPage)
            .map(|e| (e.current, e.total))
            .collect::<Vec<_>>(),
        vec![(1, 2), (2, 2)]
    );
}

fn assert_crop_and_compress_progress(base_dir: &Path, pdf_b: &Path) {
    // 7. Crop
    let mut crop_events = Vec::new();
    let mut crop_cb = |p| crop_events.push(p);
    PdfOperations::crop_pages_with_context(
        pdf_b,
        &[PageCropRect {
            page_index: PageIndex::zero(),
            left: 10.0,
            bottom: 10.0,
            right: 90.0,
            top: 180.0,
        }],
        &base_dir.join("cropped.pdf"),
        None,
        OperationContext::new(None, Some(&mut crop_cb)),
    )
    .expect("crop succeeds");
    assert_progress_invariants(
        &crop_events,
        &[
            PdfOperationStage::Preparing,
            PdfOperationStage::ReadingSource,
            PdfOperationStage::ProcessingPage,
            PdfOperationStage::EncodingOutput,
            PdfOperationStage::Finalizing,
        ],
    );
    assert_eq!(
        crop_events
            .iter()
            .filter(|e| e.stage == PdfOperationStage::ProcessingPage)
            .map(|e| (e.current, e.total))
            .collect::<Vec<_>>(),
        vec![(1, 1)]
    );

    // 8. Compress
    let mut compress_events = Vec::new();
    let mut compress_cb = |p| compress_events.push(p);
    PdfOperations::compress_pdf_with_context(
        pdf_b,
        CompressionMode::Balanced,
        &base_dir.join("compressed.pdf"),
        None,
        OperationContext::new(None, Some(&mut compress_cb)),
    )
    .expect("compress succeeds");
    assert_progress_invariants(
        &compress_events,
        &[
            PdfOperationStage::Preparing,
            PdfOperationStage::ReadingSource,
            PdfOperationStage::ProcessingPage,
            PdfOperationStage::EncodingOutput,
            PdfOperationStage::Finalizing,
        ],
    );
    assert_eq!(
        compress_events
            .iter()
            .filter(|e| e.stage == PdfOperationStage::ProcessingPage)
            .map(|e| (e.current, e.total))
            .collect::<Vec<_>>(),
        vec![(3, 4), (4, 4)]
    );
}

#[test]
fn save_pdf_doc_atomically_releases_ffi_guard_before_commit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = dir.path().join("saved.pdf");

    let _engine = crate::PdfiumEngine::new().expect("PDFium engine initializes");
    let gate = crate::pdfium_lifetime::PriorityFfiGate::new();
    let mut ffi_guard = Some(gate.acquire(FfiPriority::Background).expect("acquire"));
    let pdfium = process_pdfium().expect("pdfium");
    let mut doc = pdfium.create_new_pdf().expect("create new pdf");
    doc.pages_mut()
        .create_page_at_end(PdfPagePaperSize::a4())
        .expect("create page");

    save_pdf_doc_atomically(doc, &output, &mut ffi_guard).expect("atomic save succeeds");
    assert!(
        ffi_guard.is_none(),
        "ffi_guard must be released before sync_all/rename"
    );
    assert!(output.is_file(), "output PDF must exist after commit");

    // Error path (target is an existing directory so rename fails) must also release ffi_guard.
    let mut ffi_guard_err = Some(gate.acquire(FfiPriority::Background).expect("acquire"));
    let mut doc_err = pdfium.create_new_pdf().expect("create new pdf");
    doc_err
        .pages_mut()
        .create_page_at_end(PdfPagePaperSize::a4())
        .expect("create page");
    let err = save_pdf_doc_atomically(doc_err, dir.path(), &mut ffi_guard_err);
    assert!(err.is_err());
    assert!(
        ffi_guard_err.is_none(),
        "ffi_guard must be released even when commit fails"
    );
}
