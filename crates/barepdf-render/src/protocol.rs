use crate::error::RenderError;
use barepdf_core::{DocumentId, PageIndex, RenderDimensions, RequestId, Rotation, SecretPassword};
use barepdf_pdf::{OutlineNode, RawBitmap, TextSpan};
use std::path::PathBuf;
use std::sync::Arc;

pub type SearchMatchRecord = barepdf_core::search::SearchMatch;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("Invalid page range: start ({start}) exceeds end ({end})")]
pub struct PageRangeError {
    pub start: u32,
    pub end: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageRange {
    start: u32,
    end: u32,
}

impl PageRange {
    #[must_use]
    pub const fn try_new(start: u32, end: u32) -> Option<Self> {
        if start <= end {
            Some(Self { start, end })
        } else {
            None
        }
    }

    #[must_use]
    pub const fn start(self) -> u32 {
        self.start
    }

    #[must_use]
    pub const fn end(self) -> u32 {
        self.end
    }
}

impl TryFrom<std::ops::Range<u32>> for PageRange {
    type Error = PageRangeError;

    fn try_from(range: std::ops::Range<u32>) -> Result<Self, Self::Error> {
        Self::try_new(range.start, range.end).ok_or(PageRangeError {
            start: range.start,
            end: range.end,
        })
    }
}

impl From<PageRange> for std::ops::Range<u32> {
    fn from(range: PageRange) -> Self {
        range.start..range.end
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RenderGeneration(u64);

impl RenderGeneration {
    pub const INITIAL: Self = Self(1);

    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl Default for RenderGeneration {
    fn default() -> Self {
        Self::INITIAL
    }
}

impl std::fmt::Display for RenderGeneration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    Visible = 0,
    Prefetch = 1,
    Thumbnail = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RenderKind {
    Page,
    Thumbnail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RenderTarget {
    pub generation: RenderGeneration,
    pub document_id: DocumentId,
    pub page_index: PageIndex,
    pub dimensions: RenderDimensions,
    pub rotation: Rotation,
    pub kind: RenderKind,
}

impl RenderTarget {
    #[must_use]
    pub const fn new(
        generation: RenderGeneration,
        document_id: DocumentId,
        page_index: PageIndex,
        dimensions: RenderDimensions,
        rotation: Rotation,
        kind: RenderKind,
    ) -> Self {
        Self {
            generation,
            document_id,
            page_index,
            dimensions,
            rotation,
            kind,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RenderJob {
    pub request_id: RequestId,
    pub target: RenderTarget,
    pub priority: Priority,
}

impl RenderJob {
    #[must_use]
    pub const fn new(request_id: RequestId, target: RenderTarget, priority: Priority) -> Self {
        Self {
            request_id,
            target,
            priority,
        }
    }

    #[must_use]
    pub const fn generation(&self) -> RenderGeneration {
        self.target.generation
    }

    #[must_use]
    pub const fn document_id(&self) -> DocumentId {
        self.target.document_id
    }

    #[must_use]
    pub const fn page_index(&self) -> PageIndex {
        self.target.page_index
    }

    #[must_use]
    pub const fn dimensions(&self) -> RenderDimensions {
        self.target.dimensions
    }

    #[must_use]
    pub const fn rotation(&self) -> Rotation {
        self.target.rotation
    }

    #[must_use]
    pub const fn kind(&self) -> RenderKind {
        self.target.kind
    }
}

pub(crate) type RenderRequestKey = RenderTarget;

impl From<&RenderJob> for RenderRequestKey {
    fn from(job: &RenderJob) -> Self {
        job.target
    }
}

pub struct OpenDocumentCommand {
    pub document_id: DocumentId,
    pub path: PathBuf,
    pub password: Option<SecretPassword>,
}

pub struct SearchDocumentCommand {
    pub document_id: DocumentId,
    pub query: String,
    pub range: Option<PageRange>,
}

pub enum RenderCommand {
    OpenDocument(Box<OpenDocumentCommand>),
    RenderPage(Box<RenderJob>),
    ExtractText {
        document_id: DocumentId,
        generation: RenderGeneration,
        page_index: PageIndex,
    },
    FetchTextGeometry {
        document_id: DocumentId,
        generation: RenderGeneration,
        page_index: PageIndex,
    },
    FetchOutline {
        document_id: DocumentId,
    },
    FetchPageDimensions {
        document_id: DocumentId,
        start: u32,
        count: u32,
    },
    SearchDocument(Box<SearchDocumentCommand>),
    TrimCache {
        document_id: DocumentId,
        keep_start: u32,
        keep_end: u32,
        evict_inactive_documents: bool,
    },
    CloseDocument(DocumentId),
    Shutdown,
}

#[derive(Debug)]
pub struct TextExtractedEvent {
    pub document_id: DocumentId,
    pub generation: RenderGeneration,
    pub page_index: PageIndex,
    pub text: String,
    pub spans: Vec<TextSpan>,
}

#[derive(Debug)]
pub struct TextGeometryFetchedEvent {
    pub document_id: DocumentId,
    pub generation: RenderGeneration,
    pub page_index: PageIndex,
    pub geometry: barepdf_core::PageTextGeometry,
}

#[derive(Debug)]
pub struct SearchResultsEvent {
    pub document_id: DocumentId,
    pub query: String,
    pub matches: Vec<SearchMatchRecord>,
}

#[derive(Debug)]
pub struct RenderErrorEvent {
    pub request_id: Option<RequestId>,
    pub document_id: Option<DocumentId>,
    pub generation: Option<RenderGeneration>,
    pub error: RenderError,
}

#[derive(Debug)]
pub enum RenderEvent {
    DocumentOpened {
        document_id: DocumentId,
        page_count: u32,
        first_page_dimensions: (f32, f32),
    },
    PageRendered {
        request_id: RequestId,
        generation: RenderGeneration,
        document_id: DocumentId,
        page_index: PageIndex,
        kind: RenderKind,
        bitmap: Arc<RawBitmap>,
    },
    TextExtracted(Box<TextExtractedEvent>),
    TextGeometryFetched(Box<TextGeometryFetchedEvent>),
    OutlineFetched {
        document_id: DocumentId,
        outline: Vec<OutlineNode>,
    },
    PageDimensionsFetched {
        document_id: DocumentId,
        start: u32,
        dimensions: Vec<(f32, f32)>,
    },
    SearchResults(Box<SearchResultsEvent>),
    Error(Box<RenderErrorEvent>),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(generation: RenderGeneration, kind: RenderKind) -> RenderJob {
        RenderJob::new(
            RequestId::new(1).expect("non-zero test request id"),
            RenderTarget::new(
                generation,
                DocumentId::new(7).expect("non-zero test document id"),
                PageIndex::checked_new(2).expect("valid test page index"),
                RenderDimensions::new(800, 1000).expect("non-zero test dimensions"),
                Rotation::Degrees0,
                kind,
            ),
            Priority::Visible,
        )
    }

    #[test]
    fn page_range_rejects_inverted_bounds_and_round_trips() {
        assert!(PageRange::try_new(5, 4).is_none());
        let inverted = std::ops::Range { start: 5, end: 4 };
        assert!(PageRange::try_from(inverted).is_err());

        let valid = PageRange::try_new(2, 5).expect("ordered range is valid");
        assert_eq!(valid.start(), 2);
        assert_eq!(valid.end(), 5);
        assert_eq!(std::ops::Range::from(valid), 2..5);
        assert_eq!(PageRange::try_from(2..5), Ok(valid));
    }

    #[test]
    fn render_request_key_includes_generation_and_kind() {
        assert_ne!(
            RenderRequestKey::from(&job(RenderGeneration::new(1), RenderKind::Page)),
            RenderRequestKey::from(&job(RenderGeneration::new(2), RenderKind::Page))
        );
        assert_ne!(
            RenderRequestKey::from(&job(RenderGeneration::new(1), RenderKind::Page)),
            RenderRequestKey::from(&job(RenderGeneration::new(1), RenderKind::Thumbnail))
        );
    }

    #[test]
    fn protocol_enum_sizes_stay_within_measured_bounds() {
        assert!(
            std::mem::size_of::<RenderCommand>() <= 24,
            "RenderCommand grew beyond 24 bytes (got {})",
            std::mem::size_of::<RenderCommand>()
        );
        assert!(
            std::mem::size_of::<RenderEvent>() <= 40,
            "RenderEvent grew beyond 40 bytes (got {})",
            std::mem::size_of::<RenderEvent>()
        );
    }
}
