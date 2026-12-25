use crate::PageIndex;
use std::sync::Arc;
use thiserror::Error;

#[derive(Error, Debug)]
pub enum PdfError {
    #[error("File not found: {0}")]
    FileNotFound(String),

    #[error("Access denied: {0}")]
    AccessDenied(String),

    #[error("Invalid or malformed PDF: {source}")]
    InvalidPdf {
        #[source]
        source: Arc<dyn std::error::Error + Send + Sync>,
    },

    #[error("Invalid or malformed PDF: {0}")]
    InvalidPdfReason(String),

    #[error("PDF file access failed: {source}")]
    FileAccess {
        #[source]
        source: Arc<dyn std::error::Error + Send + Sync>,
    },

    #[error("PDF backend failed: {source}")]
    Backend {
        #[source]
        source: Arc<dyn std::error::Error + Send + Sync>,
    },

    #[error("Corrupted document header or structure: {0}")]
    CorruptedPdf(String),

    #[error("Password required to open document")]
    PasswordRequired,

    #[error("Incorrect password specified")]
    IncorrectPassword,

    #[error("Unsupported security or encryption algorithm: {source}")]
    UnsupportedEncryption {
        #[source]
        source: Arc<dyn std::error::Error + Send + Sync>,
    },

    #[error("Failed to render page {page_index}: {reason}")]
    RenderingFailed {
        page_index: PageIndex,
        reason: String,
    },

    #[error("Text extraction failed for page {page_index}: {reason}")]
    TextExtractionFailed {
        page_index: PageIndex,
        reason: String,
    },

    #[error("Operation cancelled due to memory budget ceiling ({0} bytes)")]
    OutOfMemoryBudget(usize),

    #[error("Print operation failed: {0}")]
    PrintingFailed(String),

    #[error("Cache access error: {0}")]
    CacheError(String),

    #[error("Platform API failure: {0}")]
    PlatformError(String),

    #[error("Document worker terminated unexpectedly")]
    WorkerTerminated,

    #[error("PDF backend does not support capability '{capability}'")]
    UnsupportedCapability { capability: &'static str },

    #[error("Selected pages contain no embedded text; OCR conversion is not supported")]
    OcrNotSupported { pages: Vec<PageIndex> },

    #[error("Operation cancelled")]
    Cancelled,
}

#[cfg(test)]
mod tests {
    use super::PdfError;

    #[test]
    fn unsupported_capability_displays_capability_name() {
        let err = PdfError::UnsupportedCapability {
            capability: "save_to_bytes",
        };
        assert_eq!(
            err.to_string(),
            "PDF backend does not support capability 'save_to_bytes'"
        );
    }

    #[test]
    fn cancelled_displays_expected_message() {
        assert_eq!(PdfError::Cancelled.to_string(), "Operation cancelled");
    }

    #[test]
    fn ocr_not_supported_preserves_pages_and_displays_message() {
        let pages = vec![
            crate::PageIndex::zero(),
            crate::PageIndex::try_from_raw(2).expect("valid page index"),
        ];
        let err = PdfError::OcrNotSupported {
            pages: pages.clone(),
        };
        assert!(err.to_string().contains("OCR"));
        assert!(matches!(err, PdfError::OcrNotSupported { pages: ref p } if p == &pages));
    }
}
