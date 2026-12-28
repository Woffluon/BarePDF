use barepdf_core::{DocumentId, MemoryBudget, PageIndex, Rotation};
use barepdf_pdf::RawBitmap;
use lru::LruCache;
use std::collections::HashMap;
use std::sync::Arc;

type PageVariantGroup = (DocumentId, PageIndex, Rotation, bool);

const INITIAL_VARIANT_CAPACITY: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CacheKey {
    pub document_id: DocumentId,
    pub page_index: PageIndex,
    pub target_width: u32,
    pub target_height: u32,
    pub rotation: Rotation,
    pub invert_colors: bool,
}

pub struct BitmapCache {
    cache: LruCache<CacheKey, Arc<RawBitmap>>,
    variants: HashMap<PageVariantGroup, Vec<(u32, u32)>>,
    current_bytes: usize,
    budget_bytes: usize,
}

impl BitmapCache {
    #[must_use]
    pub fn new(budget: MemoryBudget) -> Self {
        Self {
            // Byte budget controls eviction; unbounded entry count avoids artificial 1000-entry caps.
            cache: LruCache::unbounded(),
            variants: HashMap::with_capacity(INITIAL_VARIANT_CAPACITY),
            current_bytes: 0,
            budget_bytes: budget.get(),
        }
    }

    const fn variant_group(key: &CacheKey) -> PageVariantGroup {
        (
            key.document_id,
            key.page_index,
            key.rotation,
            key.invert_colors,
        )
    }

    fn index_key(&mut self, key: CacheKey) {
        let dims = (key.target_width, key.target_height);
        let variants = self.variants.entry(Self::variant_group(&key)).or_default();
        if !variants.contains(&dims) {
            variants.push(dims);
        }
    }

    fn unindex_key_from(variants: &mut HashMap<PageVariantGroup, Vec<(u32, u32)>>, key: &CacheKey) {
        let group = Self::variant_group(key);
        let dims = (key.target_width, key.target_height);
        if let Some(entries) = variants.get_mut(&group) {
            if let Some(pos) = entries.iter().position(|&existing| existing == dims) {
                entries.swap_remove(pos);
            }
            if entries.is_empty() {
                variants.remove(&group);
            }
        }
    }

    fn unindex_key(&mut self, key: &CacheKey) {
        Self::unindex_key_from(&mut self.variants, key);
    }

    fn pop_lru_entry(&mut self) -> bool {
        if let Some((popped_key, popped)) = self.cache.pop_lru() {
            self.current_bytes = self.current_bytes.saturating_sub(popped.pixels().len());
            self.unindex_key(&popped_key);
            true
        } else {
            false
        }
    }

    pub fn get(&mut self, key: &CacheKey) -> Option<Arc<RawBitmap>> {
        self.cache.get(key).cloned()
    }

    pub fn insert(&mut self, key: CacheKey, bitmap: RawBitmap) -> Arc<RawBitmap> {
        let bitmap_bytes = bitmap.pixels().len();
        let arc_bitmap = Arc::new(bitmap);
        // Zero-byte guard prevents unbounded entry growth even when budget is zero.
        if bitmap_bytes == 0 || bitmap_bytes > self.budget_bytes {
            return arc_bitmap;
        }
        let had_existing = if let Some(old) = self.cache.pop(&key) {
            self.current_bytes = self.current_bytes.saturating_sub(old.pixels().len());
            true
        } else {
            false
        };
        self.evict_for(bitmap_bytes);

        if let Some((evicted_key, old)) = self.cache.push(key, Arc::clone(&arc_bitmap)) {
            self.current_bytes = self.current_bytes.saturating_sub(old.pixels().len());
            self.unindex_key(&evicted_key);
        }
        if !had_existing {
            self.index_key(key);
        }
        self.current_bytes += bitmap_bytes;
        arc_bitmap
    }

    pub fn evict_for(&mut self, required_bytes: usize) {
        while self.current_bytes.saturating_add(required_bytes) > self.budget_bytes {
            if !self.pop_lru_entry() {
                break;
            }
        }
    }

    pub fn evict_to_budget(&mut self) {
        while self.current_bytes > self.budget_bytes {
            if !self.pop_lru_entry() {
                break;
            }
        }
    }

    pub fn set_budget(&mut self, budget: MemoryBudget) {
        self.budget_bytes = budget.get();
        self.evict_to_budget();
    }

    #[must_use]
    pub const fn budget(&self) -> MemoryBudget {
        MemoryBudget::new(self.budget_bytes)
    }

