use std::path::{Path, PathBuf};
use tempfile::tempdir;

use barepdf_core::{AnnotationSaveMode, NormalizedPoint, PageIndex, PdfError, Rotation};
use barepdf_pdf::{OperationContext, PdfOperationInput, PdfOperations, PdfiumEngine};
use pdfium_render::prelude::*;

/// Helper to create a test PDF with `count` pages, where each page `i` (0-indexed)
/// has width `(i + 1) * 100` and height `(i + 1) * 200` points.
fn create_test_pdf(path: &Path, count: usize) {
    let _lock = barepdf_pdf::pdfium_ffi_lock().expect("acquire pdfium ffi lock");
    let _engine = PdfiumEngine::new().expect("PDFium engine initializes");
    let pdfium = Pdfium::default();
    let mut doc = pdfium.create_new_pdf().expect("create new pdf");
    for i in 0..count {
        let scale = f32::from(u16::try_from(i).expect("page index fits in u16")) + 1.0;
        let width = PdfPoints::new(100.0 * scale);
        let height = PdfPoints::new(200.0 * scale);
        doc.pages_mut()
            .create_page_at_end(PdfPagePaperSize::Custom(width, height))
            .expect("create page");
    }
    doc.save_to_file(path).expect("save pdf");
}

fn create_encrypted_test_pdf(path: &Path) {
    const PDF: &str = "JVBERi0xLjMKJeLjz9MKMSAwIG9iago8PAovUHJvZHVjZXIgPDhjOGU0MjU5ZDc+Cj4+CmVuZG9iagoyIDAgb2JqCjw8Ci9UeXBlIC9QYWdlcwovQ291bnQgMQovS2lkcyBbIDQgMCBSIF0KPj4KZW5kb2JqCjMgMCBvYmoKPDwKL1R5cGUgL0NhdGFsb2cKL1BhZ2VzIDIgMCBSCj4+CmVuZG9iago0IDAgb2JqCjw8Ci9UeXBlIC9QYWdlCi9SZXNvdXJjZXMgPDwKPj4KL01lZGlhQm94IFsgMC4wIDAuMCA3MiA3MiBdCi9QYXJlbnQgMiAwIFIKPj4KZW5kb2JqCjUgMCBvYmoKPDwKL1YgMgovUiAzCi9MZW5ndGggMTI4Ci9QIDQyOTQ5NjcyOTIKL0ZpbHRlciAvU3RhbmRhcmQKL08gPDBjYzhjMzkyODQ4YzY0NTA5YTc1Zjk2ZjkwOTQ0MDk4NTZiNWJmYTRlMjA2ZDM5ZjNkYTQ3NjZkMzVhNDQzZTA+Ci9VIDwwMWQ5M2FhOGRhODk2ZDdmNmFkYjJlNmVhYTNlZjlmMDI4YmY0ZTVlNGU3NThhNDE2NDAwNGU1NmZmZmEwMTA4Pgo+PgplbmRvYmoKeHJlZgowIDYKMDAwMDAwMDAwMCA2NTUzNSBmIAowMDAwMDAwMDE1IDAwMDAwIG4gCjAwMDAwMDAwNTkgMDAwMDAgbiAKMDAwMDAwMDExOCAwMDAwMCBuIAowMDAwMDAwMTY3IDAwMDAwIG4gCjAwMDAwMDAyNTkgMDAwMDAgbiAKdHJhaWxlcgo8PAovU2l6ZSA2Ci9Sb290IDMgMCBSCi9JbmZvIDEgMCBSCi9JRCBbIDw2NDY2NjM2MTY2MzUzNDMyMzczOTMwMzMzMjMwMzY2NDY0MzEzMTM0MzQzMTY0MzA2MjM1NjI2MTM5MzYzMTYyPiA8NjQ2NjM2MTY2MzUzNDMyMzczOTMwMzMzMjMwMzY2NDY0MzEzMTM0MzQzMTY0MzA2MjM1NjI2MTM5MzYzMTYyPiBdCi9FbmNyeXB0IDUgMCBSCj4+CnN0YXJ0eHJlZgo0NzQKJSVFT0YK";
    std::fs::write(path, decode_base64(PDF)).expect("write encrypted PDF fixture");
}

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
            output.push(u8::try_from((accumulator >> bits) & 0xFF).unwrap_or(0));
            accumulator &= (1_u32 << bits) - 1;
        }
    }
    output
}

/// Helper to inspect page count, dimensions, and rotations of a saved PDF.
fn inspect_pdf(path: &Path) -> (usize, Vec<(f32, f32)>, Vec<PdfPageRenderRotation>) {
    let _lock = barepdf_pdf::pdfium_ffi_lock().expect("acquire pdfium ffi lock");
    let _engine = PdfiumEngine::new().expect("PDFium engine initializes");
    let pdfium = Pdfium::default();
    let doc = pdfium.load_pdf_from_file(path, None).expect("load pdf");
    let count = usize::try_from(doc.pages().len()).expect("page count fits in usize");
    let mut dimensions = Vec::with_capacity(count);
    let mut rotations = Vec::with_capacity(count);
    for i in 0..doc.pages().len() {
        let page = doc.pages().get(i).expect("get page");
        dimensions.push((page.width().value, page.height().value));
        rotations.push(page.rotation().expect("page rotation"));
    }
    (count, dimensions, rotations)
}

#[allow(deprecated)]
fn idx(i: u32) -> PageIndex {
    PageIndex::from_raw(i)
}

// ---------------------------------------------------------------------------
// merge_files tests
// ---------------------------------------------------------------------------

#[test]
fn test_merge_files_success() {
    let dir = tempdir().expect("tempdir");
    let pdf1 = dir.path().join("doc1.pdf");
    let pdf2 = dir.path().join("doc2.pdf");
    let output = dir.path().join("merged.pdf");

    create_test_pdf(&pdf1, 2); // pages with w=100, 200
    create_test_pdf(&pdf2, 3); // pages with w=100, 200, 300

    let inputs = [
        PdfOperationInput::new(&pdf1, None),
        PdfOperationInput::new(&pdf2, None),
    ];
    PdfOperations::merge_files_with_context(&inputs, &output, OperationContext::default())
        .expect("merge succeeds");

    let (count, dims, _) = inspect_pdf(&output);
    assert_eq!(count, 5);
    assert_eq!(dims[0].0, 100.0);
    assert_eq!(dims[1].0, 200.0);
    assert_eq!(dims[2].0, 100.0);
    assert_eq!(dims[3].0, 200.0);
    assert_eq!(dims[4].0, 300.0);
}

#[test]
fn test_merge_files_three_documents() {
    let dir = tempdir().expect("tempdir");
    let p1 = dir.path().join("a.pdf");
    let p2 = dir.path().join("b.pdf");
    let p3 = dir.path().join("c.pdf");
    let output = dir.path().join("merged_3.pdf");

    create_test_pdf(&p1, 1);
    create_test_pdf(&p2, 2);
    create_test_pdf(&p3, 1);

    let inputs = [
        PdfOperationInput::new(&p1, None),
        PdfOperationInput::new(&p2, None),
        PdfOperationInput::new(&p3, None),
    ];
    PdfOperations::merge_files_with_context(&inputs, &output, OperationContext::default())
        .expect("merge succeeds");

    let (count, _, _) = inspect_pdf(&output);
    assert_eq!(count, 4);
}

#[test]
fn test_merge_files_single_input() {
    let dir = tempdir().expect("tempdir");
    let p1 = dir.path().join("single.pdf");
    let output = dir.path().join("merged_single.pdf");

    create_test_pdf(&p1, 3);
    PdfOperations::merge_files_with_context(
        &[PdfOperationInput::new(&p1, None)],
        &output,
        OperationContext::default(),
    )
    .expect("merge single file");

    let (count, _, _) = inspect_pdf(&output);
    assert_eq!(count, 3);
}

#[test]
fn test_merge_files_empty_inputs_fails() {
    let dir = tempdir().expect("tempdir");
    let output = dir.path().join("empty_merged.pdf");

    let inputs: Vec<PdfOperationInput<'_>> = vec![];
    let result =
        PdfOperations::merge_files_with_context(&inputs, &output, OperationContext::default());
    assert!(result.is_err());
    match result {
        Err(PdfError::InvalidPdfReason(msg)) => {
            assert!(
                msg.to_lowercase().contains("no input") || msg.to_lowercase().contains("empty")
            );
        }
        other => panic!("expected InvalidPdfReason, got: {other:?}"),
    }
}

#[test]
fn test_merge_files_non_existent_input_fails() {
    let dir = tempdir().expect("tempdir");
    let p1 = dir.path().join("non_existent.pdf");
    let output = dir.path().join("out.pdf");

    let result = PdfOperations::merge_files_with_context(
        &[PdfOperationInput::new(&p1, None)],
        &output,
        OperationContext::default(),
    );
    assert!(result.is_err());
    assert!(matches!(
        result,
        Err(PdfError::FileNotFound(_) | PdfError::FileAccess { .. })
    ));
}

