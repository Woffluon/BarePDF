use std::path::{Path, PathBuf};
use std::sync::Arc;

use barepdf_core::{validate_page_selection, PageCount, PageIndex, PageRangeSelection, PdfError};
use pdfium_render::prelude::*;

use crate::pdfium_lifetime::{
    pdfium_ffi_gate, process_pdfium, yield_ffi_between_pages, FfiPriority, PriorityFfiGate,
    PriorityFfiGuard,
};
use crate::{display_file_name, OperationContext, PdfOperationStage};

use super::helpers::{
    map_pdfium_error, map_pdfium_load_error, save_pdf_doc_atomically_with_context,
    to_pdfium_page_index, validate_operation_page_count, StagedTempFile,
};
use super::PdfOperations;

impl PdfOperations {
    /// Extracts specific pages with cooperative cancellation and progress reporting.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if pages are empty, cancelled, the source cannot be loaded with the
    /// password, a page index is out of range, or the output cannot be saved.
    pub fn extract_pages_with_context(
        source: &Path,
        pages: &[PageIndex],
        output: &Path,
        password: Option<&str>,
        mut ctx: OperationContext<'_>,
    ) -> Result<(), PdfError> {
        ctx.check_cancelled()?;
        if pages.is_empty() {
            return Err(PdfError::InvalidPdfReason(
                "No pages specified for extraction".into(),
            ));
        }
        if !source.is_file() {
            return Err(PdfError::FileNotFound(source.display().to_string()));
        }

        let total = u32::try_from(pages.len()).unwrap_or(u32::MAX);
        ctx.emit(
            PdfOperationStage::Preparing,
            0,
            total,
            format!("Preparing extraction of {total} page(s)"),
        );
        ctx.emit(
            PdfOperationStage::ReadingSource,
            0,
            total,
            format!("Reading {}", display_file_name(source)),
        );

        let gate = pdfium_ffi_gate();
        let mut ffi_guard = Some(gate.acquire(FfiPriority::Background)?);
        let pdfium = process_pdfium()?;
        let src_doc = pdfium
            .load_pdf_from_file(source, password)
            .map_err(|error| map_pdfium_load_error(error, password.is_some()))?;

        let total_pages =
            validate_operation_page_count(src_doc.pages().len(), "Source PDF contains no pages")?;

        validate_page_selection(pages, total_pages).map_err(|e| PdfError::InvalidPdf {
            source: Arc::new(e),
        })?;

        let extracted_raw = u32::try_from(pages.len()).map_err(|err| {
            PdfError::InvalidPdfReason(format!(
                "Extracted page count exceeds supported range: {err}"
            ))
        })?;
        let extracted_count = PageCount::new(extracted_raw).ok_or_else(|| {
            PdfError::InvalidPdfReason("No pages specified for extraction".into())
        })?;
        barepdf_core::validate_document_page_count(extracted_count).map_err(|error| {
            PdfError::InvalidPdf {
                source: Arc::new(error),
            }
        })?;

        let mut new_doc = pdfium.create_new_pdf().map_err(map_pdfium_error)?;
        for (idx, page_idx) in pages.iter().enumerate() {
            ctx.check_cancelled()?;
            let p_idx = to_pdfium_page_index(*page_idx)?;
            let dest_idx = new_doc.pages().len();
            new_doc
                .pages_mut()
                .copy_page_from_document(&src_doc, p_idx, dest_idx)
                .map_err(map_pdfium_error)?;
            yield_ffi_between_pages(gate, &mut ffi_guard)?;
            ctx.check_cancelled()?;
            let step = u32::try_from(idx).unwrap_or(0).saturating_add(1);
            let display_page = page_idx.get().saturating_add(1);
            ctx.emit(
                PdfOperationStage::ProcessingPage,
                step,
                total,
                format!("Extracted page {display_page} ({step}/{total})"),
            );
        }

        drop(src_doc);
        ctx.check_cancelled()?;
        ctx.emit(
            PdfOperationStage::EncodingOutput,
            total,
            total,
            "Writing extracted PDF",
        );
        save_pdf_doc_atomically_with_context(new_doc, output, &mut ffi_guard, &ctx)?;
        ctx.emit(
            PdfOperationStage::Finalizing,
            total,
            total,
            format!("Extracted {total} page(s)"),
        );
        Ok(())
    }

