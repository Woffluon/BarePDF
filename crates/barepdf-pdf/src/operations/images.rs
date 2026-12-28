use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use barepdf_core::{ImageDecoder, PageCount, PdfError};
use pdfium_render::prelude::*;

use crate::pdfium_lifetime::{
    pdfium_ffi_gate, process_pdfium, yield_ffi_between_pages, FfiPriority,
};
use crate::{display_file_name, OperationContext, PdfOperationStage};

use super::helpers::{
    map_pdfium_error, save_pdf_doc_atomically_with_context, validate_signature_image,
};
use super::PdfOperations;

/// Sizing rule applied when placing raster images onto PDF pages in
/// [`PdfOperations::images_to_pdf_with_context`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ImagePageSizing {
    FitImagePixelsAtDpi { dpi: f32 },
    FitA4PreserveAspect,
}

impl PdfOperations {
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
        let image_count_u32 = u32::try_from(image_paths.len()).map_err(|err| {
            PdfError::InvalidPdfReason(format!("Image count exceeds supported range: {err}"))
        })?;
        let page_count = PageCount::new(image_count_u32).ok_or_else(|| {
            PdfError::InvalidPdfReason("No input images provided for PDF creation".into())
        })?;
        barepdf_core::validate_document_page_count(page_count).map_err(|error| {
            PdfError::InvalidPdf {
                source: Arc::new(error),
            }
        })?;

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
        let mut ffi_guard = Some(gate.acquire(FfiPriority::Background)?);
        let pdfium = process_pdfium()?;
        let mut doc = pdfium.create_new_pdf().map_err(map_pdfium_error)?;

        for (idx, path) in image_paths.iter().enumerate() {
            append_image_page(
                &mut doc,
                path,
                sizing,
                decoder,
                &mut ctx,
                idx,
                image_count_u32,
            )?;
            yield_ffi_between_pages(gate, &mut ffi_guard)?;
            ctx.check_cancelled()?;
            let step = u32::try_from(idx).unwrap_or(0).saturating_add(1);
            let file_name = display_file_name(path);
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
    if !by_ext {
        return Ok(false);
    }
    let mut file = std::fs::File::open(path).map_err(|err| PdfError::FileAccess {
        source: Arc::new(err),
    })?;
    let mut magic = [0_u8; 3];
    let n = file.read(&mut magic).map_err(|err| PdfError::FileAccess {
        source: Arc::new(err),
    })?;
    Ok(n == 3 && magic == [0xFF, 0xD8, 0xFF])
}

fn read_jpeg_dimensions(path: &Path) -> Result<Option<(u32, u32)>, PdfError> {
    let raw_file = std::fs::File::open(path).map_err(|err| PdfError::FileAccess {
        source: Arc::new(err),
    })?;
    let mut file = BufReader::with_capacity(8192, raw_file);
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

fn append_image_page(
    doc: &mut PdfDocument<'_>,
    path: &Path,
    sizing: ImagePageSizing,
    decoder: Option<&dyn ImageDecoder>,
    ctx: &mut OperationContext<'_>,
    idx: usize,
    image_count_u32: u32,
) -> Result<(), PdfError> {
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
        let mut img_obj = PdfPageImageObject::new_from_jpeg_reader(doc, BufReader::new(file))
            .map_err(map_pdfium_error)?;
        img_obj.scale(draw_w, draw_h).map_err(map_pdfium_error)?;
        img_obj
            .translate(PdfPoints::new(offset_x), PdfPoints::new(offset_y))
            .map_err(map_pdfium_error)?;
        page.objects_mut()
            .add_image_object(img_obj)
            .map_err(map_pdfium_error)?;
        page.regenerate_content().map_err(map_pdfium_error)?;
        return Ok(());
    }

    let Some(decoder) = decoder else {
        return Err(PdfError::UnsupportedCapability {
            capability: "image_decoder",
        });
    };
    let bitmap = decoder
        .decode_rgba(path)
        .map_err(|err| PdfError::InvalidPdf {
            source: Arc::new(err),
        })?;
    let img_w = bitmap.width();
    let img_h = bitmap.height();
    let (w_i32, h_i32) = validate_signature_image(img_w, img_h, bitmap.pixels())?;
    validate_image_rgba_budget(img_w, img_h)?;
    let (page_w, page_h, draw_w, draw_h, offset_x, offset_y) =
        compute_image_page_layout(img_w, img_h, sizing);

    let mut bgra = Vec::new();
    bgra.try_reserve_exact(bitmap.pixels().len()).map_err(|err| {
        tracing::warn!(error = %err, bytes = bitmap.pixels().len(), "Failed to reserve BGRA buffer");
        PdfError::OutOfMemoryBudget(bitmap.pixels().len())
    })?;
    for &[r, g, b, a] in bitmap.pixels().as_chunks::<4>().0 {
        bgra.extend_from_slice(&[b, g, r, a]);
    }
    drop(bitmap);

    let pdf_bitmap = PdfBitmap::from_bytes(w_i32, h_i32, PdfBitmapFormat::BGRA, &mut bgra)
        .map_err(map_pdfium_error)?;
    let mut page = doc
        .pages_mut()
        .create_page_at_end(PdfPagePaperSize::Custom(
            PdfPoints::new(page_w),
            PdfPoints::new(page_h),
        ))
        .map_err(map_pdfium_error)?;
    let mut img_obj = PdfPageImageObject::new(doc).map_err(map_pdfium_error)?;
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
    Ok(())
}