    pub fn evict_document(&mut self, document_id: DocumentId) {
        self.remove_matching(|k| k.document_id == document_id);
    }

    /// Evicts cached bitmaps for `document_id` outside `keep_start..=keep_end`, returning freed bytes.
    pub fn evict_outside_window(
        &mut self,
        document_id: DocumentId,
        keep_start: u32,
        keep_end: u32,
    ) -> usize {
        self.remove_matching(|k| {
            k.document_id == document_id && !(keep_start..=keep_end).contains(&k.page_index.get())
        })
    }

    /// Evicts cached bitmaps belonging to documents other than `active_document`, returning freed bytes.
    pub fn evict_other_documents(&mut self, active_document: DocumentId) -> usize {
        self.remove_matching(|k| k.document_id != active_document)
    }

    fn remove_matching<F>(&mut self, mut predicate: F) -> usize
    where
        F: FnMut(&CacheKey) -> bool,
    {
        let mut freed = 0usize;
        let variants = &mut self.variants;
        let current_bytes = &mut self.current_bytes;
        self.cache.retain(|key, bitmap| {
            if !predicate(key) {
                return true;
            }
            Self::unindex_key_from(variants, key);
            let len = bitmap.pixels().len();
            *current_bytes = current_bytes.saturating_sub(len);
            freed = freed.saturating_add(len);
            false
        });
        freed
    }

    pub fn clear(&mut self) {
        self.cache.clear();
        self.variants.clear();
        self.current_bytes = 0;
    }

    #[must_use]
    pub const fn current_bytes(&self) -> usize {
        self.current_bytes
    }

    pub fn get_larger_compatible(
        &mut self,
        doc: DocumentId,
        page: u32,
        rotation: Rotation,
        invert: bool,
        required_w: u32,
        required_h: u32,
    ) -> Option<Arc<RawBitmap>> {
        let page_index = PageIndex::checked_new(page)?;
        let variants = self.variants.get(&(doc, page_index, rotation, invert))?;
        let (target_width, target_height) = variants
            .iter()
            .copied()
            .filter(|&(w, h)| w >= required_w && h >= required_h)
            .min_by_key(|&(w, h)| u64::from(w) * u64::from(h))?;
        let best_key = CacheKey {
            document_id: doc,
            page_index,
            target_width,
            target_height,
            rotation,
            invert_colors: invert,
        };
        self.cache.get(&best_key).map(Arc::clone)
    }
}

#[cfg(test)]
#[allow(deprecated)]
mod tests {
    use super::*;

    fn doc_id(id: u64) -> DocumentId {
        DocumentId::new(id).expect("non-zero test document id")
    }

    fn key(page: u32) -> CacheKey {
        CacheKey {
            document_id: doc_id(1),
            page_index: PageIndex::from_raw(page),
            target_width: 1,
            target_height: 1,
            rotation: Rotation::Degrees0,
            invert_colors: false,
        }
    }

    fn bitmap() -> RawBitmap {
        RawBitmap::new(1, 1, vec![0; 4]).expect("one RGBA pixel is a valid bitmap")
    }

    fn bitmap_2x1() -> RawBitmap {
        RawBitmap::new(2, 1, vec![0; 8]).expect("two RGBA pixels are a valid bitmap")
    }

    #[test]
    fn byte_budget_evicts_least_recently_used_bitmap() {
        let mut cache = BitmapCache::new(MemoryBudget::new(8));
        cache.insert(key(1), bitmap());
        cache.insert(key(2), bitmap());
        assert!(cache.get(&key(1)).is_some());
        cache.insert(key(3), bitmap());

        assert_eq!(cache.current_bytes(), 8);
        assert!(cache.get(&key(1)).is_some());
        assert!(cache.get(&key(2)).is_none());
        assert!(cache.get(&key(3)).is_some());
    }

    #[test]
    fn oversized_bitmap_is_returned_without_being_cached() {
        let mut cache = BitmapCache::new(MemoryBudget::new(3));
        let bitmap = cache.insert(key(1), bitmap());

        assert_eq!(bitmap.pixels().len(), 4);
        assert_eq!(cache.current_bytes(), 0);
        assert!(cache.get(&key(1)).is_none());
    }

