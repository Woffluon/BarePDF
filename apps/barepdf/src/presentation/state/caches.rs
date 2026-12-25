use barepdf_core::{DocumentId, PageTextGeometry, ZoomFactor};
use barepdf_render::RenderKind;
use lru::LruCache;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::mem::size_of;
use std::num::NonZeroUsize;
use std::sync::Arc;

use crate::presentation::ui::{TEXT_GEOMETRY_BUDGET, UI_IMAGE_CACHE_BUDGET};

pub(crate) const ERASER_RADII: [f32; 4] = [0.015, 0.028, 0.048, 0.075];

const MAX_TEXT_GEOMETRIES: usize = 32;

struct CachedImage {
    image: Image,
    bytes: usize,
}

pub(crate) struct UiImageCache {
    entries: LruCache<(DocumentId, u32, RenderKind), CachedImage>,
    bytes: usize,
    budget: usize,
}

struct CachedTextGeometry {
    geometry: Arc<PageTextGeometry>,
    bytes: usize,
}

pub(crate) struct TextGeometryCache {
    entries: LruCache<(DocumentId, u32), CachedTextGeometry>,
    bytes: usize,
}

impl TextGeometryCache {
    pub(crate) fn new() -> Self {
        Self {
            entries: LruCache::new(
                NonZeroUsize::new(MAX_TEXT_GEOMETRIES).unwrap_or(NonZeroUsize::MIN),
            ),
            bytes: 0,
        }
    }

    pub(crate) fn contains_key(&self, document: DocumentId, page_index: u32) -> bool {
        self.entries.peek(&(document, page_index)).is_some()
    }

    pub(crate) fn get(
        &mut self,
        document: DocumentId,
        page_index: u32,
    ) -> Option<Arc<PageTextGeometry>> {
        self.entries
            .get(&(document, page_index))
            .map(|entry| Arc::clone(&entry.geometry))
    }

    pub(crate) fn insert(
        &mut self,
        document: DocumentId,
        page_index: u32,
        geometry: PageTextGeometry,
    ) {
        let key = (document, page_index);
        let bytes = size_of::<PageTextGeometry>()
            .saturating_add(
                geometry
                    .glyphs
                    .capacity()
                    .saturating_mul(size_of::<barepdf_core::GlyphRect>()),
            )
            .saturating_add(
                geometry
                    .links
                    .capacity()
                    .saturating_mul(size_of::<barepdf_core::PageLink>()),
            );
        if bytes > TEXT_GEOMETRY_BUDGET {
            return;
        }

        if let Some(previous) = self.entries.pop(&key) {
            self.bytes = self.bytes.saturating_sub(previous.bytes);
        }
        while self.entries.len() >= MAX_TEXT_GEOMETRIES
            || self.bytes.saturating_add(bytes) > TEXT_GEOMETRY_BUDGET
        {
            let Some((_oldest, previous)) = self.entries.pop_lru() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(previous.bytes);
        }

        self.bytes = self.bytes.saturating_add(bytes);
        self.entries.put(
            key,
            CachedTextGeometry {
                geometry: Arc::new(geometry),
                bytes,
            },
        );
    }

    pub(crate) fn remove_document(&mut self, document: DocumentId) {
        let keys: Vec<(DocumentId, u32)> = self
            .entries
            .iter()
            .filter_map(|(&(entry_document, page), _)| {
                (entry_document == document).then_some((entry_document, page))
            })
            .collect();
        for key in keys {
            if let Some(previous) = self.entries.pop(&key) {
                self.bytes = self.bytes.saturating_sub(previous.bytes);
            }
        }
    }

    pub(crate) fn in_page_order(&self, document: DocumentId) -> Vec<Arc<PageTextGeometry>> {
        let mut geometries = self
            .entries
            .iter()
            .filter(|(&(entry_document, _), _)| entry_document == document)
            .map(|(_, entry)| Arc::clone(&entry.geometry))
            .collect::<Vec<_>>();
        geometries.sort_unstable_by_key(|geometry| geometry.page_index);
        geometries
    }
}

impl UiImageCache {
    pub(crate) fn new(budget: usize) -> Self {
        Self {
            entries: LruCache::new(NonZeroUsize::new(512).unwrap_or(NonZeroUsize::MIN)),
            bytes: 0,
            budget,
        }
    }

