#![forbid(unsafe_code)]

use barepdf_core::{DocumentId, MemoryBudget, PageIndex, Rotation};
use barepdf_pdf::RawBitmap;
use barepdf_render::{BitmapCache, CacheKey};
use criterion::{black_box, criterion_group, criterion_main, Criterion};

const PAGES: u32 = 500;
const VARIANTS: [(u32, u32); 2] = [(32, 32), (64, 64)];
// 500 * ((32 * 32 * 4) + (64 * 64 * 4)) = 10_240_000 bytes
const EXPECTED_CACHE_BYTES: usize = 500 * ((32 * 32 * 4) + (64 * 64 * 4));

fn populate_1000_entry_cache() -> BitmapCache {
    // 500 pages x 2 sizes (32x32 and 64x64) = 1000 entries (~10 MiB total)
    let mut cache = BitmapCache::new(MemoryBudget::new(64 * 1024 * 1024));
    let doc_id = DocumentId::new(1).expect("non-zero bench document id");

    for page in 0_u32..PAGES {
        let page_index = PageIndex::checked_new(page).expect("bench page index fits in PageIndex");
        for &(w, h) in &VARIANTS {
            let byte_len = usize::try_from(w)
                .ok()
                .and_then(|width| usize::try_from(h).ok()?.checked_mul(width)?.checked_mul(4))
                .expect("bench bitmap size must not overflow");
            let bitmap = RawBitmap::new(w, h, vec![0xAA_u8; byte_len]).expect("valid bench bitmap");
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

    assert_eq!(
        cache.current_bytes(),
        EXPECTED_CACHE_BYTES,
        "benchmark cache must hold all 1000 entries without silent skips or evictions"
    );
    cache
}

fn bench_cache_lookup(c: &mut Criterion) {
    let mut cache = populate_1000_entry_cache();
    let doc_id = DocumentId::new(1).expect("non-zero bench document id");

    let warmup_hit = cache
        .get_larger_compatible(doc_id, 250, Rotation::Degrees0, false, 24, 24)
        .expect("warmup hit must return cached 32x32 bitmap");
    assert_eq!((warmup_hit.width(), warmup_hit.height()), (32, 32));
    assert!(cache
        .get_larger_compatible(doc_id, 999, Rotation::Degrees0, false, 24, 24)
        .is_none());
    assert!(cache
        .get_larger_compatible(doc_id, 250, Rotation::Degrees0, false, 128, 128)
        .is_none());

    let mut group = c.benchmark_group("bitmap_cache_get_larger_compatible_1000");

    group.bench_function("hit_smaller_sufficient", |b| {
        b.iter(|| {
            let hit = cache.get_larger_compatible(
                black_box(doc_id),
                black_box(250),
                black_box(Rotation::Degrees0),
                black_box(false),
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
                black_box(Rotation::Degrees0),
                black_box(false),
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
                black_box(Rotation::Degrees0),
                black_box(false),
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
