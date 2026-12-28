#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod cache;
mod error;
pub mod memory_budget;
mod observability;
pub mod protocol;
mod queue;
pub mod scheduler;
mod worker;

pub use cache::{BitmapCache, CacheKey};
pub use error::RenderError;
pub use memory_budget::SystemHardwareProfile;
pub use protocol::{
    OpenDocumentCommand, PageRange, PageRangeError, Priority, RenderCommand, RenderErrorEvent,
    RenderEvent, RenderGeneration, RenderJob, RenderKind, RenderTarget, SearchDocumentCommand,
    SearchMatchRecord, SearchResultsEvent, TextExtractedEvent, TextGeometryFetchedEvent,
};
pub use scheduler::RenderScheduler;