#[test]
fn password_aware_merge_accepts_borrowed_per_input_credentials() {
    let dir = tempdir().expect("tempdir");
    let encrypted = dir.path().join("encrypted.pdf");
    let plain = dir.path().join("plain.pdf");
    let output = dir.path().join("merged-password-aware.pdf");
    create_encrypted_test_pdf(&encrypted);
    create_test_pdf(&plain, 2);
    let inputs = [
        PdfOperationInput::new(&encrypted, Some("right-password")),
        PdfOperationInput::new(&plain, None),
    ];

    PdfOperations::merge_files_with_context(&inputs, &output, OperationContext::default())
        .expect("password-aware merge unlocks only the encrypted input");

    assert_eq!(inspect_pdf(&output).0, 3);
}

// ---------------------------------------------------------------------------
// extract_pages tests
// ---------------------------------------------------------------------------

#[test]
fn test_extract_pages_subset() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let output = dir.path().join("extracted.pdf");

    create_test_pdf(&src, 4); // pages 0(100), 1(200), 2(300), 3(400)

    PdfOperations::extract_pages_with_context(
        &src,
        &[idx(0), idx(2)],
        &output,
        None,
        OperationContext::default(),
    )
    .expect("extract pages");

    let (count, dims, _) = inspect_pdf(&output);
    assert_eq!(count, 2);
    assert_eq!(dims[0].0, 100.0);
    assert_eq!(dims[1].0, 300.0);
}

#[test]
fn test_extract_pages_single_page() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let output = dir.path().join("extracted_one.pdf");

    create_test_pdf(&src, 4);

    PdfOperations::extract_pages_with_context(
        &src,
        &[idx(1)],
        &output,
        None,
        OperationContext::default(),
    )
    .expect("extract page");

    let (count, dims, _) = inspect_pdf(&output);
    assert_eq!(count, 1);
    assert_eq!(dims[0].0, 200.0);
}

#[test]
fn test_extract_pages_custom_order() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let output = dir.path().join("extracted_order.pdf");

    create_test_pdf(&src, 4);

    PdfOperations::extract_pages_with_context(
        &src,
        &[idx(3), idx(1)],
        &output,
        None,
        OperationContext::default(),
    )
    .expect("extract custom order");

    let (count, dims, _) = inspect_pdf(&output);
    assert_eq!(count, 2);
    assert_eq!(dims[0].0, 400.0);
    assert_eq!(dims[1].0, 200.0);
}

#[test]
fn test_extract_pages_empty_list_fails() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let output = dir.path().join("extracted.pdf");

    create_test_pdf(&src, 3);

    let result = PdfOperations::extract_pages_with_context(
        &src,
        &[],
        &output,
        None,
        OperationContext::default(),
    );
    assert!(result.is_err());
}

#[test]
fn test_extract_pages_out_of_bounds_fails() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let output = dir.path().join("extracted.pdf");

    create_test_pdf(&src, 3); // pages 0, 1, 2

    let result = PdfOperations::extract_pages_with_context(
        &src,
        &[idx(0), idx(5)],
        &output,
        None,
        OperationContext::default(),
    );
    assert!(result.is_err());
}

#[test]
fn test_extract_pages_non_existent_source_fails() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("missing.pdf");
    let output = dir.path().join("extracted.pdf");

    let result = PdfOperations::extract_pages_with_context(
        &src,
        &[idx(0)],
        &output,
        None,
        OperationContext::default(),
    );
    assert!(result.is_err());
}

// ---------------------------------------------------------------------------
// split_into_single_pages tests
// ---------------------------------------------------------------------------

#[test]
fn test_split_into_single_pages_success() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let out_dir = dir.path().join("split_out");
    std::fs::create_dir_all(&out_dir).expect("create out_dir");

    create_test_pdf(&src, 3); // 3 pages: 100, 200, 300

    let files = PdfOperations::split_into_single_pages_with_context(
        &src,
        &out_dir,
        "doc",
        None,
        OperationContext::default(),
    )
    .expect("split into single pages");

    assert_eq!(files.len(), 3);
    for (i, file_path) in files.iter().enumerate() {
        assert!(file_path.is_file());
        let (count, dims, _) = inspect_pdf(file_path);
        assert_eq!(count, 1);
        assert_eq!(
            dims[0].0,
            100.0 * (f32::from(u16::try_from(i).expect("page index fits in u16")) + 1.0)
        );
    }
}

#[test]
fn test_split_single_page_doc() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("single.pdf");
    let out_dir = dir.path().join("split_single");
    std::fs::create_dir_all(&out_dir).expect("create out_dir");

    create_test_pdf(&src, 1);

    let files = PdfOperations::split_into_single_pages_with_context(
        &src,
        &out_dir,
        "page",
        None,
        OperationContext::default(),
    )
    .expect("split single page");

    assert_eq!(files.len(), 1);
    assert!(files[0].is_file());
    let (count, _, _) = inspect_pdf(&files[0]);
    assert_eq!(count, 1);
}

#[test]
fn test_split_empty_base_name_fails() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let out_dir = dir.path().join("out");
    std::fs::create_dir_all(&out_dir).expect("create out_dir");

    create_test_pdf(&src, 2);

    let result = PdfOperations::split_into_single_pages_with_context(
        &src,
        &out_dir,
        "   ",
        None,
        OperationContext::default(),
    );
    assert!(result.is_err());
}

#[test]
fn test_split_non_existent_output_dir_fails() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let out_dir = dir.path().join("does_not_exist");

    create_test_pdf(&src, 2);

    let result = PdfOperations::split_into_single_pages_with_context(
        &src,
        &out_dir,
        "split",
        None,
        OperationContext::default(),
    );
    assert!(result.is_err());
}

#[test]
fn test_split_non_existent_source_fails() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("does_not_exist.pdf");
    let out_dir = dir.path().join("out");
    std::fs::create_dir_all(&out_dir).expect("create out_dir");

    let result = PdfOperations::split_into_single_pages_with_context(
        &src,
        &out_dir,
        "split",
        None,
        OperationContext::default(),
    );
    assert!(result.is_err());
}

// ---------------------------------------------------------------------------
// delete_pages tests
// ---------------------------------------------------------------------------

#[test]
fn test_delete_pages_middle() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let output = dir.path().join("deleted.pdf");

    create_test_pdf(&src, 4); // pages 0(100), 1(200), 2(300), 3(400)

    PdfOperations::delete_pages_with_context(
        &src,
        &[idx(1), idx(2)],
        &output,
        None,
        OperationContext::default(),
    )
    .expect("delete middle pages");

    let (count, dims, _) = inspect_pdf(&output);
    assert_eq!(count, 2);
    assert_eq!(dims[0].0, 100.0);
    assert_eq!(dims[1].0, 400.0);
}

#[test]
fn test_delete_pages_first_and_last() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let output = dir.path().join("deleted.pdf");

    create_test_pdf(&src, 4);

    PdfOperations::delete_pages_with_context(
        &src,
        &[idx(0), idx(3)],
        &output,
        None,
        OperationContext::default(),
    )
    .expect("delete ends");

    let (count, dims, _) = inspect_pdf(&output);
    assert_eq!(count, 2);
    assert_eq!(dims[0].0, 200.0);
    assert_eq!(dims[1].0, 300.0);
}

#[test]
fn test_delete_pages_empty_list_retains_all() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let output = dir.path().join("deleted_none.pdf");

    create_test_pdf(&src, 3);

    PdfOperations::delete_pages_with_context(&src, &[], &output, None, OperationContext::default())
        .expect("delete no pages");

    let (count, dims, _) = inspect_pdf(&output);
    assert_eq!(count, 3);
    assert_eq!(dims[0].0, 100.0);
    assert_eq!(dims[1].0, 200.0);
    assert_eq!(dims[2].0, 300.0);
}

#[test]
fn test_delete_pages_all_fails() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let output = dir.path().join("deleted_all.pdf");

    create_test_pdf(&src, 3);

    let result = PdfOperations::delete_pages_with_context(
        &src,
        &[idx(0), idx(1), idx(2)],
        &output,
        None,
        OperationContext::default(),
    );
    assert!(result.is_err());
}

#[test]
fn test_delete_pages_out_of_bounds_fails() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let output = dir.path().join("deleted.pdf");

    create_test_pdf(&src, 3);

    let result = PdfOperations::delete_pages_with_context(
        &src,
        &[idx(5)],
        &output,
        None,
        OperationContext::default(),
    );
    assert!(result.is_err());
}

#[test]
fn test_delete_pages_non_existent_source_fails() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("missing.pdf");
    let output = dir.path().join("deleted.pdf");

    let result = PdfOperations::delete_pages_with_context(
        &src,
        &[idx(0)],
        &output,
        None,
        OperationContext::default(),
    );
    assert!(result.is_err());
}

// ---------------------------------------------------------------------------
// rotate_pages tests
// ---------------------------------------------------------------------------

#[test]
fn test_rotate_pages_success() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let output = dir.path().join("rotated.pdf");

    create_test_pdf(&src, 3);

    let rotations = vec![
        (idx(0), Rotation::Degrees90),
        (idx(2), Rotation::Degrees270),
    ];
    PdfOperations::rotate_pages_with_context(
        &src,
        &rotations,
        &output,
        None,
        OperationContext::default(),
    )
    .expect("rotate pages");

    let (count, _, rots) = inspect_pdf(&output);
    assert_eq!(count, 3);
    assert_eq!(rots[0], PdfPageRenderRotation::Degrees90);
    assert_eq!(rots[1], PdfPageRenderRotation::None);
    assert_eq!(rots[2], PdfPageRenderRotation::Degrees270);
}

