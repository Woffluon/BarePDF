use crate::infrastructure::PreferencesLoadError;
use barepdf_core::PdfError;
use barepdf_pdf::conversion::ConversionError;
use barepdf_render::RenderError;
use std::process::ExitCode;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error(transparent)]
    Pdf(#[from] PdfError),
    #[error(transparent)]
    Conversion(#[from] ConversionError),
    #[error(transparent)]
    Preferences(#[from] PreferencesLoadError),
    #[error(transparent)]
    Render(#[from] RenderError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Slint(#[from] slint::PlatformError),
    #[error("{0}")]
    InvalidArguments(String),
}

impl AppError {
    /// Returns the process exit code for this error (`2` for invalid CLI arguments, `1` otherwise).
    pub fn exit_code(&self) -> ExitCode {
        match self {
            Self::InvalidArguments(_) => ExitCode::from(2),
            Self::Pdf(_)
            | Self::Conversion(_)
            | Self::Preferences(_)
            | Self::Render(_)
            | Self::Io(_)
            | Self::Slint(_) => ExitCode::from(1),
        }
    }
}
