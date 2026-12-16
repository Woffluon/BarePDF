use std::collections::HashSet;
use std::io::{BufReader, BufWriter, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use barepdf_core::{
    pages_to_remove_to_retained_pages, validate_page_selection, AnnotationSaveMode,
    CompressionMode, CompressionReport, DocumentAnnotations, ImageDecoder, PageCount, PageCropRect,
    PageIndex, PageRangeSelection, PdfError, Rotation,
};
use pdfium_render::prelude::*;

use crate::jpeg_encoder::{encode_gray_jpeg, encode_rgb_jpeg};
use crate::pdfium_lifetime::{
    pdfium_ffi_gate, process_pdfium, yield_ffi_between_pages, FfiPriority, PriorityFfiGuard,
};
use crate::{display_file_name, OperationContext, PdfOperationStage, ProgressCallback};

/// Sizing rule applied when placing raster images onto PDF pages in
/// [`PdfOperations::images_to_pdf_with_context`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ImagePageSizing {
    FitImagePixelsAtDpi { dpi: f32 },
    FitA4PreserveAspect,
}

pub struct PdfOperationInput<'a> {
    path: &'a Path,
    password: Option<&'a str>,
}

impl<'a> PdfOperationInput<'a> {
    #[must_use]
    pub const fn new(path: &'a Path, password: Option<&'a str>) -> Self {
        Self { path, password }
    }
}

pub struct PdfOperations;

impl PdfOperations {
    /// Merges multiple PDF files in given order into a new PDF file.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if inputs are empty, any input file cannot be found or loaded,
    /// or the output document cannot be created or saved.
    pub fn merge_files(inputs: &[PathBuf], output: &Path) -> Result<(), PdfError> {
        let inputs = inputs
            .iter()
            .map(|path| PdfOperationInput::new(path, None))
            .collect::<Vec<_>>();
        Self::merge_files_with_passwords(&inputs, output)
    }