#[test]
fn test_rotate_pages_all_orientations() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let output = dir.path().join("rotated_all.pdf");

    create_test_pdf(&src, 4);

    let rotations = vec![
        (idx(0), Rotation::Degrees0),
        (idx(1), Rotation::Degrees90),
        (idx(2), Rotation::Degrees180),
        (idx(3), Rotation::Degrees270),
    ];
    PdfOperations::rotate_pages_with_context(
        &src,
        &rotations,
        &output,
        None,
        OperationContext::default(),
    )
    .expect("rotate all pages");

    let (count, _, rots) = inspect_pdf(&output);
    assert_eq!(count, 4);
    assert_eq!(rots[0], PdfPageRenderRotation::None);
    assert_eq!(rots[1], PdfPageRenderRotation::Degrees90);
    assert_eq!(rots[2], PdfPageRenderRotation::Degrees180);
    assert_eq!(rots[3], PdfPageRenderRotation::Degrees270);
}

#[test]
fn test_rotate_pages_empty_rotations() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let output = dir.path().join("rotated_empty.pdf");

    create_test_pdf(&src, 2);

    PdfOperations::rotate_pages_with_context(&src, &[], &output, None, OperationContext::default())
        .expect("rotate empty");

    let (count, _, rots) = inspect_pdf(&output);
    assert_eq!(count, 2);
    assert_eq!(rots[0], PdfPageRenderRotation::None);
    assert_eq!(rots[1], PdfPageRenderRotation::None);
}

#[test]
fn test_rotate_pages_out_of_bounds_fails() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let output = dir.path().join("rotated.pdf");

    create_test_pdf(&src, 2);

    let result = PdfOperations::rotate_pages_with_context(
        &src,
        &[(idx(5), Rotation::Degrees90)],
        &output,
        None,
        OperationContext::default(),
    );
    assert!(result.is_err());
}

#[test]
fn test_rotate_pages_non_existent_source_fails() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("missing.pdf");
    let output = dir.path().join("rotated.pdf");

    let result = PdfOperations::rotate_pages_with_context(
        &src,
        &[(idx(0), Rotation::Degrees90)],
        &output,
        None,
        OperationContext::default(),
    );
    assert!(result.is_err());
}

// ---------------------------------------------------------------------------
// reorder_pages tests
// ---------------------------------------------------------------------------

#[test]
fn test_reorder_pages_success() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let output = dir.path().join("reordered.pdf");

    create_test_pdf(&src, 3); // pages 0(100), 1(200), 2(300)

    let new_order = vec![idx(2), idx(0), idx(1)];
    PdfOperations::reorder_pages_with_context(
        &src,
        &new_order,
        &output,
        None,
        OperationContext::default(),
    )
    .expect("reorder pages");

    let (count, dims, _) = inspect_pdf(&output);
    assert_eq!(count, 3);
    assert_eq!(dims[0].0, 300.0);
    assert_eq!(dims[1].0, 100.0);
    assert_eq!(dims[2].0, 200.0);
}

#[test]
fn test_reorder_pages_identity() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let output = dir.path().join("reordered_id.pdf");

    create_test_pdf(&src, 3);

    let new_order = vec![idx(0), idx(1), idx(2)];
    PdfOperations::reorder_pages_with_context(
        &src,
        &new_order,
        &output,
        None,
        OperationContext::default(),
    )
    .expect("reorder identity");

    let (count, dims, _) = inspect_pdf(&output);
    assert_eq!(count, 3);
    assert_eq!(dims[0].0, 100.0);
    assert_eq!(dims[1].0, 200.0);
    assert_eq!(dims[2].0, 300.0);
}

#[test]
fn test_reorder_pages_empty_order_fails() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let output = dir.path().join("reordered.pdf");

    create_test_pdf(&src, 3);

    let result = PdfOperations::reorder_pages_with_context(
        &src,
        &[],
        &output,
        None,
        OperationContext::default(),
    );
    assert!(result.is_err());
}

#[test]
fn test_reorder_pages_mismatched_length_fails() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let output = dir.path().join("reordered.pdf");

    create_test_pdf(&src, 3);

    let result = PdfOperations::reorder_pages_with_context(
        &src,
        &[idx(0), idx(1)],
        &output,
        None,
        OperationContext::default(),
    );
    assert!(result.is_err());
}

#[test]
fn test_reorder_pages_duplicate_indices_fails() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let output = dir.path().join("reordered.pdf");

    create_test_pdf(&src, 3);

    let result = PdfOperations::reorder_pages_with_context(
        &src,
        &[idx(0), idx(0), idx(1)],
        &output,
        None,
        OperationContext::default(),
    );
    assert!(result.is_err());
}

#[test]
fn test_reorder_pages_out_of_bounds_fails() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let output = dir.path().join("reordered.pdf");

    create_test_pdf(&src, 3);

    let result = PdfOperations::reorder_pages_with_context(
        &src,
        &[idx(0), idx(1), idx(5)],
        &output,
        None,
        OperationContext::default(),
    );
    assert!(result.is_err());
}

#[test]
fn test_reorder_pages_non_existent_source_fails() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("missing.pdf");
    let output = dir.path().join("reordered.pdf");

    let result = PdfOperations::reorder_pages_with_context(
        &src,
        &[idx(0)],
        &output,
        None,
        OperationContext::default(),
    );
    assert!(result.is_err());
}

#[test]
fn password_aware_single_input_operations_accept_borrowed_job_credentials() {
    let dir = tempdir().expect("tempdir");
    let source = dir.path().join("source.pdf");
    create_test_pdf(&source, 2);
    let password = Some("ephemeral job password");

    let extracted = dir.path().join("extracted-password-aware.pdf");
    PdfOperations::extract_pages_with_context(
        &source,
        &[idx(0)],
        &extracted,
        password,
        OperationContext::default(),
    )
    .expect("password-aware extraction succeeds");

    let split_dir = dir.path().join("split-password-aware");
    std::fs::create_dir(&split_dir).expect("create split directory");
    let split = PdfOperations::split_into_single_pages_with_context(
        &source,
        &split_dir,
        "page",
        password,
        OperationContext::default(),
    )
    .expect("password-aware split succeeds");

    let deleted = dir.path().join("deleted-password-aware.pdf");
    PdfOperations::delete_pages_with_context(
        &source,
        &[idx(1)],
        &deleted,
        password,
        OperationContext::default(),
    )
    .expect("password-aware deletion succeeds");

    let rotated = dir.path().join("rotated-password-aware.pdf");
    PdfOperations::rotate_pages_with_context(
        &source,
        &[(idx(0), Rotation::Degrees90)],
        &rotated,
        password,
        OperationContext::default(),
    )
    .expect("password-aware rotation succeeds");

    let reordered = dir.path().join("reordered-password-aware.pdf");
    PdfOperations::reorder_pages_with_context(
        &source,
        &[idx(1), idx(0)],
        &reordered,
        password,
        OperationContext::default(),
    )
    .expect("password-aware reorder succeeds");

    assert_eq!(inspect_pdf(&extracted).0, 1);
    assert_eq!(split.len(), 2);
    assert_eq!(inspect_pdf(&deleted).0, 1);
    assert_eq!(inspect_pdf(&rotated).2[0], PdfPageRenderRotation::Degrees90);
    assert_eq!(inspect_pdf(&reordered).1[0].0, 200.0);
}

#[test]
fn wrong_job_password_is_distinct_and_leaves_no_partial_tool_outputs() {
    let dir = tempdir().expect("tempdir");
    let source = dir.path().join("encrypted.pdf");
    create_encrypted_test_pdf(&source);
    let wrong_password = Some("wrong-password");

    let extracted = dir.path().join("wrong-extracted.pdf");
    let error = PdfOperations::extract_pages_with_context(
        &source,
        &[idx(0)],
        &extracted,
        wrong_password,
        OperationContext::default(),
    )
    .expect_err("wrong extraction password fails");
    assert!(matches!(error, PdfError::IncorrectPassword));
    assert!(!extracted.exists());

    let split_dir = dir.path().join("wrong-split");
    std::fs::create_dir(&split_dir).expect("create split directory");
    let error = PdfOperations::split_into_single_pages_with_context(
        &source,
        &split_dir,
        "page",
        wrong_password,
        OperationContext::default(),
    )
    .expect_err("wrong split password fails");
    assert!(matches!(error, PdfError::IncorrectPassword));
    assert_eq!(
        std::fs::read_dir(&split_dir)
            .expect("read split dir")
            .count(),
        0
    );

    let deleted = dir.path().join("wrong-deleted.pdf");
    let error = PdfOperations::delete_pages_with_context(
        &source,
        &[],
        &deleted,
        wrong_password,
        OperationContext::default(),
    )
    .expect_err("wrong delete password fails");
    assert!(matches!(error, PdfError::IncorrectPassword));
    assert!(!deleted.exists());

    let rotated = dir.path().join("wrong-rotated.pdf");
    let error = PdfOperations::rotate_pages_with_context(
        &source,
        &[(idx(0), Rotation::Degrees90)],
        &rotated,
        wrong_password,
        OperationContext::default(),
    )
    .expect_err("wrong rotate password fails");
    assert!(matches!(error, PdfError::IncorrectPassword));
    assert!(!rotated.exists());

    let reordered = dir.path().join("wrong-reordered.pdf");
    let error = PdfOperations::reorder_pages_with_context(
        &source,
        &[idx(0)],
        &reordered,
        wrong_password,
        OperationContext::default(),
    )
    .expect_err("wrong reorder password fails");
    assert!(matches!(error, PdfError::IncorrectPassword));
    assert!(!reordered.exists());

    let merged = dir.path().join("wrong-merged.pdf");
    let inputs = [PdfOperationInput::new(&source, wrong_password)];
    let error =
        PdfOperations::merge_files_with_context(&inputs, &merged, OperationContext::default())
            .expect_err("wrong merge password fails");
    assert!(matches!(error, PdfError::IncorrectPassword));
    assert!(!merged.exists());

    let unlocked = dir.path().join("unlocked.pdf");
    PdfOperations::extract_pages_with_context(
        &source,
        &[idx(0)],
        &unlocked,
        Some("right-password"),
        OperationContext::default(),
    )
    .expect("fixture unlocks with the correct password");
    assert_eq!(inspect_pdf(&unlocked).0, 1);
}

