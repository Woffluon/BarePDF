#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod bitmap;
pub mod error;
pub mod export;
pub mod language;
pub mod layout;
pub mod limits;
pub mod page_range;
pub mod password;
pub mod preferences;
pub mod search;
pub mod selection;
pub mod types;

pub use bitmap::{
    EncodedImageFormat, ImageDecoder, ImageEncodeError, ImageEncoder, InvalidBitmap, RawBitmap,
};
pub use error::PdfError;
pub use export::format_annotations_markdown;
pub use language::{Language, ResolvedLanguage};
pub use layout::{
    calculate_page_pairings, compute_target_dimensions, ContinuousLayout, DocumentLayout,
    PageLayoutBox, PagePairing, ScrollAnchor,
};
pub use limits::{
    sanitize_render_dimensions, validate_document_page_count, validate_tab_count,
    ResourceLimitError, MAX_ANNOTATIONS_PER_PAGE, MAX_ANNOTATION_QUADS, MAX_DOCUMENT_PAGES,
    MAX_FORM_FIELDS_PER_DOCUMENT, MAX_FORM_FIELD_VALUE_BYTES, MAX_LINKS_PER_PAGE, MAX_OPEN_TABS,
    MAX_OUTLINE_DEPTH, MAX_OUTLINE_ITEMS, MAX_PASSWORD_BYTES, MAX_RECENT_FILES,
    MAX_SAFE_RENDER_DIMENSION, MAX_TEXT_GLYPHS_PER_PAGE,
};
pub use page_range::{
    pages_to_remove_to_retained_pages, validate_page_selection, PageRangeError, PageRangeSelection,
};
pub use password::SecretPassword;
pub use preferences::{
    contrast_ratio, export_custom_theme_json, format_hex_rgb, hsv_to_rgb, import_custom_theme_json,
    make_unique_custom_theme_id, normalize_hex_color, optimal_contrast_fg, parse_hex_rgb,
    rgb_to_hsv, AppPreferences, BookmarkEntry, CustomThemeImportError, CustomThemeProfile,
    DocumentSession, ThemeMode, UserPreferences, CUSTOM_THEME_JSON_SCHEMA_VERSION,
    MAX_CUSTOM_THEMES, MAX_CUSTOM_THEME_JSON_BYTES,
};
pub use search::SearchCancellationToken;
pub use selection::{hit_test_link, SelectionEngine};
pub use types::*;
