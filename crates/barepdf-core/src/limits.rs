use crate::{PageCount, PageIndex};

pub const MAX_DOCUMENT_PAGES: u32 = 10_000;
pub const MAX_OPEN_TABS: usize = 16;
pub const MAX_OUTLINE_DEPTH: usize = 128;
pub const MAX_OUTLINE_ITEMS: usize = 4_096;
pub const MAX_PASSWORD_BYTES: usize = 1_024;
pub const MAX_RECENT_FILES: usize = 10;
pub const MAX_TEXT_GLYPHS_PER_PAGE: usize = 250_000;
pub const MAX_LINKS_PER_PAGE: usize = 2_000;
pub const MAX_ANNOTATIONS_PER_PAGE: usize = 2_000;
pub const MAX_FORM_FIELDS_PER_DOCUMENT: usize = 4_096;
pub const MAX_FORM_FIELD_VALUE_BYTES: usize = 64 * 1024;
pub const MAX_ANNOTATION_QUADS: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ResourceLimitError {
    #[error("document has {count} pages; maximum is {MAX_DOCUMENT_PAGES}")]
    TooManyDocumentPages { count: u32 },
    #[error(
        "cannot open another tab when {count} tabs are already open; maximum is {MAX_OPEN_TABS}"
    )]
    TooManyTabs { count: usize },
}

/// # Errors
///
/// Returns [`ResourceLimitError::TooManyDocumentPages`] when the document exceeds the product
/// page limit.
pub const fn validate_document_page_count(page_count: PageCount) -> Result<(), ResourceLimitError> {
    if page_count.get() <= MAX_DOCUMENT_PAGES {
        Ok(())
    } else {
        Err(ResourceLimitError::TooManyDocumentPages {
            count: page_count.get(),
        })
    }
}

pub const MAX_SAFE_RENDER_DIMENSION: u32 = 8192;

/// Validates the current number of tabs before another tab is inserted.
///
/// # Errors
///
/// Returns [`ResourceLimitError::TooManyTabs`] when no additional tab may be opened.
pub const fn validate_tab_count(current_count: usize) -> Result<(), ResourceLimitError> {
    if current_count < MAX_OPEN_TABS {
        Ok(())
    } else {
        Err(ResourceLimitError::TooManyTabs {
            count: current_count,
        })
    }
}

/// Sanitizes requested render dimensions against maximum safe limits
///
/// # Errors
/// Returns [`crate::error::PdfError::RenderingFailed`] if dimensions are 0 or exceed the safety limit
pub fn sanitize_render_dimensions(
    width: u32,
    height: u32,
) -> Result<(u32, u32), crate::error::PdfError> {
    if width == 0
        || height == 0
        || width > MAX_SAFE_RENDER_DIMENSION
        || height > MAX_SAFE_RENDER_DIMENSION
    {
        Err(crate::error::PdfError::RenderingFailed {
            page_index: PageIndex::zero(),
            reason: format!("Dimensions {width}x{height} are out of safe rendering bounds"),
        })
    } else {
        Ok((width, height))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_page_limit_accepts_boundary_and_rejects_excess() {
        let boundary = PageCount::new(MAX_DOCUMENT_PAGES).expect("limit is non-zero");
        let excess = PageCount::new(MAX_DOCUMENT_PAGES + 1).expect("limit is below u32::MAX");

        assert_eq!(validate_document_page_count(boundary), Ok(()));
        assert_eq!(
            validate_document_page_count(excess),
            Err(ResourceLimitError::TooManyDocumentPages {
                count: MAX_DOCUMENT_PAGES + 1
            })
        );
    }

    #[test]
    fn tab_limit_reserves_space_for_one_new_tab() {
        assert_eq!(validate_tab_count(MAX_OPEN_TABS - 1), Ok(()));
        assert_eq!(
            validate_tab_count(MAX_OPEN_TABS),
            Err(ResourceLimitError::TooManyTabs {
                count: MAX_OPEN_TABS
            })
        );
    }

    #[test]
    fn product_input_limits_are_stable() {
        assert_eq!(MAX_PASSWORD_BYTES, 1_024);
        assert_eq!(MAX_OUTLINE_DEPTH, 128);
        assert_eq!(MAX_OUTLINE_ITEMS, 4_096);
        assert_eq!(crate::MAX_TEXT_GLYPHS_PER_PAGE, 250_000);
        assert_eq!(crate::MAX_LINKS_PER_PAGE, 2_000);
        assert_eq!(crate::MAX_ANNOTATIONS_PER_PAGE, 2_000);
        assert_eq!(crate::MAX_FORM_FIELDS_PER_DOCUMENT, 4_096);
        assert_eq!(crate::MAX_FORM_FIELD_VALUE_BYTES, 64 * 1024);
        assert_eq!(crate::MAX_ANNOTATION_QUADS, 512);
    }

    #[test]
    fn sanitize_render_dimensions_accepts_safe_bounds_and_rejects_zero_or_excess() {
        assert_eq!(sanitize_render_dimensions(1, 1).unwrap(), (1, 1));
        assert_eq!(
            sanitize_render_dimensions(MAX_SAFE_RENDER_DIMENSION, MAX_SAFE_RENDER_DIMENSION)
                .unwrap(),
            (MAX_SAFE_RENDER_DIMENSION, MAX_SAFE_RENDER_DIMENSION)
        );
        assert!(sanitize_render_dimensions(0, 100).is_err());
        assert!(sanitize_render_dimensions(100, 0).is_err());
        assert!(sanitize_render_dimensions(MAX_SAFE_RENDER_DIMENSION + 1, 100).is_err());
        assert!(sanitize_render_dimensions(100, MAX_SAFE_RENDER_DIMENSION + 1).is_err());
    }
}