    /// Splits a PDF into single-page PDF files with cooperative cancellation and progress reporting.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if cancelled, the source cannot be loaded with the password, the output
    /// directory is missing, the base name is empty, or a page output cannot be saved.
    pub fn split_into_single_pages_with_context(
        source: &Path,
        output_dir: &Path,
        base_name: &str,
        password: Option<&str>,
        mut ctx: OperationContext<'_>,
    ) -> Result<Vec<PathBuf>, PdfError> {
        ctx.check_cancelled()?;
        if !source.is_file() {
            return Err(PdfError::FileNotFound(source.display().to_string()));
        }
        if !output_dir.is_dir() {
            return Err(PdfError::FileNotFound(format!(
                "Output directory '{}' not found or is not a directory",
                output_dir.display()
            )));
        }
        let trimmed_base = base_name.trim();
        if trimmed_base.is_empty() {
            return Err(PdfError::InvalidPdfReason(
                "Base name cannot be empty".into(),
            ));
        }

        ctx.emit(
            PdfOperationStage::Preparing,
            0,
            0,
            format!("Preparing split for {}", display_file_name(source)),
        );
        ctx.emit(
            PdfOperationStage::ReadingSource,
            0,
            0,
            format!("Reading {}", display_file_name(source)),
        );

        let gate = pdfium_ffi_gate();
        let mut ffi_guard = Some(gate.acquire(FfiPriority::Background)?);
        let pdfium = process_pdfium()?;
        let mut src_doc = Some(
            pdfium
                .load_pdf_from_file(source, password)
                .map_err(|error| map_pdfium_load_error(error, password.is_some()))?,
        );

        let total_pages = src_doc
            .as_ref()
            .ok_or_else(|| PdfError::InvalidPdfReason("Source PDF unavailable".into()))?
            .pages()
            .len();
        let validated_total =
            validate_operation_page_count(total_pages, "Source PDF contains no pages")?;
        let total = validated_total.get();

        let mut output_paths = Vec::with_capacity(total as usize);
        let mut split_state = SplitLoopState {
            pdfium,
            gate,
            ffi_guard: &mut ffi_guard,
            src_doc: &mut src_doc,
            ctx: &mut ctx,
            output_dir,
            trimmed_base,
            output_paths: &mut output_paths,
        };
        for i in 0..total_pages {
            split_state.write_single_page(i, total_pages, total)?;
        }

        ctx.emit(
            PdfOperationStage::Finalizing,
            total,
            total,
            format!("Split document into {total} PDF file(s)"),
        );
        Ok(output_paths)
    }

