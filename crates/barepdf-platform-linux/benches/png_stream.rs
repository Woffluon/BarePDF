#![forbid(unsafe_code)]

use barepdf_platform::printing::PrintPage;
use barepdf_platform_linux::printing::write_print_page_png_to_writer;
use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use std::io::Cursor;

const MAX_DEFLATE_BLOCK: usize = 65_535;

fn max_png_len(width: u32, height: u32) -> Option<usize> {
    let row_bytes = usize::try_from(width).ok()?.checked_mul(4)?;
    let filtered_row_len = row_bytes.checked_add(1)?;
    let total_filtered_len = usize::try_from(height)
        .ok()?
        .checked_mul(filtered_row_len)?;
    let deflate_blocks = total_filtered_len.div_ceil(MAX_DEFLATE_BLOCK);
    8_usize
        .checked_add(25)?
        .checked_add(12 + 2)?
        .checked_add(total_filtered_len)?
        .checked_add(deflate_blocks.checked_mul(5)?)?
        .checked_add(4 + 12)
}

fn synthetic_bgra(width: u32, height: u32) -> Option<Vec<u8>> {
    let pixel_count = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?;
    let total_bytes = pixel_count.checked_mul(4)?;
    let mut bgra = Vec::with_capacity(total_bytes);
    for idx in 0..total_bytes {
        let byte = u8::try_from(idx & 0xFF).unwrap_or(0);
        bgra.push(byte);
    }
    Some(bgra)
}

fn bench_png_stream(c: &mut Criterion) {
    let mut group = c.benchmark_group("write_print_page_png_to_writer");

    for &(width, height, label) in &[
        (1920_u32, 1080_u32, "1920x1080"),
        (2480_u32, 3508_u32, "2480x3508_300dpi"),
    ] {
        let Some(bgra) = synthetic_bgra(width, height) else {
            continue;
        };
        let Some(out_len) = max_png_len(width, height) else {
            continue;
        };
        let Ok(page) = PrintPage::new(width, height, &bgra) else {
            continue;
        };
        let mut out_buf = vec![0_u8; out_len];

        if let Ok(input_bytes) = u64::try_from(bgra.len()) {
            group.throughput(Throughput::Bytes(input_bytes));
        }
        group.bench_with_input(BenchmarkId::from_parameter(label), &page, |b, &page| {
            b.iter(|| {
                let mut cursor = Cursor::new(out_buf.as_mut_slice());
                let res = write_print_page_png_to_writer(black_box(page), black_box(&mut cursor));
                let _ = black_box(res);
            });
        });
    }

    group.finish();
}

criterion_group!(benches, bench_png_stream);
criterion_main!(benches);
