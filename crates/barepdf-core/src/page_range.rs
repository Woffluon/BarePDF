use thiserror::Error;

use crate::types::{PageCount, PageIndex};

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PageRangeError {
    #[error("Page range input cannot be empty")]
    EmptyInput,

    #[error("Invalid page range syntax: {0}")]
    InvalidSyntax(String),

    #[error("Page numbers are 1-based; page 0 is invalid")]
    ZeroPageNumber,

    #[error("Page number {requested} is out of range (document has {max_pages} pages)")]
    PageOutOfRange { requested: u32, max_pages: u32 },

    #[error("Invalid page range order: start page {start} is greater than end page {end}")]
    InvalidRangeOrder { start: u32, end: u32 },

    #[error("Cannot delete all pages from document")]
    CannotDeleteAllPages,
}

const MAX_PAGE_RANGE_INPUT_BYTES: usize = 64 * 1024;
const MAX_PAGE_RANGE_SEGMENTS: usize = crate::limits::MAX_DOCUMENT_PAGES as usize;

pub struct PageRangeSelection;

impl PageRangeSelection {
    /// Parses a page range string (e.g. "1", "1-5", "1, 3, 5-8") into sorted, deduplicated `PageIndex`es.
    ///
    /// # Errors
    ///
    /// Returns [`PageRangeError`] if the input is empty, exceeds input/segment bounds, contains
    /// invalid range syntax, references page 0, specifies a descending range (`start > end`), or
    /// requests a page exceeding `total_pages`.
    pub fn parse(input: &str, total_pages: PageCount) -> Result<Vec<PageIndex>, PageRangeError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(PageRangeError::EmptyInput);
        }
        if trimmed.len() > MAX_PAGE_RANGE_INPUT_BYTES {
            return Err(PageRangeError::InvalidSyntax(
                "Page range input exceeds maximum length".to_string(),
            ));
        }

        let max_pages = total_pages.get();
        let effective_max = max_pages.min(crate::limits::MAX_DOCUMENT_PAGES);
        let mut ranges: Vec<(u32, u32)> = Vec::new();
        let mut segment_count = 0usize;

        for segment in trimmed.split(',') {
            segment_count += 1;
            if segment_count > MAX_PAGE_RANGE_SEGMENTS {
                return Err(PageRangeError::InvalidSyntax(
                    "Too many page range segments".to_string(),
                ));
            }
            let seg = segment.trim();
            if seg.is_empty() {
                return Err(PageRangeError::InvalidSyntax(
                    "Empty range segment".to_string(),
                ));
            }

            let (start, end) = if let Some((start_raw, end_raw)) = seg.split_once('-') {
                if end_raw.contains('-') {
                    return Err(PageRangeError::InvalidSyntax(seg.to_string()));
                }
                let start_str = start_raw.trim();
                let end_str = end_raw.trim();

                if start_str.is_empty() || end_str.is_empty() {
                    return Err(PageRangeError::InvalidSyntax(seg.to_string()));
                }

                let start = parse_page_number(start_str, max_pages)?;
                let end = parse_page_number(end_str, max_pages)?;

                if start > end {
                    return Err(PageRangeError::InvalidRangeOrder { start, end });
                }

                (start, end)
            } else {
                let page_num = parse_page_number(seg, max_pages)?;
                (page_num, page_num)
            };

            if start > effective_max {
                return Err(PageRangeError::PageOutOfRange {
                    requested: start,
                    max_pages: effective_max,
                });
            }
            if end > effective_max {
                return Err(PageRangeError::PageOutOfRange {
                    requested: effective_max.saturating_add(1),
                    max_pages: effective_max,
                });
            }

            ranges.push((start - 1, end - 1));
        }

        ranges.sort_unstable();
        let mut merged: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
        for (start, end) in ranges {
            if let Some(last) = merged.last_mut() {
                if start <= last.1.saturating_add(1) {
                    last.1 = last.1.max(end);
                    continue;
                }
            }
            merged.push((start, end));
        }

        let unique_count: usize = merged.iter().map(|&(s, e)| (e - s) as usize + 1).sum();
        let mut page_indices = Vec::with_capacity(unique_count);
        for (start, end) in merged {
            for raw_idx in start..=end {
                let page = PageIndex::try_from_raw(raw_idx).map_err(|_| {
                    PageRangeError::PageOutOfRange {
                        requested: raw_idx.saturating_add(1),
                        max_pages: effective_max,
                    }
                })?;
                page_indices.push(page);
            }
        }

        Ok(page_indices)
    }
}

