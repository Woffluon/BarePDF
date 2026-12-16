#![forbid(unsafe_code)]

use barepdf_core::{PageIndex, Rotation};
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

fn bench_render_page(c: &mut Criterion) {
    let Ok(engine) = PdfiumEngine::new() else {
        eprintln!(
            "render_page benchmark note: sibling PDFium library not found next to benchmark binary; running Noop fallback"
        );
        c.bench_function("render_page_noop_missing_pdfium", |b| {
            b.iter(|| black_box(0_u64));
        });
        return;
    };

    let pdf_bytes = synthetic_single_page_pdf();
    let Ok(document) = engine.open_bytes(pdf_bytes, None) else {
        eprintln!(
            "render_page benchmark note: synthetic PDF failed to open; running Noop fallback"
        );
        c.bench_function("render_page_noop_open_failed", |b| {
            b.iter(|| black_box(0_u64));
        });
        return;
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

criterion_group!(benches, bench_render_page);
criterion_main!(benches);
