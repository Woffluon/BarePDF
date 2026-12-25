#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod backend;
pub mod conversion;
pub mod jpeg_encoder;
pub mod operations;
pub mod pdfium_adapter;
pub mod pdfium_lifetime;
mod text;

pub use backend::{
    FormFieldRecord, FormFieldType, InvalidBitmap, OutlineNode, PdfBackend, PdfDocument, RawBitmap,
    TextSpan,
};
pub use barepdf_core::{
    AnnotationRecord, AnnotationSaveMode, CancellationToken, CompressionMode, CompressionReport,
    EncodedImageFormat, ImageDecoder, ImageEncodeError, ImageEncoder, PdfError,
};
pub use operations::{ImagePageSizing, PdfOperationInput, PdfOperations};
pub use pdfium_adapter::PdfiumEngine;
pub use pdfium_lifetime::{
    acquire_pdfium_ffi, pdfium_ffi_gate, pdfium_ffi_lock, yield_ffi_between_pages, FfiPriority,
    PriorityFfiGate, PriorityFfiGuard,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdfOperationStage {
    Preparing,
    ReadingSource,
    ProcessingPage,
    EncodingOutput,
    Finalizing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfOperationProgress {
    pub stage: PdfOperationStage,
    pub current: u32,
    pub total: u32,
    pub detail: String,
}

pub type ProgressCallback<'a> = &'a mut dyn FnMut(PdfOperationProgress);

#[derive(Default)]
pub struct OperationContext<'a> {
    cancellation: Option<&'a CancellationToken>,
    progress: Option<ProgressCallback<'a>>,
}

impl<'a> OperationContext<'a> {
    #[must_use]
    pub fn new(
        cancellation: Option<&'a CancellationToken>,
        progress: Option<ProgressCallback<'a>>,
    ) -> Self {
        Self {
            cancellation,
            progress,
        }
    }

    /// Checks whether cooperative cancellation has been requested.
    ///
    /// # Errors
    ///
    /// Returns [`PdfError::Cancelled`] when the bound token is cancelled.
    pub fn check_cancelled(&self) -> Result<(), PdfError> {
        if self
            .cancellation
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(PdfError::Cancelled);
        }
        Ok(())
    }

    pub fn emit(
        &mut self,
        stage: PdfOperationStage,
        current: u32,
        total: u32,
        detail: impl Into<String>,
    ) {
        emit_progress(&mut self.progress, stage, current, total, detail);
    }
}

pub(crate) fn emit_progress(
    progress: &mut Option<ProgressCallback<'_>>,
    stage: PdfOperationStage,
    current: u32,
    total: u32,
    detail: impl Into<String>,
) {
    if let Some(callback) = progress.as_mut() {
        (*callback)(PdfOperationProgress {
            stage,
            current,
            total,
            detail: detail.into(),
        });
    }
}

pub(crate) fn display_file_name(path: &std::path::Path) -> std::borrow::Cow<'_, str> {
    path.file_name()
        .map(|name| name.to_string_lossy())
        .filter(|name| !name.is_empty())
        .unwrap_or(std::borrow::Cow::Borrowed("document"))
}
