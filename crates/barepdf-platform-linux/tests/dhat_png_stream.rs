#![forbid(unsafe_code)]

use barepdf_platform::printing::PrintPage;
use barepdf_platform_linux::printing::write_print_page_png_to_writer;
use std::io::Cursor;

#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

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

#[test]
fn streaming_png_heap_allocation_is_bounded_for_1080p_frame() {
    let width = 1920_u32;
    let height = 1080_u32;
    let row_len = usize::try_from(width)
        .ok()
        .and_then(|w| w.checked_mul(4))
        .expect("row length fits in usize");
    let total_len = usize::try_from(height)
        .ok()
        .and_then(|h| row_len.checked_mul(h))
        .expect("frame length fits in usize");
    let bgra = vec![0x5A_u8; total_len];
    let out_len = max_png_len(width, height).expect("1080p PNG bound fits in usize");
    let mut out_buf = vec![0_u8; out_len];
    let page = PrintPage::new(width, height, &bgra).expect("valid PrintPage");

    let _profiler = dhat::Profiler::builder().testing().build();
    let before = dhat::HeapStats::get();

    {
        let mut cursor = Cursor::new(out_buf.as_mut_slice());
        write_print_page_png_to_writer(page, &mut cursor).expect("PNG streaming succeeds");
    }

    let after = dhat::HeapStats::get();
    let delta_bytes = after.total_bytes.saturating_sub(before.total_bytes);
    let delta_blocks = after.total_blocks.saturating_sub(before.total_blocks);
    let peak_overhead = after.max_bytes.saturating_sub(before.curr_bytes);

    println!(
        "dhat png_stream 1920x1080: delta_bytes={delta_bytes}, delta_blocks={delta_blocks}, peak_overhead={peak_overhead}, curr_bytes_delta={}",
        after.curr_bytes.saturating_sub(before.curr_bytes)
    );

    // Streaming PNG encoder should only allocate its fixed 64 KiB DEFLATE block
    // plus one filtered scanline (~7.7 KiB), remaining far below the ~8.3 MiB frame size.
    assert!(
        delta_bytes <= 256 * 1024,
        "streaming PNG allocated {delta_bytes} bytes unexpectedly (frame is {} bytes)",
        bgra.len()
    );
    assert!(
        peak_overhead <= 256 * 1024,
        "streaming PNG peak heap overhead reached {peak_overhead} bytes"
    );
    assert_eq!(after.curr_bytes, before.curr_bytes);
}