    #[test]
    fn evict_document_removes_only_target_document_and_drops_bitmaps() {
        let mut cache = BitmapCache::new(MemoryBudget::new(100));
        let weak_p1 = Arc::downgrade(&cache.insert(key(1), bitmap()));
        let weak_p2 = Arc::downgrade(&cache.insert(key(2), bitmap()));
        let mut key_doc2 = key(1);
        key_doc2.document_id = doc_id(2);
        let weak_doc2 = Arc::downgrade(&cache.insert(key_doc2, bitmap()));

        assert_eq!(cache.current_bytes(), 12);
        cache.evict_document(doc_id(1));
        assert_eq!(cache.current_bytes(), 4);
        assert!(cache.get(&key(1)).is_none());
        assert!(cache.get(&key(2)).is_none());
        assert!(cache.get(&key_doc2).is_some());
        assert!(weak_p1.upgrade().is_none());
        assert!(weak_p2.upgrade().is_none());
        assert!(weak_doc2.upgrade().is_some());
    }

    #[test]
    fn evict_document_handles_interleaved_entries_cleanly() {
        let mut cache = BitmapCache::new(MemoryBudget::new(100));
        for i in 1..=5 {
            let mut k1 = key(i);
            k1.document_id = doc_id(10);
            cache.insert(k1, bitmap());

            let mut k2 = key(i);
            k2.document_id = doc_id(20);
            cache.insert(k2, bitmap());
        }
        assert_eq!(cache.current_bytes(), 40);

        cache.evict_document(doc_id(10));
        assert_eq!(cache.current_bytes(), 20);

        for i in 1..=5 {
            let mut k1 = key(i);
            k1.document_id = doc_id(10);
            assert!(cache.get(&k1).is_none());

            let mut k2 = key(i);
            k2.document_id = doc_id(20);
            assert!(cache.get(&k2).is_some());
        }
    }

    #[test]
    fn updating_existing_key_does_not_evict_other_entries_if_budget_allows() {
        let mut cache = BitmapCache::new(MemoryBudget::new(12));
        cache.insert(key(1), bitmap());
        cache.insert(key(2), bitmap());
        assert!(cache.get(&key(1)).is_some());
        assert!(cache.get(&key(2)).is_some());
        assert_eq!(cache.current_bytes(), 8);

        // Update key(2) with an 8-byte bitmap (4 + 8 == 12 <= budget).
        // If old key(2) were not popped before evict_for(8), 8 + 8 = 16 > 12 would evict key(1).
        cache.insert(key(2), bitmap_2x1());

        assert!(
            cache.get(&key(1)).is_some(),
            "key(1) was prematurely evicted when updating key(2)"
        );
        assert_eq!(cache.get(&key(2)).map(|b| b.pixels().len()), Some(8));
        assert_eq!(cache.current_bytes(), 12);
    }

    #[test]
    fn evicted_and_cleared_bitmaps_are_dropped_immediately() {
        let mut cache = BitmapCache::new(MemoryBudget::new(8));

        let weak_1 = Arc::downgrade(&cache.insert(key(1), bitmap()));
        let weak_2 = Arc::downgrade(&cache.insert(key(2), bitmap()));
        assert_eq!(cache.current_bytes(), 8);
        assert!(weak_1.upgrade().is_some());

        // Inserting key(3) evicts key(1) and drops its allocation immediately
        let weak_3 = Arc::downgrade(&cache.insert(key(3), bitmap()));
        assert_eq!(cache.current_bytes(), 8);
        assert!(weak_1.upgrade().is_none());
        assert!(weak_2.upgrade().is_some());
        assert!(weak_3.upgrade().is_some());

        cache.clear();
        assert_eq!(cache.current_bytes(), 0);
        assert!(weak_2.upgrade().is_none());
        assert!(weak_3.upgrade().is_none());
    }

    #[test]
    fn test_cache_set_budget_evicts_down_to_new_budget() {
        let mut cache = BitmapCache::new(MemoryBudget::new(12));
        cache.insert(key(1), bitmap());
        cache.insert(key(2), bitmap());
        cache.insert(key(3), bitmap());
        assert_eq!(cache.current_bytes(), 12);

        cache.set_budget(MemoryBudget::new(8));
        assert_eq!(cache.budget().get(), 8);
        assert_eq!(cache.current_bytes(), 8);
        assert!(cache.get(&key(1)).is_none());
        assert!(cache.get(&key(2)).is_some());
        assert!(cache.get(&key(3)).is_some());
    }