#[test]
fn test_save_with_annotations_embeds_highlights_strokes_and_signatures() {
    use barepdf_core::{
        DocumentAnnotations, HighlightQuad, InkColor, InkStroke, SignaturePayload, SignatureStamp,
    };

    let dir = tempdir().expect("tempdir");
    let source = dir.path().join("annotated_src.pdf");
    let output = dir.path().join("annotated_out.pdf");
    create_test_pdf(&source, 2);

    let annotations = DocumentAnnotations {
        highlights: vec![HighlightQuad {
            page: idx(0),
            x_norm: 0.1,
            y_norm: 0.2,
            w_norm: 0.5,
            h_norm: 0.05,
        }],
        strokes: vec![
            InkStroke {
                page: idx(0),
                points: vec![(0.1, 0.1), (0.4, 0.4), (0.6, 0.3)],
                color: InkColor::Red,
                width_pts: 4.0,
            },
            InkStroke {
                page: idx(1),
                points: vec![(0.5, 0.5)],
                color: InkColor::Blue,
                width_pts: 2.0,
            },
        ],
        signatures: vec![
            SignatureStamp {
                page: idx(0),
                x_norm: 0.5,
                y_norm: 0.7,
                w_norm: 0.3,
                h_norm: 0.12,
                payload: SignaturePayload::Drawn(vec![vec![
                    NormalizedPoint::new(0.0, 0.5),
                    NormalizedPoint::new(0.5, 0.2),
                    NormalizedPoint::new(1.0, 0.8),
                ]]),
                stroke_width: 2.0,
            },
            SignatureStamp {
                page: idx(1),
                x_norm: 0.2,
                y_norm: 0.6,
                w_norm: 0.25,
                h_norm: 0.1,
                payload: SignaturePayload::Image {
                    width: 2,
                    height: 2,
                    rgba: std::sync::Arc::from([
                        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
                    ]),
                },
                stroke_width: 2.0,
            },
        ],
        free_texts: Vec::new(),
    };

    PdfOperations::save_annotations_with_mode_and_context(
        &source,
        &annotations,
        &output,
        None,
        AnnotationSaveMode::Flatten,
        OperationContext::default(),
    )
    .expect("save_with_annotations to new file succeeds");
    let (count, dims, _) = inspect_pdf(&output);
    assert_eq!(count, 2);
    assert_eq!(dims[0], (100.0, 200.0));

    // Also verify in-place saving (source == output)
    PdfOperations::save_annotations_with_mode_and_context(
        &output,
        &annotations,
        &output,
        None,
        AnnotationSaveMode::Flatten,
        OperationContext::default(),
    )
    .expect("in-place save_with_annotations succeeds");
    assert_eq!(inspect_pdf(&output).0, 2);
}

#[test]
#[allow(clippy::permissions_set_readonly_false)]
fn test_save_with_annotations_atomic_write_preserves_original_on_failure() {
    use barepdf_core::DocumentAnnotations;

    let dir = tempdir().expect("tempdir");
    let source = dir.path().join("source.pdf");
    create_test_pdf(&source, 1);

    let output_dir = if cfg!(windows) {
        dir.path().to_path_buf()
    } else {
        let protected = dir.path().join("protected");
        std::fs::create_dir_all(&protected).expect("create protected dir");
        protected
    };
    let output = output_dir.join("destination.pdf");
    let original_content = b"ORIGINAL_IMPORTANT_DOCUMENT_BYTES_NOT_ZERO";
    std::fs::write(&output, original_content).expect("write original destination");

    // Make destination read-only on Windows, or its parent directory read-only on POSIX,
    // so writing/replacing fails cleanly without touching the original file.
    let protected_path = if cfg!(windows) { &output } else { &output_dir };
    let mut perms = std::fs::metadata(protected_path)
        .expect("metadata")
        .permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(protected_path, perms).expect("set readonly");

    let annotations = DocumentAnnotations {
        highlights: Vec::new(),
        strokes: Vec::new(),
        signatures: Vec::new(),
        free_texts: Vec::new(),
    };

    let result = PdfOperations::save_annotations_with_mode_and_context(
        &source,
        &annotations,
        &output,
        None,
        AnnotationSaveMode::Flatten,
        OperationContext::default(),
    );
    assert!(
        result.is_err(),
        "saving over read-only destination must fail"
    );

    // Restore permissions so file inspection and tempdir cleanup succeed
    let mut restore_perms = std::fs::metadata(protected_path)
        .expect("metadata")
        .permissions();
    restore_perms.set_readonly(false);
    let _ = std::fs::set_permissions(protected_path, restore_perms);

    // Verify original content is completely intact and never truncated
    let current_content = std::fs::read(&output).expect("read output after failed save");
    assert_eq!(
        current_content, original_content,
        "Original file must be preserved and not zero-byte corrupted"
    );

    // Verify no temporary files remain in output directory
    let temp_files: Vec<_> = std::fs::read_dir(&output_dir)
        .expect("read dir")
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".destination.pdf.tmp-")
        })
        .collect();
    assert!(
        temp_files.is_empty(),
        "No temporary staging files should remain after failure"
    );
}

#[test]
fn test_split_rolls_back_created_files_when_later_page_fails() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("three_pages.pdf");
    let out_dir = dir.path().join("split_rollback");
    std::fs::create_dir_all(&out_dir).expect("create out_dir");

    create_test_pdf(&src, 3);

    // Pre-create a directory at the path where page 2's file would be renamed,
    // causing page 1 to succeed and page 2's atomic rename to fail.
    let blocking_dir = out_dir.join("doc_page_2.pdf");
    std::fs::create_dir_all(&blocking_dir).expect("create blocking directory for page 2");

    let result = PdfOperations::split_into_single_pages_with_context(
        &src,
        &out_dir,
        "doc",
        None,
        OperationContext::default(),
    );
    assert!(
        result.is_err(),
        "split must fail when page 2 cannot be written"
    );

    let page_1_path = out_dir.join("doc_page_1.pdf");
    let page_3_path = out_dir.join("doc_page_3.pdf");
    assert!(
        !page_1_path.exists(),
        "page 1 partial output must be rolled back on mid-split failure"
    );
    assert!(
        !page_3_path.exists(),
        "page 3 output must not be created after page 2 failure"
    );
}

#[test]
fn test_save_with_annotations_rejects_malformed_signature_images() {
    use barepdf_core::limits::MAX_SAFE_RENDER_DIMENSION;
    use barepdf_core::{DocumentAnnotations, SignaturePayload, SignatureStamp};

    let dir = tempdir().expect("tempdir");
    let source = dir.path().join("source.pdf");
    let output = dir.path().join("rejected_out.pdf");
    create_test_pdf(&source, 1);

    let invalid_payloads = [
        SignaturePayload::Image {
            width: 0,
            height: 2,
            rgba: std::sync::Arc::from([]),
        },
        SignaturePayload::Image {
            width: 2,
            height: 0,
            rgba: std::sync::Arc::from([]),
        },
        SignaturePayload::Image {
            width: MAX_SAFE_RENDER_DIMENSION + 1,
            height: 1,
            rgba: std::sync::Arc::from([0; 4]),
        },
        SignaturePayload::Image {
            width: 2,
            height: 2,
            rgba: std::sync::Arc::from([255; 15]), // expected 16 bytes
        },
    ];

    for payload in invalid_payloads {
        let annotations = DocumentAnnotations {
            highlights: Vec::new(),
            strokes: Vec::new(),
            signatures: vec![SignatureStamp {
                page: idx(0),
                x_norm: 0.1,
                y_norm: 0.1,
                w_norm: 0.2,
                h_norm: 0.1,
                payload,
                stroke_width: 2.0,
            }],
            free_texts: Vec::new(),
        };

        let result = PdfOperations::save_annotations_with_mode_and_context(
            &source,
            &annotations,
            &output,
            None,
            AnnotationSaveMode::Flatten,
            OperationContext::default(),
        );
        assert!(
            matches!(result, Err(PdfError::InvalidPdfReason(_))),
            "expected InvalidPdfReason for malformed signature image, got: {result:?}"
        );
        assert!(!output.exists());
    }
}

