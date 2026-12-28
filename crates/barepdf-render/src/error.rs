use barepdf_core::PdfError;

#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    /// Returned when spawning the background render worker thread fails.
    #[error("Failed to spawn render worker thread")]
    Spawn(#[from] std::io::Error),
    /// Returned when event channels are disconnected after the worker exits and queued events drain.
    #[error("Render worker stopped")]
    WorkerStopped,
    /// Returned when the worker panics or fails to stop within the bounded shutdown deadline.
    #[error("Render worker did not terminate cleanly")]
    WorkerTerminated,
    #[error(transparent)]
    Pdf(#[from] PdfError),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_error_conversion_preserves_the_source_variant() {
        assert!(matches!(
            RenderError::from(PdfError::PasswordRequired),
            RenderError::Pdf(PdfError::PasswordRequired)
        ));
    }
}
