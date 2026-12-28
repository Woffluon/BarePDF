use crate::types::{
    PageCount, PageIndex, ReadingDirection, RenderDimensions, ViewingMode, ZoomMode,
};

#[derive(Debug, Clone, PartialEq)]
pub struct PagePairing {
    pub left: Option<PageIndex>,
    pub right: Option<PageIndex>,
}

#[must_use]
pub fn calculate_page_pairings(
    viewing_mode: ViewingMode,
    reading_direction: ReadingDirection,
    page_count: PageCount,
) -> Vec<PagePairing> {
    let count = page_count.get();
    let bounded_count = usize::try_from(count.min(crate::limits::MAX_DOCUMENT_PAGES)).unwrap_or(0);
    let capacity = match viewing_mode {
        ViewingMode::SinglePage | ViewingMode::ContinuousVertical => bounded_count,
        ViewingMode::TwoPageSpread => bounded_count.div_ceil(2),
        ViewingMode::BookMode => {
            if bounded_count == 0 {
                0
            } else {
                1 + (bounded_count - 1).div_ceil(2)
            }
        }
    };
    let mut pairings = Vec::with_capacity(capacity);

    match viewing_mode {
        ViewingMode::SinglePage | ViewingMode::ContinuousVertical => {
            for i in 0..count {
                let Some(page) = PageIndex::checked_new(i) else {
                    break;
                };
                pairings.push(PagePairing {
                    left: Some(page),
                    right: None,
                });
            }
        }
        ViewingMode::TwoPageSpread => {
            let mut i = 0;
            while i < count {
                let Some(p1) = PageIndex::checked_new(i) else {
                    break;
                };
                let p2 = if i + 1 < count {
                    PageIndex::checked_new(i + 1)
                } else {
                    None
                };

                let (left, right) = match reading_direction {
                    ReadingDirection::LeftToRight => (Some(p1), p2),
                    ReadingDirection::RightToLeft => (p2, Some(p1)),
                };

                pairings.push(PagePairing { left, right });
                i += 2;
            }
        }
        ViewingMode::BookMode => {
            // First page is cover page standing alone (on the right in LTR, on the left in RTL)
            let (cover_left, cover_right) = match reading_direction {
                ReadingDirection::LeftToRight => (None, Some(PageIndex::zero())),
                ReadingDirection::RightToLeft => (Some(PageIndex::zero()), None),
            };
            pairings.push(PagePairing {
                left: cover_left,
                right: cover_right,
            });

            let mut i = 1;
            while i < count {
                let Some(p1) = PageIndex::checked_new(i) else {
                    break;
                };
                let p2 = if i + 1 < count {
                    PageIndex::checked_new(i + 1)
                } else {
                    None
                };

                let (left, right) = match reading_direction {
                    ReadingDirection::LeftToRight => (Some(p1), p2),
                    ReadingDirection::RightToLeft => (p2, Some(p1)),
                };

                pairings.push(PagePairing { left, right });
                i += 2;
            }
        }
    }

    pairings
}

pub const MAX_LAYOUT_DIMENSION: f32 = 16_384.0;

#[must_use]
#[allow(clippy::cast_precision_loss)] // Viewport pixels are bounded by the UI and converted for PDF point math.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // Finite positive values are bounded by MAX_LAYOUT_DIMENSION.
pub fn compute_target_dimensions(
    page_width_pts: f32,
    page_height_pts: f32,
    viewport_width: u32,
    viewport_height: u32,
    zoom_mode: ZoomMode,
    dpi_scale: f32,
) -> RenderDimensions {
    let scale = if !page_width_pts.is_finite()
        || !page_height_pts.is_finite()
        || !dpi_scale.is_finite()
        || dpi_scale <= 0.0
    {
        1.0
    } else {
        match zoom_mode {
            ZoomMode::ActualSize => dpi_scale,
            ZoomMode::FitWidth => {
                if page_width_pts > 0.0 {
                    (viewport_width as f32) / page_width_pts
                } else {
                    1.0
                }
            }
            ZoomMode::FitPage => {
                if page_width_pts > 0.0 && page_height_pts > 0.0 {
                    let scale_w = (viewport_width as f32) / page_width_pts;
                    let scale_h = (viewport_height as f32) / page_height_pts;
                    scale_w.min(scale_h)
                } else {
                    1.0
                }
            }
            ZoomMode::Custom(factor) => factor.get() * dpi_scale,
        }
    };

    let raw_w = (page_width_pts * scale).max(1.0);
    let raw_h = (page_height_pts * scale).max(1.0);
    let max_edge = raw_w.max(raw_h);
    let clamp_scale = if max_edge > MAX_LAYOUT_DIMENSION {
        MAX_LAYOUT_DIMENSION / max_edge
    } else {
        1.0
    };
    let target_w = (raw_w * clamp_scale).round().max(1.0) as u32;
    let target_h = (raw_h * clamp_scale).round().max(1.0) as u32;

    RenderDimensions::new(target_w, target_h).unwrap_or(RenderDimensions::ONE)
}