fn parse_page_number(s: &str, max_pages: u32) -> Result<u32, PageRangeError> {
    if s.is_empty() || !s.chars().all(|c| c.is_ascii_digit()) {
        return Err(PageRangeError::InvalidSyntax(s.to_string()));
    }

    let Ok(n) = s.parse::<u32>() else {
        return Err(PageRangeError::PageOutOfRange {
            requested: u32::MAX,
            max_pages,
        });
    };

    if n == 0 {
        return Err(PageRangeError::ZeroPageNumber);
    }

    if n > max_pages {
        return Err(PageRangeError::PageOutOfRange {
            requested: n,
            max_pages,
        });
    }

    Ok(n)
}

/// Validates that a list of page indices are non-empty and within bounds for `total_pages`.
///
/// # Errors
///
/// Returns [`PageRangeError::EmptyInput`] if `indices` is empty, or
/// [`PageRangeError::PageOutOfRange`] if any page index is greater than or equal to `total_pages`.
pub fn validate_page_selection(
    indices: &[PageIndex],
    total_pages: PageCount,
) -> Result<(), PageRangeError> {
    if indices.is_empty() {
        return Err(PageRangeError::EmptyInput);
    }

    let max_pages = total_pages.get();
    for &page in indices {
        if page.get() >= max_pages {
            return Err(PageRangeError::PageOutOfRange {
                requested: page.get() + 1,
                max_pages,
            });
        }
    }

    Ok(())
}

/// Calculates remaining pages after removing `pages_to_remove`.
///
/// # Errors
///
/// Returns [`PageRangeError::PageOutOfRange`] if any page in `pages_to_remove` is out of bounds,
/// or [`PageRangeError::CannotDeleteAllPages`] if all pages in the document would be removed.
pub fn pages_to_remove_to_retained_pages(
    total_pages: PageCount,
    pages_to_remove: &[PageIndex],
) -> Result<Vec<PageIndex>, PageRangeError> {
    let max_pages = total_pages.get();
    let mut removed = vec![false; max_pages as usize];
    let mut unique_removed = 0usize;

    for &page in pages_to_remove {
        let idx = page.get();
        if idx >= max_pages {
            return Err(PageRangeError::PageOutOfRange {
                requested: idx + 1,
                max_pages,
            });
        }
        let slot = &mut removed[idx as usize];
        if !*slot {
            *slot = true;
            unique_removed += 1;
        }
    }

    if unique_removed == max_pages as usize {
        return Err(PageRangeError::CannotDeleteAllPages);
    }

    let mut retained = Vec::with_capacity((max_pages as usize).saturating_sub(unique_removed));
    for (i, &is_removed) in removed.iter().enumerate() {
        if !is_removed {
            let page_idx = u32::try_from(i)
                .ok()
                .and_then(PageIndex::checked_new)
                .ok_or(PageRangeError::PageOutOfRange {
                    requested: u32::try_from(i).unwrap_or(u32::MAX).saturating_add(1),
                    max_pages: max_pages.min(crate::limits::MAX_DOCUMENT_PAGES),
                })?;
            retained.push(page_idx);
        }
    }

    Ok(retained)
}

#[cfg(test)]
#[allow(deprecated)]
mod tests {
    use super::*;

    fn count(n: u32) -> PageCount {
        PageCount::new(n).expect("valid page count")
    }

    fn idx(i: u32) -> PageIndex {
        PageIndex::from_raw(i)
    }

    #[test]
    fn test_parse_single_pages() {
        let total = count(10);
        assert_eq!(PageRangeSelection::parse("1", total).unwrap(), vec![idx(0)]);
        assert_eq!(PageRangeSelection::parse("5", total).unwrap(), vec![idx(4)]);
        assert_eq!(
            PageRangeSelection::parse("10", total).unwrap(),
            vec![idx(9)]
        );
    }

    #[test]
    fn test_parse_ranges() {
        let total = count(10);
        assert_eq!(
            PageRangeSelection::parse("1-5", total).unwrap(),
            vec![idx(0), idx(1), idx(2), idx(3), idx(4)]
        );
        assert_eq!(
            PageRangeSelection::parse("3-5", total).unwrap(),
            vec![idx(2), idx(3), idx(4)]
        );
        assert_eq!(
            PageRangeSelection::parse("4-4", total).unwrap(),
            vec![idx(3)]
        );
    }

