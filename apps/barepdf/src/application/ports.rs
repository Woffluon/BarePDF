//! Application-layer port contracts and domain-transfer types.
//!
//! Dynamic dispatch trait objects (`Box<dyn PrintService>`, `Box<dyn ToolService>`, and
//! `Box<dyn barepdf_pdf::PdfDocument>` at the PDF engine boundary) are retained here because
//! each boundary owns multiple async operations or runtime implementations (OS print/tool
//! workers vs. deterministic test doubles). By contrast, single-method metadata adapters such
//! as the former `UpdateService` are represented directly as immutable value objects like
//! [`VerifiedUpdate`].

use barepdf_core::{
    CompressionMode, CompressionReport, PageCropRect, PageIndex, Rotation, SecretPassword,
};
use barepdf_pdf::conversion::{
    CancellationToken, ConversionDpi, ConversionFormat, ConversionReport,
};
use barepdf_pdf::{ImagePageSizing, PdfOperationStage};
use barepdf_platform::printing::{
    Copies, PrintError, PrintJobId, PrintPage, PrintRange, PrinterSink,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PrintJobEvent {
    Progress {
        job_id: PrintJobId,
        completed: u32,
        total: u32,
    },
    Finished {
        job_id: PrintJobId,
    },
    Cancelled {
        job_id: PrintJobId,
    },
    Failed {
        job_id: PrintJobId,
        message: String,
    },
}

impl PrintJobEvent {
    #[must_use]
    pub(crate) const fn job_id(&self) -> PrintJobId {
        match self {
            Self::Progress { job_id, .. }
            | Self::Finished { job_id }
            | Self::Cancelled { job_id }
            | Self::Failed { job_id, .. } => *job_id,
        }
    }

    #[must_use]
    pub(crate) const fn is_terminal(&self) -> bool {
        !matches!(self, Self::Progress { .. })
    }
}

struct NoopPrinterSink(PrintJobId);

impl PrinterSink for NoopPrinterSink {
    fn job_id(&self) -> PrintJobId {
        self.0
    }

    fn target_dpi(&self) -> u16 {
        0
    }

    fn begin(&mut self, _title: &str) -> Result<(), PrintError> {
        Ok(())
    }

    fn write_page(&mut self, _page: PrintPage<'_>) -> Result<(), PrintError> {
        Ok(())
    }

    fn finish(self: Box<Self>) -> Result<(), PrintError> {
        Ok(())
    }
}

pub(crate) struct PrintJobRequest {
    pub(crate) id: PrintJobId,
    pub(crate) path: PathBuf,
    pub(crate) password: Option<SecretPassword>,
    pub(crate) title: String,
    pub(crate) range: PrintRange,
    pub(crate) copies: Copies,
    pub(crate) sink: Box<dyn PrinterSink>,
    pub(crate) cancel: Arc<AtomicBool>,
}

impl PrintJobRequest {
    /// Consumes the request, running [`Drop`] to clear any stored password, and returns the sink.
    pub(crate) fn into_sink(mut self) -> Box<dyn PrinterSink> {
        std::mem::replace(&mut self.sink, Box::new(NoopPrinterSink(self.id)))
    }
}

impl Drop for PrintJobRequest {
    fn drop(&mut self) {
        if let Some(password) = self.password.as_mut() {
            password.clear();
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum PrintServiceError {
    #[error("could not start print worker: {0}")]
    Spawn(#[source] std::io::Error),
    #[error("print worker command queue is busy")]
    Busy,
    #[error("print worker is unavailable")]
    Disconnected,
    #[error("print worker did not stop within 250 ms")]
    ShutdownTimeout,
    #[error("print worker panicked")]
    Panicked,
}

/// Application-layer port implemented by background print workers.
///
/// Retained as `Box<dyn PrintService>` so [`super::PrintController`] stays independent of
/// OS spooler/worker implementations and accepts in-memory test doubles.
pub(crate) trait PrintService: Send {
    fn submit(&self, request: PrintJobRequest) -> Result<(), PrintServiceError>;
    fn try_recv_event(&mut self) -> Option<PrintJobEvent>;
    fn request_shutdown(&mut self);
    fn shutdown_until(&mut self, deadline: Instant) -> Result<(), PrintServiceError>;
    #[cfg(test)]
    fn shutdown(&mut self) -> Result<(), PrintServiceError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ToolJobKey {
    id: u64,
    generation: u64,
    source_token: u64,
}

impl ToolJobKey {
    #[must_use]
    pub(crate) const fn new(id: u64, generation: u64, source_token: u64) -> Self {
        Self {
            id,
            generation,
            source_token,
        }
    }

    #[must_use]
    pub(crate) const fn is_current(self, generation: u64, source_token: u64) -> bool {
        self.generation == generation && self.source_token == source_token
    }
}

#[derive(Debug)]
pub(crate) enum ToolOperation {
    Merge {
        inputs: Vec<PathBuf>,
        output: PathBuf,
    },
    Extract {
        source: PathBuf,
        range: String,
        output: PathBuf,
    },
    SplitAll {
        source: PathBuf,
        output_parent: PathBuf,
        base_name: String,
    },
    #[allow(dead_code)]
    SplitByRanges {
        source: PathBuf,
        range_specs: Vec<String>,
        output_parent: PathBuf,
        base_name: String,
    },
    #[allow(dead_code)]
    ImagesToPdf {
        image_paths: Vec<PathBuf>,
        output: PathBuf,
        sizing: ImagePageSizing,
    },
    Delete {
        source: PathBuf,
        range: String,
        output: PathBuf,
    },
    Rotate {
        source: PathBuf,
        range: String,
        rotation: Rotation,
        output: PathBuf,
    },
    Convert {
        source: PathBuf,
        output_parent: PathBuf,
        range: String,
        format: ConversionFormat,
        dpi: ConversionDpi,
    },
    Crop {
        source: PathBuf,
        crops: Vec<PageCropRect>,
        output: PathBuf,
    },
    Reorder {
        source: PathBuf,
        new_order: Vec<PageIndex>,
        output: PathBuf,
    },
    Compress {
        source: PathBuf,
        mode: CompressionMode,
        output: PathBuf,
    },
    #[cfg(test)]
    Test,
}

#[derive(Debug)]
pub(crate) struct ToolRequest {
    pub(crate) key: ToolJobKey,
    operation: ToolOperation,
    cancellation: CancellationToken,
    passwords: Vec<(PathBuf, SecretPassword)>,
}

impl ToolRequest {
    #[must_use]
    pub(crate) fn new(key: ToolJobKey, operation: ToolOperation) -> Self {
        Self {
            key,
            operation,
            cancellation: CancellationToken::new(),
            passwords: Vec::new(),
        }
    }

    #[must_use]
    pub(crate) fn cancellation(&self) -> CancellationToken {
        self.cancellation.clone()
    }

    #[must_use]
    pub(crate) const fn operation(&self) -> &ToolOperation {
        &self.operation
    }

    #[must_use]
    pub(crate) fn password_for(&self, source: &Path) -> Option<&str> {
        self.passwords
            .iter()
            .find_map(|(path, password)| (path == source).then(|| password.expose()))
    }

    pub(crate) fn replace_password(&mut self, source: PathBuf, password: SecretPassword) {
        if let Some((_, existing)) = self.passwords.iter_mut().find(|(path, _)| path == &source) {
            existing.clear();
            *existing = password;
        } else {
            self.passwords.push((source, password));
        }
    }

    pub(crate) fn clear_password_for(&mut self, source: &Path) {
        for (path, password) in &mut self.passwords {
            if path == source {
                password.clear();
            }
        }
        self.passwords.retain(|(path, _)| path != source);
    }

    pub(crate) fn clear_passwords(&mut self) {
        for (_, password) in &mut self.passwords {
            password.clear();
        }
        self.passwords.clear();
    }

    #[must_use]
    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancellation.is_cancelled()
    }
}

impl Drop for ToolRequest {
    fn drop(&mut self) {
        self.clear_passwords();
    }
}

#[derive(Debug)]
pub(crate) enum ToolOutcome {
    Pdf {
        output: PathBuf,
    },
    Split {
        output_directory: PathBuf,
        file_count: usize,
    },
    Conversion(ConversionReport),
    Compress {
        output: PathBuf,
        report: CompressionReport,
    },
    #[cfg(test)]
    Test,
}

#[derive(Debug)]
pub(crate) enum ToolEvent {
    Progress {
        key: ToolJobKey,
        stage: PdfOperationStage,
        current: u32,
        total: u32,
        detail: String,
    },
    Completed {
        key: ToolJobKey,
        outcome: ToolOutcome,
    },
    PasswordRequired {
        key: ToolJobKey,
        source: PathBuf,
        wrong_password: bool,
    },
    Cancelled {
        key: ToolJobKey,
    },
    Failed {
        key: ToolJobKey,
        message: String,
    },
}

impl ToolEvent {
    #[must_use]
    pub(crate) const fn key(&self) -> ToolJobKey {
        match self {
            Self::Progress { key, .. }
            | Self::Completed { key, .. }
            | Self::PasswordRequired { key, .. }
            | Self::Cancelled { key }
            | Self::Failed { key, .. } => *key,
        }
    }

    #[must_use]
    pub(crate) const fn is_terminal(&self) -> bool {
        !matches!(self, Self::Progress { .. } | Self::PasswordRequired { .. })
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ToolServiceError {
    #[error("could not start PDF tool worker: {0}")]
    Spawn(#[source] std::io::Error),
    #[error("PDF tool worker is busy")]
    Busy,
    #[error("PDF tool worker is unavailable")]
    Disconnected,
    #[error("PDF tool worker did not stop within 250 ms")]
    ShutdownTimeout,
    #[error("PDF tool worker panicked")]
    Panicked,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ToolControllerError {
    #[error("another PDF tool job is already active")]
    Busy,
    #[error("PDF tool worker is stopped")]
    Stopped,
    #[error(transparent)]
    Service(#[from] ToolServiceError),
}

/// Application-layer port implemented by background PDF tool workers.
///
/// Retained as `Box<dyn ToolService>` so [`super::ToolController`] manages job lifecycle,
/// cancellation, and password forwarding without coupling to worker threads or PDFium.
pub(crate) trait ToolService: Send {
    fn submit(&self, request: ToolRequest) -> Result<CancellationToken, ToolServiceError>;
    fn provide_password(
        &self,
        key: ToolJobKey,
        source: PathBuf,
        password: SecretPassword,
    ) -> Result<(), ToolServiceError>;
    fn cancel(&self, key: ToolJobKey, cancellation: &CancellationToken);
    fn try_recv_event(&self) -> Option<ToolEvent>;
    fn request_shutdown(&mut self);
    fn shutdown_until(&mut self, deadline: Instant) -> Result<(), ToolServiceError>;
    #[cfg(test)]
    fn shutdown(&mut self) -> Result<(), ToolServiceError>;
}

#[derive(Debug, PartialEq, Eq)]
struct VerifiedUpdateInner {
    version: String,
    release_url: String,
    release_notes: String,
    installer_url: String,
    installer_sha256: String,
    installer_size: u64,
}

/// Immutable verified update metadata shared between infrastructure verification and
/// [`super::UpdateController`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VerifiedUpdate(Arc<VerifiedUpdateInner>);

impl VerifiedUpdate {
    #[must_use]
    pub(crate) fn new(
        version: String,
        release_url: String,
        release_notes: String,
        installer_url: String,
        installer_sha256: String,
        installer_size: u64,
    ) -> Self {
        Self(Arc::new(VerifiedUpdateInner {
            version,
            release_url,
            release_notes,
            installer_url,
            installer_sha256,
            installer_size,
        }))
    }

    #[must_use]
    pub(crate) fn version(&self) -> &str {
        &self.0.version
    }

    #[must_use]
    pub(crate) fn release_url(&self) -> &str {
        &self.0.release_url
    }

    #[must_use]
    pub(crate) fn release_notes(&self) -> &str {
        &self.0.release_notes
    }

    #[must_use]
    pub(crate) fn installer_url(&self) -> &str {
        &self.0.installer_url
    }

    #[must_use]
    pub(crate) fn installer_sha256(&self) -> &str {
        &self.0.installer_sha256
    }

    #[must_use]
    pub(crate) fn installer_size(&self) -> u64 {
        self.0.installer_size
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn for_test(version: &str, installer_sha256: String, installer_size: u64) -> Self {
        #[cfg(target_os = "linux")]
        let installer_url = format!(
            "https://github.com/Woffluon/BarePDF/releases/download/v{version}/barepdf_{version}_amd64.deb"
        );
        #[cfg(not(target_os = "linux"))]
        let installer_url = format!(
            "https://github.com/Woffluon/BarePDF/releases/download/v{version}/BarePDF-Setup-x64-v{version}.exe"
        );
        Self::new(
            version.to_owned(),
            format!("https://github.com/Woffluon/BarePDF/releases/tag/v{version}"),
            String::new(),
            installer_url,
            installer_sha256,
            installer_size,
        )
    }
}