pub const DEFAULT_PAGE_GAP: f32 = 12.0;

#[derive(Debug, Clone, PartialEq)]
pub struct PageLayoutBox {
    pub page_index: PageIndex,
    pub y_offset: f32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ContinuousLayout {
    pub pages: Vec<PageLayoutBox>,
    pub total_height: f32,
    pub max_width: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollAnchor {
    pub page_index: PageIndex,
    pub relative_y_ratio: f32,
}

pub type DocumentLayout = ContinuousLayout;

impl ContinuousLayout {
    #[must_use]
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)] // y-coordinates are accumulated in f64 and narrowed to f32 for UI layout.
    pub fn compute(
        page_dimensions: &[(f32, f32)],
        viewport_width: u32,
        viewport_height: u32,
        zoom_mode: ZoomMode,
        dpi_scale: f32,
        gap: f32,
    ) -> Self {
        if page_dimensions.is_empty() {
            return Self::default();
        }

        let mut pages = Vec::with_capacity(page_dimensions.len());
        let gap_f64 = f64::from(gap);
        let mut current_y = gap_f64;
        let mut max_w = 0u32;

        for (idx, &(pw, ph)) in page_dimensions.iter().enumerate() {
            let Some(page_index) = u32::try_from(idx).ok().and_then(PageIndex::checked_new) else {
                break;
            };
            let dims = compute_target_dimensions(
                pw,
                ph,
                viewport_width.saturating_sub(24), // account for margin
                viewport_height,
                zoom_mode,
                dpi_scale,
            );

            pages.push(PageLayoutBox {
                page_index,
                y_offset: current_y as f32,
                width: dims.width(),
                height: dims.height(),
            });

            current_y += f64::from(dims.height()) + gap_f64;
            if dims.width() > max_w {
                max_w = dims.width();
            }
        }

        Self {
            pages,
            total_height: current_y as f32,
            max_width: max_w,
        }
    }

    #[must_use]
    #[allow(clippy::cast_precision_loss)] // Layout coordinates use f32 throughout.
    pub fn visible_pages(&self, viewport_top: f32, viewport_height: f32) -> Vec<PageIndex> {
        if self.pages.is_empty() {
            return Vec::new();
        }
        let safe_top = if viewport_top.is_finite() {
            viewport_top
        } else {
            0.0
        };
        let safe_height = if viewport_height.is_finite() {
            viewport_height.max(0.0)
        } else {
            0.0
        };
        let viewport_bottom = safe_top + safe_height;
        let first = self
            .pages
            .partition_point(|page| page.y_offset + page.height as f32 <= safe_top);
        self.pages[first..]
            .iter()
            .take_while(|page| page.y_offset <= viewport_bottom)
            .map(|p| p.page_index)
            .collect()
    }

    #[must_use]
    #[allow(clippy::cast_precision_loss)] // Layout coordinates use f32 throughout.
    pub fn primary_page(&self, viewport_top: f32, viewport_height: f32) -> PageIndex {
        if self.pages.is_empty() {
            return PageIndex::zero();
        }
        let safe_top = if viewport_top.is_finite() {
            viewport_top
        } else {
            0.0
        };
        let safe_height = if viewport_height.is_finite() {
            viewport_height.max(0.0)
        } else {
            0.0
        };
        let viewport_bottom = safe_top + safe_height;
        let viewport_center = safe_top + safe_height * 0.5;
        let mut best_page: Option<PageIndex> = None;
        let mut best_dist = f32::MAX;

        let first = self
            .pages
            .partition_point(|page| page.y_offset + page.height as f32 <= safe_top);
        for page in self.pages[first..]
            .iter()
            .take_while(|page| page.y_offset <= viewport_bottom)
        {
            let page_center = page.y_offset + page.height as f32 * 0.5;
            let dist = (page_center - viewport_center).abs();
            if dist < best_dist {
                best_dist = dist;
                best_page = Some(page.page_index);
            }
        }

        if let Some(page) = best_page {
            return page;
        }

        // When `safe_height` is zero inside a gap or `safe_top` lies past the last page, pick
        // the nearest neighboring page instead of resetting to page 0.
        let mut fallback = self.pages[0].page_index;
        let mut fallback_dist = f32::MAX;
        for candidate in first
            .checked_sub(1)
            .and_then(|idx| self.pages.get(idx))
            .into_iter()
            .chain(self.pages.get(first))
        {
            let top = candidate.y_offset;
            let bottom = candidate.y_offset + candidate.height as f32;
            let edge_dist = (top - viewport_center)
                .max(viewport_center - bottom)
                .max(0.0);
            if edge_dist < fallback_dist {
                fallback_dist = edge_dist;
                fallback = candidate.page_index;
            }
        }
        fallback
    }