    #[test]
    fn test_parse_mixed() {
        let total = count(15);
        assert_eq!(
            PageRangeSelection::parse("1, 3-5, 8, 10-12", total).unwrap(),
            vec![
                idx(0),
                idx(2),
                idx(3),
                idx(4),
                idx(7),
                idx(9),
                idx(10),
                idx(11)
            ]
        );
    }

    #[test]
    fn test_parse_whitespace_tolerance() {
        let total = count(10);
        assert_eq!(
            PageRangeSelection::parse("  1 ,  3 - 5 , 8  ", total).unwrap(),
            vec![idx(0), idx(2), idx(3), idx(4), idx(7)]
        );
        assert_eq!(
            PageRangeSelection::parse("\t 2 - 4 \n", total).unwrap(),
            vec![idx(1), idx(2), idx(3)]
        );
    }

    #[test]
    fn test_parse_dedup_and_sort() {
        let total = count(10);
        assert_eq!(
            PageRangeSelection::parse("5, 1, 3-5, 2, 2", total).unwrap(),
            vec![idx(0), idx(1), idx(2), idx(3), idx(4)]
        );
    }

    #[test]
    fn test_parse_empty_input() {
        let total = count(10);
        assert_eq!(
            PageRangeSelection::parse("", total),
            Err(PageRangeError::EmptyInput)
        );
        assert_eq!(
            PageRangeSelection::parse("   ", total),
            Err(PageRangeError::EmptyInput)
        );
    }

    #[test]
    fn test_parse_zero_page() {
        let total = count(10);
        assert_eq!(
            PageRangeSelection::parse("0", total),
            Err(PageRangeError::ZeroPageNumber)
        );
        assert_eq!(
            PageRangeSelection::parse("0-3", total),
            Err(PageRangeError::ZeroPageNumber)
        );
        assert_eq!(
            PageRangeSelection::parse("3-0", total),
            Err(PageRangeError::ZeroPageNumber)
        );
        assert_eq!(
            PageRangeSelection::parse("1, 0, 3", total),
            Err(PageRangeError::ZeroPageNumber)
        );
    }

    #[test]
    fn test_parse_invalid_syntax() {
        let total = count(10);
        assert!(matches!(
            PageRangeSelection::parse("-1", total),
            Err(PageRangeError::InvalidSyntax(_))
        ));
        assert!(matches!(
            PageRangeSelection::parse("abc", total),
            Err(PageRangeError::InvalidSyntax(_))
        ));
        assert!(matches!(
            PageRangeSelection::parse("1a", total),
            Err(PageRangeError::InvalidSyntax(_))
        ));
        assert!(matches!(
            PageRangeSelection::parse("1,,2", total),
            Err(PageRangeError::InvalidSyntax(_))
        ));
        assert!(matches!(
            PageRangeSelection::parse(",1", total),
            Err(PageRangeError::InvalidSyntax(_))
        ));
        assert!(matches!(
            PageRangeSelection::parse("1,", total),
            Err(PageRangeError::InvalidSyntax(_))
        ));
        assert!(matches!(
            PageRangeSelection::parse("1-3-5", total),
            Err(PageRangeError::InvalidSyntax(_))
        ));
        assert!(matches!(
            PageRangeSelection::parse("-", total),
            Err(PageRangeError::InvalidSyntax(_))
        ));
        assert!(matches!(
            PageRangeSelection::parse("1-", total),
            Err(PageRangeError::InvalidSyntax(_))
        ));
        assert!(matches!(
            PageRangeSelection::parse("-5", total),
            Err(PageRangeError::InvalidSyntax(_))
        ));
    }

    #[test]
    fn test_parse_invalid_range_order() {
        let total = count(10);
        assert_eq!(
            PageRangeSelection::parse("5-2", total),
            Err(PageRangeError::InvalidRangeOrder { start: 5, end: 2 })
        );
    }