    /// Splits `source` into multiple PDF files, one per range specification in `range_specs`.
    ///
    /// # Errors
    ///
    /// Returns [`PdfError`] if `range_specs` is empty, any range fails [`PageRangeSelection::parse`],
    /// the operation is cancelled, or an output file cannot be written atomically.
    pub fn split_by_ranges_with_context(
        source: &Path,
        range_specs: &[&str],
        output_dir: &Path,
        base_name: &str,
        password: Option<&str>,
        mut ctx: OperationContext<'_>,
    ) -> Result<Vec<PathBuf>, PdfError> {
        ctx.check_cancelled()?;
        if range_specs.is_empty() {
            return Err(PdfError::InvalidPdfReason(
                "No split ranges provided".into(),
            ));
        }
        if !source.is_file() {
            return Err(PdfError::FileNotFound(source.display().to_string()));
        }
        if !output_dir.is_dir() {
            return Err(PdfError::FileNotFound(format!(
                "Output directory '{}' not found or is not a directory",
                output_dir.display()
            )));
        }
        let trimmed_base = base_name.trim();
        if trimmed_base.is_empty() {
            return Err(PdfError::InvalidPdfReason(
                "Base name cannot be empty".into(),
            ));
        }

        ctx.emit(
            PdfOperationStage::Preparing,
            0,
            0,
            format!("Preparing range split for {}", display_file_name(source)),
        );
        ctx.emit(
            PdfOperationStage::ReadingSource,
            0,
            0,
            format!("Reading {}", display_file_name(source)),
        );

        let gate = pdfium_ffi_gate();
        let mut ffi_guard = Some(gate.acquire(FfiPriority::Background)?);
        let pdfium = process_pdfium()?;
        let mut src_doc = Some(
            pdfium
                .load_pdf_from_file(source, password)
                .map_err(|error| map_pdfium_load_error(error, password.is_some()))?,
        );

        let total_pages_raw = src_doc
            .as_ref()
            .ok_or_else(|| PdfError::InvalidPdfReason("Source PDF unavailable".into()))?
            .pages()
            .len();
        let validated_total =
            validate_operation_page_count(total_pages_raw, "Source PDF contains no pages")?;

        let mut selections = Vec::with_capacity(range_specs.len());
        let mut total_pages_work: u32 = 0;
        for spec in range_specs {
            let selection = PageRangeSelection::parse(spec, validated_total).map_err(|err| {
                PdfError::InvalidPdf {
                    source: Arc::new(err),
                }
            })?;
            let count_u32 = u32::try_from(selection.len()).unwrap_or(u32::MAX);
            total_pages_work = total_pages_work.saturating_add(count_u32);
            selections.push(selection);
        }

        ctx.check_cancelled()?;
        let total_parts = selections.len();
        let mut output_paths = Vec::with_capacity(total_parts);
        let mut completed_pages: u32 = 0;

        let mut split_state = SplitLoopState {
            pdfium,
            gate,
            ffi_guard: &mut ffi_guard,
            src_doc: &mut src_doc,
            ctx: &mut ctx,
            output_dir,
            trimmed_base,
            output_paths: &mut output_paths,
        };
        for (part_idx, selection) in selections.iter().enumerate() {
            split_state.write_range_part(
                part_idx,
                total_parts,
                selection,
                total_pages_work,
                &mut completed_pages,
            )?;
        }

        ctx.emit(
            PdfOperationStage::Finalizing,
            total_pages_work,
            total_pages_work,
            format!("Split document into {total_parts} range PDF file(s)"),
        );
        Ok(output_paths)
    }
}

fn rollback_created_files(paths: &[PathBuf]) {
    for created_path in paths {
        let _ = std::fs::remove_file(created_path);
    }
}

struct SplitLoopState<'a, 'b, 'c> {
    pdfium: &'a Pdfium,
    gate: &'a PriorityFfiGate,
    ffi_guard: &'b mut Option<PriorityFfiGuard<'a>>,
    src_doc: &'b mut Option<PdfDocument<'a>>,
    ctx: &'b mut OperationContext<'c>,
    output_dir: &'b Path,
    trimmed_base: &'b str,
    output_paths: &'b mut Vec<PathBuf>,
}