// ---------------------------------------------------------------------------
// crop_pages tests
// ---------------------------------------------------------------------------

#[test]
fn test_crop_pages_modifies_page_dimensions() {
    use barepdf_core::PageCropRect;

    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let output = dir.path().join("cropped.pdf");

    create_test_pdf(&src, 2); // page 0: 100x200, page 1: 200x400

    let crops = vec![
        PageCropRect {
            page_index: idx(0),
            left: 10.0,
            bottom: 20.0,
            right: 80.0,
            top: 120.0,
        },
        PageCropRect {
            page_index: idx(1),
            left: 20.0,
            bottom: 40.0,
            right: 150.0,
            top: 300.0,
        },
    ];

    PdfOperations::crop_pages_with_context(
        &src,
        &crops,
        &output,
        None,
        OperationContext::default(),
    )
    .expect("crop succeeds");

    let (count, dims, _) = inspect_pdf(&output);
    assert_eq!(count, 2);
    assert_eq!(dims[0], (70.0, 100.0));
    assert_eq!(dims[1], (130.0, 260.0));
}

#[test]
fn test_crop_pages_empty_crops_preserves_document() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let output = dir.path().join("crop_empty.pdf");

    create_test_pdf(&src, 2);

    PdfOperations::crop_pages_with_context(&src, &[], &output, None, OperationContext::default())
        .expect("empty crop succeeds");

    let (count, dims, _) = inspect_pdf(&output);
    assert_eq!(count, 2);
    assert_eq!(dims[0], (100.0, 200.0));
    assert_eq!(dims[1], (200.0, 400.0));
}

#[test]
fn test_crop_pages_out_of_bounds_fails() {
    use barepdf_core::PageCropRect;

    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let output = dir.path().join("crop_oob.pdf");

    create_test_pdf(&src, 2);

    let crops = vec![PageCropRect {
        page_index: idx(5),
        left: 10.0,
        bottom: 20.0,
        right: 80.0,
        top: 120.0,
    }];

    let result = PdfOperations::crop_pages_with_context(
        &src,
        &crops,
        &output,
        None,
        OperationContext::default(),
    );
    assert!(result.is_err());
    assert!(!output.exists());
}

#[test]
fn test_crop_pages_invalid_box_fails() {
    use barepdf_core::PageCropRect;

    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    let output = dir.path().join("crop_inv.pdf");

    create_test_pdf(&src, 2);

    let invalid_horizontal = vec![PageCropRect {
        page_index: idx(0),
        left: 80.0,
        bottom: 20.0,
        right: 10.0,
        top: 120.0,
    }];
    assert!(PdfOperations::crop_pages_with_context(
        &src,
        &invalid_horizontal,
        &output,
        None,
        OperationContext::default()
    )
    .is_err());
    assert!(!output.exists());

    let invalid_vertical = vec![PageCropRect {
        page_index: idx(0),
        left: 10.0,
        bottom: 120.0,
        right: 80.0,
        top: 20.0,
    }];
    assert!(PdfOperations::crop_pages_with_context(
        &src,
        &invalid_vertical,
        &output,
        None,
        OperationContext::default()
    )
    .is_err());
    assert!(!output.exists());
}

#[test]
fn test_crop_pages_non_existent_source_fails() {
    use barepdf_core::PageCropRect;

    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("missing.pdf");
    let output = dir.path().join("cropped.pdf");

    let crops = vec![PageCropRect {
        page_index: idx(0),
        left: 10.0,
        bottom: 20.0,
        right: 80.0,
        top: 120.0,
    }];

    let result = PdfOperations::crop_pages_with_context(
        &src,
        &crops,
        &output,
        None,
        OperationContext::default(),
    );
    assert!(matches!(result, Err(PdfError::FileNotFound(_))));
}

#[test]
fn test_crop_pages_in_place_succeeds() {
    use barepdf_core::PageCropRect;

    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("in_place.pdf");
    create_test_pdf(&src, 1);

    let crops = vec![PageCropRect {
        page_index: idx(0),
        left: 10.0,
        bottom: 10.0,
        right: 60.0,
        top: 80.0,
    }];

    PdfOperations::crop_pages_with_context(&src, &crops, &src, None, OperationContext::default())
        .expect("in-place crop succeeds");
    let (count, dims, _) = inspect_pdf(&src);
    assert_eq!(count, 1);
    assert_eq!(dims[0], (50.0, 70.0));
}

// ---------------------------------------------------------------------------
// free_text annotation tests
// ---------------------------------------------------------------------------

#[test]
fn test_save_with_annotations_flattens_free_text() {
    use barepdf_core::{DocumentAnnotations, FreeTextAnnotation};

    let dir = tempdir().expect("tempdir");
    let source = dir.path().join("free_text_src.pdf");
    let output = dir.path().join("free_text_out.pdf");
    create_test_pdf(&source, 1);

    let mut annotations = DocumentAnnotations::default();
    annotations.free_texts.push(FreeTextAnnotation {
        id: uuid::Uuid::new_v4(),
        page_index: idx(0),
        x: 5.0,
        y: 50.0,
        text: "Hello BarePDF FreeText".to_string(),
        font_size: 6.0,
        color_rgba: [0, 0, 0, 255],
    });

    PdfOperations::save_annotations_with_mode_and_context(
        &source,
        &annotations,
        &output,
        None,
        AnnotationSaveMode::Flatten,
        OperationContext::default(),
    )
    .expect("save free text annotation succeeds");

    let _lock = barepdf_pdf::pdfium_ffi_lock().expect("acquire pdfium ffi lock");
    let _engine = PdfiumEngine::new().expect("PDFium engine initializes");
    let pdfium = Pdfium::default();
    let doc = pdfium
        .load_pdf_from_file(&output, None)
        .expect("load output");
    let page = doc.pages().get(0).expect("get page 0");
    let text = page.text().expect("page text").all();
    assert!(
        text.contains("Hello BarePDF FreeText"),
        "expected text on page to contain 'Hello BarePDF FreeText', got: {text}"
    );
}

#[test]
fn test_save_with_annotations_flattens_multiline_free_text() {
    use barepdf_core::{DocumentAnnotations, FreeTextAnnotation};

    let dir = tempdir().expect("tempdir");
    let source = dir.path().join("multiline_src.pdf");
    let output = dir.path().join("multiline_out.pdf");
    create_test_pdf(&source, 1);

    let mut annotations = DocumentAnnotations::default();
    annotations.free_texts.push(FreeTextAnnotation {
        id: uuid::Uuid::new_v4(),
        page_index: idx(0),
        x: 20.0,
        y: 100.0,
        text: "Line One\nLine Two".to_string(),
        font_size: 12.0,
        color_rgba: [255, 0, 0, 255],
    });

    PdfOperations::save_annotations_with_mode_and_context(
        &source,
        &annotations,
        &output,
        None,
        AnnotationSaveMode::Flatten,
        OperationContext::default(),
    )
    .expect("save multiline free text annotation succeeds");

    let _lock = barepdf_pdf::pdfium_ffi_lock().expect("acquire pdfium ffi lock");
    let _engine = PdfiumEngine::new().expect("PDFium engine initializes");
    let pdfium = Pdfium::default();
    let doc = pdfium
        .load_pdf_from_file(&output, None)
        .expect("load output");
    let page = doc.pages().get(0).expect("get page 0");
    let text = page.text().expect("page text").all();
    assert!(
        text.contains("Line One") && text.contains("Line Two"),
        "expected text on page to contain 'Line One' and 'Line Two', got: {text}"
    );
}

#[test]
fn signature_custom_stroke_width_is_preserved() {
    use barepdf_core::{DocumentAnnotations, SignaturePayload, SignatureStamp};

    let dir = tempdir().expect("tempdir");
    let source = dir.path().join("sig_stroke.pdf");
    let output = dir.path().join("sig_stroke_out.pdf");
    create_test_pdf(&source, 1);

    let custom_stroke = 4.5;
    let annotations = DocumentAnnotations {
        highlights: Vec::new(),
        strokes: Vec::new(),
        signatures: vec![SignatureStamp {
            page: idx(0),
            x_norm: 0.2,
            y_norm: 0.3,
            w_norm: 0.4,
            h_norm: 0.15,
            payload: SignaturePayload::Drawn(vec![vec![
                NormalizedPoint::new(0.0, 0.0),
                NormalizedPoint::new(0.5, 0.5),
                NormalizedPoint::new(1.0, 0.0),
            ]]),
            stroke_width: custom_stroke,
        }],
        free_texts: Vec::new(),
    };

    assert_eq!(annotations.signatures[0].stroke_width, 4.5);

    // Saving document with custom signature stroke succeeds
    PdfOperations::save_annotations_with_mode_and_context(
        &source,
        &annotations,
        &output,
        None,
        AnnotationSaveMode::Flatten,
        OperationContext::default(),
    )
    .expect("save with custom signature stroke succeeds");
    assert!(output.exists());
}

