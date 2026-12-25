use crate::error::RenderError;
use barepdf_core::{DocumentId, PageIndex, RequestId, Rotation, SecretPassword};
use barepdf_pdf::{OutlineNode, RawBitmap, TextSpan};
use std::path::PathBuf;
use std::sync::Arc;

pub type SearchMatchRecord = barepdf_core::search::SearchMatch;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageRange {
    pub start: u32,
    pub end: u32,
}

impl PageRange {
    #[must_use]
    pub const fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }
}

impl From<std::ops::Range<u32>> for PageRange {
    fn from(range: std::ops::Range<u32>) -> Self {
        Self {
            start: range.start,
            end: range.end,
        }
    }
}

impl From<PageRange> for std::ops::Range<u32> {
    fn from(range: PageRange) -> Self {
        range.start..range.end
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

#[derive(Debug, Clone)]
pub struct RenderJob {
    pub request_id: RequestId,
    pub generation: u64,
    pub document_id: DocumentId,
    pub page_index: PageIndex,
    pub target_width: u32,
    pub target_height: u32,
    pub rotation: Rotation,
    pub priority: Priority,
    pub kind: RenderKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct RenderRequestKey {
    pub(crate) generation: u64,
    pub(crate) document_id: DocumentId,
    pub(crate) page_index: PageIndex,
    pub(crate) target_width: u32,
    pub(crate) target_height: u32,
    pub(crate) rotation: Rotation,
    pub(crate) kind: RenderKind,
}

impl From<&RenderJob> for RenderRequestKey {
    fn from(job: &RenderJob) -> Self {
        Self {
            generation: job.generation,
            document_id: job.document_id,
            page_index: job.page_index,
            target_width: job.target_width,
            target_height: job.target_height,
            rotation: job.rotation,
            kind: job.kind,
        }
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
        generation: u64,
        page_index: PageIndex,
    },
    FetchTextGeometry {
        document_id: DocumentId,
        generation: u64,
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
    pub generation: u64,
    pub page_index: PageIndex,
    pub text: String,
    pub spans: Vec<TextSpan>,
}

#[derive(Debug)]
pub struct TextGeometryFetchedEvent {
    pub document_id: DocumentId,
    pub generation: u64,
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
    pub document_id: DocumentId,
    pub generation: Option<u64>,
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
        generation: u64,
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

    fn job(generation: u64, kind: RenderKind) -> RenderJob {
        RenderJob {
            request_id: RequestId::new(1),
            generation,
            document_id: DocumentId::new(7),
            page_index: PageIndex::checked_new(2).expect("valid test page index"),
            target_width: 800,
            target_height: 1000,
            rotation: Rotation::Degrees0,
            priority: Priority::Visible,
            kind,
        }
    }

    #[test]
    fn render_request_key_includes_generation_and_kind() {
        assert_ne!(
            RenderRequestKey::from(&job(1, RenderKind::Page)),
            RenderRequestKey::from(&job(2, RenderKind::Page))
        );
        assert_ne!(
            RenderRequestKey::from(&job(1, RenderKind::Page)),
            RenderRequestKey::from(&job(1, RenderKind::Thumbnail))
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
