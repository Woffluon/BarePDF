use serde::{Deserialize, Deserializer, Serialize};
use std::fmt;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::limits::MAX_DOCUMENT_PAGES;

#[derive(Clone, Default)]
pub struct CancellationToken(Arc<AtomicBool>);

impl CancellationToken {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

impl fmt::Debug for CancellationToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CancellationToken")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PageCount(u32);

impl PageCount {
    pub const ONE: Self = Self(1);

    #[must_use]
    pub const fn one() -> Self {
        Self::ONE
    }

    #[must_use]
    pub const fn new(count: u32) -> Option<Self> {
        if count > 0 {
            Some(Self(count))
        } else {
            None
        }
    }

    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl fmt::Display for PageCount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Error returned when a page index exceeds `MAX_DOCUMENT_PAGES - 1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "Page index {index} exceeds maximum supported document pages ({max})",
    max = MAX_DOCUMENT_PAGES - 1
)]
pub struct PageIndexError {
    pub index: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PageIndex(u32);

impl PageIndex {
    #[must_use]
    pub const fn new(index: u32, page_count: PageCount) -> Option<Self> {
        if index < page_count.get() && index < MAX_DOCUMENT_PAGES {
            Some(Self(index))
        } else {
            None
        }
    }

    #[must_use]
    pub const fn checked_new(index: u32) -> Option<Self> {
        if index < MAX_DOCUMENT_PAGES {
            Some(Self(index))
        } else {
            None
        }
    }

    #[must_use]
    pub const fn zero() -> Self {
        Self(0)
    }

    /// Converts a raw 0-based index into a `PageIndex`, returning an error if it exceeds
    /// `MAX_DOCUMENT_PAGES - 1`.
    ///
    /// # Errors
    ///
    /// Returns [`PageIndexError`] if `index >= MAX_DOCUMENT_PAGES`.
    pub const fn try_from_raw(index: u32) -> Result<Self, PageIndexError> {
        if let Some(page) = Self::checked_new(index) {
            Ok(page)
        } else {
            Err(PageIndexError { index })
        }
    }

    /// Creates a `PageIndex` directly from a 0-based index, clamping out-of-bounds values to the
    /// maximum supported page index (`MAX_DOCUMENT_PAGES - 1`).
    ///
    /// Use this only when explicit clamping to the document boundary is intentional.
    /// Prefer [`PageIndex::try_from_raw`] or [`PageIndex::new`] for untrusted inputs.
    #[must_use]
    pub const fn clamped_from_raw(index: u32) -> Self {
        let max_idx = MAX_DOCUMENT_PAGES - 1;
        if index <= max_idx {
            Self(index)
        } else {
            Self(max_idx)
        }
    }

    /// Creates a `PageIndex` directly from a known-valid 0-based index.
    ///
    /// # Panics
    ///
    /// Panics if `index >= MAX_DOCUMENT_PAGES`. For fallible validation, use [`PageIndex::try_from_raw`].
    /// For explicit clamping to the document page limit, use [`PageIndex::clamped_from_raw`].
    #[deprecated(note = "Use try_from_raw, checked_new, or clamped_from_raw in production code")]
    #[must_use]
    pub const fn from_raw(index: u32) -> Self {
        assert!(
            index < MAX_DOCUMENT_PAGES,
            "Page index exceeds maximum supported document pages"
        );
        Self(index)
    }

    #[must_use]
    pub const fn is_within_limit(self) -> bool {
        self.0 < MAX_DOCUMENT_PAGES
    }

    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }

    #[must_use]
    pub const fn as_u32(self) -> u32 {
        self.0
    }

    #[must_use]
    pub fn next(self, page_count: u32) -> Option<Self> {
        let next_idx = self.0.checked_add(1)?;
        if next_idx < page_count && next_idx < MAX_DOCUMENT_PAGES {
            Some(Self(next_idx))
        } else {
            None
        }
    }

    #[must_use]
    pub fn prev(self) -> Option<Self> {
        self.0.checked_sub(1).map(Self)
    }
}

impl fmt::Display for PageIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0.checked_add(1) {
            Some(display_index) => write!(f, "{display_index}"),
            None => write!(f, "{}", self.0),
        }
    }
}

pub(crate) fn deserialize_clamped_page_index<'de, D>(deserializer: D) -> Result<PageIndex, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = u32::deserialize(deserializer)?;
    Ok(PageIndex::clamped_from_raw(raw))
}

impl TryFrom<u32> for PageIndex {
    type Error = PageIndexError;

    fn try_from(index: u32) -> Result<Self, Self::Error> {
        Self::try_from_raw(index)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ZoomFactor(f32);

impl ZoomFactor {
    pub const MIN: f32 = 0.25;
    pub const MAX: f32 = 8.0;
    pub const DEFAULT: f32 = 1.0;
    pub const STEP: f32 = 0.25;

    #[must_use]
    pub fn new(factor: f32) -> Self {
        if factor.is_finite() {
            Self(factor.clamp(Self::MIN, Self::MAX))
        } else {
            Self::default()
        }
    }

    #[must_use]
    pub fn get(self) -> f32 {
        self.0
    }

    #[must_use]
    pub fn factor(self) -> f32 {
        self.0
    }

    #[must_use]
    pub fn zoom_in(self) -> Self {
        let next = if self.0 < 2.0 {
            self.0 + 0.25
        } else if self.0 < 4.0 {
            self.0 + 0.50
        } else {
            self.0 + 1.00
        };
        Self::new(next)
    }

    #[must_use]
    pub fn zoom_out(self) -> Self {
        let next = if self.0 > 4.0 {
            self.0 - 1.00
        } else if self.0 > 2.0 {
            self.0 - 0.50
        } else {
            self.0 - 0.25
        };
        Self::new(next)
    }
}

impl Default for ZoomFactor {
    fn default() -> Self {
        Self(1.0)
    }
}

impl<'de> Deserialize<'de> for ZoomFactor {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(Self::new(f32::deserialize(deserializer)?))
    }
}

/// Error returned when an unsupported angle is converted to [`Rotation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("Invalid rotation angle {degrees}°; supported angles are 0, 90, 180, 270")]
pub struct RotationError {
    pub degrees: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum Rotation {
    #[default]
    Degrees0,
    Degrees90,
    Degrees180,
    Degrees270,
}

impl Rotation {
    /// Attempts to convert an angle in degrees (0, 90, 180, 270) to [`Rotation`].
    #[must_use]
    pub const fn from_degrees(degrees: u32) -> Option<Self> {
        match degrees {
            0 => Some(Self::Degrees0),
            90 => Some(Self::Degrees90),
            180 => Some(Self::Degrees180),
            270 => Some(Self::Degrees270),
            _ => None,
        }
    }

    #[must_use]
    pub const fn degrees(self) -> u32 {
        match self {
            Self::Degrees0 => 0,
            Self::Degrees90 => 90,
            Self::Degrees180 => 180,
            Self::Degrees270 => 270,
        }
    }

    #[must_use]
    pub const fn rotate_cw(self) -> Self {
        match self {
            Self::Degrees0 => Self::Degrees90,
            Self::Degrees90 => Self::Degrees180,
            Self::Degrees180 => Self::Degrees270,
            Self::Degrees270 => Self::Degrees0,
        }
    }

    #[must_use]
    pub const fn rotate_ccw(self) -> Self {
        match self {
            Self::Degrees0 => Self::Degrees270,
            Self::Degrees90 => Self::Degrees0,
            Self::Degrees180 => Self::Degrees90,
            Self::Degrees270 => Self::Degrees180,
        }
    }
}

impl TryFrom<u32> for Rotation {
    type Error = RotationError;