    pub(crate) fn get(
        &mut self,
        document: DocumentId,
        page: u32,
        kind: RenderKind,
    ) -> Option<Image> {
        self.entries
            .get(&(document, page, kind))
            .map(|cached| cached.image.clone())
    }

    pub(crate) fn contains_key(&self, document: DocumentId, page: u32, kind: RenderKind) -> bool {
        self.entries.contains(&(document, page, kind))
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) const fn budget(&self) -> usize {
        self.budget
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) const fn bytes(&self) -> usize {
        self.bytes
    }

    pub(crate) fn set_budget(&mut self, new_budget: usize) {
        self.budget = new_budget;
        self.evict_to_budget();
    }

    pub(crate) fn evict_to_budget(&mut self) -> Vec<(DocumentId, u32)> {
        let mut evicted_keys = Vec::new();
        while self.bytes > self.budget {
            let Some((key, evicted)) = self.entries.pop_lru() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(evicted.bytes);
            evicted_keys.push((key.0, key.1));
        }
        evicted_keys
    }

    pub(crate) fn update_cache_budget_for_zoom(&mut self, zoom: ZoomFactor) {
        self.set_budget(adaptive_cache_budget(zoom));
    }

    pub(crate) fn insert(
        &mut self,
        document: DocumentId,
        page: u32,
        kind: RenderKind,
        image: Image,
        bytes: usize,
    ) -> Vec<(DocumentId, u32)> {
        if bytes > self.budget {
            return vec![(document, page)];
        }
        if let Some(old) = self
            .entries
            .put((document, page, kind), CachedImage { image, bytes })
        {
            self.bytes = self.bytes.saturating_sub(old.bytes);
        }
        self.bytes = self.bytes.saturating_add(bytes);
        self.evict_to_budget()
    }

    pub(crate) fn remove_document(&mut self, document: DocumentId) {
        self.remove_matching(|key| key.0 == document);
    }

    pub(crate) fn remove_page(&mut self, document: DocumentId, page: u32) {
        self.remove_matching(|key| key.0 == document && key.1 == page);
    }

    pub(crate) fn evict_outside_window(
        &mut self,
        document: DocumentId,
        keep_start: u32,
        keep_end: u32,
    ) -> usize {
        self.evict_outside_windows(document, &[(keep_start, keep_end)])
    }

    pub(crate) fn evict_outside_windows(
        &mut self,
        document: DocumentId,
        keep_ranges: &[(u32, u32)],
    ) -> usize {
        if keep_ranges.is_empty() {
            return 0;
        }
        self.remove_matching(|key| {
            key.0 == document
                && !keep_ranges
                    .iter()
                    .any(|&(start, end)| start <= end && (start..=end).contains(&key.1))
        })
    }

    pub(crate) fn evict_other_documents(&mut self, active_document: DocumentId) -> usize {
        self.remove_matching(|key| key.0 != active_document)
    }

