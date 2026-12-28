use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use barepdf_core::{PageCount, PageIndex, PdfError};
use pdfium_render::prelude::*;

use crate::pdfium_lifetime::PriorityFfiGuard;
use crate::OperationContext;

const STAGED_WRITE_BUFFER_BYTES: usize = 64 * 1024;
static ATOMIC_WRITE_SEQ: AtomicU64 = AtomicU64::new(0);

pub(super) fn validate_operation_page_count(
    raw_len: PdfPageIndex,
    empty_reason: &str,
) -> Result<PageCount, PdfError> {
    let count = u32::try_from(raw_len).map_err(|err| {
        PdfError::InvalidPdfReason(format!("PDF page count exceeds supported range: {err}"))
    })?;
    let page_count =
        PageCount::new(count).ok_or_else(|| PdfError::InvalidPdfReason(empty_reason.into()))?;
    barepdf_core::validate_document_page_count(page_count).map_err(|error| {
        PdfError::InvalidPdf {
            source: Arc::new(error),
        }
    })?;
    Ok(page_count)
}

pub(super) fn validate_signature_image(
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<(i32, i32), PdfError> {
    let max_dim = barepdf_core::limits::MAX_SAFE_RENDER_DIMENSION;
    if width == 0 || height == 0 || width > max_dim || height > max_dim {
        return Err(PdfError::InvalidPdfReason(format!(
            "signature image dimensions {width}x{height} are outside allowed bounds 1..={max_dim}"
        )));
    }
    let expected_bytes = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| PdfError::InvalidPdfReason("signature image buffer size overflow".into()))?;
    if rgba.len() != expected_bytes {
        return Err(PdfError::InvalidPdfReason(format!(
            "signature image RGBA buffer length ({}) does not match {width}x{height}x4 ({expected_bytes})",
            rgba.len()
        )));
    }
    let w_i32 = i32::try_from(width).map_err(|err| {
        PdfError::InvalidPdfReason(format!("signature image width out of bounds: {err}"))
    })?;
    let h_i32 = i32::try_from(height).map_err(|err| {
        PdfError::InvalidPdfReason(format!("signature image height out of bounds: {err}"))
    })?;
    Ok((w_i32, h_i32))
}

pub(super) struct StagedTempFile {
    writer: Option<BufWriter<std::fs::File>>,
    temp_path: PathBuf,
    bytes_written: u64,
    last_write_error: Option<std::io::Error>,
    committed: bool,
}

impl StagedTempFile {
    pub(super) fn create(output: &Path) -> Result<Self, PdfError> {
        let parent = output.parent().unwrap_or_else(|| Path::new("."));
        let file_name = output
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("barepdf_save.pdf");

        let mut last_error = None;
        for _ in 0..100 {
            let seq = ATOMIC_WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
            let pid = std::process::id();
            let temp_name = format!(".{file_name}.tmp-{pid}-{seq}");
            let temp_path = parent.join(temp_name);

            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)
            {
                Ok(file) => {
                    return Ok(Self {
                        writer: Some(BufWriter::with_capacity(STAGED_WRITE_BUFFER_BYTES, file)),
                        temp_path,
                        bytes_written: 0,
                        last_write_error: None,
                        committed: false,
                    });
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    last_error = Some(err);
                }
                Err(err) => {
                    return Err(PdfError::FileAccess {
                        source: Arc::new(err),
                    });
                }
            }
        }

        Err(PdfError::FileAccess {
            source: Arc::new(last_error.unwrap_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "unable to allocate unique temporary file for atomic write",
                )
            })),
        })
    }

    pub(super) const fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    pub(super) fn map_save_error(&mut self, error: PdfiumError) -> PdfError {
        if let Some(io_err) = self.last_write_error.take() {
            return PdfError::FileAccess {
                source: Arc::new(io_err),
            };
        }
        match error {
            PdfiumError::IoError(io_err) => PdfError::FileAccess {
                source: Arc::new(io_err),
            },
            other => map_pdfium_error(other),
        }
    }

    pub(super) fn commit(mut self, output: &Path) -> Result<(), PdfError> {
        let writer = self.writer.take().ok_or_else(|| PdfError::FileAccess {
            source: Arc::new(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "staged output writer is closed",
            )),
        })?;
        let file = writer.into_inner().map_err(|err| PdfError::FileAccess {
            source: Arc::new(err.into_error()),
        })?;
        file.sync_all().map_err(|err| PdfError::FileAccess {
            source: Arc::new(err),
        })?;
        drop(file);
        std::fs::rename(&self.temp_path, output).map_err(|err| PdfError::FileAccess {
            source: Arc::new(err),
        })?;
        self.committed = true;
        Ok(())
    }
}