impl SplitLoopState<'_, '_, '_> {
    fn abort(&mut self, error: PdfError) -> PdfError {
        if let Some(src_doc) = self.src_doc.take() {
            if self.ffi_guard.is_none() {
                match self.gate.acquire(FfiPriority::Background) {
                    Ok(guard) => *self.ffi_guard = Some(guard),
                    Err(lock_err) => {
                        tracing::error!(
                            error = %lock_err,
                            "Skipping source PDF drop because FFI gate is poisoned"
                        );
                        std::mem::forget(src_doc);
                        drop(self.ffi_guard.take());
                        rollback_created_files(self.output_paths);
                        return error;
                    }
                }
            }
            drop(src_doc);
        }
        drop(self.ffi_guard.take());
        rollback_created_files(self.output_paths);
        error
    }

    fn ensure_guard(&mut self) -> Result<(), PdfError> {
        if self.ffi_guard.is_none() {
            *self.ffi_guard = Some(self.gate.acquire(FfiPriority::Background)?);
        }
        Ok(())
    }

    fn finalize_part(
        &mut self,
        staged: StagedTempFile,
        out_path: PathBuf,
        is_last: bool,
    ) -> Result<(), PdfError> {
        if is_last {
            drop(self.src_doc.take());
        }
        drop(self.ffi_guard.take());
        if self.gate.has_interactive_waiters() {
            std::thread::yield_now();
        }
        if let Err(error) = self.ctx.check_cancelled() {
            drop(staged);
            return Err(self.abort(error));
        }
        if let Err(error) = staged.commit(&out_path) {
            return Err(self.abort(error));
        }
        self.output_paths.push(out_path);
        Ok(())
    }

    fn write_single_page(
        &mut self,
        page_idx: PdfPageIndex,
        total_pages: PdfPageIndex,
        total: u32,
    ) -> Result<(), PdfError> {
        if let Err(error) = self.ctx.check_cancelled() {
            return Err(self.abort(error));
        }
        if let Err(error) = self.ensure_guard() {
            return Err(self.abort(error));
        }
        let file_name = format!("{}_page_{}.pdf", self.trimmed_base, page_idx + 1);
        let out_path = self.output_dir.join(&file_name);

        let staged_result = (|| -> Result<StagedTempFile, PdfError> {
            let doc_ref = self
                .src_doc
                .as_ref()
                .ok_or_else(|| PdfError::InvalidPdfReason("Source PDF unavailable".into()))?;
            let mut page_doc = self.pdfium.create_new_pdf().map_err(map_pdfium_error)?;
            page_doc
                .pages_mut()
                .copy_page_from_document(doc_ref, page_idx, 0)
                .map_err(map_pdfium_error)?;
            self.ctx.check_cancelled()?;
            let mut staged = StagedTempFile::create(&out_path)?;
            if let Err(error) = page_doc.save_to_writer(&mut staged) {
                return Err(staged.map_save_error(error));
            }
            drop(page_doc);
            Ok(staged)
        })();

        let staged = match staged_result {
            Ok(staged) => staged,
            Err(error) => return Err(self.abort(error)),
        };

        self.finalize_part(staged, out_path, page_idx + 1 == total_pages)?;
        let step = u32::try_from(page_idx).unwrap_or(0).saturating_add(1);
        self.ctx.emit(
            PdfOperationStage::ProcessingPage,
            step,
            total,
            format!("Split page {step}/{total} -> {file_name}"),
        );
        Ok(())
    }

    fn write_range_part(
        &mut self,
        part_idx: usize,
        total_parts: usize,
        selection: &[PageIndex],
        total_pages_work: u32,
        completed_pages: &mut u32,
    ) -> Result<(), PdfError> {
        if let Err(error) = self.ctx.check_cancelled() {
            return Err(self.abort(error));
        }
        if let Err(error) = self.ensure_guard() {
            return Err(self.abort(error));
        }
        let file_name = format!("{}_part_{:03}.pdf", self.trimmed_base, part_idx + 1);
        let out_path = self.output_dir.join(&file_name);

        let staged_result = (|| -> Result<StagedTempFile, PdfError> {
            let mut part_doc = self.pdfium.create_new_pdf().map_err(map_pdfium_error)?;
            for &page_idx in selection {
                self.ctx.check_cancelled()?;
                if let Err(error) = self.ensure_guard() {
                    return Err(self.abort(error));
                }
                let doc_ref = self
                    .src_doc
                    .as_ref()
                    .ok_or_else(|| PdfError::InvalidPdfReason("Source PDF unavailable".into()))?;
                let p_idx = to_pdfium_page_index(page_idx)?;
                let dest_idx = part_doc.pages().len();
                part_doc
                    .pages_mut()
                    .copy_page_from_document(doc_ref, p_idx, dest_idx)
                    .map_err(map_pdfium_error)?;
                yield_ffi_between_pages(self.gate, self.ffi_guard)?;
                *completed_pages = completed_pages.saturating_add(1);
                self.ctx.emit(
                    PdfOperationStage::ProcessingPage,
                    *completed_pages,
                    total_pages_work,
                    format!(
                        "Copied page {} into {file_name} ({completed_pages}/{total_pages_work})",
                        page_idx.get().saturating_add(1)
                    ),
                );
            }
            self.ctx.check_cancelled()?;
            if let Err(error) = self.ensure_guard() {
                return Err(self.abort(error));
            }
            let mut staged = StagedTempFile::create(&out_path)?;
            if let Err(error) = part_doc.save_to_writer(&mut staged) {
                return Err(staged.map_save_error(error));
            }
            drop(part_doc);
            Ok(staged)
        })();

        let staged = match staged_result {
            Ok(staged) => staged,
            Err(error) => return Err(self.abort(error)),
        };

        self.finalize_part(staged, out_path, part_idx + 1 == total_parts)
    }
}