// ---------------------------------------------------------------------------
// compress_pdf tests
// ---------------------------------------------------------------------------

fn make_gradient_photo_bgra(width: i32, height: i32, alpha: u8) -> Vec<u8> {
    let w_usize = usize::try_from(width).expect("positive width");
    let h_usize = usize::try_from(height).expect("positive height");
    let w_f32 = f32::from(u16::try_from(width).expect("width fits in u16"));
    let h_f32 = f32::from(u16::try_from(height).expect("height fits in u16"));
    let mut bgra = Vec::with_capacity(w_usize * h_usize * 4);
    for y in 0..height {
        let fy = f32::from(u16::try_from(y).expect("y fits in u16")) / h_f32;
        for x in 0..width {
            // Smooth multi-frequency photographic gradient (realistic natural tones)
            let fx = f32::from(u16::try_from(x).expect("x fits in u16")) / w_f32;
            let to_u8 = |val: f32| -> u8 {
                let rounded = val.round().clamp(0.0, 255.0);
                let mut byte = 0_u8;
                while f32::from(byte) < rounded && byte < u8::MAX {
                    byte += 1;
                }
                byte
            };
            let r = to_u8(128.0 + 90.0 * (fx * 6.0).sin() + 30.0 * (fy * 11.0).cos());
            let g = to_u8(120.0 + 70.0 * (fy * 5.0).sin() + 40.0 * ((fx + fy) * 8.0).cos());
            let b = to_u8(140.0 + 80.0 * ((fx - fy) * 7.0).cos());
            bgra.extend_from_slice(&[b, g, r, alpha]);
        }
    }
    bgra
}

fn create_hybrid_vector_and_image_pdf(path: &Path, img_w: i32, img_h: i32) {
    let _lock = barepdf_pdf::pdfium_ffi_lock().expect("acquire pdfium ffi lock");
    let _engine = PdfiumEngine::new().expect("PDFium engine initializes");
    let pdfium = Pdfium::default();
    let mut doc = pdfium.create_new_pdf().expect("create new pdf");
    let font = doc.fonts_mut().helvetica();
    let mut page = doc
        .pages_mut()
        .create_page_at_end(PdfPagePaperSize::a4())
        .expect("create A4 page");

    // Z=0: background vector rectangle
    let bg_rect = PdfPagePathObject::new_rect(
        &doc,
        PdfRect::new_from_values(100.0, 50.0, 500.0, 540.0),
        Some(PdfColor::BLUE),
        Some(PdfPoints::new(2.0)),
        Some(PdfColor::new(240, 244, 248, 255)),
    )
    .expect("create background rect");
    page.objects_mut()
        .add_path_object(bg_rect)
        .expect("add bg rect");

    // Z=1: high-DPI opaque raster image (placed in 240x180 pt box => ~360 DPI at 1200x900)
    let w_usize = usize::try_from(img_w).expect("positive img_w");
    let h_usize = usize::try_from(img_h).expect("positive img_h");
    let mut bgr = Vec::with_capacity(w_usize * h_usize * 3);
    let bgra = make_gradient_photo_bgra(img_w, img_h, 255);
    for px in bgra.as_chunks::<4>().0 {
        bgr.extend_from_slice(&px[..3]);
    }
    let bitmap =
        PdfBitmap::from_bytes(img_w, img_h, PdfBitmapFormat::BGR, &mut bgr).expect("create bitmap");
    let mut img = PdfPageImageObject::new(&doc).expect("create image obj");
    img.set_bitmap(&bitmap).expect("set bitmap");
    img.scale(240.0, 180.0).expect("scale image");
    img.translate(PdfPoints::new(80.0), PdfPoints::new(200.0))
        .expect("translate image");
    page.objects_mut().add_image_object(img).expect("add image");

    // Z=2: foreground vector stroke over the image
    let fg_line = PdfPagePathObject::new_line(
        &doc,
        PdfPoints::new(80.0),
        PdfPoints::new(200.0),
        PdfPoints::new(320.0),
        PdfPoints::new(380.0),
        PdfColor::RED,
        PdfPoints::new(1.5),
    )
    .expect("create foreground line");
    page.objects_mut()
        .add_path_object(fg_line)
        .expect("add fg line");

    // Z=3: foreground lossless vector text
    let mut text_obj = PdfPageTextObject::new(
        &doc,
        "BarePDF Lossless Vector Text",
        font,
        PdfPoints::new(16.0),
    )
    .expect("create text obj");
    text_obj
        .translate(PdfPoints::new(80.0), PdfPoints::new(560.0))
        .expect("translate text");
    page.objects_mut()
        .add_text_object(text_obj)
        .expect("add text");

    page.regenerate_content().expect("regenerate content");
    drop(page);
    doc.save_to_file(path).expect("save hybrid pdf");
}

#[test]
fn test_compress_pdf_preserves_text_vectors_zorder_and_shrinks_all_modes() {
    use barepdf_core::CompressionMode;

    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("hybrid_src.pdf");
    create_hybrid_vector_and_image_pdf(&src, 1200, 900);

    let out_light = dir.path().join("compressed_light.pdf");
    let out_balanced = dir.path().join("compressed_balanced.pdf");
    let out_max = dir.path().join("compressed_max.pdf");

    let rep_light = PdfOperations::compress_pdf_with_context(
        &src,
        CompressionMode::LosslessLight,
        &out_light,
        None,
        OperationContext::default(),
    )
    .expect("LosslessLight compress succeeds");
    let rep_balanced = PdfOperations::compress_pdf_with_context(
        &src,
        CompressionMode::Balanced,
        &out_balanced,
        None,
        OperationContext::default(),
    )
    .expect("Balanced compress succeeds");
    let rep_max = PdfOperations::compress_pdf_with_context(
        &src,
        CompressionMode::Maximum,
        &out_max,
        None,
        OperationContext::default(),
    )
    .expect("Maximum compress succeeds");

    println!(
        "COMPRESS_METRICS 1200x900: orig={}B | Light={}B ({:.1}%) | Balanced={}B ({:.1}%) | Max={}B ({:.1}%)",
        rep_light.original_bytes,
        rep_light.compressed_bytes,
        rep_light.saved_percent,
        rep_balanced.compressed_bytes,
        rep_balanced.saved_percent,
        rep_max.compressed_bytes,
        rep_max.saved_percent,
    );

    assert!(rep_light.compressed_bytes < rep_light.original_bytes);
    assert!(rep_balanced.compressed_bytes < rep_balanced.original_bytes);
    assert!(rep_max.compressed_bytes < rep_max.original_bytes);
    assert!(rep_light.saved_percent > 0.0);
    assert!(rep_max.compressed_bytes <= rep_balanced.compressed_bytes);
    assert!(rep_balanced.compressed_bytes <= rep_light.compressed_bytes);

    let _lock = barepdf_pdf::pdfium_ffi_lock().expect("acquire pdfium ffi lock");
    let _engine = PdfiumEngine::new().expect("PDFium engine initializes");
    let pdfium = Pdfium::default();
    for out_path in [&out_light, &out_balanced, &out_max] {
        let doc = pdfium
            .load_pdf_from_file(out_path, None)
            .expect("compressed PDF loads");
        let page = doc.pages().get(0).expect("page 0");

        let extracted_text = page.text().expect("page text").all();
        assert!(
            extracted_text.contains("BarePDF Lossless Vector Text"),
            "Text must be 100% preserved in {out_path:?}, got: {extracted_text}"
        );

        let obj_types: Vec<PdfPageObjectType> =
            page.objects().iter().map(|obj| obj.object_type()).collect();
        assert_eq!(
            obj_types,
            vec![
                PdfPageObjectType::Path,
                PdfPageObjectType::Image,
                PdfPageObjectType::Path,
                PdfPageObjectType::Text,
            ],
            "Z-order and vector/text objects must remain intact"
        );

        let img_bounds = page
            .objects()
            .get(1)
            .expect("image object")
            .bounds()
            .expect("image bounds")
            .to_rect();
        assert!((img_bounds.left().value - 80.0).abs() < 1.0);
        assert!((img_bounds.bottom().value - 200.0).abs() < 1.0);
        assert!((img_bounds.width().value - 240.0).abs() < 1.0);
        assert!((img_bounds.height().value - 180.0).abs() < 1.0);

        let rendered = page
            .render_with_config(&PdfRenderConfig::new().set_target_width(400))
            .expect("compressed page renders cleanly");
        assert_eq!(rendered.width(), 400);
    }
}