impl Write for StagedTempFile {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let Some(writer) = self.writer.as_mut() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "staged output writer is closed",
            ));
        };
        match writer.write(buf) {
            Ok(written) => {
                self.bytes_written = self
                    .bytes_written
                    .saturating_add(u64::try_from(written).unwrap_or(u64::MAX));
                Ok(written)
            }
            Err(err) => {
                if self.last_write_error.is_none() {
                    self.last_write_error = Some(std::io::Error::new(err.kind(), err.to_string()));
                }
                Err(err)
            }
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let Some(writer) = self.writer.as_mut() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "staged output writer is closed",
            ));
        };
        writer.flush().inspect_err(|err| {
            if self.last_write_error.is_none() {
                self.last_write_error = Some(std::io::Error::new(err.kind(), err.to_string()));
            }
        })
    }
}

impl Drop for StagedTempFile {
    fn drop(&mut self) {
        drop(self.writer.take());
        if !self.committed {
            let _ = std::fs::remove_file(&self.temp_path);
        }
    }
}

pub(super) fn save_pdf_doc_atomically_with_context(
    doc: PdfDocument<'_>,
    output: &Path,
    ffi_guard: &mut Option<PriorityFfiGuard<'_>>,
    ctx: &OperationContext<'_>,
) -> Result<(), PdfError> {
    ctx.check_cancelled()?;
    let mut staged = StagedTempFile::create(output)?;
    let save_res = doc.save_to_writer(&mut staged);
    drop(doc);
    drop(ffi_guard.take());
    if let Err(error) = save_res {
        return Err(staged.map_save_error(error));
    }
    ctx.check_cancelled()?;
    staged.commit(output)
}

#[cfg(test)]
pub(super) fn save_pdf_doc_atomically(
    doc: PdfDocument<'_>,
    output: &Path,
    ffi_guard: &mut Option<PriorityFfiGuard<'_>>,
) -> Result<(), PdfError> {
    save_pdf_doc_atomically_with_context(doc, output, ffi_guard, &OperationContext::default())
}

pub(super) fn to_pdfium_raw_page_index(raw: u32) -> Result<PdfPageIndex, PdfError> {
    if raw >= barepdf_core::limits::MAX_DOCUMENT_PAGES {
        return Err(PdfError::InvalidPdfReason(
            "Page index exceeds supported document page limit".into(),
        ));
    }
    PdfPageIndex::try_from(raw).map_err(|err| {
        PdfError::InvalidPdfReason(format!(
            "Page index exceeds PDFium's supported range: {err}"
        ))
    })
}

pub(super) fn to_pdfium_page_index(index: PageIndex) -> Result<PdfPageIndex, PdfError> {
    if !index.is_within_limit() {
        return Err(PdfError::InvalidPdfReason(
            "Page index exceeds supported document page limit".into(),
        ));
    }
    to_pdfium_raw_page_index(index.get())
}

pub(super) fn map_pdfium_error(error: PdfiumError) -> PdfError {
    match error {
        PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::PasswordError) => {
            PdfError::PasswordRequired
        }
        error @ PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::FileError) => {
            PdfError::FileAccess {
                source: Arc::new(error),
            }
        }
        error @ PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::FormatError) => {
            PdfError::InvalidPdf {
                source: Arc::new(error),
            }
        }
        error @ PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::SecurityError) => {
            PdfError::UnsupportedEncryption {
                source: Arc::new(error),
            }
        }
        error => PdfError::Backend {
            source: Arc::new(error),
        },
    }
}

pub(super) fn map_pdfium_load_error(error: PdfiumError, password_supplied: bool) -> PdfError {
    match error {
        PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::PasswordError) => {
            if password_supplied {
                PdfError::IncorrectPassword
            } else {
                PdfError::PasswordRequired
            }
        }
        error => map_pdfium_error(error),
    }
}
