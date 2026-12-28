use std::path::Path;

use barepdf_core::{AnnotationSaveMode, DocumentAnnotations, PageIndex, PdfError};
use pdfium_render::prelude::*;

use crate::pdfium_lifetime::{
    pdfium_ffi_gate, process_pdfium, yield_ffi_between_pages, FfiPriority, PriorityFfiGate,
    PriorityFfiGuard,
};
use crate::{display_file_name, OperationContext, PdfOperationStage};

use super::helpers::{
    map_pdfium_error, map_pdfium_load_error, save_pdf_doc_atomically_with_context,
    validate_operation_page_count, validate_signature_image,
};
use super::PdfOperations;

impl PdfOperations {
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
        let mut ffi_guard = Some(gate.acquire(FfiPriority::Background)?);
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
    gate: &'a PriorityFfiGate,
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
        yield_ffi_between_pages(gate, ffi_guard)?;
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
                    let Some(&p0) = polyline.first() else {
                        continue;
                    };
                    let (px0, py0) = p0.as_tuple();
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
                        for &pt in polyline.iter().skip(1) {
                            let (px, py) = pt.as_tuple();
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
    gate: &'a PriorityFfiGate,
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
            yield_ffi_between_pages(gate, ffi_guard)?;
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
                        let Some(&p0) = polyline.first() else {
                            continue;
                        };
                        let (px0, py0) = p0.as_tuple();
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
                            for &pt in polyline.iter().skip(1) {
                                let (px, py) = pt.as_tuple();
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
        yield_ffi_between_pages(gate, ffi_guard)?;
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