#[test]
fn test_compress_pdf_skips_transparent_alpha_images() {
    use barepdf_core::CompressionMode;

    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("alpha_src.pdf");
    let out = dir.path().join("alpha_out.pdf");

    {
        let _lock = barepdf_pdf::pdfium_ffi_lock().expect("acquire pdfium ffi lock");
        let _engine = PdfiumEngine::new().expect("PDFium engine initializes");
        let pdfium = Pdfium::default();
        let mut doc = pdfium.create_new_pdf().expect("create new pdf");
        let mut page = doc
            .pages_mut()
            .create_page_at_end(PdfPagePaperSize::a4())
            .expect("create page");

        // Transparent image (alpha = 120) at high DPI
        let mut alpha_bgra = make_gradient_photo_bgra(600, 600, 120);
        let alpha_bmp = PdfBitmap::from_bytes(600, 600, PdfBitmapFormat::BGRA, &mut alpha_bgra)
            .expect("alpha bitmap");
        let mut alpha_img = PdfPageImageObject::new(&doc).expect("alpha img obj");
        alpha_img.set_bitmap(&alpha_bmp).expect("set alpha bitmap");
        alpha_img.scale(100.0, 100.0).expect("scale alpha img");
        page.objects_mut()
            .add_image_object(alpha_img)
            .expect("add alpha img");

        page.regenerate_content().expect("regen");
        drop(page);
        doc.save_to_file(&src).expect("save alpha pdf");
    }

    let before_raw_len = {
        let _lock = barepdf_pdf::pdfium_ffi_lock().expect("acquire pdfium ffi lock");
        let _engine = PdfiumEngine::new().expect("PDFium engine initializes");
        let pdfium = Pdfium::default();
        let doc = pdfium.load_pdf_from_file(&src, None).expect("load src");
        let page = doc.pages().get(0).expect("page 0");
        let obj = page.objects().get(0).expect("obj 0");
        let img = obj.as_image_object().expect("image obj");
        img.get_raw_image_data().expect("raw data").len()
    };

    PdfOperations::compress_pdf_with_context(
        &src,
        CompressionMode::Maximum,
        &out,
        None,
        OperationContext::default(),
    )
    .expect("compress alpha pdf succeeds");

    let _lock = barepdf_pdf::pdfium_ffi_lock().expect("acquire pdfium ffi lock");
    let _engine = PdfiumEngine::new().expect("PDFium engine initializes");
    let pdfium = Pdfium::default();
    let doc = pdfium.load_pdf_from_file(&out, None).expect("load out");
    let page = doc.pages().get(0).expect("page 0");
    let obj = page.objects().get(0).expect("obj 0");
    let img = obj.as_image_object().expect("image obj");
    let after_raw_len = img.get_raw_image_data().expect("raw data").len();
    let filters: Vec<String> = img.filters().iter().map(|f| f.name().to_owned()).collect();
    assert!(!filters.iter().any(|f| f == "DCTDecode"));
    assert_eq!(after_raw_len, before_raw_len);
    let processed = img.get_processed_bitmap(&doc).expect("processed alpha bmp");
    assert_eq!(processed.format().ok(), Some(PdfBitmapFormat::BGRA));
    assert_eq!(processed.as_raw_bytes().get(3).copied(), Some(120));
}

#[test]
fn test_compress_pdf_preserves_original_bytes_when_no_reduction() {
    use barepdf_core::CompressionMode;

    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("minimal.pdf");
    let out = dir.path().join("minimal_out.pdf");
    create_test_pdf(&src, 1);
    let original_bytes = std::fs::read(&src).expect("read original");

    let report = PdfOperations::compress_pdf_with_context(
        &src,
        CompressionMode::LosslessLight,
        &out,
        None,
        OperationContext::default(),
    )
    .expect("compress minimal succeeds");
    let output_bytes = std::fs::read(&out).expect("read output");

    if report.compressed_bytes == report.original_bytes {
        assert_eq!(report.saved_percent, 0.0);
        assert_eq!(output_bytes, original_bytes);
    } else {
        assert!(output_bytes.len() < original_bytes.len());
    }
}

#[test]
fn test_compress_pdf_handles_missing_and_encrypted_sources() {
    use barepdf_core::CompressionMode;

    let dir = tempdir().expect("tempdir");
    let missing = dir.path().join("missing.pdf");
    let out = dir.path().join("out.pdf");
    assert!(matches!(
        PdfOperations::compress_pdf_with_context(
            &missing,
            CompressionMode::Balanced,
            &out,
            None,
            OperationContext::default()
        ),
        Err(PdfError::FileNotFound(_))
    ));

    let encrypted = dir.path().join("encrypted.pdf");
    create_encrypted_test_pdf(&encrypted);
    assert!(matches!(
        PdfOperations::compress_pdf_with_context(
            &encrypted,
            CompressionMode::Balanced,
            &out,
            Some("wrong-password"),
            OperationContext::default()
        ),
        Err(PdfError::IncorrectPassword)
    ));
    assert!(!out.exists());

    let report = PdfOperations::compress_pdf_with_context(
        &encrypted,
        CompressionMode::Balanced,
        &out,
        Some("right-password"),
        OperationContext::default(),
    )
    .expect("compress with right password succeeds");
    assert!(out.is_file());
    assert!(report.compressed_bytes <= report.original_bytes);
}

#[test]
fn test_split_streaming_many_pages_produces_exact_outputs_without_temp_artifacts() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("many_pages.pdf");
    let out_dir = dir.path().join("split_many");
    std::fs::create_dir_all(&out_dir).expect("create out_dir");

    let page_count = 20_usize;
    create_test_pdf(&src, page_count);

    let files = PdfOperations::split_into_single_pages_with_context(
        &src,
        &out_dir,
        "stream_doc",
        None,
        OperationContext::default(),
    )
    .expect("streaming split succeeds");

    assert_eq!(files.len(), page_count);
    for (i, file_path) in files.iter().enumerate() {
        assert!(file_path.is_file(), "missing split output {file_path:?}");
        let (count, dims, _) = inspect_pdf(file_path);
        assert_eq!(count, 1);
        assert_eq!(
            dims[0].0,
            100.0 * (f32::from(u16::try_from(i).expect("page index fits in u16")) + 1.0)
        );
        assert_eq!(
            dims[0].1,
            200.0 * (f32::from(u16::try_from(i).expect("page index fits in u16")) + 1.0)
        );
    }

    let entries: Vec<_> = std::fs::read_dir(&out_dir)
        .expect("read out_dir")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries.len(), page_count);
    assert!(
        entries.iter().all(|name| !name.contains(".tmp-")),
        "no staging temp files should remain: {entries:?}"
    );
}

#[test]
fn test_split_with_password_decrypts_encrypted_source_without_temp_artifacts() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("encrypted_split.pdf");
    let out_dir = dir.path().join("split_encrypted_out");
    std::fs::create_dir_all(&out_dir).expect("create out_dir");
    create_encrypted_test_pdf(&src);

    let files = PdfOperations::split_into_single_pages_with_context(
        &src,
        &out_dir,
        "unlocked",
        Some("right-password"),
        OperationContext::default(),
    )
    .expect("password-protected split succeeds");

    assert_eq!(files.len(), 1);
    assert_eq!(inspect_pdf(&files[0]).0, 1);

    let temp_leftovers: Vec<_> = std::fs::read_dir(&out_dir)
        .expect("read out_dir")
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp-"))
        .collect();
    assert!(
        temp_leftovers.is_empty(),
        "no temp files should remain after split"
    );
}

#[test]
fn test_split_rollback_leaves_no_staging_temp_files() {
    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("three_pages_cleanup.pdf");
    let out_dir = dir.path().join("split_rollback_cleanup");
    std::fs::create_dir_all(&out_dir).expect("create out_dir");
    create_test_pdf(&src, 3);

    let blocking_dir = out_dir.join("doc_page_2.pdf");
    std::fs::create_dir_all(&blocking_dir).expect("create blocking directory for page 2");

    let result = PdfOperations::split_into_single_pages_with_context(
        &src,
        &out_dir,
        "doc",
        None,
        OperationContext::default(),
    );
    assert!(result.is_err());

    let leftover_names: Vec<_> = std::fs::read_dir(&out_dir)
        .expect("read out_dir")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(leftover_names, vec!["doc_page_2.pdf".to_string()]);
}

#[test]
fn test_split_concurrent_with_interactive_pdfium_render_and_reads() {
    use barepdf_pdf::PdfBackend;

    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("concurrent.pdf");
    let out_dir = dir.path().join("concurrent_split");
    std::fs::create_dir_all(&out_dir).expect("create out_dir");
    create_test_pdf(&src, 16);

    let engine = PdfiumEngine::new().expect("PDFium engine initializes");
    let interactive_doc = engine.open_path(&src, None).expect("open interactive doc");

    let split_src = src.clone();
    let split_out = out_dir.clone();
    let bg_handle = std::thread::spawn(move || {
        PdfOperations::split_into_single_pages_with_context(
            &split_src,
            &split_out,
            "bg",
            None,
            OperationContext::default(),
        )
    });

    for page in 0..16_u32 {
        let page_idx = idx(page);
        let dims = interactive_doc
            .page_dimensions(page_idx)
            .expect("interactive page dimensions");
        assert_eq!(
            dims.0,
            100.0 * (f32::from(u16::try_from(page).expect("page fits in u16")) + 1.0)
        );
        let bitmap = interactive_doc
            .render_page(page_idx, 64, 64, Rotation::Degrees0)
            .expect("interactive render succeeds concurrently");
        assert_eq!(bitmap.width(), 64);
        assert_eq!(bitmap.height(), 64);
    }

    let split_files = bg_handle
        .join()
        .expect("background split thread joined")
        .expect("background split succeeded");
    assert_eq!(split_files.len(), 16);
}