    #[must_use]
    #[allow(clippy::cast_precision_loss)] // Layout coordinates use f32 throughout.
    pub fn compute_anchor(&self, viewport_top: f32, viewport_height: f32) -> ScrollAnchor {
        let safe_top = if viewport_top.is_finite() {
            viewport_top
        } else {
            0.0
        };
        let primary = self.primary_page(safe_top, viewport_height);
        if let Some(page) = self.pages.iter().find(|p| p.page_index == primary) {
            let page_h = (page.height as f32).max(1.0);
            let rel_y = (safe_top - page.y_offset).clamp(0.0, page_h);
            ScrollAnchor {
                page_index: primary,
                relative_y_ratio: (rel_y / page_h).clamp(0.0, 1.0),
            }
        } else {
            ScrollAnchor {
                page_index: PageIndex::zero(),
                relative_y_ratio: 0.0,
            }
        }
    }

    #[must_use]
    #[allow(clippy::cast_precision_loss)] // Layout coordinates use f32 throughout.
    pub fn restore_anchor(&self, anchor: ScrollAnchor) -> f32 {
        if let Some(page) = self
            .pages
            .iter()
            .find(|p| p.page_index == anchor.page_index)
        {
            let ratio = if anchor.relative_y_ratio.is_finite() {
                anchor.relative_y_ratio.clamp(0.0, 1.0)
            } else {
                0.0
            };
            page.y_offset + page.height as f32 * ratio
        } else {
            0.0
        }
    }
}

#[cfg(test)]
#[allow(deprecated)]
mod tests {
    use super::*;

    #[test]
    #[allow(clippy::cast_precision_loss, clippy::float_cmp)] // Fixed small test fixtures are exactly representable.
    fn test_continuous_layout_compute() {
        let dims = vec![(600.0, 800.0), (600.0, 800.0)];
        let layout = ContinuousLayout::compute(&dims, 800, 1000, ZoomMode::FitWidth, 1.0, 10.0);
        assert_eq!(layout.pages.len(), 2);
        assert_eq!(layout.pages[0].y_offset, 10.0);
        assert_eq!(
            layout.pages[1].y_offset,
            10.0 + layout.pages[0].height as f32 + 10.0
        );
    }

    #[test]
    fn test_visible_pages() {
        let dims = vec![(600.0, 800.0), (600.0, 800.0), (600.0, 800.0)];
        let layout = ContinuousLayout::compute(&dims, 800, 1000, ZoomMode::FitWidth, 1.0, 10.0);
        let visible = layout.visible_pages(0.0, 900.0);
        assert_ne!(visible, []);
        assert_eq!(visible[0], PageIndex::from_raw(0));
    }

    #[test]
    fn test_two_page_spread_ltr() {
        let count = PageCount::new(5).unwrap();
        let pairs = calculate_page_pairings(
            ViewingMode::TwoPageSpread,
            ReadingDirection::LeftToRight,
            count,
        );
        assert_eq!(pairs.len(), 3);
        assert_eq!(
            pairs[0],
            PagePairing {
                left: Some(PageIndex::from_raw(0)),
                right: Some(PageIndex::from_raw(1))
            }
        );
    }

    #[test]
    fn test_book_mode_ltr() {
        let count = PageCount::new(5).unwrap();
        let pairs =
            calculate_page_pairings(ViewingMode::BookMode, ReadingDirection::LeftToRight, count);
        assert_eq!(pairs.len(), 3);
        assert_eq!(
            pairs[0],
            PagePairing {
                left: None,
                right: Some(PageIndex::from_raw(0)),
            }
        );
        assert_eq!(
            pairs[1],
            PagePairing {
                left: Some(PageIndex::from_raw(1)),
                right: Some(PageIndex::from_raw(2)),
            }
        );
        assert_eq!(
            pairs[2],
            PagePairing {
                left: Some(PageIndex::from_raw(3)),
                right: Some(PageIndex::from_raw(4)),
            }
        );
    }

