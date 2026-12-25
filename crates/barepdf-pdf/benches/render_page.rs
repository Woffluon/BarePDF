#![forbid(unsafe_code)]

use barepdf_core::search::SearchQuery;
use barepdf_core::{GlyphRect, PageIndex, PageTextGeometry, Rotation};
use barepdf_pdf::{PdfBackend, PdfiumEngine};
use criterion::{black_box, criterion_group, criterion_main, Criterion};
use std::fmt::Write as _;

fn synthetic_single_page_pdf() -> Vec<u8> {
    let stream = "q 0.15 0.35 0.65 rg 72 700 450 72 re f Q";
    let content_obj = format!(
        "<< /Length {} >>\nstream\n{stream}\nendstream",
        stream.len()
    );
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /Resources << >> /MediaBox [0 0 595 842] /Contents 4 0 R >>",
        content_obj.as_str(),
    ];

    let mut out = Vec::from(b"%PDF-1.4\n".as_slice());
    let mut offsets = Vec::with_capacity(objects.len());
    for (idx, body) in objects.iter().enumerate() {
        let obj_id = idx + 1;
        offsets.push(out.len());
        let mut chunk = String::new();
        let _ = writeln!(chunk, "{obj_id} 0 obj\n{body}\nendobj");
        out.extend_from_slice(chunk.as_bytes());
    }
    let xref_offset = out.len();
    let size = objects.len() + 1;
    let mut trailer = String::new();
    let _ = writeln!(trailer, "xref\n0 {size}\n0000000000 65535 f ");
    for offset in offsets {
        let _ = writeln!(trailer, "{offset:010} 00000 n ");
    }
    let _ = writeln!(
        trailer,
        "trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF"
    );
    out.extend_from_slice(trailer.as_bytes());
    out
}

fn synthetic_search_pages(page_count: u32) -> Vec<PageTextGeometry> {
    let sample = "İstanbul ve Iğdır'da hızlı PDF arama testi. BarePDF çok sayfalı Unicode metin araması yapar.";
    (0..page_count)
        .map(|page| {
            let glyphs = sample
                .chars()
                .enumerate()
                .map(|(i, ch)| GlyphRect {
                    x: f32::from(u16::try_from(i).unwrap_or(u16::MAX)),
                    y: 0.0,
                    width: 6.0,
                    height: 12.0,
                    ch,
                })
                .collect();
            PageTextGeometry {
                page_index: PageIndex::try_from_raw(page).unwrap_or_else(|_| PageIndex::zero()),
                glyphs,
                links: Vec::new(),
            }
        })
        .collect()
}

fn bench_search_pure_rust(c: &mut Criterion) {
    let pages = synthetic_search_pages(64);
    let Some(query) = SearchQuery::new("istanbul".to_string(), false, true) else {
        panic!("non-empty search query must construct");
    };

    let mut group = c.benchmark_group("pure_rust_search");
    group.bench_function("unicode_turkish_64_pages", |b| {
        b.iter(|| {
            let mut total_matches = 0usize;
            for page in &pages {
                total_matches += query.find_in_geometry(black_box(page)).len();
            }
            black_box(total_matches)
        });
    });
    group.finish();
}

fn bench_render_page(c: &mut Criterion) {
    let strict = std::env::var("BAREPDF_STRICT_BENCH").as_deref() == Ok("1");
    let engine = match PdfiumEngine::new() {
        Ok(engine) => engine,
        Err(error) => {
            let msg = format!(
                "render_page benchmark SKIPPED: sibling PDFium library not found ({error}); set BAREPDF_STRICT_BENCH=1 to fail instead"
            );
            assert!(!strict, "{msg}");
            eprintln!("{msg}");
            return;
        }
    };

    let pdf_bytes = synthetic_single_page_pdf();
    let document = match engine.open_bytes(pdf_bytes, None) {
        Ok(document) => document,
        Err(error) => {
            let msg = format!(
                "render_page benchmark SKIPPED: synthetic PDF failed to open ({error}); set BAREPDF_STRICT_BENCH=1 to fail instead"
            );
            assert!(!strict, "{msg}");
            eprintln!("{msg}");
            return;
        }
    };

    let mut group = c.benchmark_group("pdfium_render_page");
    group.bench_function("visible_a4_1240x1754", |b| {
        b.iter(|| {
            let rendered = document.render_page(
                black_box(PageIndex::zero()),
                black_box(1240),
                black_box(1754),
                Rotation::Degrees0,
            );
            black_box(rendered)
        });
    });
    group.finish();
}

criterion_group!(benches, bench_search_pure_rust, bench_render_page);
criterion_main!(benches);
