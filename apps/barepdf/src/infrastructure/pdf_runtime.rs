use barepdf_core::PdfError;
use barepdf_pdf::PdfiumEngine;
use barepdf_render::{RenderError, RenderScheduler, SystemHardwareProfile};

#[cfg(test)]
pub(crate) use barepdf_pdf::conversion::CancellationToken;
pub(crate) use barepdf_pdf::conversion::{ConversionDpi, ConversionFormat};
pub(crate) use barepdf_pdf::{OutlineNode, PdfOperationStage};

#[cfg(test)]
pub(crate) use barepdf_pdf::{PdfBackend, PdfDocument, PdfiumEngine as TestPdfiumEngine, TextSpan};

pub(crate) struct PdfEngineHandle(PdfiumEngine);

impl PdfEngineHandle {
    pub(crate) fn init() -> Result<Self, PdfError> {
        PdfiumEngine::new().map(Self)
    }

    pub(crate) fn into_scheduler(
        self,
        profile: &SystemHardwareProfile,
    ) -> Result<RenderScheduler, RenderError> {
        RenderScheduler::spawn_adaptive(self.0, profile)
    }
}
