use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use barepdf_core::{
    pages_to_remove_to_retained_pages, PageCropRect, PageIndex, PdfError, Rotation,
};
use pdfium_render::prelude::*;

use crate::pdfium_lifetime::{
    pdfium_ffi_gate, process_pdfium, yield_ffi_between_pages, FfiPriority,
};
use crate::{display_file_name, OperationContext, PdfOperationStage};

use super::helpers::{
    map_pdfium_error, map_pdfium_load_error, save_pdf_doc_atomically_with_context,
    to_pdfium_page_index, validate_operation_page_count,
};
use super::PdfOperations;

impl PdfOperations {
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
        let mut ffi_guard = Some(gate.acquire(FfiPriority::Background)?);
        let pdfium = process_pdfium()?;
        let src_doc = pdfium
            .load_pdf_from_file(source, password)
            .map_err(|error| map_pdfium_load_error(error, password.is_some()))?;

        let total_pages =
            validate_operation_page_count(src_doc.pages().len(), "Source PDF contains no pages")?;

        let retained_pages = pages_to_remove_to_retained_pages(total_pages, pages_to_remove)
            .map_err(|e| PdfError::InvalidPdf {
                source: Arc::new(e),
            })?;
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
            yield_ffi_between_pages(gate, &mut ffi_guard)?;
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
        let mut ffi_guard = Some(gate.acquire(FfiPriority::Background)?);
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
            yield_ffi_between_pages(gate, &mut ffi_guard)?;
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
            yield_ffi_between_pages(gate, &mut ffi_guard)?;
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
        let mut ffi_guard = Some(gate.acquire(FfiPriority::Background)?);
        let pdfium = process_pdfium()?;
        let src_doc = pdfium
            .load_pdf_from_file(source, password)
            .map_err(|error| map_pdfium_load_error(error, password.is_some()))?;

        let total_pages = src_doc.pages().len();
        let total_pages_u32 =
            validate_operation_page_count(total_pages, "Source PDF contains no pages")?.get();

        if new_order.len() != usize::try_from(total_pages).unwrap_or(usize::MAX) {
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
            yield_ffi_between_pages(gate, &mut ffi_guard)?;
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
        let mut ffi_guard = Some(gate.acquire(FfiPriority::Background)?);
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
            yield_ffi_between_pages(gate, &mut ffi_guard)?;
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
}

const fn rotation_degrees(rotation: Rotation) -> u16 {
    match rotation {
        Rotation::Degrees0 => 0,
        Rotation::Degrees90 => 90,
        Rotation::Degrees180 => 180,
        Rotation::Degrees270 => 270,
    }
}

pub(super) fn to_pdfium_rotation(rotation: Rotation) -> PdfPageRenderRotation {
    match rotation {
        Rotation::Degrees0 => PdfPageRenderRotation::None,
        Rotation::Degrees90 => PdfPageRenderRotation::Degrees90,
        Rotation::Degrees180 => PdfPageRenderRotation::Degrees180,
        Rotation::Degrees270 => PdfPageRenderRotation::Degrees270,
    }
}
