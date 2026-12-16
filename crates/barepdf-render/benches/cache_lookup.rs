#![forbid(unsafe_code)]

use barepdf_core::{DocumentId, MemoryBudget, PageIndex, Rotation};
use barepdf_pdf::RawBitmap;
use barepdf_render::{BitmapCache, CacheKey};
use criterion::{black_box, criterion_group, criterion_main, Criterion};

fn populate_1000_entry_cache() -> BitmapCache {
    // 500 pages x 2 sizes (32x32 and 64x64) = 1000 entries (~10 MiB total)
    let mut cache = BitmapCache::new(MemoryBudget::new(64 * 1024 * 1024));
    let doc_id = DocumentId::new(1);

    for page in 0_u32..500_u32 {
        let Some(page_index) = PageIndex::checked_new(page) else {
            continue;
        };
        for &(w, h) in &[(32_u32, 32_u32), (64_u32, 64_u32)] {
            let byte_len = usize::try_from(w)
                .ok()
                .and_then(|width| usize::try_from(h).ok()?.checked_mul(width)?.checked_mul(4));
            let Some(byte_len) = byte_len else {
                continue;
            };
            let Ok(bitmap) = RawBitmap::new(w, h, vec![0xAA_u8; byte_len]) else {
                continue;
            };
            let key = CacheKey {
                document_id: doc_id,
                page_index,
                target_width: w,
                target_height: h,
                rotation: Rotation::Degrees0,
                invert_colors: false,
            };
            cache.insert(key, bitmap);
        }
    }

    cache
}

fn bench_cache_lookup(c: &mut Criterion) {
    let mut cache = populate_1000_entry_cache();
    let doc_id = DocumentId::new(1);

    let mut group = c.benchmark_group("bitmap_cache_get_larger_compatible_1000");

    group.bench_function("hit_smaller_sufficient", |b| {
        b.iter(|| {
            let hit = cache.get_larger_compatible(
                black_box(doc_id),
                black_box(250),
                Rotation::Degrees0,
                false,
                black_box(24),
                black_box(24),
            );
            black_box(hit)
        });
    });

    group.bench_function("miss_absent_page", |b| {
        b.iter(|| {
            let miss = cache.get_larger_compatible(
                black_box(doc_id),
                black_box(999),
                Rotation::Degrees0,
                false,
                black_box(24),
                black_box(24),
            );
            black_box(miss)
        });
    });

    group.bench_function("miss_oversized_request", |b| {
        b.iter(|| {
            let miss = cache.get_larger_compatible(
                black_box(doc_id),
                black_box(250),
                Rotation::Degrees0,
                false,
                black_box(128),
                black_box(128),
            );
            black_box(miss)
        });
    });

    group.finish();
}

criterion_group!(benches, bench_cache_lookup);
criterion_main!(benches);