    #[test]
    fn invert_colors_keys_are_cached_independently() {
        let mut cache = BitmapCache::new(MemoryBudget::new(16));
        let normal_key = key(1);
        let mut inverted_key = key(1);
        inverted_key.invert_colors = true;

        let normal_bmp =
            RawBitmap::new(1, 1, vec![10, 20, 30, 255]).expect("valid normal RGBA bitmap");
        let inverted_bmp =
            RawBitmap::new(1, 1, vec![245, 235, 225, 255]).expect("valid inverted RGBA bitmap");

        cache.insert(normal_key, normal_bmp);
        cache.insert(inverted_key, inverted_bmp);

        assert_eq!(cache.current_bytes(), 8);
        assert_eq!(
            cache.get(&normal_key).map(|b| b.pixels().to_vec()),
            Some(vec![10, 20, 30, 255])
        );
        assert_eq!(
            cache.get(&inverted_key).map(|b| b.pixels().to_vec()),
            Some(vec![245, 235, 225, 255])
        );
    }

    #[test]
    fn test_get_larger_compatible() {
        let mut cache = BitmapCache::new(MemoryBudget::new(4096));
        let key_10x10 = CacheKey {
            document_id: doc_id(1),
            page_index: PageIndex::from_raw(0),
            target_width: 10,
            target_height: 10,
            rotation: Rotation::Degrees0,
            invert_colors: false,
        };
        let bmp_10x10 = RawBitmap::new(10, 10, vec![42; 400]).expect("valid 10x10 bitmap");
        cache.insert(key_10x10, bmp_10x10);

        // Required 5x5: compatible larger bitmap exists
        let hit = cache.get_larger_compatible(doc_id(1), 0, Rotation::Degrees0, false, 5, 5);
        assert!(hit.is_some());
        let hit_bmp = hit.unwrap();
        assert_eq!(hit_bmp.width(), 10);
        assert_eq!(hit_bmp.height(), 10);

        // Required 10x10: exact size is also compatible
        let hit_exact =
            cache.get_larger_compatible(doc_id(1), 0, Rotation::Degrees0, false, 10, 10);
        assert!(hit_exact.is_some());

        // Required 5x15 or 15x5: one axis exceeds cached 10x10, return None to avoid blurry upscale
        let miss_taller =
            cache.get_larger_compatible(doc_id(1), 0, Rotation::Degrees0, false, 5, 15);
        assert!(miss_taller.is_none());

        let miss_wider =
            cache.get_larger_compatible(doc_id(1), 0, Rotation::Degrees0, false, 15, 5);
        assert!(miss_wider.is_none());

        // Required 15x15: cache bitmap is smaller, return None
        let miss_too_large =
            cache.get_larger_compatible(doc_id(1), 0, Rotation::Degrees0, false, 15, 15);
        assert!(miss_too_large.is_none());

        // Different page: return None
        let miss_page = cache.get_larger_compatible(doc_id(1), 1, Rotation::Degrees0, false, 5, 5);
        assert!(miss_page.is_none());

        // Different document: return None
        let miss_doc = cache.get_larger_compatible(doc_id(2), 0, Rotation::Degrees0, false, 5, 5);
        assert!(miss_doc.is_none());

        // Different rotation: return None
        let miss_rot = cache.get_larger_compatible(doc_id(1), 0, Rotation::Degrees90, false, 5, 5);
        assert!(miss_rot.is_none());

        // Different invert: return None
        let miss_invert = cache.get_larger_compatible(doc_id(1), 0, Rotation::Degrees0, true, 5, 5);
        assert!(miss_invert.is_none());

        // When multiple larger variants exist, select the smallest sufficient bitmap
        let key_20x20 = CacheKey {
            target_width: 20,
            target_height: 20,
            ..key_10x10
        };
        let bmp_20x20 = RawBitmap::new(20, 20, vec![7; 1600]).expect("valid 20x20 bitmap");
        cache.insert(key_20x20, bmp_20x20);

        let smallest_hit = cache
            .get_larger_compatible(doc_id(1), 0, Rotation::Degrees0, false, 5, 5)
            .expect("compatible bitmap exists");
        assert_eq!(smallest_hit.width(), 10);
        assert_eq!(smallest_hit.height(), 10);

        let larger_hit = cache
            .get_larger_compatible(doc_id(1), 0, Rotation::Degrees0, false, 12, 12)
            .expect("20x20 bitmap covers 12x12");
        assert_eq!(larger_hit.width(), 20);
        assert_eq!(larger_hit.height(), 20);
    }