    fn remove_matching<F>(&mut self, mut predicate: F) -> usize
    where
        F: FnMut(&(DocumentId, u32, RenderKind)) -> bool,
    {
        let keys = self
            .entries
            .iter()
            .filter_map(|(key, _)| predicate(key).then_some(*key))
            .collect::<Vec<_>>();
        let mut freed = 0usize;
        for key in keys {
            if let Some(removed) = self.entries.pop(&key) {
                self.bytes = self.bytes.saturating_sub(removed.bytes);
                freed = freed.saturating_add(removed.bytes);
            }
        }
        freed
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ActiveStrokeStamp {
    pub(crate) page: u32,
    pub(crate) color: (u8, u8, u8, u8),
    pub(crate) width_pts_bits: u32,
    pub(crate) first_point_bits: (u32, u32),
    pub(crate) last_point_bits: (u32, u32),
    pub(crate) points_len: usize,
    pub(crate) is_dot: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct CommittedOverlayCache {
    pub(crate) document_id: DocumentId,
    pub(crate) page: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixels: Vec<u8>,
    pub(crate) working_buffer: SharedPixelBuffer<Rgba8Pixel>,
    pub(crate) dirty_rect: Option<(u32, u32, u32, u32)>,
    pub(crate) rendered_stroke: Option<ActiveStrokeStamp>,
}

impl PartialEq for CommittedOverlayCache {
    fn eq(&self, other: &Self) -> bool {
        self.document_id == other.document_id
            && self.page == other.page
            && self.width == other.width
            && self.height == other.height
            && self.pixels == other.pixels
            && self.working_buffer.as_bytes() == other.working_buffer.as_bytes()
            && self.dirty_rect == other.dirty_rect
            && self.rendered_stroke == other.rendered_stroke
    }
}

/// Per-page cache of rendered committed annotation overlays (no active stroke).
/// Keyed by `(document, page)` with the expected overlay dimensions; an Image
/// handle clone is cheap, so hits avoid re-rendering unchanged pages during
/// pointer-move refreshes. Entries are invalidated by annotation mutations
/// (see `presentation/callbacks/drawing.rs`) and bounded by `MAX_ENTRIES`
/// with LRU eviction.
pub(crate) struct PageOverlayCache {
    entries: LruCache<(DocumentId, u32), (u32, u32, Image)>,
    pub(crate) hits: u64,
    pub(crate) misses: u64,
}

impl Default for PageOverlayCache {
    fn default() -> Self {
        Self::new()
    }
}

impl PageOverlayCache {
    pub(crate) const MAX_ENTRIES: usize = 8;

    pub(crate) fn new() -> Self {
        Self {
            entries: LruCache::new(
                NonZeroUsize::new(Self::MAX_ENTRIES).unwrap_or(NonZeroUsize::MIN),
            ),
            hits: 0,
            misses: 0,
        }
    }

    pub(crate) fn get(
        &mut self,
        document: DocumentId,
        page: u32,
        width: u32,
        height: u32,
    ) -> Option<Image> {
        match self.entries.get(&(document, page)) {
            Some((cached_width, cached_height, image))
                if *cached_width == width && *cached_height == height =>
            {
                self.hits = self.hits.saturating_add(1);
                Some(image.clone())
            }
            _ => {
                self.misses = self.misses.saturating_add(1);
                None
            }
        }
    }

    pub(crate) fn insert(
        &mut self,
        document: DocumentId,
        page: u32,
        width: u32,
        height: u32,
        image: Image,
    ) {
        if width == 0 || height == 0 {
            return;
        }
        self.entries.put((document, page), (width, height, image));
    }

    pub(crate) fn remove_page(&mut self, document: DocumentId, page: u32) {
        self.entries.pop(&(document, page));
    }

    #[cfg(test)]
    pub(crate) fn entries_len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn clear_document(&mut self, document: DocumentId) {
        let keys: Vec<(DocumentId, u32)> = self
            .entries
            .iter()
            .filter_map(|(&(entry_document, page), _)| {
                (entry_document == document).then_some((entry_document, page))
            })
            .collect();
        for key in keys {
            self.entries.pop(&key);
        }
    }
}

#[must_use]
pub(crate) fn adaptive_cache_budget(zoom: ZoomFactor) -> usize {
    if zoom.factor() <= 1.25 {
        24 * 1024 * 1024
    } else if zoom.factor() <= 2.0 {
        48 * 1024 * 1024
    } else {
        UI_IMAGE_CACHE_BUDGET
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "Pixel dimensions and bounded budget ratios fit safely after max(1.0) clamp"
)]
pub(crate) fn fit_bitmap_to_budget(width: u32, height: u32, budget: usize) -> (u32, u32) {
    let max_pixels = u64::try_from(budget / size_of::<Rgba8Pixel>()).unwrap_or(u64::MAX);
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    if pixels <= max_pixels {
        return (width, height);
    }

    let scale = (max_pixels as f64 / pixels as f64).sqrt();
    let mut fitted_width = (f64::from(width) * scale).round().max(1.0) as u32;
    let mut fitted_height = (f64::from(height) * scale).round().max(1.0) as u32;
    while u64::from(fitted_width).saturating_mul(u64::from(fitted_height)) > max_pixels {
        if fitted_width >= fitted_height && fitted_width > 1 {
            fitted_width -= 1;
        } else if fitted_height > 1 {
            fitted_height -= 1;
        } else {
            break;
        }
    }
    (fitted_width, fitted_height)
}