    #[test]
    fn test_book_mode_rtl() {
        let count = PageCount::new(5).unwrap();
        let pairs =
            calculate_page_pairings(ViewingMode::BookMode, ReadingDirection::RightToLeft, count);
        assert_eq!(pairs.len(), 3);
        assert_eq!(
            pairs[0],
            PagePairing {
                left: Some(PageIndex::from_raw(0)),
                right: None,
            }
        );
        assert_eq!(
            pairs[1],
            PagePairing {
                left: Some(PageIndex::from_raw(2)),
                right: Some(PageIndex::from_raw(1)),
            }
        );
        assert_eq!(
            pairs[2],
            PagePairing {
                left: Some(PageIndex::from_raw(4)),
                right: Some(PageIndex::from_raw(3)),
            }
        );
    }

    #[test]
    fn test_two_page_spread_rtl() {
        let count = PageCount::new(4).unwrap();
        let pairs = calculate_page_pairings(
            ViewingMode::TwoPageSpread,
            ReadingDirection::RightToLeft,
            count,
        );
        assert_eq!(
            pairs[0],
            PagePairing {
                left: Some(PageIndex::from_raw(1)),
                right: Some(PageIndex::from_raw(0))
            }
        );
    }

    #[test]
    #[allow(clippy::cast_possible_truncation, clippy::float_cmp)]
    fn continuous_layout_f64_accumulation_avoids_drift_across_many_pages() {
        let page_count = 8_000u32;
        let dims = vec![(612.0f32, 792.0f32); page_count as usize];
        let gap = 12.1f32;
        let layout = DocumentLayout::compute(&dims, 800, 1000, ZoomMode::ActualSize, 3.0, gap);
        assert_eq!(layout.pages.len(), page_count as usize);

        let page_h = f64::from(layout.pages[0].height);
        let gap_f64 = f64::from(gap);
        let expected_last_y = (gap_f64 + (f64::from(page_count) - 1.0) * (page_h + gap_f64)) as f32;
        let expected_total = (gap_f64 + f64::from(page_count) * (page_h + gap_f64)) as f32;

        assert_eq!(
            layout.pages[(page_count - 1) as usize].y_offset,
            expected_last_y
        );
        assert_eq!(layout.total_height, expected_total);
    }

    #[test]
    #[allow(clippy::cast_precision_loss)]
    fn compute_target_dimensions_preserves_aspect_ratio_at_high_zoom() {
        let a4_w = 595.28_f32;
        let a4_h = 841.89_f32;
        let expected_ratio = a4_w / a4_h;

        for zoom in [5.0_f32, 6.0, 8.0] {
            let dims = compute_target_dimensions(
                a4_w,
                a4_h,
                1920,
                1080,
                ZoomMode::Custom(crate::types::ZoomFactor::new(zoom)),
                1.0,
            );
            let actual_ratio = dims.width() as f32 / dims.height() as f32;
            assert!(
                (actual_ratio - expected_ratio).abs() < 1e-3,
                "Aspect ratio distorted at zoom {zoom}x: got {actual_ratio}, expected {expected_ratio}"
            );
        }
    }

    #[test]
    #[allow(clippy::cast_precision_loss, clippy::float_cmp)]
    fn compute_anchor_and_restore_anchor_handle_zero_negative_and_non_finite_viewports() {
        let empty = ContinuousLayout::default();
        let empty_anchor = empty.compute_anchor(120.0, 0.0);
        assert_eq!(empty_anchor.page_index, PageIndex::zero());
        assert_eq!(empty_anchor.relative_y_ratio, 0.0);
        assert_eq!(empty.restore_anchor(empty_anchor), 0.0);
        assert_eq!(empty.visible_pages(0.0, -10.0), []);

        let dims = vec![(600.0, 800.0); 5];
        let layout = ContinuousLayout::compute(&dims, 800, 1000, ZoomMode::FitWidth, 1.0, 14.0);
        let page2 = &layout.pages[2];
        let mid_page2 = page2.y_offset + (page2.height as f32) * 0.5;

        // Zero, negative, and NaN viewport heights must not jump back to page 0.
        for vh in [0.0_f32, -120.0, f32::NAN, f32::INFINITY] {
            let anchor = layout.compute_anchor(mid_page2, vh);
            assert_eq!(anchor.page_index, PageIndex::from_raw(2));
            assert!(anchor.relative_y_ratio.is_finite());
            assert!((0.0..=1.0).contains(&anchor.relative_y_ratio));
            let restored = layout.restore_anchor(anchor);
            assert!((restored - mid_page2).abs() < 1.0);
        }

        // Zero viewport height inside an inter-page gap picks nearest page instead of page 0.
        let gap_between_2_and_3 = layout.pages[2].y_offset + layout.pages[2].height as f32 + 4.0;
        let gap_anchor = layout.compute_anchor(gap_between_2_and_3, 0.0);
        assert_eq!(gap_anchor.page_index, PageIndex::from_raw(2));

        // Scroll past the final page with zero/negative viewport picks the last page.
        let past_end_anchor = layout.compute_anchor(layout.total_height + 500.0, -50.0);
        assert_eq!(past_end_anchor.page_index, PageIndex::from_raw(4));

        // Non-finite top or anchor ratios are safely clamped without NaN propagation.
        let nan_top_anchor = layout.compute_anchor(f32::NAN, 600.0);
        assert_eq!(nan_top_anchor.page_index, PageIndex::zero());
        assert_eq!(
            layout.restore_anchor(ScrollAnchor {
                page_index: PageIndex::from_raw(1),
                relative_y_ratio: f32::NAN,
            }),
            layout.pages[1].y_offset
        );
    }

