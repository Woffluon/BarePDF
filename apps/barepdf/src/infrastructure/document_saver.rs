use barepdf_core::{AnnotationSaveMode, DocumentAnnotations, SecretPassword};
use barepdf_pdf::PdfOperations;
use std::path::Path;

pub(crate) fn save_annotations_with_mode_and_secret_password(
    source_path: &Path,
    annotations: &DocumentAnnotations,
    output_path: &Path,
    mode: AnnotationSaveMode,
    mut password: Option<SecretPassword>,
) -> Result<(), String> {
    let result = PdfOperations::save_annotations_with_mode(
        source_path,
        annotations,
        output_path,
        password.as_ref().map(SecretPassword::expose),
        mode,
    )
    .map_err(|err| super::format_error_with_source(&err));
    if let Some(ref mut secret) = password {
        secret.clear();
    }
    result
}

pub(crate) fn save_annotations_with_secret_password(
    source_path: &Path,
    annotations: &DocumentAnnotations,
    output_path: &Path,
    password: Option<SecretPassword>,
) -> Result<(), String> {
    save_annotations_with_mode_and_secret_password(
        source_path,
        annotations,
        output_path,
        AnnotationSaveMode::Native,
        password,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use barepdf_core::{FreeTextAnnotation, InkColor, InkStroke, PageIndex, PdfError};
    use barepdf_pdf::{PdfBackend, PdfiumEngine};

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

    fn create_encrypted_test_pdf(path: &Path) {
        const PDF: &str = "JVBERi0xLjMKJeLjz9MKMSAwIG9iago8PAovUHJvZHVjZXIgPDhjOGU0MjU5ZDc+Cj4+CmVuZG9iagoyIDAgb2JqCjw8Ci9UeXBlIC9QYWdlcwovQ291bnQgMQovS2lkcyBbIDQgMCBSIF0KPj4KZW5kb2JqCjMgMCBvYmoKPDwKL1R5cGUgL0NhdGFsb2cKL1BhZ2VzIDIgMCBSCj4+CmVuZG9iago0IDAgb2JqCjw8Ci9UeXBlIC9QYWdlCi9SZXNvdXJjZXMgPDwKPj4KL01lZGlhQm94IFsgMC4wIDAuMCA3MiA3MiBdCi9QYXJlbnQgMiAwIFIKPj4KZW5kb2JqCjUgMCBvYmoKPDwKL1YgMgovUiAzCi9MZW5ndGggMTI4Ci9QIDQyOTQ5NjcyOTIKL0ZpbHRlciAvU3RhbmRhcmQKL08gPDBjYzhjMzkyODQ4YzY0NTA5YTc1Zjk2ZjkwOTQ0MDk4NTZiNWJmYTRlMjA2ZDM5ZjNkYTQ3NjZkMzVhNDQzZTA+Ci9VIDwwMWQ5M2FhOGRhODk2ZDdmNmFkYjJlNmVhYTNlZjlmMDI4YmY0ZTVlNGU3NThhNDE2NDAwNGU1NmZmZmEwMTA4Pgo+PgplbmRvYmoKeHJlZgowIDYKMDAwMDAwMDAwMCA2NTUzNSBmIAowMDAwMDAwMDE1IDAwMDAwIG4gCjAwMDAwMDAwNTkgMDAwMDAgbiAKMDAwMDAwMDExOCAwMDAwMCBuIAowMDAwMDAwMTY3IDAwMDAwIG4gCjAwMDAwMDAyNTkgMDAwMDAgbiAKdHJhaWxlcgo8PAovU2l6ZSA2Ci9Sb290IDMgMCBSCi9JbmZvIDEgMCBSCi9JRCBbIDw2NDY2NjM2MTY2MzUzNDMyMzczOTMwMzMzMjMwMzY2NDY0MzEzMTM0MzQzMTY0MzA2MjM1NjI2MTM5MzYzMTYyPiA8NjQ2NjM2MTY2MzUzNDMyMzczOTMwMzMzMjMwMzY2NDY0MzEzMTM0MzQzMTY0MzA2MjM1NjI2MTM5MzYzMTYyPiBdCi9FbmNyeXB0IDUgMCBSCj4+CnN0YXJ0eHJlZgo0NzQKJSVFT0YK";
        std::fs::write(path, decode_base64(PDF)).expect("write encrypted PDF fixture");
    }

    #[test]
    fn save_annotations_with_secret_password_round_trips_encrypted_pdf() {
        let dir = tempfile::tempdir().expect("tempdir");
        let source = dir.path().join("encrypted.pdf");
        let output_none = dir.path().join("out_none.pdf");
        let output_wrong = dir.path().join("out_wrong.pdf");
        let output_ok = dir.path().join("out_ok.pdf");
        create_encrypted_test_pdf(&source);

        let mut annotations = DocumentAnnotations::default();
        annotations.strokes.push(InkStroke {
            page: PageIndex::zero(),
            points: vec![(0.1, 0.1), (0.8, 0.8)],
            color: InkColor::Red,
            width_pts: 2.0,
        });
        annotations.free_texts.push(FreeTextAnnotation {
            id: uuid::Uuid::new_v4(),
            page_index: PageIndex::zero(),
            x: 4.0,
            y: 36.0,
            text: "ENC-OK".into(),
            font_size: 6.0,
            color_rgba: [0, 0, 0, 255],
        });

        assert!(
            save_annotations_with_secret_password(&source, &annotations, &output_none, None)
                .is_err()
        );
        assert!(!output_none.exists());

        assert!(save_annotations_with_secret_password(
            &source,
            &annotations,
            &output_wrong,
            Some(SecretPassword::new("wrong-password".into())),
        )
        .is_err());
        assert!(!output_wrong.exists());

        save_annotations_with_secret_password(
            &source,
            &annotations,
            &output_ok,
            Some(SecretPassword::new("right-password".into())),
        )
        .expect("encrypted annotation save succeeds with active secret password");
        assert!(output_ok.exists());

        let engine = PdfiumEngine::new().expect("pdfium engine");
        assert!(matches!(
            engine.open_path(&output_ok, None),
            Err(PdfError::PasswordRequired)
        ));
        let doc = engine
            .open_path(&output_ok, Some("right-password"))
            .expect("open annotated output with password");
        assert_eq!(doc.page_count().expect("page count").get(), 1);
        let native_annots = doc
            .annotations(PageIndex::zero())
            .expect("read native annotations");
        assert!(
            native_annots.iter().any(|record| matches!(
                record,
                barepdf_core::AnnotationRecord::FreeText { text, .. } if text == "ENC-OK"
            )),
            "expected native FreeText annotation in output PDF, got: {native_annots:?}"
        );

        let output_flat = dir.path().join("out_flat.pdf");
        save_annotations_with_mode_and_secret_password(
            &source,
            &annotations,
            &output_flat,
            AnnotationSaveMode::Flatten,
            Some(SecretPassword::new("right-password".into())),
        )
        .expect("encrypted flattened annotation save succeeds");
        let flat_doc = engine
            .open_path(&output_flat, Some("right-password"))
            .expect("open flattened output with password");
        let text = flat_doc
            .extract_text(PageIndex::zero())
            .expect("extract flattened text");
        assert!(
            text.contains("ENC-OK"),
            "expected flattened annotation text in output PDF, got: {text}"
        );
    }
}
