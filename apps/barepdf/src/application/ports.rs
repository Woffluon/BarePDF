use barepdf_core::SecretPassword;
use barepdf_platform::printing::{Copies, PrintJobId, PrintRange, PrinterSink};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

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

pub(crate) struct PrintJobRequest {
    pub(crate) id: PrintJobId,
    pub(crate) path: PathBuf,
    pub(crate) password: Option<SecretPassword>,
    pub(crate) title: String,
    pub(crate) range: PrintRange,
    pub(crate) copies: Copies,
    pub(crate) sink: Option<Box<dyn PrinterSink>>,
    pub(crate) cancel: Arc<AtomicBool>,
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
pub(crate) trait PrintService: Send {
    fn submit(&self, request: PrintJobRequest) -> Result<(), PrintServiceError>;
    fn try_recv_event(&mut self) -> Option<PrintJobEvent>;
    fn shutdown(&mut self) -> Result<(), PrintServiceError>;
}

/// Application-layer port exposing immutable update metadata needed by [`super::UpdateController`].
pub(crate) trait UpdateService: Clone {
    fn release_url(&self) -> &str;
}