    #[test]
    #[allow(clippy::cast_precision_loss)]
    fn compute_anchor_preserves_page_when_viewport_height_matches_layout() {
        let dims = vec![(612.0, 792.0); 10];
        let small_layout = ContinuousLayout::compute(&dims, 240, 240, ZoomMode::FitPage, 1.0, 14.0);
        let normal_layout =
            ContinuousLayout::compute(&dims, 1280, 900, ZoomMode::FitPage, 1.0, 14.0);

        // Using `old_viewport_height` (240) matching `small_layout` anchors page 0 accurately,
        // whereas passing a mismatched larger `new_viewport_height` (900) shifts the center
        // across multiple minimized pages and causes page drift.
        let matching_anchor = small_layout.compute_anchor(0.0, 240.0);
        assert_eq!(matching_anchor.page_index, PageIndex::zero());
        let restored_y = normal_layout.restore_anchor(matching_anchor);
        assert_eq!(
            normal_layout.primary_page(restored_y, 900.0),
            PageIndex::zero()
        );

        let mismatched_anchor = small_layout.compute_anchor(0.0, 900.0);
        assert!(mismatched_anchor.page_index.get() > 0);

        // Mid-document anchor round-trips cleanly across normal -> compact -> normal resize.
        let page4_mid =
            normal_layout.pages[4].y_offset + normal_layout.pages[4].height as f32 * 0.4;
        let anchor_before = normal_layout.compute_anchor(page4_mid, 900.0);
        assert_eq!(anchor_before.page_index, PageIndex::from_raw(4));
        let restored_compact = small_layout.restore_anchor(anchor_before);
        let anchor_compact = small_layout.compute_anchor(restored_compact, 240.0);
        assert_eq!(anchor_compact.page_index, PageIndex::from_raw(4));
    }

    #[test]
    fn layout_and_pairings_bound_pages_beyond_max_document_pages_without_panicking() {
        let oversized_count =
            PageCount::new(crate::limits::MAX_DOCUMENT_PAGES + 5).expect("valid count");
        let pairings = calculate_page_pairings(
            ViewingMode::SinglePage,
            ReadingDirection::LeftToRight,
            oversized_count,
        );
        assert_eq!(pairings.len(), crate::limits::MAX_DOCUMENT_PAGES as usize);

        let dims = vec![(100.0, 100.0); (crate::limits::MAX_DOCUMENT_PAGES + 3) as usize];
        let layout = ContinuousLayout::compute(&dims, 800, 600, ZoomMode::ActualSize, 1.0, 8.0);
        assert_eq!(
            layout.pages.len(),
            crate::limits::MAX_DOCUMENT_PAGES as usize
        );
    }

    #[test]
    fn calculate_page_pairings_preallocates_exact_capacity_for_all_modes() {
        for n in [1u32, 2, 3, 4, 5, 10, 11] {
            let count = PageCount::new(n).expect("non-zero page count");
            for mode in [
                ViewingMode::SinglePage,
                ViewingMode::ContinuousVertical,
                ViewingMode::TwoPageSpread,
                ViewingMode::BookMode,
            ] {
                let pairings = calculate_page_pairings(mode, ReadingDirection::LeftToRight, count);
                assert_eq!(
                    pairings.len(),
                    pairings.capacity(),
                    "exact capacity expected for mode={mode:?}, n={n}"
                );
            }
        }
    }
}
