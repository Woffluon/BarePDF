use std::path::Path;
use std::sync::Arc;

use barepdf_core::{PageCount, PdfError};
use pdfium_render::prelude::*;

use crate::pdfium_lifetime::{
    pdfium_ffi_gate, process_pdfium, yield_ffi_between_pages, FfiPriority, PriorityFfiGate,
    PriorityFfiGuard,
};
use crate::{display_file_name, OperationContext, PdfOperationStage};

use super::helpers::{
    map_pdfium_error, map_pdfium_load_error, save_pdf_doc_atomically_with_context,
    validate_operation_page_count,
};
use super::{PdfOperationInput, PdfOperations};

impl PdfOperations {
    /// Merges PDF inputs using optional borrowed passwords, cancellation, and progress reporting.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if inputs are empty, cancelled, any input file cannot be found or loaded
    /// with its password, or the output document cannot be created or saved.
    pub fn merge_files_with_context(
        inputs: &[PdfOperationInput<'_>],
        output: &Path,
        mut ctx: OperationContext<'_>,
    ) -> Result<(), PdfError> {
        ctx.check_cancelled()?;
        if inputs.is_empty() {
            return Err(PdfError::InvalidPdfReason(
                "No input files provided for merge".into(),
            ));
        }

        for input in inputs {
            if !input.path.is_file() {
                return Err(PdfError::FileNotFound(input.path.display().to_string()));
            }
        }

        let total_files = u32::try_from(inputs.len()).unwrap_or(u32::MAX);
        if total_files == 1 {
            ctx.emit(
                PdfOperationStage::Preparing,
                0,
                0,
                format!("Preparing merge for {}", display_file_name(inputs[0].path)),
            );
        } else {
            ctx.emit(
                PdfOperationStage::Preparing,
                0,
                100,
                format!("Preparing merge of {total_files} files"),
            );
        }

        let gate = pdfium_ffi_gate();
        let mut ffi_guard = Some(gate.acquire(FfiPriority::Background)?);
        let pdfium = process_pdfium()?;
        let mut new_doc = pdfium.create_new_pdf().map_err(map_pdfium_error)?;
        let mut merge_state = MergeProgressState {
            pdfium,
            new_doc: &mut new_doc,
            gate,
            ffi_guard: &mut ffi_guard,
            ctx: &mut ctx,
            total_files,
            total_merged_pages: 0,
        };
        for (file_idx, input) in inputs.iter().enumerate() {
            merge_state.merge_single_input(input, file_idx)?;
        }
        let total_merged_pages = merge_state.total_merged_pages;

        ctx.check_cancelled()?;
        let final_total = if total_files == 1 {
            total_merged_pages
        } else {
            100
        };
        ctx.emit(
            PdfOperationStage::EncodingOutput,
            final_total,
            final_total,
            "Writing merged PDF",
        );
        save_pdf_doc_atomically_with_context(new_doc, output, &mut ffi_guard, &ctx)?;
        ctx.emit(
            PdfOperationStage::Finalizing,
            final_total,
            final_total,
            format!("Merged {total_merged_pages} page(s) from {total_files} file(s)"),
        );
        Ok(())
    }
}

struct MergeProgressState<'a, 'b, 'c> {
    pdfium: &'a Pdfium,
    new_doc: &'b mut PdfDocument<'a>,
    gate: &'a PriorityFfiGate,
    ffi_guard: &'b mut Option<PriorityFfiGuard<'a>>,
    ctx: &'b mut OperationContext<'c>,
    total_files: u32,
    total_merged_pages: u32,
}

impl MergeProgressState<'_, '_, '_> {
    fn merge_single_input(
        &mut self,
        input: &PdfOperationInput<'_>,
        file_idx: usize,
    ) -> Result<(), PdfError> {
        self.ctx.check_cancelled()?;
        let file_idx_u32 = u32::try_from(file_idx).unwrap_or(u32::MAX);
        let file_step = file_idx_u32.saturating_add(1);
        let file_name = display_file_name(input.path);
        if self.total_files == 1 {
            self.ctx.emit(
                PdfOperationStage::ReadingSource,
                0,
                0,
                format!("Reading {file_name}"),
            );
        } else {
            let base_pct =
                u32::try_from((u64::from(file_idx_u32) * 100) / u64::from(self.total_files))
                    .unwrap_or(100);
            self.ctx.emit(
                PdfOperationStage::ReadingSource,
                base_pct,
                100,
                format!(
                    "Reading {file_name} (file {file_step}/{})",
                    self.total_files
                ),
            );
        }

        let src_doc = self
            .pdfium
            .load_pdf_from_file(input.path, input.password)
            .map_err(|error| map_pdfium_load_error(error, input.password.is_some()))?;
        let page_count = src_doc.pages().len();
        let src_pages = validate_operation_page_count(
            page_count,
            &format!("Input file '{}' contains no pages", input.path.display()),
        )?;
        self.total_merged_pages = self
            .total_merged_pages
            .checked_add(src_pages.get())
            .ok_or_else(|| {
                PdfError::InvalidPdfReason("Merged PDF page count exceeds supported range".into())
            })?;
        let merged_count = PageCount::new(self.total_merged_pages)
            .ok_or_else(|| PdfError::InvalidPdfReason("Merged PDF contains no pages".into()))?;
        barepdf_core::validate_document_page_count(merged_count).map_err(|error| {
            PdfError::InvalidPdf {
                source: Arc::new(error),
            }
        })?;

        let page_total = src_pages.get();
        for src_idx in 0..page_count {
            self.ctx.check_cancelled()?;
            let dest_idx = self.new_doc.pages().len();
            self.new_doc
                .pages_mut()
                .copy_page_from_document(&src_doc, src_idx, dest_idx)
                .map_err(map_pdfium_error)?;
            yield_ffi_between_pages(self.gate, self.ffi_guard)?;
            self.ctx.check_cancelled()?;
            let page_step = u32::try_from(src_idx).unwrap_or(0).saturating_add(1);
            if self.total_files == 1 {
                self.ctx.emit(
                    PdfOperationStage::ProcessingPage,
                    page_step,
                    page_total,
                    format!("Merged {file_name}: page {page_step}/{page_total}"),
                );
            } else {
                let pct = (u64::from(file_idx_u32) * 100
                    + (u64::from(page_step) * 100) / u64::from(page_total))
                    / u64::from(self.total_files);
                self.ctx.emit(
                    PdfOperationStage::ProcessingPage,
                    u32::try_from(pct).unwrap_or(100),
                    100,
                    format!(
                        "Merged {file_name}: page {page_step}/{page_total} (file {file_step}/{})",
                        self.total_files
                    ),
                );
            }
        }
        drop(src_doc);
        Ok(())
    }
}
