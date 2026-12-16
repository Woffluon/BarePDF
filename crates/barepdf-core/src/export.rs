use std::fmt::Write as _;

use crate::types::AnnotationRecord;

/// Formats a slice of [`AnnotationRecord`] entries into Markdown grouped sequentially with
/// 1-based page numbers.
#[must_use]
pub fn format_annotations_markdown(doc_title: &str, annotations: &[AnnotationRecord]) -> String {
    let mut out = String::with_capacity(annotations.len().saturating_mul(96) + 64);
    let _ = writeln!(out, "# {doc_title}\n");
    for record in annotations {
        let page_num = record.page().get().saturating_add(1);
        match record {
            AnnotationRecord::Highlight { contents, .. } => {
                let note = contents.as_deref().unwrap_or("");
                let _ = writeln!(out, "- **Sayfa {page_num} (Vurgu):** {note}");
            }
            AnnotationRecord::Underline { contents, .. } => {
                let note = contents.as_deref().unwrap_or("");
                let _ = writeln!(out, "- **Sayfa {page_num} (Altı Çizili):** {note}");
            }
            AnnotationRecord::FreeText { text, .. } => {
                let _ = writeln!(out, "- **Sayfa {page_num} (Not):** {text}");
            }
            AnnotationRecord::Stamp { .. } => {
                let _ = writeln!(out, "- **Sayfa {page_num}:** [Damga / İmza]");
            }
            AnnotationRecord::Unknown { raw_type, .. } => {
                let _ = writeln!(out, "- **Sayfa {page_num}:** [{raw_type}]");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::format_annotations_markdown;
    use crate::types::{AnnotationRecord, HighlightQuad, PageCropRect, PageIndex};

    #[test]
    fn format_annotations_markdown_handles_empty_list() {
        let md = format_annotations_markdown("Boş Belge", &[]);
        assert_eq!(md, "# Boş Belge\n\n");
    }

    #[test]
    fn format_annotations_markdown_formats_utf8_and_all_variants() {
        let p0 = PageIndex::zero();
        let p2 = PageIndex::try_from_raw(2).expect("valid page index");
        let quad = HighlightQuad {
            page: p0,
            x_norm: 0.1,
            y_norm: 0.2,
            w_norm: 0.3,
            h_norm: 0.05,
        };
        let rect = PageCropRect {
            page_index: p2,
            left: 10.0,
            bottom: 20.0,
            right: 200.0,
            top: 80.0,
        };
        let records = vec![
            AnnotationRecord::Highlight {
                page: p0,
                quads: vec![quad.clone()],
                contents: Some("Türkçe vurgu: ğüşiöçİĞÜŞÖÇ".to_string()),
            },
            AnnotationRecord::Underline {
                page: p0,
                quads: vec![quad],
                contents: Some("Altı çizili açıklama".to_string()),
            },
            AnnotationRecord::FreeText {
                page: p2,
                rect,
                text: "Kenar notu — önemli".to_string(),
            },
            AnnotationRecord::Stamp { page: p2, rect },
            AnnotationRecord::Unknown {
                page: p2,
                raw_type: "Ink".to_string(),
            },
        ];

        let md = format_annotations_markdown("Araştırma Raporu — 2026", &records);
        assert!(md.starts_with("# Araştırma Raporu — 2026\n\n"));
        assert!(md.contains("- **Sayfa 1 (Vurgu):** Türkçe vurgu: ğüşiöçİĞÜŞÖÇ\n"));
        assert!(md.contains("- **Sayfa 1 (Altı Çizili):** Altı çizili açıklama\n"));
        assert!(md.contains("- **Sayfa 3 (Not):** Kenar notu — önemli\n"));
        assert!(md.contains("- **Sayfa 3:** [Damga / İmza]\n"));
        assert!(md.contains("- **Sayfa 3:** [Ink]\n"));
    }

    #[test]
    fn format_annotations_markdown_handles_1000_annotations() {
        let mut records = Vec::with_capacity(1000);
        for i in 0..1000_u32 {
            let page = PageIndex::try_from_raw(i).expect("valid page index");
            records.push(AnnotationRecord::FreeText {
                page,
                rect: PageCropRect {
                    page_index: page,
                    left: 10.0,
                    bottom: 10.0,
                    right: 100.0,
                    top: 40.0,
                },
                text: format!("Not #{i}"),
            });
        }

        let md = format_annotations_markdown("Büyük Belge", &records);
        let lines: Vec<&str> = md.lines().collect();
        // "# Büyük Belge", "", plus 1000 bullet lines = 1002 lines
        assert_eq!(lines.len(), 1002);
        assert_eq!(lines[2], "- **Sayfa 1 (Not):** Not #0");
        assert_eq!(lines[1001], "- **Sayfa 1000 (Not):** Not #999");
    }
}