    fn try_from(degrees: u32) -> Result<Self, Self::Error> {
        Self::from_degrees(degrees).ok_or(RotationError { degrees })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RenderDimensions {
    width: u32,
    height: u32,
}

impl RenderDimensions {
    pub const ONE: Self = Self {
        width: 1,
        height: 1,
    };

    #[must_use]
    pub const fn new(width: u32, height: u32) -> Option<Self> {
        if width > 0 && height > 0 {
            Some(Self { width, height })
        } else {
            None
        }
    }

    #[must_use]
    pub const fn width(self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(self) -> u32 {
        self.height
    }

    #[must_use]
    pub fn estimated_bytes(self) -> Option<usize> {
        let pixels = (self.width as usize).checked_mul(self.height as usize)?;
        pixels.checked_mul(4)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryBudget(usize);

impl MemoryBudget {
    pub const DEFAULT_BYTES: usize = 96 * 1024 * 1024; // 96 MB

    #[must_use]
    pub const fn new(bytes: usize) -> Self {
        Self(bytes)
    }

    #[must_use]
    pub const fn get(self) -> usize {
        self.0
    }
}

impl Default for MemoryBudget {
    fn default() -> Self {
        Self(Self::DEFAULT_BYTES)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct DocumentId(NonZeroU64);

impl DocumentId {
    #[must_use]
    pub const fn new(id: u64) -> Option<Self> {
        match NonZeroU64::new(id) {
            Some(non_zero) => Some(Self(non_zero)),
            None => None,
        }
    }

    #[must_use]
    pub const fn from_non_zero(id: NonZeroU64) -> Self {
        Self(id)
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RequestId(NonZeroU64);

impl RequestId {
    #[must_use]
    pub const fn new(id: u64) -> Option<Self> {
        match NonZeroU64::new(id) {
            Some(non_zero) => Some(Self(non_zero)),
            None => None,
        }
    }

    #[must_use]
    pub const fn from_non_zero(id: NonZeroU64) -> Self {
        Self(id)
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TabId(NonZeroU64);

impl TabId {
    #[must_use]
    pub const fn new(id: u64) -> Option<Self> {
        match NonZeroU64::new(id) {
            Some(non_zero) => Some(Self(non_zero)),
            None => None,
        }
    }

    #[must_use]
    pub const fn from_non_zero(id: NonZeroU64) -> Self {
        Self(id)
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0.get()
    }

    /// Converts this `TabId` into a positive `i32` suitable for Slint UI models,
    /// returning `None` if the value exceeds `i32::MAX`.
    #[must_use]
    pub fn to_slint_id(self) -> Option<i32> {
        i32::try_from(self.0.get()).ok()
    }

    /// Reconstructs a `TabId` from a Slint `i32` identifier, rejecting zero or negative values.
    #[must_use]
    pub fn from_slint_id(slint_id: i32) -> Option<Self> {
        if slint_id <= 0 {
            return None;
        }
        u64::try_from(slint_id).ok().and_then(Self::new)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ViewingMode {
    SinglePage,
    #[default]
    ContinuousVertical,
    TwoPageSpread,
    BookMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ReadingDirection {
    #[default]
    LeftToRight,
    RightToLeft,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub enum ZoomMode {
    FitPage,
    #[default]
    FitWidth,
    ActualSize,
    Custom(ZoomFactor),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WindowMode {
    #[default]
    Normal,
    FullScreen,
    Presentation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SidebarTab {
    #[default]
    Thumbnails,
    Outline,
    Bookmarks,
}

impl SidebarTab {
    #[must_use]
    pub const fn from_slint_index(index: i32) -> Option<Self> {
        match index {
            0 => Some(Self::Thumbnails),
            1 => Some(Self::Outline),
            2 => Some(Self::Bookmarks),
            _ => None,
        }
    }

    #[must_use]
    pub const fn to_slint_index(self) -> i32 {
        match self {
            Self::Thumbnails => 0,
            Self::Outline => 1,
            Self::Bookmarks => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TextPosition {
    pub page: PageIndex,
    pub char_index: u32,
}

impl TextPosition {
    #[must_use]
    pub fn new(page: PageIndex, char_index: u32) -> Self {
        Self { page, char_index }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextSelection {
    pub anchor: TextPosition,
    pub focus: TextPosition,
}

impl TextSelection {
    #[must_use]
    pub fn new(anchor: TextPosition, focus: TextPosition) -> Self {
        Self { anchor, focus }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.anchor == self.focus
    }

    #[must_use]
    pub fn start_and_end(&self) -> (TextPosition, TextPosition) {
        if self.anchor <= self.focus {
            (self.anchor, self.focus)
        } else {
            (self.focus, self.anchor)
        }
    }

    #[must_use]
    pub fn range_for_page(&self, page: PageIndex) -> Option<(u32, u32)> {
        let (start, end) = self.start_and_end();
        if page < start.page || page > end.page {
            return None;
        }

        let start_idx = if page == start.page {
            start.char_index
        } else {
            0
        };
        let end_idx = if page == end.page {
            end.char_index
        } else {
            u32::MAX
        };

        if start_idx <= end_idx {
            Some((start_idx, end_idx))
        } else {
            Some((end_idx, start_idx))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GlyphRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub ch: char,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LinkTarget {
    Url(String),
    Page(PageIndex),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageLink {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub target: LinkTarget,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageTextGeometry {
    pub page_index: PageIndex,
    pub glyphs: Vec<GlyphRect>,
    #[serde(default)]
    pub links: Vec<PageLink>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum InkColor {
    #[default]
    Black,
    Red,
    Blue,
    Yellow,
}

impl InkColor {
    #[must_use]
    pub const fn rgba(self) -> (u8, u8, u8, u8) {
        match self {
            Self::Black => (20, 20, 20, 255),
            Self::Red => (220, 38, 38, 255),
            Self::Blue => (37, 99, 235, 255),
            Self::Yellow => (250, 204, 21, 140),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InkStroke {
    pub page: PageIndex,
    /// Normalized page coordinates in `[0.0, 1.0]` (top-left origin `(x_norm, y_norm)`).
    pub points: Vec<(f32, f32)>,
    pub color: InkColor,
    pub width_pts: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HighlightQuad {
    pub page: PageIndex,
    /// Normalized top-left origin `(x_norm, y_norm, w_norm, h_norm)` in `[0.0, 1.0]`.
    pub x_norm: f32,
    pub y_norm: f32,
    pub w_norm: f32,
    pub h_norm: f32,
}

/// Normalized 2D coordinate within `[0.0, 1.0]`.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NormalizedPoint {
    pub x: f32,
    pub y: f32,
}

impl NormalizedPoint {
    #[must_use]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    #[must_use]
    pub fn clamped(x: f32, y: f32) -> Self {
        Self {
            x: x.clamp(0.0, 1.0),
            y: y.clamp(0.0, 1.0),
        }
    }

    #[must_use]
    pub const fn as_tuple(self) -> (f32, f32) {
        (self.x, self.y)
    }
}

mod arc_bytes_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::sync::Arc;

    pub fn serialize<S>(bytes: &Arc<[u8]>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        bytes.as_ref().serialize(serializer)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Arc<[u8]>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let vec = Vec::<u8>::deserialize(deserializer)?;
        Ok(Arc::from(vec))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SignaturePayload {
    /// Normalized points in `[0.0, 1.0]` within the signature stamp box.
    Drawn(Vec<Vec<NormalizedPoint>>),
    /// Raw RGBA pixels + dimensions.
    Image {
        width: u32,
        height: u32,
        #[serde(with = "arc_bytes_serde")]
        rgba: Arc<[u8]>,
    },
}

const fn default_signature_stroke_width() -> f32 {
    2.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SignatureStamp {
    pub page: PageIndex,
    /// Normalized top-left origin box `(x_norm, y_norm, w_norm, h_norm)` in `[0.0, 1.0]`.
    pub x_norm: f32,
    pub y_norm: f32,
    pub w_norm: f32,
    pub h_norm: f32,
    pub payload: SignaturePayload,
    #[serde(default = "default_signature_stroke_width")]
    pub stroke_width: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AnnotationSaveMode {
    #[default]
    Native,
    Flatten,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FreeTextAnnotation {
    pub id: uuid::Uuid,
    #[serde(deserialize_with = "deserialize_clamped_page_index")]
    pub page_index: PageIndex,
    pub x: f32,
    pub y: f32,
    pub text: String,
    pub font_size: f32,
    pub color_rgba: [u8; 4],
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PageCropRect {
    #[serde(deserialize_with = "deserialize_clamped_page_index")]
    pub page_index: PageIndex,
    pub left: f32,
    pub bottom: f32,
    pub right: f32,
    pub top: f32,
}

/// Quality/size trade-off preset for hybrid vector-preserving PDF compression.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CompressionMode {
    /// Light downsampling (220 DPI) and high-quality JPEG (85%).
    LosslessLight,
    /// Balanced downsampling (150 DPI) and medium-high JPEG (75%).
    #[default]
    Balanced,
    /// Aggressive downsampling (110 DPI) and compact JPEG (60%).
    Maximum,
}

impl CompressionMode {
    /// Target raster image DPI above which embedded images are downsampled.
    #[must_use]
    pub const fn target_dpi(self) -> u16 {
        match self {
            Self::LosslessLight => 220,
            Self::Balanced => 150,
            Self::Maximum => 110,
        }
    }

    /// Baseline JPEG quality (1-100) applied to recompressed raster images.
    #[must_use]
    pub const fn jpeg_quality(self) -> u8 {
        match self {
            Self::LosslessLight => 85,
            Self::Balanced => 75,
            Self::Maximum => 60,
        }
    }

    /// Converts a Slint UI segment index (`0..=2`) to [`CompressionMode`].
    #[must_use]
    pub const fn from_slint_index(index: i32) -> Option<Self> {
        match index {
            0 => Some(Self::LosslessLight),
            1 => Some(Self::Balanced),
            2 => Some(Self::Maximum),
            _ => None,
        }
    }

    /// Converts this [`CompressionMode`] to a Slint UI segment index (`0..=2`).
    #[must_use]
    pub const fn to_slint_index(self) -> i32 {
        match self {
            Self::LosslessLight => 0,
            Self::Balanced => 1,
            Self::Maximum => 2,
        }
    }
}

/// Byte-size and savings summary returned after compressing a PDF document.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CompressionReport {
    pub original_bytes: u64,
    pub compressed_bytes: u64,
    pub saved_percent: f32,
}

impl CompressionReport {
    /// Builds a [`CompressionReport`] from pre- and post-compression file sizes.
    #[must_use]
    pub fn from_sizes(original_bytes: u64, compressed_bytes: u64) -> Self {
        let saved_percent = if original_bytes == 0 || compressed_bytes >= original_bytes {
            0.0
        } else {
            let saved = u128::from(original_bytes - compressed_bytes);
            let orig = u128::from(original_bytes);
            let basis_points = (saved.saturating_mul(10_000).saturating_add(orig / 2)) / orig;
            f32::from(u16::try_from(basis_points).unwrap_or(10_000)) / 100.0
        };
        Self {
            original_bytes,
            compressed_bytes,
            saved_percent,
        }
    }

    /// Returns the number of bytes saved (`0` if output did not shrink).
    #[must_use]
    pub const fn saved_bytes(self) -> u64 {
        self.original_bytes.saturating_sub(self.compressed_bytes)
    }
}

/// A read-only representation of an annotation loaded from a PDF document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AnnotationRecord {
    Highlight {
        page: PageIndex,
        quads: Vec<HighlightQuad>,
        contents: Option<String>,
    },
    Underline {
        page: PageIndex,
        quads: Vec<HighlightQuad>,
        contents: Option<String>,
    },
    FreeText {
        page: PageIndex,
        rect: PageCropRect,
        text: String,
    },
    Stamp {
        page: PageIndex,
        rect: PageCropRect,
    },
    Unknown {
        page: PageIndex,
        raw_type: String,
    },
}

impl AnnotationRecord {
    #[must_use]
    pub const fn page(&self) -> PageIndex {
        match self {
            Self::Highlight { page, .. }
            | Self::Underline { page, .. }
            | Self::FreeText { page, .. }
            | Self::Stamp { page, .. }
            | Self::Unknown { page, .. } => *page,
        }
    }
}

/// The type of an interactive form field in a PDF document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FormFieldType {
    Text,
    Checkbox,
    RadioButton,
    ComboBox,
    ListBox,
    Signature,
    Unknown(String),
}

/// A representation of a form field loaded from or modified in a PDF document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FormFieldRecord {
    pub name: String,
    pub field_type: FormFieldType,
    pub page_index: PageIndex,
    pub bounds: PageCropRect,
    pub value: Option<String>,
    pub is_read_only: bool,
    #[serde(default)]
    pub options: Vec<String>,
}

impl FormFieldRecord {
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        field_type: FormFieldType,
        page_index: PageIndex,
        bounds: PageCropRect,
        value: Option<String>,
        is_read_only: bool,
    ) -> Self {
        Self {
            name: name.into(),
            field_type,
            page_index,
            bounds,
            value,
            is_read_only,
            options: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_options(mut self, options: Vec<String>) -> Self {
        self.options = options;
        self
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OutlineNode {
    pub title: String,
    pub page_index: Option<u32>,
    pub children: Vec<OutlineNode>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DocumentAnnotations {
    pub strokes: Vec<InkStroke>,
    pub highlights: Vec<HighlightQuad>,
    pub signatures: Vec<SignatureStamp>,
    #[serde(default)]
    pub free_texts: Vec<FreeTextAnnotation>,
}

impl DocumentAnnotations {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.strokes.is_empty()
            && self.highlights.is_empty()
            && self.signatures.is_empty()
            && self.free_texts.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct AnnotationHistory {
    pub undo_stack: Vec<DocumentAnnotations>,
    pub redo_stack: Vec<DocumentAnnotations>,
}

impl AnnotationHistory {
    pub const MAX_STACK_SIZE: usize = 50;

    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_snapshot(&mut self, current: DocumentAnnotations) {
        self.redo_stack.clear();
        self.undo_stack.push(current);
        if self.undo_stack.len() > Self::MAX_STACK_SIZE {
            let excess = self.undo_stack.len() - Self::MAX_STACK_SIZE;
            self.undo_stack.drain(0..excess);
        }
    }

    pub fn undo(&mut self, current: DocumentAnnotations) -> Option<DocumentAnnotations> {
        let previous = self.undo_stack.pop()?;
        self.redo_stack.push(current);
        Some(previous)
    }

    pub fn redo(&mut self, current: DocumentAnnotations) -> Option<DocumentAnnotations> {
        let next = self.redo_stack.pop()?;
        self.undo_stack.push(current);
        Some(next)
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn push_action(&mut self, _action: AnnotationAction, before: DocumentAnnotations) {
        self.push_snapshot(before);
    }
}

/// A delta action representing a discrete modification to document annotations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AnnotationAction {
    AddStroke(InkStroke),
    AddHighlight(HighlightQuad),
    AddSignature(SignatureStamp),
    AddFreeText(FreeTextAnnotation),
    RemoveFreeText(uuid::Uuid),
    SetSnapshot(DocumentAnnotations),
}

impl AnnotationAction {
    pub fn apply(&self, annotations: &mut DocumentAnnotations) {
        match self {
            Self::AddStroke(stroke) => annotations.strokes.push(stroke.clone()),
            Self::AddHighlight(quad) => annotations.highlights.push(quad.clone()),
            Self::AddSignature(sig) => annotations.signatures.push(sig.clone()),
            Self::AddFreeText(ft) => annotations.free_texts.push(ft.clone()),
            Self::RemoveFreeText(id) => annotations.free_texts.retain(|f| f.id != *id),
            Self::SetSnapshot(snapshot) => *annotations = snapshot.clone(),
        }
    }
}

/// Smooths a polyline using quadratic Bézier curve interpolation through midpoints.
#[must_use]
pub fn smooth_ink_points(points: &[(f32, f32)]) -> Vec<(f32, f32)> {
    const SUBDIVISIONS: usize = 4;
    if points.len() < 3 {
        return points.to_vec();
    }

    let n = points.len();
    let mut smoothed = Vec::with_capacity(1 + n * SUBDIVISIONS);
    let p0 = points[0];
    smoothed.push(p0);

    let mut midpoints = Vec::with_capacity(n - 1);
    for i in 0..(n - 1) {
        let p_curr = points[i];
        let p_next = points[i + 1];
        midpoints.push((
            f32::midpoint(p_curr.0, p_next.0),
            f32::midpoint(p_curr.1, p_next.1),
        ));
    }

    let mut curr = p0;
    for (i, &mid) in midpoints.iter().enumerate() {
        let ctrl = points[i];
        for step in 1..=SUBDIVISIONS {
            #[allow(clippy::cast_precision_loss)]
            let t = step as f32 / SUBDIVISIONS as f32;
            let one_minus_t = 1.0 - t;
            let x =
                one_minus_t * one_minus_t * curr.0 + 2.0 * one_minus_t * t * ctrl.0 + t * t * mid.0;
            let y =
                one_minus_t * one_minus_t * curr.1 + 2.0 * one_minus_t * t * ctrl.1 + t * t * mid.1;
            smoothed.push((x, y));
        }
        curr = mid;
    }

    let p_last = points[n - 1];
    for step in 1..=SUBDIVISIONS {
        #[allow(clippy::cast_precision_loss)]
        let t = step as f32 / SUBDIVISIONS as f32;
        let one_minus_t = 1.0 - t;
        let x = one_minus_t * one_minus_t * curr.0
            + 2.0 * one_minus_t * t * p_last.0
            + t * t * p_last.0;
        let y = one_minus_t * one_minus_t * curr.1
            + 2.0 * one_minus_t * t * p_last.1
            + t * t * p_last.1;
        smoothed.push((x, y));
    }

    smoothed
}

#[inline]
fn polyline_length(pts: &[(f32, f32)]) -> f32 {
    if pts.len() < 2 {
        return 0.0;
    }
    pts.windows(2)
        .map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1))
        .sum()
}

type Segment2D = ((f32, f32), (f32, f32));

enum SegmentEllipseHit {
    Disjoint,
    FullyInside,
    Clipped { u1: f32, u2: f32 },
}

#[inline]
fn point_in_ellipse(p: (f32, f32), ex: f32, ey: f32, rx: f32, ry: f32) -> bool {
    let nx = (p.0 - ex) / rx;
    let ny = (p.1 - ey) / ry;
    nx * nx + ny * ny <= 1.0
}

fn segment_ellipse_intersection(
    a: (f32, f32),
    b: (f32, f32),
    ex: f32,
    ey: f32,
    rx: f32,
    ry: f32,
) -> SegmentEllipseHit {
    let a_prime = ((a.0 - ex) / rx, (a.1 - ey) / ry);
    let b_prime = ((b.0 - ex) / rx, (b.1 - ey) / ry);
    let v = (b_prime.0 - a_prime.0, b_prime.1 - a_prime.1);
    let w = a_prime;

    let a_quad = v.0 * v.0 + v.1 * v.1;
    let b_quad = 2.0 * (v.0 * w.0 + v.1 * w.1);
    let c_quad = w.0 * w.0 + w.1 * w.1 - 1.0;

    if a_quad < 1e-12 {
        return if c_quad <= 0.0 {
            SegmentEllipseHit::FullyInside
        } else {
            SegmentEllipseHit::Disjoint
        };
    }

    let delta = b_quad * b_quad - 4.0 * a_quad * c_quad;
    if delta <= 0.0 {
        return SegmentEllipseHit::Disjoint;
    }

    let sqrt_delta = delta.sqrt();
    let u1 = (-b_quad - sqrt_delta) / (2.0 * a_quad);
    let u2 = (-b_quad + sqrt_delta) / (2.0 * a_quad);

    if u2 <= 0.0 || u1 >= 1.0 {
        SegmentEllipseHit::Disjoint
    } else {
        SegmentEllipseHit::Clipped { u1, u2 }
    }
}

fn clip_segment_against_ellipse(
    a: (f32, f32),
    b: (f32, f32),
    ex: f32,
    ey: f32,
    rx: f32,
    ry: f32,
) -> (Vec<Segment2D>, bool) {
    match segment_ellipse_intersection(a, b, ex, ey, rx, ry) {
        SegmentEllipseHit::Disjoint => (vec![(a, b)], false),
        SegmentEllipseHit::FullyInside => (Vec::new(), true),
        SegmentEllipseHit::Clipped { u1, u2 } => {
            let mut surviving = Vec::with_capacity(2);

            if u1 > 0.0 {
                let prefix_ratio = u1.min(1.0);
                let prefix_point = (
                    a.0 + prefix_ratio * (b.0 - a.0),
                    a.1 + prefix_ratio * (b.1 - a.1),
                );
                surviving.push((a, prefix_point));
            }

            if u2 < 1.0 {
                let suffix_ratio = u2.max(0.0);
                let suffix_point = (
                    a.0 + suffix_ratio * (b.0 - a.0),
                    a.1 + suffix_ratio * (b.1 - a.1),
                );
                surviving.push((suffix_point, b));
            }

            (surviving, true)
        }
    }
}

fn stroke_intersects_eraser_at_point(
    stroke: &InkStroke,
    ex: f32,
    ey: f32,
    rx: f32,
    ry: f32,
) -> bool {
    match stroke.points.as_slice() {
        [] => true,
        [p] => point_in_ellipse(*p, ex, ey, rx, ry),
        points => {
            points.windows(2).any(|window| {
                let [a, b] = window else {
                    return false;
                };
                !matches!(
                    segment_ellipse_intersection(*a, *b, ex, ey, rx, ry),
                    SegmentEllipseHit::Disjoint
                )
            }) || polyline_length(points) < 1e-4
        }
    }
}

fn clip_stroke_at_point(
    stroke: &InkStroke,
    ex: f32,
    ey: f32,
    rx: f32,
    ry: f32,
) -> (Vec<Vec<(f32, f32)>>, bool) {
    let mut sub_strokes = Vec::new();
    let mut current_polyline: Vec<(f32, f32)> = Vec::new();
    let mut stroke_modified = false;

    for window in stroke.points.windows(2) {
        let [a, b] = window else {
            continue;
        };
        let (surviving, modified) = clip_segment_against_ellipse(*a, *b, ex, ey, rx, ry);
        if modified {
            stroke_modified = true;
        }

        match surviving.as_slice() {
            [] => {
                if !current_polyline.is_empty() {
                    sub_strokes.push(std::mem::take(&mut current_polyline));
                }
            }
            &[(start_pt, end_pt)] => {
                if let Some(&last) = current_polyline.last() {
                    if (start_pt.0 - last.0).hypot(start_pt.1 - last.1) < 1e-5 {
                        current_polyline.push(end_pt);
                    } else {
                        sub_strokes.push(std::mem::take(&mut current_polyline));
                        current_polyline.push(start_pt);
                        current_polyline.push(end_pt);
                    }
                } else {
                    current_polyline.push(start_pt);
                    current_polyline.push(end_pt);
                }
            }
            &[(part1_start, part1_end), (part2_start, part2_end), ..] => {
                if let Some(&last) = current_polyline.last() {
                    if (part1_start.0 - last.0).hypot(part1_start.1 - last.1) < 1e-5 {
                        current_polyline.push(part1_end);
                    } else {
                        sub_strokes.push(std::mem::take(&mut current_polyline));
                        current_polyline.push(part1_start);
                        current_polyline.push(part1_end);
                    }
                } else {
                    current_polyline.push(part1_start);
                    current_polyline.push(part1_end);
                }
                sub_strokes.push(std::mem::take(&mut current_polyline));
                current_polyline.push(part2_start);
                current_polyline.push(part2_end);
            }
        }
    }

    if !current_polyline.is_empty() {
        sub_strokes.push(current_polyline);
    }

    (sub_strokes, stroke_modified)
}

const MAX_ERASE_STEPS: usize = 2_048;

#[derive(Debug, Clone, Copy)]
struct EraserSweep {
    from_pt: (f32, f32),
    dx: f32,
    dy: f32,
    steps: usize,
    radius_x: f32,
    radius_y: f32,
}

impl EraserSweep {
    fn new(from_pt: (f32, f32), to_pt: (f32, f32), radius_x: f32, radius_y: f32) -> Option<Self> {
        if !radius_x.is_finite()
            || !radius_y.is_finite()
            || radius_x <= 0.0
            || radius_y <= 0.0
            || !from_pt.0.is_finite()
            || !from_pt.1.is_finite()
            || !to_pt.0.is_finite()
            || !to_pt.1.is_finite()
        {
            return None;
        }

        let dx = to_pt.0 - from_pt.0;
        let dy = to_pt.1 - from_pt.1;
        let total_dist = dx.hypot(dy);
        if !total_dist.is_finite() {
            return None;
        }
        let min_r = radius_x.min(radius_y);
        let step_dist = (0.5 * min_r).max(1e-5);
        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss
        )]
        let steps = ((total_dist / step_dist).ceil() as usize).clamp(1, MAX_ERASE_STEPS);
        Some(Self {
            from_pt,
            dx,
            dy,
            steps,
            radius_x,
            radius_y,
        })
    }

    fn point_at(self, step: usize) -> (f32, f32) {
        #[allow(clippy::cast_precision_loss)]
        let t = step as f32 / self.steps as f32;
        (self.from_pt.0 + t * self.dx, self.from_pt.1 + t * self.dy)
    }
}

/// Returns `true` if [`erase_ink_strokes_along_segment`] with the same parameters would modify,
/// split, or delete at least one ink stroke on `page`, without mutating or cloning `strokes`.
#[must_use]
pub fn would_erase_ink_stroke(
    strokes: &[InkStroke],
    page: PageIndex,
    from_pt: (f32, f32),
    to_pt: (f32, f32),
    radius_x: f32,
    radius_y: f32,
) -> bool {
    if strokes.is_empty() {
        return false;
    }
    let Some(sweep) = EraserSweep::new(from_pt, to_pt, radius_x, radius_y) else {
        return false;
    };

    strokes
        .iter()
        .filter(|stroke| stroke.page == page)
        .any(|stroke| {
            (0..=sweep.steps).any(|s| {
                let (ex, ey) = sweep.point_at(s);
                stroke_intersects_eraser_at_point(stroke, ex, ey, sweep.radius_x, sweep.radius_y)
            })
        })
}

/// Erases ink strokes along the line segment from `from_pt` to `to_pt` using an elliptical eraser footprint.
///
/// Returns `true` if any stroke was modified, split, or deleted.
pub fn erase_ink_strokes_along_segment(
    strokes: &mut Vec<InkStroke>,
    page: PageIndex,
    from_pt: (f32, f32),
    to_pt: (f32, f32),
    radius_x: f32,
    radius_y: f32,
) -> bool {
    if strokes.is_empty() {
        return false;
    }
    let Some(sweep) = EraserSweep::new(from_pt, to_pt, radius_x, radius_y) else {
        return false;
    };

    let mut any_modified = false;

    for s in 0..=sweep.steps {
        let (ex, ey) = sweep.point_at(s);

        let mut next_strokes = Vec::with_capacity(strokes.len());
        for stroke in strokes.drain(..) {
            if stroke.page != page {
                next_strokes.push(stroke);
                continue;
            }

            if stroke.points.is_empty() {
                any_modified = true;
                continue;
            }

            if let [p] = stroke.points.as_slice() {
                if point_in_ellipse(*p, ex, ey, sweep.radius_x, sweep.radius_y) {
                    any_modified = true;
                } else {
                    next_strokes.push(stroke);
                }
                continue;
            }

            let (cut_pieces, modified) =
                clip_stroke_at_point(&stroke, ex, ey, sweep.radius_x, sweep.radius_y);
            if modified {
                any_modified = true;
            }
            for piece in cut_pieces {
                if polyline_length(&piece) >= 1e-4 {
                    next_strokes.push(InkStroke {
                        page: stroke.page,
                        points: piece,
                        color: stroke.color,
                        width_pts: stroke.width_pts,
                    });
                } else {
                    any_modified = true;
                }
            }
        }
        *strokes = next_strokes;
    }

    any_modified
}

#[cfg(test)]
#[allow(deprecated)]
mod tests {
    use super::*;

    #[test]
    fn zoom_factor_normalizes_non_finite_values() {
        assert_eq!(ZoomFactor::new(f32::NAN), ZoomFactor::default());
        assert_eq!(ZoomFactor::new(f32::INFINITY), ZoomFactor::default());
    }

    #[test]
    fn zoom_factor_uses_fixed_steps_and_bounds() {
        assert_eq!(ZoomFactor::new(0.25).zoom_out(), ZoomFactor::new(0.25));
        assert_eq!(ZoomFactor::new(0.25).zoom_in(), ZoomFactor::new(0.5));
        assert_eq!(ZoomFactor::new(1.75).zoom_in(), ZoomFactor::new(2.0));
        assert_eq!(ZoomFactor::new(2.0).zoom_in(), ZoomFactor::new(2.5));
        assert_eq!(ZoomFactor::new(3.5).zoom_in(), ZoomFactor::new(4.0));
        assert_eq!(ZoomFactor::new(4.0).zoom_in(), ZoomFactor::new(5.0));
        assert_eq!(ZoomFactor::new(7.0).zoom_in(), ZoomFactor::new(8.0));
        assert_eq!(ZoomFactor::new(8.0).zoom_in(), ZoomFactor::new(8.0));
        assert_eq!(ZoomFactor::new(8.0).zoom_out(), ZoomFactor::new(7.0));
        assert_eq!(ZoomFactor::new(4.5).zoom_out(), ZoomFactor::new(3.5));
        assert_eq!(ZoomFactor::new(4.0).zoom_out(), ZoomFactor::new(3.5));
        assert_eq!(ZoomFactor::new(2.5).zoom_out(), ZoomFactor::new(2.0));
        assert_eq!(ZoomFactor::new(2.0).zoom_out(), ZoomFactor::new(1.75));
    }

    #[test]
    fn persisted_zoom_values_remain_deserializable() {
        let zoom = ZoomFactor::deserialize(serde::de::value::F32Deserializer::<
            serde::de::value::Error,
        >::new(10.0))
        .expect("valid persisted zoom");

        assert_eq!(zoom, ZoomFactor::new(8.0));
    }

    #[test]
    fn page_index_next_and_prev() {
        let page = PageIndex::from_raw(2);
        assert_eq!(page.next(5), Some(PageIndex::from_raw(3)));
        assert_eq!(page.next(3), None);
        assert_eq!(page.prev(), Some(PageIndex::from_raw(1)));

        let first = PageIndex::from_raw(0);
        assert_eq!(first.prev(), None);
    }

    #[test]
    fn page_index_checked_new_and_from_raw_enforce_document_page_limit() {
        assert_eq!(PageIndex::checked_new(0).map(PageIndex::get), Some(0));
        assert_eq!(
            PageIndex::checked_new(MAX_DOCUMENT_PAGES - 1).map(PageIndex::get),
            Some(MAX_DOCUMENT_PAGES - 1)
        );
        assert!(PageIndex::checked_new(MAX_DOCUMENT_PAGES).is_none());
        assert!(PageIndex::checked_new(u32::MAX).is_none());

        let clamped = PageIndex::clamped_from_raw(MAX_DOCUMENT_PAGES + 50);
        assert_eq!(clamped.get(), MAX_DOCUMENT_PAGES - 1);
        assert!(clamped.is_within_limit());
        assert!(clamped.next(MAX_DOCUMENT_PAGES + 100).is_none());

        let large_count = PageCount::new(MAX_DOCUMENT_PAGES + 10).unwrap();
        assert!(PageIndex::new(MAX_DOCUMENT_PAGES, large_count).is_none());
        assert_eq!(
            PageIndex::new(MAX_DOCUMENT_PAGES - 1, large_count).map(PageIndex::get),
            Some(MAX_DOCUMENT_PAGES - 1)
        );
    }

    #[test]
    fn page_index_try_from_raw_and_try_from_return_error_on_out_of_bounds() {
        assert_eq!(PageIndex::try_from(0u32), Ok(PageIndex::zero()));
        assert_eq!(
            PageIndex::try_from(MAX_DOCUMENT_PAGES - 1),
            Ok(PageIndex::clamped_from_raw(MAX_DOCUMENT_PAGES - 1))
        );
        assert_eq!(
            PageIndex::try_from(MAX_DOCUMENT_PAGES),
            Err(PageIndexError {
                index: MAX_DOCUMENT_PAGES
            })
        );
        assert_eq!(
            PageIndex::try_from(MAX_DOCUMENT_PAGES + 50),
            Err(PageIndexError {
                index: MAX_DOCUMENT_PAGES + 50
            })
        );
        assert_eq!(
            PageIndex::try_from_raw(MAX_DOCUMENT_PAGES + 50),
            Err(PageIndexError {
                index: MAX_DOCUMENT_PAGES + 50
            })
        );
        assert_eq!(
            PageIndex::try_from(u32::MAX),
            Err(PageIndexError { index: u32::MAX })
        );
    }

    #[test]
    #[should_panic(expected = "Page index exceeds maximum supported document pages")]
    fn page_index_from_raw_panics_on_out_of_bounds() {
        let _ = PageIndex::from_raw(MAX_DOCUMENT_PAGES + 50);
    }

    #[test]
    fn rotation_try_from_and_from_degrees() {
        assert_eq!(Rotation::try_from(0u32), Ok(Rotation::Degrees0));
        assert_eq!(Rotation::try_from(90u32), Ok(Rotation::Degrees90));
        assert_eq!(Rotation::try_from(180u32), Ok(Rotation::Degrees180));
        assert_eq!(Rotation::try_from(270u32), Ok(Rotation::Degrees270));
        assert_eq!(
            Rotation::try_from(45u32),
            Err(RotationError { degrees: 45 })
        );
        assert_eq!(
            Rotation::try_from(360u32),
            Err(RotationError { degrees: 360 })
        );

        assert_eq!(Rotation::from_degrees(0), Some(Rotation::Degrees0));
        assert_eq!(Rotation::from_degrees(90), Some(Rotation::Degrees90));
        assert_eq!(Rotation::from_degrees(180), Some(Rotation::Degrees180));
        assert_eq!(Rotation::from_degrees(270), Some(Rotation::Degrees270));
        assert_eq!(Rotation::from_degrees(45), None);
    }

    #[test]
    fn tab_id_slint_conversions_prevent_truncation_and_invalid_ids() {
        assert!(TabId::new(0).is_none());
        let valid = TabId::new(42).expect("non-zero tab id");
        assert_eq!(valid.get(), 42);
        assert_eq!(valid.to_slint_id(), Some(42));
        assert_eq!(TabId::from_slint_id(42), Some(valid));

        let max_slint = TabId::new(i32::MAX as u64).unwrap();
        assert_eq!(max_slint.to_slint_id(), Some(i32::MAX));
        assert_eq!(TabId::from_slint_id(i32::MAX), Some(max_slint));

        let overflow = TabId::new((i32::MAX as u64) + 1).unwrap();
        assert_eq!(overflow.to_slint_id(), None);

        assert_eq!(TabId::from_slint_id(0), None);
        assert_eq!(TabId::from_slint_id(-1), None);
        assert_eq!(TabId::from_slint_id(i32::MIN), None);

        let nz = NonZeroU64::new(7).unwrap();
        assert_eq!(TabId::from_non_zero(nz).get(), 7);
    }

    #[test]
    fn sidebar_tab_slint_index_round_trips_and_rejects_invalid() {
        assert_eq!(
            SidebarTab::from_slint_index(0),
            Some(SidebarTab::Thumbnails)
        );
        assert_eq!(SidebarTab::from_slint_index(1), Some(SidebarTab::Outline));
        assert_eq!(SidebarTab::from_slint_index(2), Some(SidebarTab::Bookmarks));
        assert_eq!(SidebarTab::from_slint_index(-1), None);
        assert_eq!(SidebarTab::from_slint_index(3), None);

        assert_eq!(SidebarTab::Thumbnails.to_slint_index(), 0);
        assert_eq!(SidebarTab::Outline.to_slint_index(), 1);
        assert_eq!(SidebarTab::Bookmarks.to_slint_index(), 2);
    }

    #[test]
    fn rotation_ccw_cycles_correctly() {
        assert_eq!(Rotation::Degrees0.rotate_ccw(), Rotation::Degrees270);
        assert_eq!(Rotation::Degrees90.rotate_ccw(), Rotation::Degrees0);
        assert_eq!(Rotation::Degrees180.rotate_ccw(), Rotation::Degrees90);
        assert_eq!(Rotation::Degrees270.rotate_ccw(), Rotation::Degrees180);
    }

    #[test]
    fn document_annotations_is_empty_and_ink_rgba() {
        let mut annotations = DocumentAnnotations::default();
        assert!(annotations.is_empty());
        assert_eq!(InkColor::Black.rgba(), (20, 20, 20, 255));
        assert_eq!(InkColor::Red.rgba(), (220, 38, 38, 255));
        assert_eq!(InkColor::Blue.rgba(), (37, 99, 235, 255));
        assert_eq!(InkColor::Yellow.rgba(), (250, 204, 21, 140));

        annotations.highlights.push(HighlightQuad {
            page: PageIndex::zero(),
            x_norm: 0.1,
            y_norm: 0.2,
            w_norm: 0.3,
            h_norm: 0.05,
        });
        assert!(!annotations.is_empty());
    }

    #[test]
    fn smooth_ink_points_short_inputs_returned_as_is() {
        assert_eq!(smooth_ink_points(&[]), Vec::<(f32, f32)>::new());
        assert_eq!(smooth_ink_points(&[(1.0, 2.0)]), vec![(1.0, 2.0)]);
        assert_eq!(
            smooth_ink_points(&[(1.0, 2.0), (3.0, 4.0)]),
            vec![(1.0, 2.0), (3.0, 4.0)]
        );
    }

    #[test]
    fn smooth_ink_points_produces_smooth_curve_starting_and_ending_at_endpoints() {
        let raw = vec![(0.0, 0.0), (1.0, 2.0), (2.0, 0.0)];
        let smoothed = smooth_ink_points(&raw);
        assert!(smoothed.len() > raw.len());
        assert_eq!(smoothed.first(), Some(&(0.0, 0.0)));
        assert_eq!(smoothed.last(), Some(&(2.0, 0.0)));
    }

    #[test]
    fn erase_ink_strokes_cuts_stroke_middle_into_two() {
        let page = PageIndex::zero();
        let mut strokes = vec![InkStroke {
            page,
            points: vec![(0.0, 0.5), (1.0, 0.5)],
            color: InkColor::Black,
            width_pts: 2.0,
        }];

        let modified =
            erase_ink_strokes_along_segment(&mut strokes, page, (0.5, 0.5), (0.5, 0.5), 0.1, 0.1);

        assert!(modified);
        assert_eq!(strokes.len(), 2);
        assert_eq!(strokes[0].points[0], (0.0, 0.5));
        assert!((strokes[0].points[1].0 - 0.4).abs() < 1e-4);
        assert!((strokes[1].points[0].0 - 0.6).abs() < 1e-4);
        assert_eq!(strokes[1].points[1], (1.0, 0.5));
    }

    #[test]
    fn erase_ink_strokes_cuts_end_of_stroke() {
        let page = PageIndex::zero();
        let mut strokes = vec![InkStroke {
            page,
            points: vec![(0.0, 0.5), (1.0, 0.5)],
            color: InkColor::Black,
            width_pts: 2.0,
        }];

        let modified =
            erase_ink_strokes_along_segment(&mut strokes, page, (0.95, 0.5), (0.95, 0.5), 0.1, 0.1);

        assert!(modified);
        assert_eq!(strokes.len(), 1);
        assert_eq!(strokes[0].points[0], (0.0, 0.5));
        assert!((strokes[0].points[1].0 - 0.85).abs() < 1e-4);
    }

    #[test]
    fn erase_ink_strokes_fast_drag_interpolates_across_stroke() {
        let page = PageIndex::zero();
        let mut strokes = vec![InkStroke {
            page,
            points: vec![(0.5, 0.0), (0.5, 1.0)],
            color: InkColor::Blue,
            width_pts: 2.0,
        }];

        // Fast drag jumps from x=0.2 to x=0.8 with small radius 0.04
        let modified =
            erase_ink_strokes_along_segment(&mut strokes, page, (0.2, 0.5), (0.8, 0.5), 0.04, 0.04);

        assert!(modified);
        assert_eq!(strokes.len(), 2);
    }

    #[test]
    fn erase_ink_strokes_preserves_strokes_on_other_pages() {
        let page0 = PageIndex::from_raw(0);
        let page1 = PageIndex::from_raw(1);
        let mut strokes = vec![InkStroke {
            page: page1,
            points: vec![(0.0, 0.5), (1.0, 0.5)],
            color: InkColor::Red,
            width_pts: 2.0,
        }];

        let modified =
            erase_ink_strokes_along_segment(&mut strokes, page0, (0.5, 0.5), (0.5, 0.5), 0.2, 0.2);

        assert!(!modified);
        assert_eq!(strokes.len(), 1);
        assert_eq!(strokes[0].points.len(), 2);
    }

    #[test]
    fn erase_ink_strokes_rejects_non_finite_and_bounds_steps() {
        let page = PageIndex::zero();
        let original = vec![InkStroke {
            page,
            points: vec![(0.0, 0.5), (1.0, 0.5)],
            color: InkColor::Black,
            width_pts: 2.0,
        }];

        let mut strokes = original.clone();
        for (rx, ry) in [
            (f32::NAN, 0.1),
            (0.1, f32::NAN),
            (f32::INFINITY, 0.1),
            (0.1, f32::NEG_INFINITY),
            (0.0, 0.1),
            (0.1, -0.1),
        ] {
            assert!(!erase_ink_strokes_along_segment(
                &mut strokes,
                page,
                (0.5, 0.5),
                (0.5, 0.5),
                rx,
                ry,
            ));
        }
        for (from_pt, to_pt) in [
            ((f32::NAN, 0.5), (0.5, 0.5)),
            ((0.5, f32::INFINITY), (0.5, 0.5)),
            ((0.5, 0.5), (f32::NEG_INFINITY, 0.5)),
            ((-f32::MAX, 0.0), (f32::MAX, 0.0)),
        ] {
            assert!(!erase_ink_strokes_along_segment(
                &mut strokes,
                page,
                from_pt,
                to_pt,
                0.1,
                0.1,
            ));
        }
        assert_eq!(strokes.len(), 1);
        assert_eq!(strokes[0].points, original[0].points);

        // Extreme ratio (1e9 / 1e-5) must terminate promptly because steps are clamped.
        let _ =
            erase_ink_strokes_along_segment(&mut strokes, page, (0.0, 0.0), (1e9, 0.0), 1e-5, 1e-5);
    }

    #[test]
    fn annotation_history_push_undo_redo_and_cap() {
        let mut history = AnnotationHistory::default();
        assert!(!history.can_undo());
        assert!(!history.can_redo());

        let state0 = DocumentAnnotations::default();
        let mut state1 = DocumentAnnotations::default();
        state1.strokes.push(InkStroke {
            page: PageIndex::zero(),
            points: vec![(0.1, 0.1)],
            color: InkColor::Black,
            width_pts: 1.0,
        });

        history.push_snapshot(state0.clone());
        assert!(history.can_undo());
        assert!(!history.can_redo());

        // Undo
        let undone = history.undo(state1.clone()).expect("undo succeeds");
        assert_eq!(undone, state0);
        assert!(!history.can_undo());
        assert!(history.can_redo());

        // Redo
        let redone = history.redo(state0).expect("redo succeeds");
        assert_eq!(redone, state1);
        assert!(history.can_undo());
        assert!(!history.can_redo());

        // Test cap at 50
        let mut cap_history = AnnotationHistory::default();
        for i in 0..60 {
            let mut s = DocumentAnnotations::default();
            s.strokes.push(InkStroke {
                page: PageIndex::from_raw(i),
                points: vec![],
                color: InkColor::Red,
                width_pts: 1.0,
            });
            cap_history.push_snapshot(s);
        }
        assert_eq!(cap_history.undo_stack.len(), 50);
        assert_eq!(
            cap_history.undo_stack[0].strokes[0].page,
            PageIndex::from_raw(10)
        );
    }

    #[test]
    fn annotation_action_apply_and_push_action() {
        let mut doc = DocumentAnnotations::default();
        let stroke = InkStroke {
            page: PageIndex::zero(),
            points: vec![(0.1, 0.2)],
            color: InkColor::Black,
            width_pts: 2.0,
        };
        let action = AnnotationAction::AddStroke(stroke.clone());
        action.apply(&mut doc);
        assert_eq!(doc.strokes.len(), 1);
        assert_eq!(doc.strokes[0], stroke);

        let ft_id = uuid::Uuid::new_v4();
        let ft = FreeTextAnnotation {
            id: ft_id,
            page_index: PageIndex::zero(),
            x: 10.0,
            y: 20.0,
            text: "test".to_string(),
            font_size: 12.0,
            color_rgba: [0, 0, 0, 255],
        };
        AnnotationAction::AddFreeText(ft).apply(&mut doc);
        assert_eq!(doc.free_texts.len(), 1);

        AnnotationAction::RemoveFreeText(ft_id).apply(&mut doc);
        assert_eq!(doc.free_texts.len(), 0);

        let mut history = AnnotationHistory::new();
        history.push_action(
            AnnotationAction::AddStroke(stroke),
            DocumentAnnotations::default(),
        );
        assert!(history.can_undo());
    }

    #[test]
    fn free_text_annotation_and_crop_rect_properties() {
        let id = uuid::Uuid::new_v4();
        let p2 = PageIndex::from_raw(2);
        let annotation = FreeTextAnnotation {
            id,
            page_index: p2,
            x: 72.0,
            y: 144.0,
            text: "Hello BarePDF".to_string(),
            font_size: 14.0,
            color_rgba: [255, 0, 0, 255],
        };

        assert_eq!(annotation.id, id);
        assert_eq!(annotation.page_index, p2);
        assert_eq!(annotation.x, 72.0);
        assert_eq!(annotation.y, 144.0);
        assert_eq!(annotation.text, "Hello BarePDF");
        assert_eq!(annotation.font_size, 14.0);
        assert_eq!(annotation.color_rgba, [255, 0, 0, 255]);

        let serialized = serde_json::to_string(&annotation).expect("serialization succeeds");
        assert!(serialized.contains(r#""page_index":2"#));
        let deserialized: FreeTextAnnotation =
            serde_json::from_str(&serialized).expect("deserialization succeeds");
        assert_eq!(annotation, deserialized);

        let crop = PageCropRect {
            page_index: PageIndex::zero(),
            left: 10.0,
            bottom: 20.0,
            right: 500.0,
            top: 700.0,
        };
        assert_eq!(crop.page_index, PageIndex::zero());
        assert_eq!(crop.left, 10.0);
        assert_eq!(crop.bottom, 20.0);
        assert_eq!(crop.right, 500.0);
        assert_eq!(crop.top, 700.0);

        let crop_serialized = serde_json::to_string(&crop).expect("crop serialization succeeds");
        assert!(crop_serialized.contains(r#""page_index":0"#));
        let crop_deserialized: PageCropRect =
            serde_json::from_str(&crop_serialized).expect("crop deserialization succeeds");
        assert_eq!(crop, crop_deserialized);

        let oversized_crop_json = format!(
            r#"{{"page_index":{},"left":0.0,"bottom":0.0,"right":10.0,"top":10.0}}"#,
            MAX_DOCUMENT_PAGES + 123
        );
        let clamped_crop: PageCropRect =
            serde_json::from_str(&oversized_crop_json).expect("clamped crop deserializes");
        assert_eq!(
            clamped_crop.page_index,
            PageIndex::clamped_from_raw(MAX_DOCUMENT_PAGES - 1)
        );
    }

    #[test]
    fn document_annotations_free_text_and_backward_compatibility() {
        let mut annotations = DocumentAnnotations::default();
        assert!(annotations.is_empty());
        assert_eq!(annotations.free_texts, []);

        let id = uuid::Uuid::nil();
        annotations.free_texts.push(FreeTextAnnotation {
            id,
            page_index: PageIndex::zero(),
            x: 10.0,
            y: 20.0,
            text: "Note".to_string(),
            font_size: 12.0,
            color_rgba: [0, 0, 0, 255],
        });
        assert!(!annotations.is_empty());

        // Backward compatibility: old JSON without free_texts field deserializes cleanly
        let legacy_json = r#"{"strokes":[],"highlights":[],"signatures":[]}"#;
        let legacy_deserialized: DocumentAnnotations =
            serde_json::from_str(legacy_json).expect("legacy JSON deserialization succeeds");
        assert!(legacy_deserialized.is_empty());
        assert_eq!(legacy_deserialized.free_texts, []);

        // Full round-trip
        let serialized = serde_json::to_string(&annotations).expect("serialization succeeds");
        let roundtrip: DocumentAnnotations =
            serde_json::from_str(&serialized).expect("deserialization succeeds");
        assert_eq!(annotations, roundtrip);
    }

    #[test]
    fn normalized_point_clamps_and_converts_to_tuple() {
        let p = NormalizedPoint::new(0.25, 0.75);
        assert_eq!(p.as_tuple(), (0.25, 0.75));
        let clamped = NormalizedPoint::clamped(-0.5, 1.5);
        assert_eq!(clamped, NormalizedPoint::new(0.0, 1.0));
    }

    #[test]
    fn signature_stamp_stroke_width_serialization_and_default() {
        let json_without_stroke = r#"{
            "page": 0,
            "x_norm": 0.1,
            "y_norm": 0.2,
            "w_norm": 0.3,
            "h_norm": 0.4,
            "payload": { "Drawn": [[{"x": 0.0, "y": 0.0}, {"x": 1.0, "y": 1.0}]] }
        }"#;
        let stamp: SignatureStamp =
            serde_json::from_str(json_without_stroke).expect("deserialization succeeds");
        assert_eq!(stamp.stroke_width, 2.0);

        let stamp_custom = SignatureStamp {
            page: PageIndex::zero(),
            x_norm: 0.1,
            y_norm: 0.2,
            w_norm: 0.3,
            h_norm: 0.4,
            payload: SignaturePayload::Drawn(vec![vec![
                NormalizedPoint::new(0.0, 0.0),
                NormalizedPoint::new(1.0, 1.0),
            ]]),
            stroke_width: 5.5,
        };
        let serialized = serde_json::to_string(&stamp_custom).expect("serialization succeeds");
        let roundtrip: SignatureStamp =
            serde_json::from_str(&serialized).expect("deserialization succeeds");
        assert_eq!(roundtrip.stroke_width, 5.5);
    }

    #[test]
    fn annotation_record_variants_serialization_and_page_accessor() {
        let page = PageIndex::from_raw(3);
        let quad = HighlightQuad {
            page,
            x_norm: 0.1,
            y_norm: 0.2,
            w_norm: 0.3,
            h_norm: 0.05,
        };
        let crop = PageCropRect {
            page_index: page,
            left: 50.0,
            bottom: 100.0,
            right: 200.0,
            top: 150.0,
        };

        let highlight = AnnotationRecord::Highlight {
            page,
            quads: vec![quad.clone()],
            contents: Some("Highlight note".into()),
        };
        assert_eq!(highlight.page(), page);

        let underline = AnnotationRecord::Underline {
            page,
            quads: vec![quad],
            contents: None,
        };
        assert_eq!(underline.page(), page);

        let free_text = AnnotationRecord::FreeText {
            page,
            rect: crop,
            text: "Free text comment".into(),
        };
        assert_eq!(free_text.page(), page);

        let stamp = AnnotationRecord::Stamp { page, rect: crop };
        assert_eq!(stamp.page(), page);

        let unknown = AnnotationRecord::Unknown {
            page,
            raw_type: "Ink".into(),
        };
        assert_eq!(unknown.page(), page);

        let records = vec![highlight, underline, free_text, stamp, unknown];
        for record in &records {
            let serialized = serde_json::to_string(record).expect("record serializes");
            let deserialized: AnnotationRecord =
                serde_json::from_str(&serialized).expect("record deserializes");
            assert_eq!(*record, deserialized);
            assert_eq!(deserialized.page(), page);
        }
    }

    #[test]
    fn form_field_record_variants_serialization_and_constructor() {
        let page = PageIndex::from_raw(2);
        let bounds = PageCropRect {
            page_index: page,
            left: 10.0,
            bottom: 20.0,
            right: 150.0,
            top: 45.0,
        };

        let field_types = vec![
            FormFieldType::Text,
            FormFieldType::Checkbox,
            FormFieldType::RadioButton,
            FormFieldType::ComboBox,
            FormFieldType::ListBox,
            FormFieldType::Signature,
            FormFieldType::Unknown("CustomWidget".into()),
        ];

        for ft in field_types {
            let record = FormFieldRecord::new(
                "test_field",
                ft.clone(),
                page,
                bounds,
                Some("val".into()),
                false,
            );
            assert_eq!(record.name, "test_field");
            assert_eq!(record.field_type, ft);
            assert_eq!(record.page_index, page);
            assert_eq!(record.bounds, bounds);
            assert_eq!(record.value.as_deref(), Some("val"));
            assert!(!record.is_read_only);

            let serialized = serde_json::to_string(&record).expect("field record serializes");
            let deserialized: FormFieldRecord =
                serde_json::from_str(&serialized).expect("field record deserializes");
            assert_eq!(record, deserialized);
        }
    }

    #[test]
    fn compression_mode_and_report_calculations() {
        assert_eq!(CompressionMode::LosslessLight.target_dpi(), 220);
        assert_eq!(CompressionMode::LosslessLight.jpeg_quality(), 85);
        assert_eq!(CompressionMode::Balanced.target_dpi(), 150);
        assert_eq!(CompressionMode::Balanced.jpeg_quality(), 75);
        assert_eq!(CompressionMode::Maximum.target_dpi(), 110);
        assert_eq!(CompressionMode::Maximum.jpeg_quality(), 60);

        assert_eq!(
            CompressionMode::from_slint_index(0),
            Some(CompressionMode::LosslessLight)
        );
        assert_eq!(
            CompressionMode::from_slint_index(1),
            Some(CompressionMode::Balanced)
        );
        assert_eq!(
            CompressionMode::from_slint_index(2),
            Some(CompressionMode::Maximum)
        );
        assert_eq!(CompressionMode::from_slint_index(3), None);

        let report = CompressionReport::from_sizes(1_000, 400);
        assert_eq!(report.original_bytes, 1_000);
        assert_eq!(report.compressed_bytes, 400);
        assert_eq!(report.saved_bytes(), 600);
        assert!((report.saved_percent - 60.0).abs() < 0.001);

        let unchanged = CompressionReport::from_sizes(1_000, 1_200);
        assert_eq!(unchanged.saved_bytes(), 0);
        assert_eq!(unchanged.saved_percent, 0.0);

        let empty = CompressionReport::from_sizes(0, 0);
        assert_eq!(empty.saved_percent, 0.0);
    }

    #[test]
    fn form_field_record_legacy_json_without_options_defaults_to_empty() {
        let p0 = PageIndex::zero();
        let bounds = PageCropRect {
            page_index: p0,
            left: 10.0,
            bottom: 20.0,
            right: 110.0,
            top: 40.0,
        };
        let legacy_json = serde_json::json!({
            "name": "country",
            "field_type": "ComboBox",
            "page_index": 0,
            "bounds": bounds,
            "value": "TR",
            "is_read_only": false
        });
        let decoded: FormFieldRecord =
            serde_json::from_value(legacy_json).expect("deserializes legacy JSON without options");
        assert_eq!(decoded.options, [] as [String; 0]);
    }

    #[test]
    fn document_id_and_request_id_use_non_zero_niche_optimization() {
        assert_eq!(
            std::mem::size_of::<Option<DocumentId>>(),
            std::mem::size_of::<u64>()
        );
        assert_eq!(
            std::mem::size_of::<Option<RequestId>>(),
            std::mem::size_of::<u64>()
        );

        assert!(DocumentId::new(0).is_none());
        let doc = DocumentId::new(42).expect("non-zero doc id");
        assert_eq!(doc.get(), 42);
        assert_eq!(
            DocumentId::from_non_zero(NonZeroU64::new(9).unwrap()).get(),
            9
        );

        let serialized = serde_json::to_string(&doc).expect("serializes DocumentId");
        assert_eq!(serialized, "42");
        assert_eq!(
            serde_json::from_str::<DocumentId>(&serialized).expect("deserializes DocumentId"),
            doc
        );
        assert!(serde_json::from_str::<DocumentId>("0").is_err());

        assert!(RequestId::new(0).is_none());
        let req = RequestId::new(99).expect("non-zero request id");
        assert_eq!(req.get(), 99);
        assert_eq!(
            RequestId::from_non_zero(NonZeroU64::new(7).unwrap()).get(),
            7
        );
    }

    #[test]
    fn render_dimensions_getters_and_one_constant() {
        assert!(RenderDimensions::new(0, 10).is_none());
        assert!(RenderDimensions::new(10, 0).is_none());
        let dims = RenderDimensions::new(640, 480).expect("non-zero dims");
        assert_eq!(dims.width(), 640);
        assert_eq!(dims.height(), 480);
        assert_eq!(RenderDimensions::ONE.width(), 1);
        assert_eq!(RenderDimensions::ONE.height(), 1);
    }

    #[test]
    fn signature_payload_image_arc_bytes_preserves_json_schema() {
        let payload = SignaturePayload::Image {
            width: 1,
            height: 1,
            rgba: Arc::from([10u8, 20, 30, 255]),
        };
        let json = serde_json::to_string(&payload).expect("serializes image payload");
        assert!(json.contains(r#""rgba":[10,20,30,255]"#));
        let roundtrip: SignaturePayload =
            serde_json::from_str(&json).expect("deserializes image payload");
        assert_eq!(roundtrip, payload);
    }

    #[test]
    fn would_erase_ink_stroke_matches_erase_behavior_without_mutating() {
        let page0 = PageIndex::zero();
        let page1 = PageIndex::from_raw(1);
        let single_pt = InkStroke {
            page: page0,
            points: vec![(0.5, 0.5)],
            color: InkColor::Black,
            width_pts: 2.0,
        };
        let segment = InkStroke {
            page: page0,
            points: vec![(0.2, 0.1), (0.2, 0.9)],
            color: InkColor::Blue,
            width_pts: 2.0,
        };
        let other_page = InkStroke {
            page: page1,
            points: vec![(0.5, 0.0), (0.5, 1.0)],
            color: InkColor::Red,
            width_pts: 2.0,
        };
        let empty_pts = InkStroke {
            page: page0,
            points: Vec::new(),
            color: InkColor::Black,
            width_pts: 2.0,
        };
        let tiny_segment = InkStroke {
            page: page0,
            points: vec![(0.9, 0.9), (0.900_01, 0.9)],
            color: InkColor::Black,
            width_pts: 2.0,
        };

        struct EraseCase {
            strokes: Vec<InkStroke>,
            page: PageIndex,
            from_pt: (f32, f32),
            to_pt: (f32, f32),
            rx: f32,
            ry: f32,
        }

        let cases = [
            EraseCase {
                strokes: vec![],
                page: page0,
                from_pt: (0.5, 0.5),
                to_pt: (0.5, 0.5),
                rx: 0.1,
                ry: 0.1,
            },
            EraseCase {
                strokes: vec![single_pt.clone()],
                page: page0,
                from_pt: (0.52, 0.5),
                to_pt: (0.52, 0.5),
                rx: 0.05,
                ry: 0.05,
            },
            EraseCase {
                strokes: vec![single_pt],
                page: page0,
                from_pt: (0.8, 0.8),
                to_pt: (0.9, 0.9),
                rx: 0.05,
                ry: 0.05,
            },
            EraseCase {
                strokes: vec![segment.clone()],
                page: page0,
                from_pt: (0.1, 0.5),
                to_pt: (0.3, 0.5),
                rx: 0.04,
                ry: 0.04,
            },
            EraseCase {
                strokes: vec![segment],
                page: page0,
                from_pt: (0.7, 0.5),
                to_pt: (0.9, 0.5),
                rx: 0.05,
                ry: 0.05,
            },
            EraseCase {
                strokes: vec![other_page],
                page: page0,
                from_pt: (0.5, 0.5),
                to_pt: (0.5, 0.5),
                rx: 0.2,
                ry: 0.2,
            },
            EraseCase {
                strokes: vec![empty_pts],
                page: page0,
                from_pt: (0.0, 0.0),
                to_pt: (0.0, 0.0),
                rx: 0.05,
                ry: 0.05,
            },
            EraseCase {
                strokes: vec![tiny_segment],
                page: page0,
                from_pt: (0.0, 0.0),
                to_pt: (0.0, 0.0),
                rx: 0.05,
                ry: 0.05,
            },
            EraseCase {
                strokes: vec![InkStroke {
                    page: page0,
                    points: vec![(0.5, 0.5)],
                    color: InkColor::Black,
                    width_pts: 2.0,
                }],
                page: page0,
                from_pt: (f32::NAN, 0.5),
                to_pt: (0.5, 0.5),
                rx: 0.1,
                ry: 0.1,
            },
        ];

        for mut case in cases {
            let predicted = would_erase_ink_stroke(
                &case.strokes,
                case.page,
                case.from_pt,
                case.to_pt,
                case.rx,
                case.ry,
            );
            let actual = erase_ink_strokes_along_segment(
                &mut case.strokes,
                case.page,
                case.from_pt,
                case.to_pt,
                case.rx,
                case.ry,
            );
            assert_eq!(predicted, actual);
        }
    }
}