    /// Merges PDF inputs using a separate optional borrowed password for each file.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if inputs are empty, any input file cannot be found or loaded with its
    /// password, or the output document cannot be created or saved.
    pub fn merge_files_with_passwords(
        inputs: &[PdfOperationInput<'_>],
        output: &Path,
    ) -> Result<(), PdfError> {
        Self::merge_files_with_passwords_and_progress(inputs, output, None)
    }

    /// Merges PDF inputs using optional borrowed passwords while reporting progress.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if inputs are empty, any input file cannot be found or loaded with its
    /// password, or the output document cannot be created or saved.
    pub fn merge_files_with_passwords_and_progress(
        inputs: &[PdfOperationInput<'_>],
        output: &Path,
        progress: Option<ProgressCallback<'_>>,
    ) -> Result<(), PdfError> {
        Self::merge_files_with_context(inputs, output, OperationContext::new(None, progress))
    }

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
        let mut ffi_guard = Some(gate.acquire(FfiPriority::Background));
        let pdfium = process_pdfium()?;
        let mut new_doc = pdfium.create_new_pdf().map_err(map_pdfium_error)?;
        let mut total_merged_pages: u32 = 0;

        for (file_idx, input) in inputs.iter().enumerate() {
            ctx.check_cancelled()?;
            let file_idx_u32 = u32::try_from(file_idx).unwrap_or(u32::MAX);
            let file_step = file_idx_u32.saturating_add(1);
            let file_name = display_file_name(input.path);
            if total_files == 1 {
                ctx.emit(
                    PdfOperationStage::ReadingSource,
                    0,
                    0,
                    format!("Reading {file_name}"),
                );
            } else {
                let base_pct =
                    u32::try_from((u64::from(file_idx_u32) * 100) / u64::from(total_files))
                        .unwrap_or(100);
                ctx.emit(
                    PdfOperationStage::ReadingSource,
                    base_pct,
                    100,
                    format!("Reading {file_name} (file {file_step}/{total_files})"),
                );
            }

            let src_doc = pdfium
                .load_pdf_from_file(input.path, input.password)
                .map_err(|error| map_pdfium_load_error(error, input.password.is_some()))?;
            let page_count = src_doc.pages().len();
            let src_pages = validate_operation_page_count(
                page_count,
                &format!("Input file '{}' contains no pages", input.path.display()),
            )?;
            total_merged_pages =
                total_merged_pages
                    .checked_add(src_pages.get())
                    .ok_or_else(|| {
                        PdfError::InvalidPdfReason(
                            "Merged PDF page count exceeds supported range".into(),
                        )
                    })?;
            let merged_count = PageCount::new(total_merged_pages)
                .ok_or_else(|| PdfError::InvalidPdfReason("Merged PDF contains no pages".into()))?;
            barepdf_core::validate_document_page_count(merged_count)
                .map_err(|error| PdfError::InvalidPdfReason(error.to_string()))?;

            let page_total = src_pages.get();
            for src_idx in 0..page_count {
                ctx.check_cancelled()?;
                let dest_idx = new_doc.pages().len();
                new_doc
                    .pages_mut()
                    .copy_page_from_document(&src_doc, src_idx, dest_idx)
                    .map_err(map_pdfium_error)?;
                yield_ffi_between_pages(gate, &mut ffi_guard);
                ctx.check_cancelled()?;
                let page_step = u32::try_from(src_idx).unwrap_or(0).saturating_add(1);
                if total_files == 1 {
                    ctx.emit(
                        PdfOperationStage::ProcessingPage,
                        page_step,
                        page_total,
                        format!("Merged {file_name}: page {page_step}/{page_total}"),
                    );
                } else {
                    let pct = (u64::from(file_idx_u32) * 100
                        + (u64::from(page_step) * 100) / u64::from(page_total))
                        / u64::from(total_files);
                    ctx.emit(
                        PdfOperationStage::ProcessingPage,
                        u32::try_from(pct).unwrap_or(100),
                        100,
                        format!(
                            "Merged {file_name}: page {page_step}/{page_total} (file {file_step}/{total_files})"
                        ),
                    );
                }
            }
            drop(src_doc);
        }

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

    /// Extracts specific pages from source PDF into a new PDF file.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if pages list is empty, source file is missing or invalid,
    /// any page index is out of range, or the output file cannot be saved.
    pub fn extract_pages(
        source: &Path,
        pages: &[PageIndex],
        output: &Path,
    ) -> Result<(), PdfError> {
        Self::extract_pages_with_password(source, pages, output, None)
    }

    /// Extracts specific pages using an optional borrowed source password.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if pages are empty, the source cannot be loaded with the password,
    /// a page index is out of range, or the output cannot be saved.
    pub fn extract_pages_with_password(
        source: &Path,
        pages: &[PageIndex],
        output: &Path,
        password: Option<&str>,
    ) -> Result<(), PdfError> {
        Self::extract_pages_with_password_and_progress(source, pages, output, password, None)
    }

    /// Extracts specific pages using an optional borrowed source password while reporting progress.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if pages are empty, the source cannot be loaded with the password,
    /// a page index is out of range, or the output cannot be saved.
    pub fn extract_pages_with_password_and_progress(
        source: &Path,
        pages: &[PageIndex],
        output: &Path,
        password: Option<&str>,
        progress: Option<ProgressCallback<'_>>,
    ) -> Result<(), PdfError> {
        Self::extract_pages_with_context(
            source,
            pages,
            output,
            password,
            OperationContext::new(None, progress),
        )
    }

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
        let mut ffi_guard = Some(gate.acquire(FfiPriority::Background));
        let pdfium = process_pdfium()?;
        let src_doc = pdfium
            .load_pdf_from_file(source, password)
            .map_err(|error| map_pdfium_load_error(error, password.is_some()))?;

        let total_pages =
            validate_operation_page_count(src_doc.pages().len(), "Source PDF contains no pages")?;

        validate_page_selection(pages, total_pages)
            .map_err(|e| PdfError::InvalidPdfReason(e.to_string()))?;

        let extracted_raw = u32::try_from(pages.len()).map_err(|_| {
            PdfError::InvalidPdfReason("Extracted page count exceeds supported range".into())
        })?;
        let extracted_count = PageCount::new(extracted_raw).ok_or_else(|| {
            PdfError::InvalidPdfReason("No pages specified for extraction".into())
        })?;
        barepdf_core::validate_document_page_count(extracted_count)
            .map_err(|error| PdfError::InvalidPdfReason(error.to_string()))?;

        let mut new_doc = pdfium.create_new_pdf().map_err(map_pdfium_error)?;
        for (idx, page_idx) in pages.iter().enumerate() {
            ctx.check_cancelled()?;
            let p_idx = to_pdfium_page_index(*page_idx)?;
            let dest_idx = new_doc.pages().len();
            new_doc
                .pages_mut()
                .copy_page_from_document(&src_doc, p_idx, dest_idx)
                .map_err(map_pdfium_error)?;
            yield_ffi_between_pages(gate, &mut ffi_guard);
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

    /// Splits a PDF into single-page PDF files saved in output_dir.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if source file or output directory is missing,
    /// base name is empty, source contains no pages, or any single-page file cannot be saved.
    pub fn split_into_single_pages(
        source: &Path,
        output_dir: &Path,
        base_name: &str,
    ) -> Result<Vec<PathBuf>, PdfError> {
        Self::split_into_single_pages_with_password(source, output_dir, base_name, None)
    }

    /// Splits a PDF using an optional borrowed source password.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if the source cannot be loaded with the password, the output directory
    /// is missing, the base name is empty, or a page output cannot be saved.
    pub fn split_into_single_pages_with_password(
        source: &Path,
        output_dir: &Path,
        base_name: &str,
        password: Option<&str>,
    ) -> Result<Vec<PathBuf>, PdfError> {
        Self::split_into_single_pages_with_password_and_progress(
            source, output_dir, base_name, password, None,
        )
    }

    /// Splits a PDF using an optional borrowed source password while reporting progress.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if the source cannot be loaded with the password, the output directory
    /// is missing, the base name is empty, or a page output cannot be saved.
    pub fn split_into_single_pages_with_password_and_progress(
        source: &Path,
        output_dir: &Path,
        base_name: &str,
        password: Option<&str>,
        progress: Option<ProgressCallback<'_>>,
    ) -> Result<Vec<PathBuf>, PdfError> {
        Self::split_into_single_pages_with_context(
            source,
            output_dir,
            base_name,
            password,
            OperationContext::new(None, progress),
        )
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
        let mut ffi_guard = Some(gate.acquire(FfiPriority::Background));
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
        for i in 0..total_pages {
            if let Err(error) = ctx.check_cancelled() {
                if ffi_guard.is_none() {
                    ffi_guard = Some(gate.acquire(FfiPriority::Background));
                }
                drop(src_doc.take());
                drop(ffi_guard.take());
                rollback_created_files(&output_paths);
                return Err(error);
            }
            if ffi_guard.is_none() {
                ffi_guard = Some(gate.acquire(FfiPriority::Background));
            }
            let file_name = format!("{trimmed_base}_page_{}.pdf", i + 1);
            let out_path = output_dir.join(&file_name);

            let staged_result = (|| -> Result<StagedTempFile, PdfError> {
                let doc_ref = src_doc
                    .as_ref()
                    .ok_or_else(|| PdfError::InvalidPdfReason("Source PDF unavailable".into()))?;
                let mut page_doc = pdfium.create_new_pdf().map_err(map_pdfium_error)?;
                page_doc
                    .pages_mut()
                    .copy_page_from_document(doc_ref, i, 0)
                    .map_err(map_pdfium_error)?;
                ctx.check_cancelled()?;
                let mut staged = StagedTempFile::create(&out_path)?;
                if let Err(error) = page_doc.save_to_writer(&mut staged) {
                    return Err(staged.map_save_error(error));
                }
                drop(page_doc);
                Ok(staged)
            })();

            let staged = match staged_result {
                Ok(staged) => staged,
                Err(error) => {
                    drop(src_doc.take());
                    drop(ffi_guard.take());
                    rollback_created_files(&output_paths);
                    return Err(error);
                }
            };

            if i + 1 == total_pages {
                drop(src_doc.take());
            }
            drop(ffi_guard.take());
            if gate.has_interactive_waiters() {
                std::thread::yield_now();
            }

            if let Err(error) = ctx.check_cancelled() {
                drop(staged);
                if src_doc.is_some() {
                    let _guard = gate.acquire(FfiPriority::Background);
                    drop(src_doc.take());
                }
                rollback_created_files(&output_paths);
                return Err(error);
            }

            if let Err(error) = staged.commit(&out_path) {
                if src_doc.is_some() {
                    let _guard = gate.acquire(FfiPriority::Background);
                    drop(src_doc.take());
                }
                rollback_created_files(&output_paths);
                return Err(error);
            }
            output_paths.push(out_path);
            let step = u32::try_from(i).unwrap_or(0).saturating_add(1);
            ctx.emit(
                PdfOperationStage::ProcessingPage,
                step,
                total,
                format!("Split page {step}/{total} -> {file_name}"),
            );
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
        let mut ffi_guard = Some(gate.acquire(FfiPriority::Background));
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
            let selection = PageRangeSelection::parse(spec, validated_total)
                .map_err(|err| PdfError::InvalidPdfReason(err.to_string()))?;
            let count_u32 = u32::try_from(selection.len()).unwrap_or(u32::MAX);
            total_pages_work = total_pages_work.saturating_add(count_u32);
            selections.push(selection);
        }

        ctx.check_cancelled()?;
        let total_parts = selections.len();
        let mut output_paths = Vec::with_capacity(total_parts);
        let mut completed_pages: u32 = 0;

        for (part_idx, selection) in selections.iter().enumerate() {
            if let Err(error) = ctx.check_cancelled() {
                if ffi_guard.is_none() {
                    ffi_guard = Some(gate.acquire(FfiPriority::Background));
                }
                drop(src_doc.take());
                drop(ffi_guard.take());
                rollback_created_files(&output_paths);
                return Err(error);
            }
            if ffi_guard.is_none() {
                ffi_guard = Some(gate.acquire(FfiPriority::Background));
            }
            let file_name = format!("{trimmed_base}_part_{:03}.pdf", part_idx + 1);
            let out_path = output_dir.join(&file_name);

            let staged_result = (|| -> Result<StagedTempFile, PdfError> {
                let mut part_doc = pdfium.create_new_pdf().map_err(map_pdfium_error)?;
                for &page_idx in selection {
                    ctx.check_cancelled()?;
                    if ffi_guard.is_none() {
                        ffi_guard = Some(gate.acquire(FfiPriority::Background));
                    }
                    let doc_ref = src_doc.as_ref().ok_or_else(|| {
                        PdfError::InvalidPdfReason("Source PDF unavailable".into())
                    })?;
                    let p_idx = to_pdfium_page_index(page_idx)?;
                    let dest_idx = part_doc.pages().len();
                    part_doc
                        .pages_mut()
                        .copy_page_from_document(doc_ref, p_idx, dest_idx)
                        .map_err(map_pdfium_error)?;
                    yield_ffi_between_pages(gate, &mut ffi_guard);
                    completed_pages = completed_pages.saturating_add(1);
                    ctx.emit(
                        PdfOperationStage::ProcessingPage,
                        completed_pages,
                        total_pages_work,
                        format!(
                            "Copied page {} into {file_name} ({completed_pages}/{total_pages_work})",
                            page_idx.get().saturating_add(1)
                        ),
                    );
                }
                ctx.check_cancelled()?;
                if ffi_guard.is_none() {
                    ffi_guard = Some(gate.acquire(FfiPriority::Background));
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
                Err(error) => {
                    if ffi_guard.is_none() {
                        ffi_guard = Some(gate.acquire(FfiPriority::Background));
                    }
                    drop(src_doc.take());
                    drop(ffi_guard.take());
                    rollback_created_files(&output_paths);
                    return Err(error);
                }
            };

            if part_idx + 1 == total_parts {
                drop(src_doc.take());
            }
            drop(ffi_guard.take());
            if gate.has_interactive_waiters() {
                std::thread::yield_now();
            }

            if let Err(error) = ctx.check_cancelled() {
                drop(staged);
                if src_doc.is_some() {
                    let _guard = gate.acquire(FfiPriority::Background);
                    drop(src_doc.take());
                }
                rollback_created_files(&output_paths);
                return Err(error);
            }

            if let Err(error) = staged.commit(&out_path) {
                if src_doc.is_some() {
                    let _guard = gate.acquire(FfiPriority::Background);
                    drop(src_doc.take());
                }
                rollback_created_files(&output_paths);
                return Err(error);
            }
            output_paths.push(out_path);
        }

        ctx.emit(
            PdfOperationStage::Finalizing,
            total_pages_work,
            total_pages_work,
            format!("Split document into {total_parts} range PDF file(s)"),
        );
        Ok(output_paths)
    }

    /// Deletes specified pages from source PDF and writes the result to output.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if source file is missing, source contains no pages,
    /// any removal page index is out of bounds, all pages would be deleted,
    /// or output file cannot be saved.
    pub fn delete_pages(
        source: &Path,
        pages_to_remove: &[PageIndex],
        output: &Path,
    ) -> Result<(), PdfError> {
        Self::delete_pages_with_password(source, pages_to_remove, output, None)
    }

    /// Deletes specified pages using an optional borrowed source password.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if the source cannot be loaded with the password, a removal index is
    /// invalid, all pages would be removed, or the output cannot be saved.
    pub fn delete_pages_with_password(
        source: &Path,
        pages_to_remove: &[PageIndex],
        output: &Path,
        password: Option<&str>,
    ) -> Result<(), PdfError> {
        Self::delete_pages_with_password_and_progress(
            source,
            pages_to_remove,
            output,
            password,
            None,
        )
    }

    /// Deletes specified pages using an optional borrowed source password while reporting progress.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if the source cannot be loaded with the password, a removal index is
    /// invalid, all pages would be removed, or the output cannot be saved.
    pub fn delete_pages_with_password_and_progress(
        source: &Path,
        pages_to_remove: &[PageIndex],
        output: &Path,
        password: Option<&str>,
        progress: Option<ProgressCallback<'_>>,
    ) -> Result<(), PdfError> {
        Self::delete_pages_with_context(
            source,
            pages_to_remove,
            output,
            password,
            OperationContext::new(None, progress),
        )
    }

    /// Deletes specified pages with cooperative cancellation and progress reporting.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if cancelled, the source cannot be loaded with the password, a removal
    /// index is invalid, all pages would be removed, or the output cannot be saved.
    pub fn delete_pages_with_context(
        source: &Path,
        pages_to_remove: &[PageIndex],
        output: &Path,
        password: Option<&str>,
        mut ctx: OperationContext<'_>,
    ) -> Result<(), PdfError> {
        ctx.check_cancelled()?;
        if !source.is_file() {
            return Err(PdfError::FileNotFound(source.display().to_string()));
        }

        ctx.emit(
            PdfOperationStage::Preparing,
            0,
            0,
            format!("Preparing page deletion for {}", display_file_name(source)),
        );
        ctx.emit(
            PdfOperationStage::ReadingSource,
            0,
            0,
            format!("Reading {}", display_file_name(source)),
        );

        let gate = pdfium_ffi_gate();
        let mut ffi_guard = Some(gate.acquire(FfiPriority::Background));
        let pdfium = process_pdfium()?;
        let src_doc = pdfium
            .load_pdf_from_file(source, password)
            .map_err(|error| map_pdfium_load_error(error, password.is_some()))?;

        let total_pages =
            validate_operation_page_count(src_doc.pages().len(), "Source PDF contains no pages")?;

        let retained_pages = pages_to_remove_to_retained_pages(total_pages, pages_to_remove)
            .map_err(|e| PdfError::InvalidPdfReason(e.to_string()))?;
        let total = u32::try_from(retained_pages.len()).unwrap_or(u32::MAX);

        let mut new_doc = pdfium.create_new_pdf().map_err(map_pdfium_error)?;
        for (idx, page_idx) in retained_pages.iter().enumerate() {
            ctx.check_cancelled()?;
            let p_idx = to_pdfium_page_index(*page_idx)?;
            let dest_idx = new_doc.pages().len();
            new_doc
                .pages_mut()
                .copy_page_from_document(&src_doc, p_idx, dest_idx)
                .map_err(map_pdfium_error)?;
            yield_ffi_between_pages(gate, &mut ffi_guard);
            ctx.check_cancelled()?;
            let step = u32::try_from(idx).unwrap_or(0).saturating_add(1);
            let display_page = page_idx.get().saturating_add(1);
            ctx.emit(
                PdfOperationStage::ProcessingPage,
                step,
                total,
                format!("Retained page {display_page} ({step}/{total})"),
            );
        }

        drop(src_doc);
        ctx.check_cancelled()?;
        ctx.emit(
            PdfOperationStage::EncodingOutput,
            total,
            total,
            "Writing updated PDF",
        );
        save_pdf_doc_atomically_with_context(new_doc, output, &mut ffi_guard, &ctx)?;
        ctx.emit(
            PdfOperationStage::Finalizing,
            total,
            total,
            format!("Saved PDF with {total} remaining page(s)"),
        );
        Ok(())
    }

    /// Rotates specified pages in source PDF by given rotation and writes to output.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if source file is missing, source contains no pages,
    /// any rotation page index is out of bounds, or output file cannot be saved.
    pub fn rotate_pages(
        source: &Path,
        rotations: &[(PageIndex, Rotation)],
        output: &Path,
    ) -> Result<(), PdfError> {
        Self::rotate_pages_with_password(source, rotations, output, None)
    }

    /// Rotates specified pages using an optional borrowed source password.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if the source cannot be loaded with the password, a rotation page index
    /// is invalid, or the output cannot be saved.
    pub fn rotate_pages_with_password(
        source: &Path,
        rotations: &[(PageIndex, Rotation)],
        output: &Path,
        password: Option<&str>,
    ) -> Result<(), PdfError> {
        Self::rotate_pages_with_password_and_progress(source, rotations, output, password, None)
    }

    /// Rotates specified pages using an optional borrowed source password while reporting progress.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if the source cannot be loaded with the password, a rotation page index
    /// is invalid, or the output cannot be saved.
    pub fn rotate_pages_with_password_and_progress(
        source: &Path,
        rotations: &[(PageIndex, Rotation)],
        output: &Path,
        password: Option<&str>,
        progress: Option<ProgressCallback<'_>>,
    ) -> Result<(), PdfError> {
        Self::rotate_pages_with_context(
            source,
            rotations,
            output,
            password,
            OperationContext::new(None, progress),
        )
    }

    /// Rotates specified pages with cooperative cancellation and progress reporting.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if cancelled, the source cannot be loaded with the password, a rotation
    /// page index is invalid, or the output cannot be saved.
    pub fn rotate_pages_with_context(
        source: &Path,
        rotations: &[(PageIndex, Rotation)],
        output: &Path,
        password: Option<&str>,
        mut ctx: OperationContext<'_>,
    ) -> Result<(), PdfError> {
        ctx.check_cancelled()?;
        if !source.is_file() {
            return Err(PdfError::FileNotFound(source.display().to_string()));
        }

        ctx.emit(
            PdfOperationStage::Preparing,
            0,
            0,
            format!("Preparing page rotation for {}", display_file_name(source)),
        );
        ctx.emit(
            PdfOperationStage::ReadingSource,
            0,
            0,
            format!("Reading {}", display_file_name(source)),
        );

        let gate = pdfium_ffi_gate();
        let mut ffi_guard = Some(gate.acquire(FfiPriority::Background));
        let pdfium = process_pdfium()?;
        let src_doc = pdfium
            .load_pdf_from_file(source, password)
            .map_err(|error| map_pdfium_load_error(error, password.is_some()))?;

        let total_pages = src_doc.pages().len();
        let total_pages_u32 =
            validate_operation_page_count(total_pages, "Source PDF contains no pages")?.get();

        for (page_idx, _) in rotations {
            if page_idx.get() >= total_pages_u32 {
                return Err(PdfError::InvalidPdfReason(format!(
                    "Page index {} is out of bounds (document has {} pages)",
                    page_idx.get() + 1,
                    total_pages
                )));
            }
        }

        let rot_total = u32::try_from(rotations.len()).unwrap_or(u32::MAX);
        let total_work = total_pages_u32.saturating_add(rot_total);

        let mut new_doc = pdfium.create_new_pdf().map_err(map_pdfium_error)?;
        for src_idx in 0..total_pages {
            ctx.check_cancelled()?;
            new_doc
                .pages_mut()
                .copy_page_from_document(&src_doc, src_idx, src_idx)
                .map_err(map_pdfium_error)?;
            yield_ffi_between_pages(gate, &mut ffi_guard);
            ctx.check_cancelled()?;
            let step = u32::try_from(src_idx).unwrap_or(0).saturating_add(1);
            ctx.emit(
                PdfOperationStage::ProcessingPage,
                step,
                total_work,
                format!("Copied page {step}/{total_pages_u32}"),
            );
        }

        for (idx, (page_idx, rotation)) in rotations.iter().enumerate() {
            ctx.check_cancelled()?;
            let p_idx = to_pdfium_page_index(*page_idx)?;
            let mut page = new_doc.pages_mut().get(p_idx).map_err(map_pdfium_error)?;
            page.set_rotation(to_pdfium_rotation(*rotation));
            drop(page);
            yield_ffi_between_pages(gate, &mut ffi_guard);
            ctx.check_cancelled()?;
            let rot_step = u32::try_from(idx).unwrap_or(0).saturating_add(1);
            let overall_step = total_pages_u32.saturating_add(rot_step);
            let display_page = page_idx.get().saturating_add(1);
            ctx.emit(
                PdfOperationStage::ProcessingPage,
                overall_step,
                total_work,
                format!(
                    "Rotated page {display_page} by {} deg ({rot_step}/{rot_total})",
                    rotation_degrees(*rotation)
                ),
            );
        }

        drop(src_doc);
        ctx.check_cancelled()?;
        ctx.emit(
            PdfOperationStage::EncodingOutput,
            total_work,
            total_work,
            "Writing rotated PDF",
        );
        save_pdf_doc_atomically_with_context(new_doc, output, &mut ffi_guard, &ctx)?;
        ctx.emit(
            PdfOperationStage::Finalizing,
            total_work,
            total_work,
            format!("Rotated {rot_total} page(s)"),
        );
        Ok(())
    }

    /// Reorders pages in source PDF according to new_order and writes to output.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if source file is missing, new_order is empty,
    /// new_order length does not match page count, duplicate or out-of-bounds indices are present,
    /// or output file cannot be saved.
    pub fn reorder_pages(
        source: &Path,
        new_order: &[PageIndex],
        output: &Path,
    ) -> Result<(), PdfError> {
        Self::reorder_pages_with_password(source, new_order, output, None)
    }

    /// Reorders pages using an optional borrowed source password.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if the source cannot be loaded with the password, the order is invalid,
    /// or the output cannot be saved.
    pub fn reorder_pages_with_password(
        source: &Path,
        new_order: &[PageIndex],
        output: &Path,
        password: Option<&str>,
    ) -> Result<(), PdfError> {
        Self::reorder_pages_with_password_and_progress(source, new_order, output, password, None)
    }

    /// Reorders pages using an optional borrowed source password while reporting progress.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if the source cannot be loaded with the password, the order is invalid,
    /// or the output cannot be saved.
    pub fn reorder_pages_with_password_and_progress(
        source: &Path,
        new_order: &[PageIndex],
        output: &Path,
        password: Option<&str>,
        progress: Option<ProgressCallback<'_>>,
    ) -> Result<(), PdfError> {
        Self::reorder_pages_with_context(
            source,
            new_order,
            output,
            password,
            OperationContext::new(None, progress),
        )
    }

    /// Reorders pages with cooperative cancellation and progress reporting.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if cancelled, the source cannot be loaded with the password, the order
    /// is invalid, or the output cannot be saved.
    pub fn reorder_pages_with_context(
        source: &Path,
        new_order: &[PageIndex],
        output: &Path,
        password: Option<&str>,
        mut ctx: OperationContext<'_>,
    ) -> Result<(), PdfError> {
        ctx.check_cancelled()?;
        if !source.is_file() {
            return Err(PdfError::FileNotFound(source.display().to_string()));
        }
        if new_order.is_empty() {
            return Err(PdfError::InvalidPdfReason(
                "New page order cannot be empty".into(),
            ));
        }

        let total = u32::try_from(new_order.len()).unwrap_or(u32::MAX);
        ctx.emit(
            PdfOperationStage::Preparing,
            0,
            total,
            format!("Preparing page reorder for {total} page(s)"),
        );
        ctx.emit(
            PdfOperationStage::ReadingSource,
            0,
            total,
            format!("Reading {}", display_file_name(source)),
        );

        let gate = pdfium_ffi_gate();
        let mut ffi_guard = Some(gate.acquire(FfiPriority::Background));
        let pdfium = process_pdfium()?;
        let src_doc = pdfium
            .load_pdf_from_file(source, password)
            .map_err(|error| map_pdfium_load_error(error, password.is_some()))?;

        let total_pages = src_doc.pages().len();
        let total_pages_u32 =
            validate_operation_page_count(total_pages, "Source PDF contains no pages")?.get();

        if new_order.len() != total_pages as usize {
            return Err(PdfError::InvalidPdfReason(format!(
                "Reorder list length ({}) does not match document page count ({})",
                new_order.len(),
                total_pages
            )));
        }

        let mut seen = HashSet::with_capacity(new_order.len());
        for page_idx in new_order {
            if page_idx.get() >= total_pages_u32 {
                return Err(PdfError::InvalidPdfReason(format!(
                    "Page index {} is out of bounds (document has {} pages)",
                    page_idx.get() + 1,
                    total_pages
                )));
            }
            if !seen.insert(page_idx.get()) {
                return Err(PdfError::InvalidPdfReason(format!(
                    "Duplicate page index {} in reorder list",
                    page_idx.get() + 1
                )));
            }
        }

        let mut new_doc = pdfium.create_new_pdf().map_err(map_pdfium_error)?;
        for (idx, page_idx) in new_order.iter().enumerate() {
            ctx.check_cancelled()?;
            let p_idx = to_pdfium_page_index(*page_idx)?;
            let dest_idx = new_doc.pages().len();
            new_doc
                .pages_mut()
                .copy_page_from_document(&src_doc, p_idx, dest_idx)
                .map_err(map_pdfium_error)?;
            yield_ffi_between_pages(gate, &mut ffi_guard);
            ctx.check_cancelled()?;
            let step = u32::try_from(idx).unwrap_or(0).saturating_add(1);
            let display_page = page_idx.get().saturating_add(1);
            ctx.emit(
                PdfOperationStage::ProcessingPage,
                step,
                total,
                format!("Moved source page {display_page} to position {step}/{total}"),
            );
        }

        drop(src_doc);
        ctx.check_cancelled()?;
        ctx.emit(
            PdfOperationStage::EncodingOutput,
            total,
            total,
            "Writing reordered PDF",
        );
        save_pdf_doc_atomically_with_context(new_doc, output, &mut ffi_guard, &ctx)?;
        ctx.emit(
            PdfOperationStage::Finalizing,
            total,
            total,
            format!("Reordered {total} page(s)"),
        );
        Ok(())
    }

    /// Crops specified pages in source PDF according to crops and writes to output.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if source file is missing, cannot be loaded,
    /// any crop page index is out of bounds, crop dimensions are invalid, or output cannot be saved.
    pub fn crop_pages(
        source: &Path,
        crops: &[PageCropRect],
        output: &Path,
    ) -> Result<(), PdfError> {
        Self::crop_pages_with_password(source, crops, output, None)
    }

    /// Crops specified pages in source PDF using an optional borrowed source password.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if source file is missing, cannot be loaded with the password,
    /// any crop page index is out of bounds, crop dimensions are invalid, or output cannot be saved.
    pub fn crop_pages_with_password(
        source: &Path,
        crops: &[PageCropRect],
        output: &Path,
        password: Option<&str>,
    ) -> Result<(), PdfError> {
        Self::crop_pages_with_password_and_progress(source, crops, output, password, None)
    }

    /// Crops specified pages using an optional borrowed source password while reporting progress.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if source file is missing, cannot be loaded with the password,
    /// any crop page index is out of bounds, crop dimensions are invalid, or output cannot be saved.
    pub fn crop_pages_with_password_and_progress(
        source: &Path,
        crops: &[PageCropRect],
        output: &Path,
        password: Option<&str>,
        progress: Option<ProgressCallback<'_>>,
    ) -> Result<(), PdfError> {
        Self::crop_pages_with_context(
            source,
            crops,
            output,
            password,
            OperationContext::new(None, progress),
        )
    }

    /// Crops specified pages with cooperative cancellation and progress reporting.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if cancelled, source file is missing, cannot be loaded with the password,
    /// any crop page index is out of bounds, crop dimensions are invalid, or output cannot be saved.
    pub fn crop_pages_with_context(
        source: &Path,
        crops: &[PageCropRect],
        output: &Path,
        password: Option<&str>,
        mut ctx: OperationContext<'_>,
    ) -> Result<(), PdfError> {
        ctx.check_cancelled()?;
        if !source.is_file() {
            return Err(PdfError::FileNotFound(source.display().to_string()));
        }

        let total = u32::try_from(crops.len()).unwrap_or(u32::MAX);
        ctx.emit(
            PdfOperationStage::Preparing,
            0,
            total,
            format!("Preparing crop for {total} page(s)"),
        );
        ctx.emit(
            PdfOperationStage::ReadingSource,
            0,
            total,
            format!("Reading {}", display_file_name(source)),
        );

        let gate = pdfium_ffi_gate();
        let mut ffi_guard = Some(gate.acquire(FfiPriority::Background));
        let pdfium = process_pdfium()?;
        let mut doc = pdfium
            .load_pdf_from_file(source, password)
            .map_err(|error| map_pdfium_load_error(error, password.is_some()))?;

        let total_pages = doc.pages().len();
        let total_pages_u32 =
            validate_operation_page_count(total_pages, "Source PDF contains no pages")?.get();

        for crop in crops {
            if crop.page_index.get() >= total_pages_u32 {
                return Err(PdfError::InvalidPdfReason(format!(
                    "Page index {} is out of bounds (document has {} pages)",
                    crop.page_index.get() + 1,
                    total_pages
                )));
            }
            if crop.left >= crop.right || crop.bottom >= crop.top {
                return Err(PdfError::InvalidPdfReason(format!(
                    "Invalid crop box dimensions for page {}: left={}, bottom={}, right={}, top={}",
                    crop.page_index.get() + 1,
                    crop.left,
                    crop.bottom,
                    crop.right,
                    crop.top
                )));
            }
        }

        for (idx, crop) in crops.iter().enumerate() {
            ctx.check_cancelled()?;
            let p_idx = to_pdfium_page_index(crop.page_index)?;
            let mut page = doc.pages_mut().get(p_idx).map_err(map_pdfium_error)?;
            let rect = PdfRect::new_from_values(crop.bottom, crop.left, crop.top, crop.right);
            page.boundaries_mut()
                .set_crop(rect)
                .map_err(map_pdfium_error)?;
            page.boundaries_mut()
                .set_media(rect)
                .map_err(map_pdfium_error)?;
            drop(page);
            yield_ffi_between_pages(gate, &mut ffi_guard);
            ctx.check_cancelled()?;
            let step = u32::try_from(idx).unwrap_or(0).saturating_add(1);
            let display_page = crop.page_index.get().saturating_add(1);
            ctx.emit(
                PdfOperationStage::ProcessingPage,
                step,
                total,
                format!("Cropped page {display_page} ({step}/{total})"),
            );
        }

        ctx.check_cancelled()?;
        ctx.emit(
            PdfOperationStage::EncodingOutput,
            total,
            total,
            "Writing cropped PDF",
        );
        save_pdf_doc_atomically_with_context(doc, output, &mut ffi_guard, &ctx)?;
        ctx.emit(
            PdfOperationStage::Finalizing,
            total,
            total,
            format!("Cropped {total} page(s)"),
        );
        Ok(())
    }

    /// Flattens annotations into the PDF and writes to output. Alias for `save_with_annotations`.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if source file is missing, cannot be loaded, or output file cannot be saved.
    pub fn save_annotations(
        source: &Path,
        annotations: &barepdf_core::DocumentAnnotations,
        output: &Path,
    ) -> Result<(), PdfError> {
        Self::save_with_annotations(source, annotations, output)
    }

    /// Flattens annotations into the PDF using an optional password. Alias for `save_with_annotations_with_password`.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if source file is missing, cannot be loaded with the password, or output file cannot be saved.
    pub fn save_annotations_with_password(
        source: &Path,
        annotations: &barepdf_core::DocumentAnnotations,
        output: &Path,
        password: Option<&str>,
    ) -> Result<(), PdfError> {
        Self::save_with_annotations_with_password(source, annotations, output, password)
    }

    /// Flattens highlights, ink strokes, signature stamps, and free text annotations into the PDF and writes to output.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if source file is missing, cannot be loaded, or output file cannot be saved.
    pub fn save_with_annotations(
        source: &Path,
        annotations: &barepdf_core::DocumentAnnotations,
        output: &Path,
    ) -> Result<(), PdfError> {
        Self::save_with_annotations_with_password(source, annotations, output, None)
    }

    /// Saves annotations to the PDF using the specified [`AnnotationSaveMode`] (`Native` by
    /// default for editable PDF annotations, `Flatten` to bake into page content).
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if source file is missing, cannot be loaded with the password,
    /// any annotation page index is out of bounds, or output file cannot be saved.
    pub fn save_annotations_with_mode(
        source: &Path,
        annotations: &DocumentAnnotations,
        output: &Path,
        password: Option<&str>,
        mode: AnnotationSaveMode,
    ) -> Result<(), PdfError> {
        Self::save_annotations_with_mode_and_context(
            source,
            annotations,
            output,
            password,
            mode,
            OperationContext::default(),
        )
    }

    /// Saves annotations to the PDF using the specified [`AnnotationSaveMode`] with cooperative
    /// cancellation and progress reporting.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if cancelled, source file is missing, cannot be loaded with the
    /// password, any annotation page index is out of bounds, or output file cannot be saved.
    pub fn save_annotations_with_mode_and_context(
        source: &Path,
        annotations: &DocumentAnnotations,
        output: &Path,
        password: Option<&str>,
        mode: AnnotationSaveMode,
        mut ctx: OperationContext<'_>,
    ) -> Result<(), PdfError> {
        ctx.check_cancelled()?;
        if !source.is_file() {
            return Err(PdfError::FileNotFound(source.display().to_string()));
        }

        ctx.emit(
            PdfOperationStage::Preparing,
            0,
            0,
            format!(
                "Preparing annotation save for {}",
                display_file_name(source)
            ),
        );
        ctx.emit(
            PdfOperationStage::ReadingSource,
            0,
            0,
            format!("Reading {}", display_file_name(source)),
        );

        let gate = pdfium_ffi_gate();
        let mut ffi_guard = Some(gate.acquire(FfiPriority::Background));
        let pdfium = process_pdfium()?;
        let mut doc = pdfium
            .load_pdf_from_file(source, password)
            .map_err(|error| map_pdfium_load_error(error, password.is_some()))?;

        let total_pages = doc.pages().len();
        let total_pages_u32 =
            validate_operation_page_count(total_pages, "Source PDF contains no pages")?.get();

        match mode {
            AnnotationSaveMode::Native => {
                write_annotations_to_pdfium_doc_with_context(
                    &mut doc,
                    annotations,
                    gate,
                    &mut ffi_guard,
                    &mut ctx,
                )?;
            }
            AnnotationSaveMode::Flatten => {
                flatten_annotations_to_pdfium_doc(
                    &mut doc,
                    annotations,
                    total_pages,
                    total_pages_u32,
                    gate,
                    &mut ffi_guard,
                    &mut ctx,
                )?;
            }
        }

        ctx.check_cancelled()?;
        ctx.emit(
            PdfOperationStage::EncodingOutput,
            total_pages_u32,
            total_pages_u32,
            "Writing annotated PDF",
        );
        save_pdf_doc_atomically_with_context(doc, output, &mut ffi_guard, &ctx)?;
        ctx.emit(
            PdfOperationStage::Finalizing,
            total_pages_u32,
            total_pages_u32,
            "Saved annotated PDF",
        );
        Ok(())
    }

    /// Flattens highlights, ink strokes, and signature stamps into the PDF using an optional borrowed password.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if source file is missing, cannot be loaded with the password, or output file cannot be saved.
    pub fn save_with_annotations_with_password(
        source: &Path,
        annotations: &DocumentAnnotations,
        output: &Path,
        password: Option<&str>,
    ) -> Result<(), PdfError> {
        Self::save_annotations_with_mode(
            source,
            annotations,
            output,
            password,
            AnnotationSaveMode::Flatten,
        )
    }

    /// Builds a PDF from a sequence of raster image files (`JPEG`, `PNG`, etc.).
    ///
    /// JPEG inputs are embedded directly via [`PdfPageImageObject::new_from_jpeg_reader`] without
    /// re-encoding; other formats are decoded page-by-page using `decoder` and dropped
    /// immediately after each page is added to stay within memory limits.
    ///
    /// # Errors
    ///
    /// Returns [`PdfError`] if `image_paths` is empty, cancelled, any input file is missing,
    /// a non-JPEG image is passed without a `decoder`, decoding fails, or the output PDF cannot be
    /// saved atomically.
    pub fn images_to_pdf_with_context(
        image_paths: &[PathBuf],
        output: &Path,
        sizing: ImagePageSizing,
        decoder: Option<&dyn ImageDecoder>,
        mut ctx: OperationContext<'_>,
    ) -> Result<(), PdfError> {
        ctx.check_cancelled()?;
        if image_paths.is_empty() {
            return Err(PdfError::InvalidPdfReason(
                "No input images provided for PDF creation".into(),
            ));
        }
        let image_count_u32 = u32::try_from(image_paths.len()).map_err(|_| {
            PdfError::InvalidPdfReason("Image count exceeds supported range".into())
        })?;
        let page_count = PageCount::new(image_count_u32).ok_or_else(|| {
            PdfError::InvalidPdfReason("No input images provided for PDF creation".into())
        })?;
        barepdf_core::validate_document_page_count(page_count)
            .map_err(|error| PdfError::InvalidPdfReason(error.to_string()))?;

        if let ImagePageSizing::FitImagePixelsAtDpi { dpi } = sizing {
            if !dpi.is_finite() || dpi <= 0.0 {
                return Err(PdfError::InvalidPdfReason(
                    "Image DPI must be a positive finite number".into(),
                ));
            }
        }

        for path in image_paths {
            if !path.is_file() {
                return Err(PdfError::FileNotFound(path.display().to_string()));
            }
        }

        ctx.emit(
            PdfOperationStage::Preparing,
            0,
            image_count_u32,
            format!("Preparing PDF from {image_count_u32} image(s)"),
        );

        let gate = pdfium_ffi_gate();
        let mut ffi_guard = Some(gate.acquire(FfiPriority::Background));
        let pdfium = process_pdfium()?;
        let mut doc = pdfium.create_new_pdf().map_err(map_pdfium_error)?;

        for (idx, path) in image_paths.iter().enumerate() {
            ctx.check_cancelled()?;
            let step = u32::try_from(idx).unwrap_or(0).saturating_add(1);
            let file_name = display_file_name(path);
            ctx.emit(
                PdfOperationStage::ReadingSource,
                step.saturating_sub(1),
                image_count_u32,
                format!("Reading image {file_name} ({step}/{image_count_u32})"),
            );

            let jpeg_dims = if is_jpeg_file(path)? {
                read_jpeg_dimensions(path)?
            } else {
                None
            };

            if let Some((img_w, img_h)) = jpeg_dims {
                validate_image_dimensions(img_w, img_h)?;
                let (page_w, page_h, draw_w, draw_h, offset_x, offset_y) =
                    compute_image_page_layout(img_w, img_h, sizing);

                let file = std::fs::File::open(path).map_err(|err| PdfError::FileAccess {
                    source: Arc::new(err),
                })?;
                let mut page = doc
                    .pages_mut()
                    .create_page_at_end(PdfPagePaperSize::Custom(
                        PdfPoints::new(page_w),
                        PdfPoints::new(page_h),
                    ))
                    .map_err(map_pdfium_error)?;
                let mut img_obj =
                    PdfPageImageObject::new_from_jpeg_reader(&doc, BufReader::new(file))
                        .map_err(map_pdfium_error)?;
                img_obj.scale(draw_w, draw_h).map_err(map_pdfium_error)?;
                img_obj
                    .translate(PdfPoints::new(offset_x), PdfPoints::new(offset_y))
                    .map_err(map_pdfium_error)?;
                page.objects_mut()
                    .add_image_object(img_obj)
                    .map_err(map_pdfium_error)?;
                page.regenerate_content().map_err(map_pdfium_error)?;
                drop(page);
            } else {
                let Some(decoder) = decoder else {
                    return Err(PdfError::UnsupportedCapability {
                        capability: "image_decoder",
                    });
                };
                let bitmap = decoder
                    .decode_rgba(path)
                    .map_err(|err| PdfError::InvalidPdfReason(err.to_string()))?;
                let img_w = bitmap.width();
                let img_h = bitmap.height();
                let (w_i32, h_i32) = validate_signature_image(img_w, img_h, bitmap.pixels())?;
                validate_image_rgba_budget(img_w, img_h)?;
                let (page_w, page_h, draw_w, draw_h, offset_x, offset_y) =
                    compute_image_page_layout(img_w, img_h, sizing);

                let mut bgra = Vec::new();
                bgra.try_reserve_exact(bitmap.pixels().len())
                    .map_err(|_| PdfError::OutOfMemoryBudget(bitmap.pixels().len()))?;
                for &[r, g, b, a] in bitmap.pixels().as_chunks::<4>().0 {
                    bgra.extend_from_slice(&[b, g, r, a]);
                }
                drop(bitmap);

                let pdf_bitmap =
                    PdfBitmap::from_bytes(w_i32, h_i32, PdfBitmapFormat::BGRA, &mut bgra)
                        .map_err(map_pdfium_error)?;
                let mut page = doc
                    .pages_mut()
                    .create_page_at_end(PdfPagePaperSize::Custom(
                        PdfPoints::new(page_w),
                        PdfPoints::new(page_h),
                    ))
                    .map_err(map_pdfium_error)?;
                let mut img_obj = PdfPageImageObject::new(&doc).map_err(map_pdfium_error)?;
                img_obj.set_bitmap(&pdf_bitmap).map_err(map_pdfium_error)?;
                drop(pdf_bitmap);
                drop(bgra);

                img_obj.scale(draw_w, draw_h).map_err(map_pdfium_error)?;
                img_obj
                    .translate(PdfPoints::new(offset_x), PdfPoints::new(offset_y))
                    .map_err(map_pdfium_error)?;
                page.objects_mut()
                    .add_image_object(img_obj)
                    .map_err(map_pdfium_error)?;
                page.regenerate_content().map_err(map_pdfium_error)?;
                drop(page);
            }

            yield_ffi_between_pages(gate, &mut ffi_guard);
            ctx.check_cancelled()?;
            ctx.emit(
                PdfOperationStage::ProcessingPage,
                step,
                image_count_u32,
                format!("Added image {file_name} ({step}/{image_count_u32})"),
            );
        }

        ctx.check_cancelled()?;
        ctx.emit(
            PdfOperationStage::EncodingOutput,
            image_count_u32,
            image_count_u32,
            "Writing PDF from images",
        );
        save_pdf_doc_atomically_with_context(doc, output, &mut ffi_guard, &ctx)?;
        ctx.emit(
            PdfOperationStage::Finalizing,
            image_count_u32,
            image_count_u32,
            format!("Created PDF with {image_count_u32} image page(s)"),
        );
        Ok(())
    }

    /// Compresses a PDF while keeping all text, fonts, and vector paths lossless.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if the source file cannot be loaded or the output cannot be saved.
    pub fn compress_pdf(
        source: &Path,
        mode: CompressionMode,
        output: &Path,
    ) -> Result<CompressionReport, PdfError> {
        Self::compress_pdf_with_password(source, mode, output, None)
    }

    /// Compresses a PDF using an optional borrowed source password.
    ///
    /// Cleans unreachable/dead objects via `create_new_pdf` + `copy_page_from_document`,
    /// preserves text/fonts/vector graphics losslessly, preserves z-order, skips images
    /// with transparent alpha or clip paths, downsamples raster images exceeding the mode's
    /// target DPI, and replaces images only when baseline JPEG encoding shrinks their raw size.
    /// If the resulting PDF does not shrink overall, the original bytes are preserved.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if the source file is missing, cannot be loaded with the password,
    /// contains no pages, or the output file cannot be written.
    pub fn compress_pdf_with_password(
        source: &Path,
        mode: CompressionMode,
        output: &Path,
        password: Option<&str>,
    ) -> Result<CompressionReport, PdfError> {
        Self::compress_pdf_with_password_and_progress(source, mode, output, password, None)
    }

    /// Compresses a PDF using an optional borrowed source password while reporting progress.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if the source file is missing, cannot be loaded with the password,
    /// contains no pages, or the output file cannot be written.
    pub fn compress_pdf_with_password_and_progress(
        source: &Path,
        mode: CompressionMode,
        output: &Path,
        password: Option<&str>,
        progress: Option<ProgressCallback<'_>>,
    ) -> Result<CompressionReport, PdfError> {
        Self::compress_pdf_with_context(
            source,
            mode,
            output,
            password,
            OperationContext::new(None, progress),
        )
    }

    /// Compresses a PDF with cooperative cancellation and progress reporting.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if cancelled, the source file is missing, cannot be loaded with the
    /// password, contains no pages, or the output file cannot be written.
    #[allow(clippy::too_many_lines)]
    pub fn compress_pdf_with_context(
        source: &Path,
        mode: CompressionMode,
        output: &Path,
        password: Option<&str>,
        mut ctx: OperationContext<'_>,
    ) -> Result<CompressionReport, PdfError> {
        ctx.check_cancelled()?;
        if !source.is_file() {
            return Err(PdfError::FileNotFound(source.display().to_string()));
        }

        let original_bytes = std::fs::metadata(source)
            .map_err(|err| PdfError::FileAccess {
                source: Arc::new(err),
            })?
            .len();

        ctx.emit(
            PdfOperationStage::Preparing,
            0,
            0,
            format!("Preparing compression for {}", display_file_name(source)),
        );
        ctx.emit(
            PdfOperationStage::ReadingSource,
            0,
            0,
            format!("Reading {}", display_file_name(source)),
        );

        let gate = pdfium_ffi_gate();
        let mut ffi_guard = Some(gate.acquire(FfiPriority::Background));
        let pdfium = process_pdfium()?;
        let src_doc = pdfium
            .load_pdf_from_file(source, password)
            .map_err(|error| map_pdfium_load_error(error, password.is_some()))?;

        let total_pages = src_doc.pages().len();
        let pages_u32 =
            validate_operation_page_count(total_pages, "Source PDF contains no pages")?.get();
        let total_steps = pages_u32.saturating_mul(2);

        let mut work_doc = pdfium.create_new_pdf().map_err(map_pdfium_error)?;
        for src_idx in 0..total_pages {
            ctx.check_cancelled()?;
            work_doc
                .pages_mut()
                .copy_page_from_document(&src_doc, src_idx, src_idx)
                .map_err(map_pdfium_error)?;
            yield_ffi_between_pages(gate, &mut ffi_guard);
            ctx.check_cancelled()?;
            let step = u32::try_from(src_idx).unwrap_or(0).saturating_add(1);
            ctx.emit(
                PdfOperationStage::ReadingSource,
                step,
                total_steps,
                format!("Prepared page {step}/{pages_u32}"),
            );
        }
        drop(src_doc);

        let mut any_page_modified = false;
        for p_idx in 0..total_pages {
            ctx.check_cancelled()?;
            let mut page = work_doc.pages_mut().get(p_idx).map_err(map_pdfium_error)?;
            page.set_content_regeneration_strategy(PdfPageContentRegenerationStrategy::Manual);
            let obj_count = page.objects().len();
            let mut page_modified = false;

            for obj_idx in 0..obj_count {
                ctx.check_cancelled()?;
                let candidate = {
                    let Ok(obj) = page.objects().get(obj_idx) else {
                        continue;
                    };
                    if obj.has_transparency()
                        || obj.get_clip_path().is_some_and(|cp| !cp.is_empty())
                    {
                        continue;
                    }
                    let Some(img) = obj.as_image_object() else {
                        continue;
                    };
                    prepare_compressed_jpeg(&work_doc, img, mode)
                };

                if let Some((jpeg_bytes, orig_matrix)) = candidate {
                    let Ok(mut new_img) = PdfPageImageObject::new_from_jpeg_reader(
                        &work_doc,
                        Cursor::new(&jpeg_bytes),
                    ) else {
                        continue;
                    };
                    if new_img.reset_matrix(orig_matrix).is_err() {
                        continue;
                    }
                    let removed = page
                        .objects_mut()
                        .remove_object_at_index(obj_idx)
                        .map_err(map_pdfium_error)?;
                    drop(removed);
                    page.objects_mut()
                        .insert_object_at_index(obj_idx, PdfPageObject::Image(new_img))
                        .map_err(map_pdfium_error)?;
                    page_modified = true;
                }
            }

            if page_modified {
                page.regenerate_content().map_err(map_pdfium_error)?;
                any_page_modified = true;
            }
            drop(page);
            yield_ffi_between_pages(gate, &mut ffi_guard);
            ctx.check_cancelled()?;
            let page_step = u32::try_from(p_idx).unwrap_or(0).saturating_add(1);
            let overall_step = pages_u32.saturating_add(page_step);
            ctx.emit(
                PdfOperationStage::ProcessingPage,
                overall_step,
                total_steps,
                format!("Compressed page {page_step}/{pages_u32}"),
            );
        }

        ctx.check_cancelled()?;
        ctx.emit(
            PdfOperationStage::EncodingOutput,
            total_steps,
            total_steps,
            "Writing compressed PDF",
        );

        // Replacing page image objects leaves orphaned XObject streams in PDFium's indirect table;
        // copying pages into a fresh document retains only reachable objects.
        let out_doc = if any_page_modified {
            let mut clean_doc = pdfium.create_new_pdf().map_err(map_pdfium_error)?;
            for p_idx in 0..total_pages {
                ctx.check_cancelled()?;
                clean_doc
                    .pages_mut()
                    .copy_page_from_document(&work_doc, p_idx, p_idx)
                    .map_err(map_pdfium_error)?;
                yield_ffi_between_pages(gate, &mut ffi_guard);
                ctx.check_cancelled()?;
            }
            drop(work_doc);
            clean_doc
        } else {
            work_doc
        };

        let mut staged = StagedTempFile::create(output)?;
        if let Err(error) = out_doc.save_to_writer(&mut staged) {
            return Err(staged.map_save_error(error));
        }
        let compressed_len = staged.bytes_written();
        drop(out_doc);
        drop(ffi_guard.take());
        ctx.check_cancelled()?;

        let report = if compressed_len < original_bytes {
            staged.commit(output)?;
            CompressionReport::from_sizes(original_bytes, compressed_len)
        } else {
            drop(staged);
            if !paths_refer_to_same_file(source, output) {
                copy_file_atomically(source, output)?;
            }
            CompressionReport::from_sizes(original_bytes, original_bytes)
        };
        ctx.emit(
            PdfOperationStage::Finalizing,
            total_steps,
            total_steps,
            format!(
                "Compressed {} -> {} bytes ({:.1}% saved)",
                report.original_bytes, report.compressed_bytes, report.saved_percent
            ),
        );
        Ok(report)
    }
}

enum ExtractedPixels {
    Gray(Vec<u8>),
    Rgb(Vec<u8>),
}

fn prepare_compressed_jpeg(
    doc: &PdfDocument<'_>,
    img: &PdfPageImageObject<'_>,
    mode: CompressionMode,
) -> Option<(Vec<u8>, PdfMatrix)> {
    if img.has_transparency() {
        return None;
    }
    // PDFium's FPDFPageObj_HasTransparency can return false for images carrying an /SMask or /Mask;
    // inspect the rendered bitmap alpha channel so masked/transparent images remain untouched.
    let processed_bmp = img.get_processed_bitmap(doc).ok()?;
    if bitmap_has_non_opaque_alpha(&processed_bmp)? {
        return None;
    }
    if matches!(img.bits_per_pixel(), Ok(bpp) if bpp <= 1) {
        return None;
    }
    let has_bitonal_or_jpx_filter = img
        .filters()
        .iter()
        .any(|f| matches!(f.name(), "JBIG2Decode" | "CCITTFaxDecode"));
    if has_bitonal_or_jpx_filter {
        return None;
    }
    let is_already_jpeg = img.filters().iter().any(|f| f.name() == "DCTDecode");

    let orig_matrix = img.matrix().ok()?;
    let w_pts = orig_matrix.a().hypot(orig_matrix.b());
    let h_pts = orig_matrix.c().hypot(orig_matrix.d());
    if !w_pts.is_finite() || !h_pts.is_finite() || w_pts <= 0.0 || h_pts <= 0.0 {
        return None;
    }

    let bitmap = img.get_raw_bitmap().ok()?;
    let src_w = u32::try_from(bitmap.width()).ok().filter(|&w| w > 0)?;
    let src_h = u32::try_from(bitmap.height()).ok().filter(|&h| h > 0)?;

    #[allow(clippy::cast_precision_loss)]
    let dpi_x = (src_w as f32) * 72.0 / w_pts;
    #[allow(clippy::cast_precision_loss)]
    let dpi_y = (src_h as f32) * 72.0 / h_pts;
    let max_dpi = dpi_x.max(dpi_y);
    let target_dpi = f32::from(mode.target_dpi());

    if max_dpi <= target_dpi && is_already_jpeg {
        return None;
    }

    let raw_len = img
        .get_raw_image_data()
        .ok()
        .filter(|data| !data.is_empty())?
        .len();

    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    let (dst_w, dst_h) = if max_dpi > target_dpi {
        let scale_x = (target_dpi / dpi_x).min(1.0);
        let scale_y = (target_dpi / dpi_y).min(1.0);
        let dw = ((src_w as f32) * scale_x).round().clamp(1.0, src_w as f32) as u32;
        let dh = ((src_h as f32) * scale_y).round().clamp(1.0, src_h as f32) as u32;
        (dw, dh)
    } else {
        (src_w, src_h)
    };

    let pixels = extract_opaque_pixels(&bitmap, src_w, src_h)?;
    let quality = mode.jpeg_quality();
    let jpeg_bytes = match pixels {
        ExtractedPixels::Gray(gray) => {
            let sampled = if (dst_w, dst_h) != (src_w, src_h) {
                downsample_area_average(&gray, src_w, src_h, dst_w, dst_h, 1)
            } else {
                gray
            };
            encode_gray_jpeg(&sampled, dst_w, dst_h, quality).ok()?
        }
        ExtractedPixels::Rgb(rgb) => {
            let sampled = if (dst_w, dst_h) != (src_w, src_h) {
                downsample_area_average(&rgb, src_w, src_h, dst_w, dst_h, 3)
            } else {
                rgb
            };
            encode_rgb_jpeg(&sampled, dst_w, dst_h, quality).ok()?
        }
    };

    if jpeg_bytes.len() < raw_len {
        Some((jpeg_bytes, orig_matrix))
    } else {
        None
    }
}

fn bitmap_has_non_opaque_alpha(bitmap: &PdfBitmap<'_>) -> Option<bool> {
    let format = bitmap.format().ok()?;
    if format != PdfBitmapFormat::BGRA {
        return Some(false);
    }
    let w = usize::try_from(bitmap.width()).ok().filter(|&v| v > 0)?;
    let h = usize::try_from(bitmap.height()).ok().filter(|&v| v > 0)?;
    let row_bytes = w.checked_mul(4)?;
    let raw = bitmap.as_raw_bytes();
    let stride = raw.len().checked_div(h)?;
    if stride < row_bytes {
        return None;
    }
    for y in 0..h {
        let row = &raw[y * stride..y * stride + row_bytes];
        if row.as_chunks::<4>().0.iter().any(|px| px[3] != 255) {
            return Some(true);
        }
    }
    Some(false)
}

fn extract_opaque_pixels(
    bitmap: &PdfBitmap<'_>,
    width: u32,
    height: u32,
) -> Option<ExtractedPixels> {
    let w = width as usize;
    let h = height as usize;
    let format = bitmap.format().ok()?;
    let raw = bitmap.as_raw_bytes();
    let stride = raw.len().checked_div(h)?;

    match format {
        PdfBitmapFormat::Gray => {
            if stride < w {
                return None;
            }
            let mut out = Vec::with_capacity(w.checked_mul(h)?);
            for y in 0..h {
                let row = &raw[y * stride..y * stride + w];
                out.extend_from_slice(row);
            }
            Some(ExtractedPixels::Gray(out))
        }
        PdfBitmapFormat::BGR => {
            let row_bytes = w.checked_mul(3)?;
            if stride < row_bytes {
                return None;
            }
            let mut out = Vec::with_capacity(row_bytes.checked_mul(h)?);
            for y in 0..h {
                let row = &raw[y * stride..y * stride + row_bytes];
                for px in row.as_chunks::<3>().0 {
                    out.push(px[2]);
                    out.push(px[1]);
                    out.push(px[0]);
                }
            }
            Some(ExtractedPixels::Rgb(out))
        }
        PdfBitmapFormat::BGRx => {
            let row_bytes = w.checked_mul(4)?;
            if stride < row_bytes {
                return None;
            }
            let mut out = Vec::with_capacity(w.checked_mul(3)?.checked_mul(h)?);
            for y in 0..h {
                let row = &raw[y * stride..y * stride + row_bytes];
                for px in row.as_chunks::<4>().0 {
                    out.push(px[2]);
                    out.push(px[1]);
                    out.push(px[0]);
                }
            }
            Some(ExtractedPixels::Rgb(out))
        }
        PdfBitmapFormat::BGRA => {
            let row_bytes = w.checked_mul(4)?;
            if stride < row_bytes {
                return None;
            }
            let mut out = Vec::with_capacity(w.checked_mul(3)?.checked_mul(h)?);
            for y in 0..h {
                let row = &raw[y * stride..y * stride + row_bytes];
                for px in row.as_chunks::<4>().0 {
                    if px[3] != 255 {
                        return None;
                    }
                    out.push(px[2]);
                    out.push(px[1]);
                    out.push(px[0]);
                }
            }
            Some(ExtractedPixels::Rgb(out))
        }
    }
}

fn downsample_area_average(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    channels: usize,
) -> Vec<u8> {
    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let mut dst = Vec::with_capacity(dw * dh * channels);

    for dy in 0..dh {
        let y0 = (dy * sh) / dh;
        let y1 = (((dy + 1) * sh).div_ceil(dh)).max(y0 + 1).min(sh);
        for dx in 0..dw {
            let x0 = (dx * sw) / dw;
            let x1 = (((dx + 1) * sw).div_ceil(dw)).max(x0 + 1).min(sw);
            let count = ((x1 - x0) * (y1 - y0)) as u64;
            let mut sums = [0_u64; 3];
            for sy in y0..y1 {
                let row_base = sy * sw * channels;
                for sx in x0..x1 {
                    let px = row_base + sx * channels;
                    for c in 0..channels {
                        sums[c] += u64::from(src[px + c]);
                    }
                }
            }
            for &sum in sums.iter().take(channels) {
                #[allow(clippy::cast_possible_truncation)]
                let avg = ((sum + count / 2) / count).min(255) as u8;
                dst.push(avg);
            }
        }
    }
    dst
}

fn paths_refer_to_same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn validate_operation_page_count(
    raw_len: PdfPageIndex,
    empty_reason: &str,
) -> Result<PageCount, PdfError> {
    let count = u32::try_from(raw_len)
        .map_err(|_| PdfError::InvalidPdfReason("PDF page count exceeds supported range".into()))?;
    let page_count =
        PageCount::new(count).ok_or_else(|| PdfError::InvalidPdfReason(empty_reason.into()))?;
    barepdf_core::validate_document_page_count(page_count)
        .map_err(|error| PdfError::InvalidPdfReason(error.to_string()))?;
    Ok(page_count)
}

fn validate_signature_image(width: u32, height: u32, rgba: &[u8]) -> Result<(i32, i32), PdfError> {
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
    let w_i32 = i32::try_from(width)
        .map_err(|_| PdfError::InvalidPdfReason("signature image width out of bounds".into()))?;
    let h_i32 = i32::try_from(height)
        .map_err(|_| PdfError::InvalidPdfReason("signature image height out of bounds".into()))?;
    Ok((w_i32, h_i32))
}

const STAGED_WRITE_BUFFER_BYTES: usize = 64 * 1024;
static ATOMIC_WRITE_SEQ: AtomicU64 = AtomicU64::new(0);

struct StagedTempFile {
    writer: Option<BufWriter<std::fs::File>>,
    temp_path: PathBuf,
    bytes_written: u64,
    last_write_error: Option<std::io::Error>,
    committed: bool,
}

impl StagedTempFile {
    fn create(output: &Path) -> Result<Self, PdfError> {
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

    const fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    fn map_save_error(&mut self, error: PdfiumError) -> PdfError {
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

    fn commit(mut self, output: &Path) -> Result<(), PdfError> {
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

fn save_pdf_doc_atomically_with_context(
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
fn save_pdf_doc_atomically(
    doc: PdfDocument<'_>,
    output: &Path,
    ffi_guard: &mut Option<PriorityFfiGuard<'_>>,
) -> Result<(), PdfError> {
    save_pdf_doc_atomically_with_context(doc, output, ffi_guard, &OperationContext::default())
}

pub(crate) fn write_annotations_to_pdfium_doc(
    doc: &mut PdfDocument<'_>,
    annotations: &DocumentAnnotations,
) -> Result<(), PdfError> {
    let total_pages = doc.pages().len();
    let total_pages_u32 =
        validate_operation_page_count(total_pages, "Source PDF contains no pages")?.get();
    validate_annotations_page_bounds(total_pages_u32, annotations)?;

    for p_idx in 0..total_pages {
        let Some(page_idx) = u32::try_from(p_idx).ok().and_then(PageIndex::checked_new) else {
            return Err(PdfError::InvalidPdfReason(
                "Page index exceeds maximum supported document pages".into(),
            ));
        };
        if !page_has_annotations(page_idx, annotations) {
            continue;
        }
        write_page_native_annotations(doc, p_idx, page_idx, annotations)?;
    }

    Ok(())
}

fn write_annotations_to_pdfium_doc_with_context<'a>(
    doc: &mut PdfDocument<'_>,
    annotations: &DocumentAnnotations,
    gate: &'a crate::pdfium_lifetime::PriorityFfiGate,
    ffi_guard: &mut Option<PriorityFfiGuard<'a>>,
    ctx: &mut OperationContext<'_>,
) -> Result<(), PdfError> {
    let total_pages = doc.pages().len();
    let total_pages_u32 =
        validate_operation_page_count(total_pages, "Source PDF contains no pages")?.get();
    validate_annotations_page_bounds(total_pages_u32, annotations)?;

    for p_idx in 0..total_pages {
        ctx.check_cancelled()?;
        let Some(page_idx) = u32::try_from(p_idx).ok().and_then(PageIndex::checked_new) else {
            return Err(PdfError::InvalidPdfReason(
                "Page index exceeds maximum supported document pages".into(),
            ));
        };
        if page_has_annotations(page_idx, annotations) {
            write_page_native_annotations(doc, p_idx, page_idx, annotations)?;
        }
        yield_ffi_between_pages(gate, ffi_guard);
        let step = u32::try_from(p_idx).unwrap_or(0).saturating_add(1);
        ctx.emit(
            PdfOperationStage::ProcessingPage,
            step,
            total_pages_u32,
            format!("Annotated page {step}/{total_pages_u32}"),
        );
    }

    Ok(())
}

fn validate_annotations_page_bounds(
    total_pages_u32: u32,
    annotations: &DocumentAnnotations,
) -> Result<(), PdfError> {
    let check_page = |page: PageIndex| -> Result<(), PdfError> {
        if page.get() >= total_pages_u32 {
            return Err(PdfError::InvalidPdfReason(format!(
                "Annotation page index {} is out of bounds (document has {total_pages_u32} pages)",
                page.get() + 1
            )));
        }
        Ok(())
    };
    for quad in &annotations.highlights {
        check_page(quad.page)?;
    }
    for stroke in &annotations.strokes {
        check_page(stroke.page)?;
    }
    for sig in &annotations.signatures {
        check_page(sig.page)?;
    }
    for ft in &annotations.free_texts {
        check_page(ft.page_index)?;
    }
    Ok(())
}

fn page_has_annotations(page_idx: PageIndex, annotations: &DocumentAnnotations) -> bool {
    annotations.highlights.iter().any(|h| h.page == page_idx)
        || annotations.strokes.iter().any(|s| s.page == page_idx)
        || annotations.signatures.iter().any(|s| s.page == page_idx)
        || annotations
            .free_texts
            .iter()
            .any(|ft| ft.page_index == page_idx)
}

#[allow(clippy::too_many_lines)]
fn write_page_native_annotations(
    doc: &mut PdfDocument<'_>,
    p_idx: PdfPageIndex,
    page_idx: PageIndex,
    annotations: &DocumentAnnotations,
) -> Result<(), PdfError> {
    let mut page = doc.pages_mut().get(p_idx).map_err(map_pdfium_error)?;
    let page_w = page.width().value;
    let page_h = page.height().value;

    for quad in annotations.highlights.iter().filter(|h| h.page == page_idx) {
        let x1 = quad.x_norm * page_w;
        let x2 = (quad.x_norm + quad.w_norm) * page_w;
        let y1 = (1.0 - quad.y_norm) * page_h;
        let y2 = (1.0 - (quad.y_norm + quad.h_norm)) * page_h;
        let left = x1.min(x2);
        let right = x1.max(x2).max(left + 0.5);
        let bottom = y1.min(y2);
        let top = y1.max(y2).max(bottom + 0.5);

        let mut highlight = page
            .annotations_mut()
            .create_highlight_annotation()
            .map_err(map_pdfium_error)?;
        highlight
            .set_bounds(PdfRect::new_from_values(bottom, left, top, right))
            .map_err(map_pdfium_error)?;
        highlight
            .set_stroke_color(PdfColor::new(250, 204, 21, 95))
            .map_err(map_pdfium_error)?;
        highlight
            .attachment_points_mut()
            .create_attachment_point_at_end(PdfQuadPoints::new_from_values(
                left, bottom, right, bottom, right, top, left, top,
            ))
            .map_err(map_pdfium_error)?;
    }

    for ft in annotations
        .free_texts
        .iter()
        .filter(|ft| ft.page_index == page_idx)
    {
        #[allow(clippy::cast_precision_loss)]
        let line_count = ft.text.lines().count().max(1) as f32;
        #[allow(clippy::cast_precision_loss)]
        let max_chars = ft
            .text
            .lines()
            .map(|line| line.chars().count())
            .max()
            .unwrap_or(1)
            .max(1) as f32;
        let font_size = ft.font_size.max(1.0);
        let line_height = font_size * 1.2;
        let box_w = (max_chars * font_size * 0.6).max(font_size * 2.0);
        let box_h = (line_count * line_height).max(font_size * 1.2);
        let left = ft.x;
        let right = ft.x + box_w;
        let top = ft.y + font_size;
        let bottom = top - box_h;

        let mut free_text = page
            .annotations_mut()
            .create_free_text_annotation(&ft.text)
            .map_err(map_pdfium_error)?;
        free_text
            .set_bounds(PdfRect::new_from_values(bottom, left, top, right))
            .map_err(map_pdfium_error)?;
        let [r, g, b, a] = ft.color_rgba;
        let _ = free_text.set_stroke_color(PdfColor::new(r, g, b, a));
    }

    for stroke in annotations.strokes.iter().filter(|s| s.page == page_idx) {
        let Some(&(nx0, ny0)) = stroke.points.first() else {
            continue;
        };
        let x0 = nx0 * page_w;
        let y0 = (1.0 - ny0) * page_h;
        let (mut min_x, mut max_x) = (x0, x0);
        let (mut min_y, mut max_y) = (y0, y0);
        let (r, g, b, a) = stroke.color.rgba();
        let mut path = PdfPagePathObject::new(
            doc,
            PdfPoints::new(x0),
            PdfPoints::new(y0),
            Some(PdfColor::new(r, g, b, a)),
            Some(PdfPoints::new(stroke.width_pts.max(0.5))),
            None,
        )
        .map_err(map_pdfium_error)?;
        if stroke.points.len() == 1 {
            let x1 = x0 + 0.5;
            let y1 = y0 + 0.5;
            max_x = max_x.max(x1);
            max_y = max_y.max(y1);
            path.line_to(PdfPoints::new(x1), PdfPoints::new(y1))
                .map_err(map_pdfium_error)?;
        } else {
            for &(nx, ny) in stroke.points.iter().skip(1) {
                let px = nx * page_w;
                let py = (1.0 - ny) * page_h;
                min_x = min_x.min(px);
                max_x = max_x.max(px);
                min_y = min_y.min(py);
                max_y = max_y.max(py);
                path.line_to(PdfPoints::new(px), PdfPoints::new(py))
                    .map_err(map_pdfium_error)?;
            }
        }
        let pad = stroke.width_pts.max(1.0);
        let mut ink = page
            .annotations_mut()
            .create_ink_annotation()
            .map_err(map_pdfium_error)?;
        ink.set_bounds(PdfRect::new_from_values(
            min_y - pad,
            min_x - pad,
            max_y + pad,
            max_x + pad,
        ))
        .map_err(map_pdfium_error)?;
        let _ = ink.set_stroke_color(PdfColor::new(r, g, b, a));
        ink.objects_mut()
            .add_path_object(path)
            .map_err(map_pdfium_error)?;
    }

    for sig in annotations.signatures.iter().filter(|s| s.page == page_idx) {
        let box_x = sig.x_norm * page_w;
        let box_y_bottom = (1.0 - (sig.y_norm + sig.h_norm)) * page_h;
        let box_w = (sig.w_norm * page_w).max(1.0);
        let box_h = (sig.h_norm * page_h).max(1.0);

        let mut stamp = page
            .annotations_mut()
            .create_stamp_annotation()
            .map_err(map_pdfium_error)?;
        stamp
            .set_bounds(PdfRect::new_from_values(
                box_y_bottom,
                box_x,
                box_y_bottom + box_h,
                box_x + box_w,
            ))
            .map_err(map_pdfium_error)?;

        match &sig.payload {
            barepdf_core::SignaturePayload::Drawn(polylines) => {
                for polyline in polylines {
                    let Some(&(px0, py0)) = polyline.first() else {
                        continue;
                    };
                    let x0 = box_x + px0 * box_w;
                    let y0 = box_y_bottom + (1.0 - py0) * box_h;
                    let mut path = PdfPagePathObject::new(
                        doc,
                        PdfPoints::new(x0),
                        PdfPoints::new(y0),
                        Some(PdfColor::new(20, 20, 40, 255)),
                        Some(PdfPoints::new(sig.stroke_width.max(0.5))),
                        None,
                    )
                    .map_err(map_pdfium_error)?;
                    if polyline.len() == 1 {
                        path.line_to(PdfPoints::new(x0 + 0.5), PdfPoints::new(y0 + 0.5))
                            .map_err(map_pdfium_error)?;
                    } else {
                        for &(px, py) in polyline.iter().skip(1) {
                            path.line_to(
                                PdfPoints::new(box_x + px * box_w),
                                PdfPoints::new(box_y_bottom + (1.0 - py) * box_h),
                            )
                            .map_err(map_pdfium_error)?;
                        }
                    }
                    stamp
                        .objects_mut()
                        .add_path_object(path)
                        .map_err(map_pdfium_error)?;
                }
            }
            barepdf_core::SignaturePayload::Image {
                width,
                height,
                rgba,
            } => {
                let img_obj = build_signature_image_object(
                    doc,
                    *width,
                    *height,
                    rgba,
                    box_x,
                    box_y_bottom,
                    box_w,
                    box_h,
                )?;
                stamp
                    .objects_mut()
                    .add_image_object(img_obj)
                    .map_err(map_pdfium_error)?;
            }
        }
    }

    Ok(())
}

#[allow(clippy::too_many_lines)]
fn flatten_annotations_to_pdfium_doc<'a>(
    doc: &mut PdfDocument<'_>,
    annotations: &DocumentAnnotations,
    total_pages: PdfPageIndex,
    total_pages_u32: u32,
    gate: &'a crate::pdfium_lifetime::PriorityFfiGate,
    ffi_guard: &mut Option<PriorityFfiGuard<'a>>,
    ctx: &mut OperationContext<'_>,
) -> Result<(), PdfError> {
    let font_token = if annotations.free_texts.is_empty() {
        None
    } else {
        Some(doc.fonts_mut().helvetica())
    };

    for p_idx in 0..total_pages {
        ctx.check_cancelled()?;
        let Some(page_idx) = u32::try_from(p_idx).ok().and_then(PageIndex::checked_new) else {
            return Err(PdfError::InvalidPdfReason(
                "Page index exceeds maximum supported document pages".into(),
            ));
        };
        if !page_has_annotations(page_idx, annotations) {
            yield_ffi_between_pages(gate, ffi_guard);
            let step = u32::try_from(p_idx).unwrap_or(0).saturating_add(1);
            ctx.emit(
                PdfOperationStage::ProcessingPage,
                step,
                total_pages_u32,
                format!("Processed page {step}/{total_pages_u32}"),
            );
            continue;
        }

        let mut page = doc.pages_mut().get(p_idx).map_err(map_pdfium_error)?;
        let page_w = page.width().value;
        let page_h = page.height().value;

        for quad in annotations.highlights.iter().filter(|h| h.page == page_idx) {
            let left = quad.x_norm * page_w;
            let right = (quad.x_norm + quad.w_norm) * page_w;
            let top = (1.0 - quad.y_norm) * page_h;
            let bottom = (1.0 - (quad.y_norm + quad.h_norm)) * page_h;
            let rect_obj = PdfPagePathObject::new_rect(
                doc,
                PdfRect::new_from_values(bottom, left, top, right),
                None,
                None,
                Some(PdfColor::new(250, 204, 21, 95)),
            )
            .map_err(map_pdfium_error)?;
            page.objects_mut()
                .add_path_object(rect_obj)
                .map_err(map_pdfium_error)?;
        }

        for stroke in annotations.strokes.iter().filter(|s| s.page == page_idx) {
            let Some(&(nx0, ny0)) = stroke.points.first() else {
                continue;
            };
            let x0 = nx0 * page_w;
            let y0 = (1.0 - ny0) * page_h;
            let (r, g, b, a) = stroke.color.rgba();
            let mut path = PdfPagePathObject::new(
                doc,
                PdfPoints::new(x0),
                PdfPoints::new(y0),
                Some(PdfColor::new(r, g, b, a)),
                Some(PdfPoints::new(stroke.width_pts.max(0.5))),
                None,
            )
            .map_err(map_pdfium_error)?;
            if stroke.points.len() == 1 {
                path.line_to(PdfPoints::new(x0 + 0.5), PdfPoints::new(y0 + 0.5))
                    .map_err(map_pdfium_error)?;
            } else {
                for &(nx, ny) in stroke.points.iter().skip(1) {
                    path.line_to(
                        PdfPoints::new(nx * page_w),
                        PdfPoints::new((1.0 - ny) * page_h),
                    )
                    .map_err(map_pdfium_error)?;
                }
            }
            page.objects_mut()
                .add_path_object(path)
                .map_err(map_pdfium_error)?;
        }

        for sig in annotations.signatures.iter().filter(|s| s.page == page_idx) {
            let box_x = sig.x_norm * page_w;
            let box_y_bottom = (1.0 - (sig.y_norm + sig.h_norm)) * page_h;
            let box_w = (sig.w_norm * page_w).max(1.0);
            let box_h = (sig.h_norm * page_h).max(1.0);

            match &sig.payload {
                barepdf_core::SignaturePayload::Drawn(polylines) => {
                    for polyline in polylines {
                        let Some(&(px0, py0)) = polyline.first() else {
                            continue;
                        };
                        let x0 = box_x + px0 * box_w;
                        let y0 = box_y_bottom + (1.0 - py0) * box_h;
                        let mut path = PdfPagePathObject::new(
                            doc,
                            PdfPoints::new(x0),
                            PdfPoints::new(y0),
                            Some(PdfColor::new(20, 20, 40, 255)),
                            Some(PdfPoints::new(sig.stroke_width.max(0.5))),
                            None,
                        )
                        .map_err(map_pdfium_error)?;
                        if polyline.len() == 1 {
                            path.line_to(PdfPoints::new(x0 + 0.5), PdfPoints::new(y0 + 0.5))
                                .map_err(map_pdfium_error)?;
                        } else {
                            for &(px, py) in polyline.iter().skip(1) {
                                path.line_to(
                                    PdfPoints::new(box_x + px * box_w),
                                    PdfPoints::new(box_y_bottom + (1.0 - py) * box_h),
                                )
                                .map_err(map_pdfium_error)?;
                            }
                        }
                        page.objects_mut()
                            .add_path_object(path)
                            .map_err(map_pdfium_error)?;
                    }
                }
                barepdf_core::SignaturePayload::Image {
                    width,
                    height,
                    rgba,
                } => {
                    let img_obj = build_signature_image_object(
                        doc,
                        *width,
                        *height,
                        rgba,
                        box_x,
                        box_y_bottom,
                        box_w,
                        box_h,
                    )?;
                    page.objects_mut()
                        .add_image_object(img_obj)
                        .map_err(map_pdfium_error)?;
                }
            }
        }

        if let Some(font) = font_token {
            for ft in annotations
                .free_texts
                .iter()
                .filter(|ft| ft.page_index == page_idx)
            {
                let lines: Vec<&str> = if ft.text.is_empty() {
                    vec![""]
                } else {
                    ft.text.lines().collect()
                };
                let [r, g, b, a] = ft.color_rgba;
                let color = PdfColor::new(r, g, b, a);
                let font_size_pts = PdfPoints::new(ft.font_size.max(1.0));
                let line_height = ft.font_size.max(1.0) * 1.2;

                for (line_idx, line) in lines.iter().enumerate() {
                    #[allow(clippy::cast_precision_loss)]
                    let line_y = ft.y - (line_idx as f32 * line_height);
                    let mut text_obj = PdfPageTextObject::new(doc, *line, font, font_size_pts)
                        .map_err(map_pdfium_error)?;
                    text_obj.set_fill_color(color).map_err(map_pdfium_error)?;
                    text_obj
                        .translate(PdfPoints::new(ft.x), PdfPoints::new(line_y))
                        .map_err(map_pdfium_error)?;
                    page.objects_mut()
                        .add_text_object(text_obj)
                        .map_err(map_pdfium_error)?;
                }
            }
        }

        page.regenerate_content().map_err(map_pdfium_error)?;
        drop(page);
        yield_ffi_between_pages(gate, ffi_guard);
        let step = u32::try_from(p_idx).unwrap_or(0).saturating_add(1);
        ctx.emit(
            PdfOperationStage::ProcessingPage,
            step,
            total_pages_u32,
            format!("Flattened page {step}/{total_pages_u32}"),
        );
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn build_signature_image_object<'a>(
    doc: &'a PdfDocument<'_>,
    width: u32,
    height: u32,
    rgba: &[u8],
    box_x: f32,
    box_y_bottom: f32,
    box_w: f32,
    box_h: f32,
) -> Result<PdfPageImageObject<'a>, PdfError> {
    let (w_i32, h_i32) = validate_signature_image(width, height, rgba)?;
    let mut bgra = Vec::with_capacity(rgba.len());
    for &[r, g, b, a] in rgba.as_chunks::<4>().0 {
        bgra.extend_from_slice(&[b, g, r, a]);
    }
    let bitmap = PdfBitmap::from_bytes(w_i32, h_i32, PdfBitmapFormat::BGRA, &mut bgra)
        .map_err(map_pdfium_error)?;
    let mut img_obj = PdfPageImageObject::new(doc).map_err(map_pdfium_error)?;
    img_obj.set_bitmap(&bitmap).map_err(map_pdfium_error)?;
    img_obj.scale(box_w, box_h).map_err(map_pdfium_error)?;
    img_obj
        .translate(PdfPoints::new(box_x), PdfPoints::new(box_y_bottom))
        .map_err(map_pdfium_error)?;
    Ok(img_obj)
}

const MAX_IMAGE_RGBA_BYTES: usize = 64 * 1024 * 1024;

fn validate_image_dimensions(width: u32, height: u32) -> Result<(), PdfError> {
    let max_dim = barepdf_core::limits::MAX_SAFE_RENDER_DIMENSION;
    if width == 0 || height == 0 || width > max_dim || height > max_dim {
        return Err(PdfError::InvalidPdfReason(format!(
            "image dimensions {width}x{height} are outside allowed bounds 1..={max_dim}"
        )));
    }
    Ok(())
}

fn validate_image_rgba_budget(width: u32, height: u32) -> Result<(), PdfError> {
    let total_bytes = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| PdfError::OutOfMemoryBudget(MAX_IMAGE_RGBA_BYTES))?;
    if total_bytes > MAX_IMAGE_RGBA_BYTES {
        return Err(PdfError::OutOfMemoryBudget(MAX_IMAGE_RGBA_BYTES));
    }
    Ok(())
}

#[allow(clippy::cast_precision_loss)]
fn compute_image_page_layout(
    width: u32,
    height: u32,
    sizing: ImagePageSizing,
) -> (f32, f32, f32, f32, f32, f32) {
    let img_w = width as f32;
    let img_h = height as f32;
    match sizing {
        ImagePageSizing::FitImagePixelsAtDpi { dpi } => {
            let w_pts = (img_w * 72.0 / dpi).max(1.0);
            let h_pts = (img_h * 72.0 / dpi).max(1.0);
            (w_pts, h_pts, w_pts, h_pts, 0.0, 0.0)
        }
        ImagePageSizing::FitA4PreserveAspect => {
            const A4_W: f32 = 595.28;
            const A4_H: f32 = 841.89;
            let scale = (A4_W / img_w).min(A4_H / img_h);
            let draw_w = (img_w * scale).max(1.0);
            let draw_h = (img_h * scale).max(1.0);
            let offset_x = ((A4_W - draw_w) * 0.5).max(0.0);
            let offset_y = ((A4_H - draw_h) * 0.5).max(0.0);
            (A4_W, A4_H, draw_w, draw_h, offset_x, offset_y)
        }
    }
}

fn is_jpeg_file(path: &Path) -> Result<bool, PdfError> {
    let by_ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg"));
    let mut file = std::fs::File::open(path).map_err(|err| PdfError::FileAccess {
        source: Arc::new(err),
    })?;
    let mut magic = [0_u8; 3];
    let n = file.read(&mut magic).map_err(|err| PdfError::FileAccess {
        source: Arc::new(err),
    })?;
    Ok(by_ext && n == 3 && magic == [0xFF, 0xD8, 0xFF])
}

fn read_jpeg_dimensions(path: &Path) -> Result<Option<(u32, u32)>, PdfError> {
    let mut file = std::fs::File::open(path).map_err(|err| PdfError::FileAccess {
        source: Arc::new(err),
    })?;
    let mut soi = [0_u8; 2];
    if file.read_exact(&mut soi).is_err() || soi != [0xFF, 0xD8] {
        return Ok(None);
    }

    loop {
        let mut marker_prefix = [0_u8; 1];
        if file.read_exact(&mut marker_prefix).is_err() {
            return Ok(None);
        }
        while marker_prefix[0] != 0xFF {
            if file.read_exact(&mut marker_prefix).is_err() {
                return Ok(None);
            }
        }
        let mut marker = [0_u8; 1];
        if file.read_exact(&mut marker).is_err() {
            return Ok(None);
        }
        while marker[0] == 0xFF {
            if file.read_exact(&mut marker).is_err() {
                return Ok(None);
            }
        }

        let code = marker[0];
        if code == 0x00 || (0xD0..=0xD7).contains(&code) || code == 0x01 {
            continue;
        }
        if code == 0xD9 || code == 0xDA {
            return Ok(None);
        }

        let mut len_bytes = [0_u8; 2];
        if file.read_exact(&mut len_bytes).is_err() {
            return Ok(None);
        }
        let seg_len = u16::from_be_bytes(len_bytes);
        if seg_len < 2 {
            return Ok(None);
        }

        let is_sof = matches!(
            code,
            0xC0 | 0xC1
                | 0xC2
                | 0xC3
                | 0xC5
                | 0xC6
                | 0xC7
                | 0xC9
                | 0xCA
                | 0xCB
                | 0xCD
                | 0xCE
                | 0xCF
        );
        if is_sof {
            if seg_len < 7 {
                return Ok(None);
            }
            let mut sof = [0_u8; 5];
            if file.read_exact(&mut sof).is_err() {
                return Ok(None);
            }
            let height = u32::from(u16::from_be_bytes([sof[1], sof[2]]));
            let width = u32::from(u16::from_be_bytes([sof[3], sof[4]]));
            return Ok(Some((width, height)));
        }

        let skip = i64::from(seg_len - 2);
        if file.seek(SeekFrom::Current(skip)).is_err() {
            return Ok(None);
        }
    }
}

fn copy_file_atomically(source: &Path, output: &Path) -> Result<(), PdfError> {
    let mut src_file = std::fs::File::open(source).map_err(|err| PdfError::FileAccess {
        source: Arc::new(err),
    })?;
    let mut staged = StagedTempFile::create(output)?;
    std::io::copy(&mut src_file, &mut staged).map_err(|err| PdfError::FileAccess {
        source: Arc::new(err),
    })?;
    staged.commit(output)
}

fn rollback_created_files(paths: &[PathBuf]) {
    for created_path in paths {
        let _ = std::fs::remove_file(created_path);
    }
}

fn to_pdfium_raw_page_index(raw: u32) -> Result<PdfPageIndex, PdfError> {
    if raw >= barepdf_core::limits::MAX_DOCUMENT_PAGES {
        return Err(PdfError::InvalidPdfReason(
            "Page index exceeds supported document page limit".into(),
        ));
    }
    PdfPageIndex::try_from(raw).map_err(|_| {
        PdfError::InvalidPdfReason("Page index exceeds PDFium's supported range".into())
    })
}

fn to_pdfium_page_index(index: PageIndex) -> Result<PdfPageIndex, PdfError> {
    if !index.is_within_limit() {
        return Err(PdfError::InvalidPdfReason(
            "Page index exceeds supported document page limit".into(),
        ));
    }
    to_pdfium_raw_page_index(index.get())
}

const fn rotation_degrees(rotation: Rotation) -> u16 {
    match rotation {
        Rotation::Degrees0 => 0,
        Rotation::Degrees90 => 90,
        Rotation::Degrees180 => 180,
        Rotation::Degrees270 => 270,
    }
}

fn to_pdfium_rotation(rotation: Rotation) -> PdfPageRenderRotation {
    match rotation {
        Rotation::Degrees0 => PdfPageRenderRotation::None,
        Rotation::Degrees90 => PdfPageRenderRotation::Degrees90,
        Rotation::Degrees180 => PdfPageRenderRotation::Degrees180,
        Rotation::Degrees270 => PdfPageRenderRotation::Degrees270,
    }
}

fn map_pdfium_error(error: PdfiumError) -> PdfError {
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

fn map_pdfium_load_error(error: PdfiumError, password_supplied: bool) -> PdfError {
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

#[cfg(test)]
#[allow(deprecated)]
mod tests {
    use super::*;
    use barepdf_core::limits::{MAX_DOCUMENT_PAGES, MAX_SAFE_RENDER_DIMENSION};
    use barepdf_core::{PageIndex, Rotation};

    #[test]
    fn test_to_pdfium_rotation_mapping() {
        assert_eq!(
            to_pdfium_rotation(Rotation::Degrees0),
            PdfPageRenderRotation::None
        );
        assert_eq!(
            to_pdfium_rotation(Rotation::Degrees90),
            PdfPageRenderRotation::Degrees90
        );
        assert_eq!(
            to_pdfium_rotation(Rotation::Degrees180),
            PdfPageRenderRotation::Degrees180
        );
        assert_eq!(
            to_pdfium_rotation(Rotation::Degrees270),
            PdfPageRenderRotation::Degrees270
        );
    }

    #[test]
    fn test_to_pdfium_page_index_bounds() {
        assert_eq!(to_pdfium_page_index(PageIndex::zero()).unwrap(), 0);
        assert_eq!(to_pdfium_page_index(PageIndex::from_raw(100)).unwrap(), 100);
        // PageIndex::clamped_from_raw clamps to MAX_DOCUMENT_PAGES - 1, while raw conversion rejects >= MAX_DOCUMENT_PAGES
        let clamped_index = PageIndex::clamped_from_raw(u32::MAX);
        assert_eq!(clamped_index.get(), MAX_DOCUMENT_PAGES - 1);
        assert!(to_pdfium_page_index(clamped_index).is_ok());
        assert!(to_pdfium_raw_page_index(MAX_DOCUMENT_PAGES).is_err());
        assert!(to_pdfium_raw_page_index(u32::MAX).is_err());
    }

    #[test]
    fn validate_operation_page_count_enforces_max_document_pages() {
        assert!(validate_operation_page_count(0, "empty").is_err());
        let max_valid = PdfPageIndex::try_from(MAX_DOCUMENT_PAGES).expect("fits in PdfPageIndex");
        assert_eq!(
            validate_operation_page_count(max_valid, "empty")
                .expect("at limit")
                .get(),
            MAX_DOCUMENT_PAGES
        );
        let over_limit =
            PdfPageIndex::try_from(MAX_DOCUMENT_PAGES + 1).expect("fits in PdfPageIndex");
        assert!(validate_operation_page_count(over_limit, "empty").is_err());
    }

    #[test]
    fn validate_signature_image_rejects_zero_oversized_or_mismatched_buffers() {
        assert!(validate_signature_image(0, 2, &[0; 8]).is_err());
        assert!(validate_signature_image(2, 0, &[0; 8]).is_err());
        assert!(validate_signature_image(MAX_SAFE_RENDER_DIMENSION + 1, 1, &[0; 4]).is_err());
        assert!(validate_signature_image(1, MAX_SAFE_RENDER_DIMENSION + 1, &[0; 4]).is_err());
        assert!(validate_signature_image(2, 2, &[0; 12]).is_err());
        assert!(validate_signature_image(2, 2, &[0; 20]).is_err());
        assert_eq!(
            validate_signature_image(2, 3, &[0; 24]).expect("valid 2x3 RGBA"),
            (2, 3)
        );
    }

    #[test]
    fn test_map_pdfium_error_password() {
        let err = PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::PasswordError);
        assert!(matches!(map_pdfium_error(err), PdfError::PasswordRequired));
    }

    #[test]
    fn supplied_password_maps_pdfium_password_error_to_incorrect_password() {
        let err = PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::PasswordError);
        assert!(matches!(
            map_pdfium_load_error(err, true),
            PdfError::IncorrectPassword
        ));
    }

    fn create_sample_pdf(path: &Path, page_count: usize) {
        let _lock = crate::pdfium_ffi_lock();
        let _engine = crate::PdfiumEngine::new().expect("PDFium engine initializes");
        let pdfium = Pdfium::default();
        let mut doc = pdfium.create_new_pdf().expect("create new pdf");
        for i in 0..page_count {
            let width = PdfPoints::new(100.0 * (i as f32 + 1.0));
            let height = PdfPoints::new(200.0 * (i as f32 + 1.0));
            doc.pages_mut()
                .create_page_at_end(PdfPagePaperSize::Custom(width, height))
                .expect("create page");
        }
        doc.save_to_file(path).expect("save pdf");
    }

    fn assert_progress_invariants(
        events: &[crate::PdfOperationProgress],
        expected_stages: &[PdfOperationStage],
    ) {
        assert!(!events.is_empty());
        for expected in expected_stages {
            assert!(
                events.iter().any(|e| e.stage == *expected),
                "missing stage {expected:?} in {events:?}"
            );
        }
        let mut prev_ratio = 0.0_f64;
        for event in events {
            assert!(!event.detail.is_empty(), "empty detail in {event:?}");
            if event.total > 0 {
                assert!(
                    event.current <= event.total,
                    "current exceeds total: {event:?}"
                );
                let ratio = f64::from(event.current) / f64::from(event.total);
                assert!(
                    ratio + f64::EPSILON >= prev_ratio,
                    "progress ratio decreased from {prev_ratio} to {ratio} in {event:?}"
                );
                prev_ratio = ratio;
            }
        }
    }

    #[test]
    fn all_pdf_operations_emit_monotone_progress_events() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pdf_a = dir.path().join("a.pdf");
        let pdf_b = dir.path().join("b.pdf");
        create_sample_pdf(&pdf_a, 3);
        create_sample_pdf(&pdf_b, 2);

        // 1. Merge (multi-file)
        let mut merge_events = Vec::new();
        let mut merge_cb = |p| merge_events.push(p);
        PdfOperations::merge_files_with_passwords_and_progress(
            &[
                PdfOperationInput::new(&pdf_a, None),
                PdfOperationInput::new(&pdf_b, None),
            ],
            &dir.path().join("merged.pdf"),
            Some(&mut merge_cb),
        )
        .expect("merge succeeds");
        assert_progress_invariants(
            &merge_events,
            &[
                PdfOperationStage::Preparing,
                PdfOperationStage::ReadingSource,
                PdfOperationStage::ProcessingPage,
                PdfOperationStage::EncodingOutput,
                PdfOperationStage::Finalizing,
            ],
        );
        assert_eq!(
            merge_events
                .iter()
                .filter(|e| e.stage == PdfOperationStage::ProcessingPage)
                .count(),
            5
        );

        // 2. Extract
        let mut extract_events = Vec::new();
        let mut extract_cb = |p| extract_events.push(p);
        PdfOperations::extract_pages_with_password_and_progress(
            &pdf_a,
            &[PageIndex::from_raw(0), PageIndex::from_raw(2)],
            &dir.path().join("extracted.pdf"),
            None,
            Some(&mut extract_cb),
        )
        .expect("extract succeeds");
        assert_progress_invariants(
            &extract_events,
            &[
                PdfOperationStage::Preparing,
                PdfOperationStage::ReadingSource,
                PdfOperationStage::ProcessingPage,
                PdfOperationStage::EncodingOutput,
                PdfOperationStage::Finalizing,
            ],
        );
        assert_eq!(
            extract_events
                .iter()
                .filter(|e| e.stage == PdfOperationStage::ProcessingPage)
                .map(|e| (e.current, e.total))
                .collect::<Vec<_>>(),
            vec![(1, 2), (2, 2)]
        );

        // 3. Split
        let split_dir = dir.path().join("split_out");
        std::fs::create_dir(&split_dir).expect("create split dir");
        let mut split_events = Vec::new();
        let mut split_cb = |p| split_events.push(p);
        let split_paths = PdfOperations::split_into_single_pages_with_password_and_progress(
            &pdf_a,
            &split_dir,
            "part",
            None,
            Some(&mut split_cb),
        )
        .expect("split succeeds");
        assert_eq!(split_paths.len(), 3);
        assert_progress_invariants(
            &split_events,
            &[
                PdfOperationStage::Preparing,
                PdfOperationStage::ReadingSource,
                PdfOperationStage::ProcessingPage,
                PdfOperationStage::Finalizing,
            ],
        );
        assert_eq!(
            split_events
                .iter()
                .filter(|e| e.stage == PdfOperationStage::ProcessingPage)
                .map(|e| (e.current, e.total))
                .collect::<Vec<_>>(),
            vec![(1, 3), (2, 3), (3, 3)]
        );

        // 4. Delete
        let mut delete_events = Vec::new();
        let mut delete_cb = |p| delete_events.push(p);
        PdfOperations::delete_pages_with_password_and_progress(
            &pdf_a,
            &[PageIndex::from_raw(1)],
            &dir.path().join("deleted.pdf"),
            None,
            Some(&mut delete_cb),
        )
        .expect("delete succeeds");
        assert_progress_invariants(
            &delete_events,
            &[
                PdfOperationStage::Preparing,
                PdfOperationStage::ReadingSource,
                PdfOperationStage::ProcessingPage,
                PdfOperationStage::EncodingOutput,
                PdfOperationStage::Finalizing,
            ],
        );
        assert_eq!(
            delete_events
                .iter()
                .filter(|e| e.stage == PdfOperationStage::ProcessingPage)
                .map(|e| (e.current, e.total))
                .collect::<Vec<_>>(),
            vec![(1, 2), (2, 2)]
        );

        // 5. Rotate
        let mut rotate_events = Vec::new();
        let mut rotate_cb = |p| rotate_events.push(p);
        PdfOperations::rotate_pages_with_password_and_progress(
            &pdf_b,
            &[(PageIndex::from_raw(0), Rotation::Degrees90)],
            &dir.path().join("rotated.pdf"),
            None,
            Some(&mut rotate_cb),
        )
        .expect("rotate succeeds");
        assert_progress_invariants(
            &rotate_events,
            &[
                PdfOperationStage::Preparing,
                PdfOperationStage::ReadingSource,
                PdfOperationStage::ProcessingPage,
                PdfOperationStage::EncodingOutput,
                PdfOperationStage::Finalizing,
            ],
        );
        assert_eq!(
            rotate_events
                .iter()
                .filter(|e| e.stage == PdfOperationStage::ProcessingPage)
                .map(|e| (e.current, e.total))
                .collect::<Vec<_>>(),
            vec![(1, 3), (2, 3), (3, 3)]
        );

        // 6. Reorder
        let mut reorder_events = Vec::new();
        let mut reorder_cb = |p| reorder_events.push(p);
        PdfOperations::reorder_pages_with_password_and_progress(
            &pdf_b,
            &[PageIndex::from_raw(1), PageIndex::from_raw(0)],
            &dir.path().join("reordered.pdf"),
            None,
            Some(&mut reorder_cb),
        )
        .expect("reorder succeeds");
        assert_progress_invariants(
            &reorder_events,
            &[
                PdfOperationStage::Preparing,
                PdfOperationStage::ReadingSource,
                PdfOperationStage::ProcessingPage,
                PdfOperationStage::EncodingOutput,
                PdfOperationStage::Finalizing,
            ],
        );
        assert_eq!(
            reorder_events
                .iter()
                .filter(|e| e.stage == PdfOperationStage::ProcessingPage)
                .map(|e| (e.current, e.total))
                .collect::<Vec<_>>(),
            vec![(1, 2), (2, 2)]
        );

        // 7. Crop
        let mut crop_events = Vec::new();
        let mut crop_cb = |p| crop_events.push(p);
        PdfOperations::crop_pages_with_password_and_progress(
            &pdf_b,
            &[PageCropRect {
                page_index: PageIndex::zero(),
                left: 10.0,
                bottom: 10.0,
                right: 90.0,
                top: 180.0,
            }],
            &dir.path().join("cropped.pdf"),
            None,
            Some(&mut crop_cb),
        )
        .expect("crop succeeds");
        assert_progress_invariants(
            &crop_events,
            &[
                PdfOperationStage::Preparing,
                PdfOperationStage::ReadingSource,
                PdfOperationStage::ProcessingPage,
                PdfOperationStage::EncodingOutput,
                PdfOperationStage::Finalizing,
            ],
        );
        assert_eq!(
            crop_events
                .iter()
                .filter(|e| e.stage == PdfOperationStage::ProcessingPage)
                .map(|e| (e.current, e.total))
                .collect::<Vec<_>>(),
            vec![(1, 1)]
        );

        // 8. Compress
        let mut compress_events = Vec::new();
        let mut compress_cb = |p| compress_events.push(p);
        PdfOperations::compress_pdf_with_password_and_progress(
            &pdf_b,
            CompressionMode::Balanced,
            &dir.path().join("compressed.pdf"),
            None,
            Some(&mut compress_cb),
        )
        .expect("compress succeeds");
        assert_progress_invariants(
            &compress_events,
            &[
                PdfOperationStage::Preparing,
                PdfOperationStage::ReadingSource,
                PdfOperationStage::ProcessingPage,
                PdfOperationStage::EncodingOutput,
                PdfOperationStage::Finalizing,
            ],
        );
        assert_eq!(
            compress_events
                .iter()
                .filter(|e| e.stage == PdfOperationStage::ProcessingPage)
                .map(|e| (e.current, e.total))
                .collect::<Vec<_>>(),
            vec![(3, 4), (4, 4)]
        );
    }

    #[test]
    fn save_pdf_doc_atomically_releases_ffi_guard_before_commit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let output = dir.path().join("saved.pdf");

        let _engine = crate::PdfiumEngine::new().expect("PDFium engine initializes");
        let gate = crate::pdfium_lifetime::PriorityFfiGate::new();
        let mut ffi_guard = Some(gate.acquire(FfiPriority::Background));
        let pdfium = process_pdfium().expect("pdfium");
        let mut doc = pdfium.create_new_pdf().expect("create new pdf");
        doc.pages_mut()
            .create_page_at_end(PdfPagePaperSize::a4())
            .expect("create page");

        save_pdf_doc_atomically(doc, &output, &mut ffi_guard).expect("atomic save succeeds");
        assert!(
            ffi_guard.is_none(),
            "ffi_guard must be released before sync_all/rename"
        );
        assert!(output.is_file(), "output PDF must exist after commit");

        // Error path (target is an existing directory so rename fails) must also release ffi_guard.
        let mut ffi_guard_err = Some(gate.acquire(FfiPriority::Background));
        let mut doc_err = pdfium.create_new_pdf().expect("create new pdf");
        doc_err
            .pages_mut()
            .create_page_at_end(PdfPagePaperSize::a4())
            .expect("create page");
        let err = save_pdf_doc_atomically(doc_err, dir.path(), &mut ffi_guard_err);
        assert!(err.is_err());
        assert!(
            ffi_guard_err.is_none(),
            "ffi_guard must be released even when commit fails"
        );
    }
}
