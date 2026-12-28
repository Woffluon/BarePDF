use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;

use barepdf_core::{CompressionMode, CompressionReport, PdfError};
use pdfium_render::prelude::*;

use crate::jpeg_encoder::{encode_gray_jpeg, encode_rgb_jpeg};
use crate::pdfium_lifetime::{
    pdfium_ffi_gate, process_pdfium, yield_ffi_between_pages, FfiPriority,
};
use crate::{display_file_name, OperationContext, PdfOperationStage};

use super::helpers::{
    map_pdfium_error, map_pdfium_load_error, validate_operation_page_count, StagedTempFile,
};
use super::PdfOperations;

impl PdfOperations {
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
        let mut ffi_guard = Some(gate.acquire(FfiPriority::Background)?);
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
            yield_ffi_between_pages(gate, &mut ffi_guard)?;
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
            yield_ffi_between_pages(gate, &mut ffi_guard)?;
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
                yield_ffi_between_pages(gate, &mut ffi_guard)?;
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
            let sampled = if (dst_w, dst_h) == (src_w, src_h) {
                gray
            } else {
                downsample_area_average(&gray, src_w, src_h, dst_w, dst_h, 1)
            };
            encode_gray_jpeg(&sampled, dst_w, dst_h, quality).ok()?
        }
        ExtractedPixels::Rgb(rgb) => {
            let sampled = if (dst_w, dst_h) == (src_w, src_h) {
                rgb
            } else {
                downsample_area_average(&rgb, src_w, src_h, dst_w, dst_h, 3)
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