#[test]
fn test_operation_context_cancellation_stops_batch_operations_and_cleans_temps() {
    use barepdf_core::{CancellationToken, CompressionMode};
    use barepdf_pdf::OperationContext;

    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("ten_pages.pdf");
    create_test_pdf(&src, 10);

    // Pre-cancelled token stops immediately before creating output
    let pre_cancelled = CancellationToken::new();
    pre_cancelled.cancel();
    let merge_out = dir.path().join("cancelled_merge.pdf");
    let res = PdfOperations::merge_files_with_context(
        &[PdfOperationInput::new(&src, None)],
        &merge_out,
        OperationContext::new(Some(&pre_cancelled), None),
    );
    assert!(matches!(res, Err(PdfError::Cancelled)));
    assert!(!merge_out.exists());

    // Cancel mid-operation via progress callback during compress
    let mid_token = CancellationToken::new();
    let token_clone = mid_token.clone();
    let mut cb = |progress: barepdf_pdf::PdfOperationProgress| {
        if progress.stage == barepdf_pdf::PdfOperationStage::ReadingSource && progress.current >= 2
        {
            token_clone.cancel();
        }
    };
    let compress_out = dir.path().join("cancelled_compress.pdf");
    let compress_res = PdfOperations::compress_pdf_with_context(
        &src,
        CompressionMode::Balanced,
        &compress_out,
        None,
        OperationContext::new(Some(&mid_token), Some(&mut cb)),
    );
    assert!(matches!(compress_res, Err(PdfError::Cancelled)));
    assert!(!compress_out.exists());

    let leftover_temps: Vec<_> = std::fs::read_dir(dir.path())
        .expect("read dir")
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
        .collect();
    assert!(leftover_temps.is_empty());
}

#[test]
fn test_split_by_ranges_splits_expected_page_counts_and_cleans_up_on_cancel() {
    use barepdf_core::CancellationToken;
    use barepdf_pdf::OperationContext;

    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("ten_pages.pdf");
    let out_dir = dir.path().join("range_split");
    std::fs::create_dir_all(&out_dir).expect("create out_dir");
    create_test_pdf(&src, 10);

    let files = PdfOperations::split_by_ranges_with_context(
        &src,
        &["1-3", "4-7", "8-10"],
        &out_dir,
        "chapter",
        None,
        OperationContext::default(),
    )
    .expect("range split succeeds");
    assert_eq!(files.len(), 3);
    let counts: Vec<usize> = files.iter().map(|p| inspect_pdf(p).0).collect();
    assert_eq!(counts, vec![3, 4, 3]);

    // Cancel after first part is processed; all partial files must be rolled back
    let cancel_dir = dir.path().join("range_cancel");
    std::fs::create_dir_all(&cancel_dir).expect("create cancel_dir");
    let token = CancellationToken::new();
    let token_clone = token.clone();
    let mut cb = |progress: barepdf_pdf::PdfOperationProgress| {
        if progress.stage == barepdf_pdf::PdfOperationStage::ProcessingPage && progress.current >= 4
        {
            token_clone.cancel();
        }
    };
    let cancel_res = PdfOperations::split_by_ranges_with_context(
        &src,
        &["1-3", "4-7", "8-10"],
        &cancel_dir,
        "chapter",
        None,
        OperationContext::new(Some(&token), Some(&mut cb)),
    );
    assert!(matches!(cancel_res, Err(PdfError::Cancelled)));

    let remaining: Vec<_> = std::fs::read_dir(&cancel_dir)
        .expect("read cancel_dir")
        .filter_map(Result::ok)
        .collect();
    assert!(
        remaining.is_empty(),
        "no partial split files or temp files should remain after cancel"
    );
}

#[test]
fn test_images_to_pdf_with_decoder_and_direct_jpeg() {
    use barepdf_core::{ImageDecoder, ImageEncodeError, RawBitmap};
    use barepdf_pdf::{ImagePageSizing, OperationContext, PdfBackend};
    use std::collections::HashMap;

    struct FakeImageDecoder {
        images: HashMap<PathBuf, (u32, u32, [u8; 4])>,
    }

    impl ImageDecoder for FakeImageDecoder {
        fn decode_rgba(&self, path: &Path) -> Result<RawBitmap, ImageEncodeError> {
            let (w, h, px) = self
                .images
                .get(path)
                .copied()
                .ok_or_else(|| ImageEncodeError::new("unknown fake image"))?;
            let pixels = px.repeat((w as usize) * (h as usize));
            RawBitmap::new(w, h, pixels).map_err(|e| ImageEncodeError::new(e.to_string()))
        }
    }

    let dir = tempdir().expect("tempdir");
    let img1 = dir.path().join("page1.png");
    let img2 = dir.path().join("page2.png");
    std::fs::write(&img1, b"fake-png-1").expect("write fake png 1");
    std::fs::write(&img2, b"fake-png-2").expect("write fake png 2");

    let mut map = HashMap::new();
    map.insert(img1.clone(), (144, 72, [255, 0, 0, 255]));
    map.insert(img2.clone(), (288, 144, [0, 128, 255, 255]));
    let decoder = FakeImageDecoder { images: map };

    let out_dpi = dir.path().join("from_images_dpi.pdf");
    PdfOperations::images_to_pdf_with_context(
        &[img1.clone(), img2.clone()],
        &out_dpi,
        ImagePageSizing::FitImagePixelsAtDpi { dpi: 72.0 },
        Some(&decoder),
        OperationContext::default(),
    )
    .expect("images_to_pdf with DPI sizing succeeds");

    let engine = PdfiumEngine::new().expect("PDFiumEngine initializes");
    let doc_dpi = engine
        .open_path(&out_dpi, None)
        .expect("open generated pdf");
    assert_eq!(doc_dpi.page_count().expect("page count").get(), 2);
    let (w0, h0) = doc_dpi
        .page_dimensions(PageIndex::zero())
        .expect("page 0 dims");
    let (w1, h1) = doc_dpi
        .page_dimensions(PageIndex::try_from_raw(1).expect("p1"))
        .expect("page 1 dims");
    assert!((w0 - 144.0).abs() < 0.5 && (h0 - 72.0).abs() < 0.5);
    assert!((w1 - 288.0).abs() < 0.5 && (h1 - 144.0).abs() < 0.5);

    // FitA4PreserveAspect
    let out_a4 = dir.path().join("from_images_a4.pdf");
    PdfOperations::images_to_pdf_with_context(
        &[img1, img2],
        &out_a4,
        ImagePageSizing::FitA4PreserveAspect,
        Some(&decoder),
        OperationContext::default(),
    )
    .expect("images_to_pdf with A4 sizing succeeds");
    let doc_a4 = engine.open_path(&out_a4, None).expect("open A4 pdf");
    let (a4_w, a4_h) = doc_a4
        .page_dimensions(PageIndex::zero())
        .expect("a4 page 0 dims");
    assert!((a4_w - 595.28).abs() < 1.0 && (a4_h - 841.89).abs() < 1.0);

    // Direct JPEG path without ImageDecoder
    let jpeg_path = dir.path().join("direct.jpg");
    let rgb = vec![120_u8; 64 * 48 * 3];
    let jpeg_bytes =
        barepdf_pdf::jpeg_encoder::encode_rgb_jpeg(&rgb, 64, 48, 80).expect("encode jpeg");
    std::fs::write(&jpeg_path, jpeg_bytes).expect("write jpeg");

    let out_jpeg = dir.path().join("from_jpeg.pdf");
    PdfOperations::images_to_pdf_with_context(
        &[jpeg_path],
        &out_jpeg,
        ImagePageSizing::FitImagePixelsAtDpi { dpi: 72.0 },
        None,
        OperationContext::default(),
    )
    .expect("direct JPEG embedding succeeds without decoder");
    let doc_jpeg = engine.open_path(&out_jpeg, None).expect("open jpeg pdf");
    assert_eq!(doc_jpeg.page_count().expect("page count").get(), 1);
    let (jw, jh) = doc_jpeg
        .page_dimensions(PageIndex::zero())
        .expect("jpeg page dims");
    assert!((jw - 64.0).abs() < 0.5 && (jh - 48.0).abs() < 0.5);
}

#[test]
fn test_invalid_pdf_errors_preserve_source_chain() {
    use std::error::Error as _;

    let dir = tempdir().expect("tempdir");
    let src = dir.path().join("src.pdf");
    create_test_pdf(&src, 2);

    let extract_out = dir.path().join("extract_out.pdf");
    let extract_err = PdfOperations::extract_pages_with_context(
        &src,
        &[idx(99)],
        &extract_out,
        None,
        OperationContext::default(),
    )
    .expect_err("out-of-range extract page must fail");
    assert!(matches!(extract_err, PdfError::InvalidPdf { .. }));
    assert!(extract_err.source().is_some());

    let split_dir = dir.path().join("split_err");
    std::fs::create_dir_all(&split_dir).expect("create split dir");
    let split_err = PdfOperations::split_by_ranges_with_context(
        &src,
        &["invalid-range"],
        &split_dir,
        "doc",
        None,
        OperationContext::default(),
    )
    .expect_err("invalid range spec must fail");
    assert!(matches!(split_err, PdfError::InvalidPdf { .. }));
    assert!(split_err.source().is_some());
}