    #[test]
    fn variants_index_does_not_leak_after_pop_lru_remove_matching_or_clear() {
        let mut cache = BitmapCache::new(MemoryBudget::new(16));
        let k_p0_1x1 = key(0);
        let k_p0_2x1 = CacheKey {
            target_width: 2,
            target_height: 1,
            ..key(0)
        };
        let k_p1_1x1 = key(1);

        cache.insert(k_p0_1x1, bitmap());
        cache.insert(k_p0_2x1, bitmap_2x1());
        cache.insert(k_p1_1x1, bitmap());
        assert_eq!(cache.current_bytes(), 16);
        assert_eq!(cache.variants.len(), 2);

        // Inserting k_p2_1x1 (4 bytes) exceeds 16-byte budget and pops LRU (k_p0_1x1, 4 bytes)
        let k_p2_1x1 = key(2);
        cache.insert(k_p2_1x1, bitmap());
        let p0_group = BitmapCache::variant_group(&k_p0_1x1);
        assert_eq!(
            cache.variants.get(&p0_group).map(Vec::len),
            Some(1),
            "evicted LRU key must be removed from its variant group"
        );

        // Shrinking budget triggers evict_to_budget (pop_lru) and must drop empty variant groups
        cache.set_budget(MemoryBudget::new(8));
        assert!(
            !cache.variants.contains_key(&p0_group),
            "empty variant group must be removed after pop_lru eviction"
        );
        assert!(cache
            .get_larger_compatible(doc_id(1), 0, Rotation::Degrees0, false, 1, 1)
            .is_none());

        // remove_matching via evict_outside_window must remove matching variant groups cleanly
        let freed = cache.evict_outside_window(doc_id(1), 2, 2);
        assert_eq!(freed, 4);
        assert_eq!(cache.variants.len(), 1);
        assert!(cache
            .variants
            .contains_key(&BitmapCache::variant_group(&k_p2_1x1)));
        assert!(cache
            .get_larger_compatible(doc_id(1), 1, Rotation::Degrees0, false, 1, 1)
            .is_none());

        // clear must empty variants completely
        cache.clear();
        assert!(cache.variants.is_empty());
    }

    #[test]
    fn evict_outside_window_removes_distant_pages_and_preserves_window() {
        let mut cache = BitmapCache::new(MemoryBudget::new(100));
        let mut weak_pages = Vec::new();
        for page in 0..8 {
            weak_pages.push(Arc::downgrade(&cache.insert(key(page), bitmap())));
        }
        let mut doc2_key = key(0);
        doc2_key.document_id = doc_id(2);
        let weak_doc2 = Arc::downgrade(&cache.insert(doc2_key, bitmap()));
        assert_eq!(cache.current_bytes(), 36);

        // Keep pages 3..=5 for document 1 (pages 0..=2 and 6..=7 are evicted)
        let freed = cache.evict_outside_window(doc_id(1), 3, 5);
        assert_eq!(freed, 20);
        assert_eq!(cache.current_bytes(), 16);

        for (page, weak) in weak_pages.into_iter().enumerate() {
            let page_u32 = u32::try_from(page).expect("page index fits in u32");
            if (3..=5).contains(&page_u32) {
                assert!(cache.get(&key(page_u32)).is_some());
                assert!(weak.upgrade().is_some());
            } else {
                assert!(cache.get(&key(page_u32)).is_none());
                assert!(weak.upgrade().is_none());
            }
        }
        // Other document stays intact
        assert!(cache.get(&doc2_key).is_some());
        assert!(weak_doc2.upgrade().is_some());
    }

    #[test]
    fn evict_other_documents_drops_inactive_tabs_and_keeps_active() {
        let mut cache = BitmapCache::new(MemoryBudget::new(100));
        let weak_active = Arc::downgrade(&cache.insert(key(2), bitmap()));
        let mut doc2_key = key(0);
        doc2_key.document_id = doc_id(2);
        let weak_other = Arc::downgrade(&cache.insert(doc2_key, bitmap()));

        let freed = cache.evict_other_documents(doc_id(1));
        assert_eq!(freed, 4);
        assert_eq!(cache.current_bytes(), 4);
        assert!(weak_active.upgrade().is_some());
        assert!(weak_other.upgrade().is_none());
    }

    #[test]
    fn cache_holds_more_than_1000_entries_when_byte_budget_allows() {
        let mut cache = BitmapCache::new(MemoryBudget::new(1024 * 1024));
        for page in 0..1200 {
            cache.insert(key(page), bitmap());
        }
        assert_eq!(cache.current_bytes(), 1200 * 4);
        assert!(cache.get(&key(0)).is_some());
        assert!(cache.get(&key(1199)).is_some());
    }
}