    #[test]
    fn test_parse_out_of_range() {
        let total = count(10);
        assert_eq!(
            PageRangeSelection::parse("1-99999", total),
            Err(PageRangeError::PageOutOfRange {
                requested: 99999,
                max_pages: 10
            })
        );
        assert_eq!(
            PageRangeSelection::parse("11", total),
            Err(PageRangeError::PageOutOfRange {
                requested: 11,
                max_pages: 10
            })
        );
        assert_eq!(
            PageRangeSelection::parse("20-25", total),
            Err(PageRangeError::PageOutOfRange {
                requested: 20,
                max_pages: 10
            })
        );
    }

    #[test]
    fn test_validate_page_selection() {
        let total = count(10);
        assert_eq!(
            validate_page_selection(&[], total),
            Err(PageRangeError::EmptyInput)
        );
        assert_eq!(
            validate_page_selection(&[idx(0), idx(4), idx(9)], total),
            Ok(())
        );
        assert_eq!(
            validate_page_selection(&[idx(0), idx(10)], total),
            Err(PageRangeError::PageOutOfRange {
                requested: 11,
                max_pages: 10
            })
        );
    }

    #[test]
    fn test_pages_to_remove_to_retained_pages() {
        let total = count(5);

        // Delete all pages
        assert_eq!(
            pages_to_remove_to_retained_pages(total, &[idx(0), idx(1), idx(2), idx(3), idx(4)]),
            Err(PageRangeError::CannotDeleteAllPages)
        );
        assert_eq!(
            pages_to_remove_to_retained_pages(total, &[idx(4), idx(3), idx(2), idx(1), idx(0)]),
            Err(PageRangeError::CannotDeleteAllPages)
        );

        // Delete some pages
        assert_eq!(
            pages_to_remove_to_retained_pages(total, &[idx(0), idx(2), idx(4)]).unwrap(),
            vec![idx(1), idx(3)]
        );

        // Delete with duplicates in remove list
        assert_eq!(
            pages_to_remove_to_retained_pages(total, &[idx(1), idx(1), idx(3)]).unwrap(),
            vec![idx(0), idx(2), idx(4)]
        );

        // Delete no pages (empty remove list)
        assert_eq!(
            pages_to_remove_to_retained_pages(total, &[]).unwrap(),
            vec![idx(0), idx(1), idx(2), idx(3), idx(4)]
        );

        // Out of range remove index
        assert_eq!(
            pages_to_remove_to_retained_pages(total, &[idx(5)]),
            Err(PageRangeError::PageOutOfRange {
                requested: 6,
                max_pages: 5
            })
        );
    }

    #[test]
    fn page_range_rejects_pages_above_max_document_pages_without_panicking() {
        let oversized = count(crate::limits::MAX_DOCUMENT_PAGES + 5);
        assert!(matches!(
            PageRangeSelection::parse("10001", oversized),
            Err(PageRangeError::PageOutOfRange {
                requested: 10001,
                ..
            })
        ));
        assert!(matches!(
            pages_to_remove_to_retained_pages(oversized, &[idx(0)]),
            Err(PageRangeError::PageOutOfRange {
                requested: 10001,
                ..
            })
        ));
    }

    #[test]
    fn page_range_deduplicates_repeated_large_ranges_without_unbounded_growth() {
        let total = count(crate::limits::MAX_DOCUMENT_PAGES);
        let repeated = std::iter::repeat_n("1-10000", 500)
            .collect::<Vec<_>>()
            .join(",");
        let parsed = PageRangeSelection::parse(&repeated, total).expect("valid repeated range");
        assert_eq!(parsed.len(), crate::limits::MAX_DOCUMENT_PAGES as usize);
        assert_eq!(parsed.first().copied(), Some(idx(0)));
        assert_eq!(
            parsed.last().copied(),
            Some(idx(crate::limits::MAX_DOCUMENT_PAGES - 1))
        );

        let oversized_input = std::iter::repeat_n("1-10000", 10_000)
            .collect::<Vec<_>>()
            .join(",");
        assert!(matches!(
            PageRangeSelection::parse(&oversized_input, total),
            Err(PageRangeError::InvalidSyntax(_))
        ));

        let too_many_segments = std::iter::repeat_n("1", MAX_PAGE_RANGE_SEGMENTS + 1)
            .collect::<Vec<_>>()
            .join(",");
        assert!(too_many_segments.len() <= MAX_PAGE_RANGE_INPUT_BYTES);
        assert!(matches!(
            PageRangeSelection::parse(&too_many_segments, total),
            Err(PageRangeError::InvalidSyntax(_))
        ));
    }
}
