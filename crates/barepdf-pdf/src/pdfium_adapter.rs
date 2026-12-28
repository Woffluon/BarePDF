use crate::backend::{
    DocumentCapabilities, OutlineNode, PdfBackend, PdfDocument as CorePdfDocument, RawBitmap,
    TextSpan,
};
use crate::pdfium_lifetime::{acquire_pdfium_ffi, process_pdfium, FfiPriority};
use barepdf_core::{
    AnnotationRecord, DocumentAnnotations, FormFieldRecord, FormFieldType, HighlightQuad,
    PageCount, PageCropRect, PageIndex, PdfError, Rotation, SecretPassword,
    MAX_ANNOTATIONS_PER_PAGE, MAX_ANNOTATION_QUADS, MAX_FORM_FIELDS_PER_DOCUMENT,
    MAX_FORM_FIELD_VALUE_BYTES, MAX_LINKS_PER_PAGE, MAX_OUTLINE_DEPTH, MAX_OUTLINE_ITEMS,
    MAX_PASSWORD_BYTES, MAX_TEXT_GLYPHS_PER_PAGE,
};
use pdfium_render::prelude::*;
use std::path::Path;
use std::sync::Arc;

struct ZeroizingFfiPassword {
    secret: SecretPassword,
}

impl ZeroizingFfiPassword {
    fn new(password: Option<&str>) -> Result<Option<Self>, PdfError> {
        let Some(password) = password else {
            return Ok(None);
        };
        if password.len() > MAX_PASSWORD_BYTES || password.as_bytes().contains(&0) {
            return Err(PdfError::IncorrectPassword);
        }
        Ok(Some(Self {
            secret: SecretPassword::new(password.to_owned()),
        }))
    }

    fn expose(&self) -> &str {
        self.secret.expose()
    }

    fn clear(&mut self) {
        self.secret.clear();
    }

    #[cfg(test)]
    fn bytes_for_test(&self) -> &[u8] {
        self.secret.bytes_for_test()
    }
}

impl Drop for ZeroizingFfiPassword {
    fn drop(&mut self) {
        self.secret.clear();
    }
}

pub struct PdfiumEngine {
    pdfium: &'static Pdfium,
}

impl PdfiumEngine {
    /// # Errors
    ///
    /// Returns a platform error when the sibling `PDFium` library cannot be located or bound.
    pub fn new() -> Result<Self, PdfError> {
        process_pdfium()
            .map(|pdfium| Self { pdfium })
            .inspect_err(|error| {
                tracing::warn!(%error, "Failed to initialize PDFium engine");
            })
    }
}

pub struct PdfiumDocumentOwned {
    doc: Option<PdfDocument<'static>>,
}

impl PdfiumDocumentOwned {
    fn doc(&self) -> Result<&PdfDocument<'static>, PdfError> {
        self.doc
            .as_ref()
            .ok_or_else(|| PdfError::PlatformError("PDF document is closed".into()))
    }

    fn doc_mut(&mut self) -> Result<&mut PdfDocument<'static>, PdfError> {
        self.doc
            .as_mut()
            .ok_or_else(|| PdfError::PlatformError("PDF document is closed".into()))
    }

    fn render_page_with_priority(
        &self,
        page_index: PageIndex,
        target_width: u32,
        target_height: u32,
        rotation: Rotation,
        priority: FfiPriority,
    ) -> Result<RawBitmap, PdfError> {
        let (target_width, target_height) =
            barepdf_core::limits::sanitize_render_dimensions(target_width, target_height).map_err(
                |error| {
                    tracing::warn!(
                        page_index = page_index.as_u32(),
                        target_width,
                        target_height,
                        "Rejected out-of-bounds render dimensions"
                    );
                    match error {
                        PdfError::RenderingFailed { reason, .. } => {
                            PdfError::RenderingFailed { page_index, reason }
                        }
                        other => PdfError::RenderingFailed {
                            page_index,
                            reason: other.to_string(),
                        },
                    }
                },
            )?;
        let target_width =
            i32::try_from(target_width).map_err(|err| PdfError::RenderingFailed {
                page_index,
                reason: format!("target width exceeds PDFium's supported range: {err}"),
            })?;
        let target_height =
            i32::try_from(target_height).map_err(|err| PdfError::RenderingFailed {
                page_index,
                reason: format!("target height exceeds PDFium's supported range: {err}"),
            })?;
        let p_idx = to_pdfium_index(page_index)?;
        let pdfium_rotation = match rotation {
            Rotation::Degrees0 => PdfPageRenderRotation::None,
            Rotation::Degrees90 => PdfPageRenderRotation::Degrees90,
            Rotation::Degrees180 => PdfPageRenderRotation::Degrees180,
            Rotation::Degrees270 => PdfPageRenderRotation::Degrees270,
        };
        let render_config = PdfRenderConfig::new()
            .set_target_width(target_width)
            .set_target_height(target_height)
            .rotate(pdfium_rotation, true)
            .limit_render_image_cache_size(true);

        let (w, h, pixels) = {
            let _ffi_guard = acquire_pdfium_ffi(priority)?;
            let pages = self.doc()?.pages();
            let page = pages.get(p_idx).map_err(|e| PdfError::RenderingFailed {
                page_index,
                reason: e.to_string(),
            })?;

            let bitmap = page.render_with_config(&render_config).map_err(|e| {
                tracing::warn!(
                    page_index = page_index.as_u32(),
                    target_width,
                    target_height,
                    "PDFium page render failed"
                );
                PdfError::RenderingFailed {
                    page_index,
                    reason: e.to_string(),
                }
            })?;

            let w = u32::try_from(bitmap.width()).map_err(|err| PdfError::RenderingFailed {
                page_index,
                reason: format!("PDFium returned a negative bitmap width: {err}"),
            })?;
            let h = u32::try_from(bitmap.height()).map_err(|err| PdfError::RenderingFailed {
                page_index,
                reason: format!("PDFium returned a negative bitmap height: {err}"),
            })?;
            let pixels = bitmap.as_rgba_bytes();
            (w, h, pixels)
        };

        RawBitmap::new(w, h, pixels).map_err(|error| PdfError::RenderingFailed {
            page_index,
            reason: error.to_string(),
        })
    }

    /// Serializes and saves the loaded document into a byte vector.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if serialization fails within `PDFium`.
    pub fn save_to_bytes(&self) -> Result<Vec<u8>, PdfError> {
        let _ffi_guard = acquire_pdfium_ffi(FfiPriority::Interactive)?;
        self.doc()?
            .save_to_bytes()
            .map_err(|error| PdfError::Backend {
                source: Arc::new(error),
            })
    }

    /// Serializes and streams the loaded document directly into `writer`.
    ///
    /// # Errors
    ///
    /// Returns `PdfError` if serialization or writing fails.
    pub fn save_to_writer<W: std::io::Write + 'static>(
        &self,
        writer: &mut W,
    ) -> Result<(), PdfError> {
        let _ffi_guard = acquire_pdfium_ffi(FfiPriority::Interactive)?;
        self.doc()?
            .save_to_writer(writer)
            .map_err(|error| match error {
                PdfiumError::IoError(source) => PdfError::FileAccess {
                    source: Arc::new(source),
                },
                other => PdfError::Backend {
                    source: Arc::new(other),
                },
            })
    }
}

impl Drop for PdfiumDocumentOwned {
    fn drop(&mut self) {
        if let Some(doc) = self.doc.take() {
            if let Ok(_ffi_guard) = acquire_pdfium_ffi(FfiPriority::Interactive) {
                drop(doc);
            } else {
                tracing::error!("Skipping PDFium document drop because FFI gate is poisoned");
                std::mem::forget(doc);
            }
        }
    }
}

impl PdfBackend for PdfiumEngine {
    fn open_path(
        &self,
        path: &Path,
        password: Option<&str>,
    ) -> Result<Box<dyn CorePdfDocument>, PdfError> {
        let mut ffi_password = ZeroizingFfiPassword::new(password)?;
        let ffi_guard = acquire_pdfium_ffi(FfiPriority::Interactive)?;
        let load_result = self.pdfium.load_pdf_from_file(
            path,
            ffi_password.as_ref().map(ZeroizingFfiPassword::expose),
        );
        if let Some(ref mut secret) = ffi_password {
            secret.clear();
        }
        let doc = load_result.map_err(|error| map_load_error(error, password.is_some()))?;
        let _ = validate_loaded_page_count(doc.pages().len())?;
        drop(ffi_guard);
        Ok(Box::new(PdfiumDocumentOwned { doc: Some(doc) }))
    }

    fn open_bytes(
        &self,
        bytes: Vec<u8>,
        password: Option<&str>,
    ) -> Result<Box<dyn CorePdfDocument>, PdfError> {
        let mut ffi_password = ZeroizingFfiPassword::new(password)?;
        let ffi_guard = acquire_pdfium_ffi(FfiPriority::Interactive)?;
        let load_result = self.pdfium.load_pdf_from_byte_vec(
            bytes,
            ffi_password.as_ref().map(ZeroizingFfiPassword::expose),
        );
        if let Some(ref mut secret) = ffi_password {
            secret.clear();
        }
        let doc = load_result.map_err(|error| map_load_error(error, password.is_some()))?;
        let _ = validate_loaded_page_count(doc.pages().len())?;
        drop(ffi_guard);
        Ok(Box::new(PdfiumDocumentOwned { doc: Some(doc) }))
    }
}

impl CorePdfDocument for PdfiumDocumentOwned {
    fn capabilities(&self) -> DocumentCapabilities {
        DocumentCapabilities::READ_ANNOTATIONS
            .union(DocumentCapabilities::WRITE_ANNOTATIONS)
            .union(DocumentCapabilities::READ_FORM_FIELDS)
            .union(DocumentCapabilities::WRITE_FORM_FIELDS)
            .union(DocumentCapabilities::SAVE_BYTES)
    }

    fn page_count(&self) -> Result<PageCount, PdfError> {
        let _ffi_guard = acquire_pdfium_ffi(FfiPriority::Interactive)?;
        validate_loaded_page_count(self.doc()?.pages().len())
    }

    fn page_dimensions(&self, page_index: PageIndex) -> Result<(f32, f32), PdfError> {
        let p_idx = to_pdfium_index(page_index)?;
        let _ffi_guard = acquire_pdfium_ffi(FfiPriority::Interactive)?;
        let pages = self.doc()?.pages();
        let page = pages.get(p_idx).map_err(|e| PdfError::RenderingFailed {
            page_index,
            reason: e.to_string(),
        })?;

        let width = page.width().value;
        let height = page.height().value;
        Ok((width, height))
    }

    fn render_page(
        &self,
        page_index: PageIndex,
        target_width: u32,
        target_height: u32,
        rotation: Rotation,
    ) -> Result<RawBitmap, PdfError> {
        self.render_page_with_priority(
            page_index,
            target_width,
            target_height,
            rotation,
            FfiPriority::Interactive,
        )
    }

    fn render_page_background(
        &self,
        page_index: PageIndex,
        target_width: u32,
        target_height: u32,
        rotation: Rotation,
    ) -> Result<RawBitmap, PdfError> {
        self.render_page_with_priority(
            page_index,
            target_width,
            target_height,
            rotation,
            FfiPriority::Background,
        )
    }

    fn extract_text(&self, page_index: PageIndex) -> Result<String, PdfError> {
        let p_idx = to_pdfium_index(page_index)?;
        let _ffi_guard = acquire_pdfium_ffi(FfiPriority::Interactive)?;
        let pages = self.doc()?.pages();
        let page = pages
            .get(p_idx)
            .map_err(|e| PdfError::TextExtractionFailed {
                page_index,
                reason: e.to_string(),
            })?;

        let text_page = page.text().map_err(|e| PdfError::TextExtractionFailed {
            page_index,
            reason: e.to_string(),
        })?;

        validate_glyph_count(page_index, text_page.chars().len())?;
        Ok(text_page.all())
    }

    fn extract_text_spans(&self, page_index: PageIndex) -> Result<Vec<TextSpan>, PdfError> {
        let p_idx = to_pdfium_index(page_index)?;
        let _ffi_guard = acquire_pdfium_ffi(FfiPriority::Interactive)?;
        let pages = self.doc()?.pages();
        let page = pages
            .get(p_idx)
            .map_err(|e| PdfError::TextExtractionFailed {
                page_index,
                reason: e.to_string(),
            })?;

        let text_page = page.text().map_err(|e| PdfError::TextExtractionFailed {
            page_index,
            reason: e.to_string(),
        })?;

        spans_from_text_page(page_index, &text_page)
    }

    fn get_page_text_geometry(
        &self,
        page_index: PageIndex,
    ) -> Result<barepdf_core::PageTextGeometry, PdfError> {
        self.get_page_text_geometry_with_priority(page_index, FfiPriority::Interactive)
    }

    fn get_page_text_geometry_background(
        &self,
        page_index: PageIndex,
    ) -> Result<barepdf_core::PageTextGeometry, PdfError> {
        self.get_page_text_geometry_with_priority(page_index, FfiPriority::Background)
    }

    fn extract_text_and_spans(
        &self,
        page_index: PageIndex,
    ) -> Result<(String, Vec<TextSpan>), PdfError> {
        let p_idx = to_pdfium_index(page_index)?;
        let _ffi_guard = acquire_pdfium_ffi(FfiPriority::Interactive)?;
        let pages = self.doc()?.pages();
        let page = pages
            .get(p_idx)
            .map_err(|e| PdfError::TextExtractionFailed {
                page_index,
                reason: e.to_string(),
            })?;

        let text_page = page.text().map_err(|e| PdfError::TextExtractionFailed {
            page_index,
            reason: e.to_string(),
        })?;

        let spans = spans_from_text_page(page_index, &text_page)?;
        let text = text_page.all();
        Ok((text, spans))
    }

    fn get_outline(&self) -> Result<Vec<OutlineNode>, PdfError> {
        let _ffi_guard = acquire_pdfium_ffi(FfiPriority::Interactive)?;
        let mut nodes = Vec::new();
        let mut current = self.doc()?.bookmarks().root();
        let mut visited = 0;
        while let Some(bookmark) = current {
            current = bookmark.next_sibling();
            nodes.push(bounded_outline(&bookmark, &mut visited)?);
        }
        Ok(nodes)
    }

    fn annotations(&self, page_index: PageIndex) -> Result<Vec<AnnotationRecord>, PdfError> {
        let p_idx = to_pdfium_index(page_index)?;
        let _ffi_guard = acquire_pdfium_ffi(FfiPriority::Interactive)?;
        let pages = self.doc()?.pages();
        let page = pages.get(p_idx).map_err(|e| PdfError::RenderingFailed {
            page_index,
            reason: e.to_string(),
        })?;

        let page_w = page.width().value;
        let page_h = page.height().value;
        let annots = page.annotations();
        let total_annots = annots.len();
        let reserve_len = total_annots.min(MAX_ANNOTATIONS_PER_PAGE);
        let mut records = Vec::new();
        records.try_reserve(reserve_len).map_err(|err| {
            tracing::warn!(error = %err, reserve_len, "Failed to reserve AnnotationRecord storage");
            PdfError::OutOfMemoryBudget(
                reserve_len.saturating_mul(std::mem::size_of::<AnnotationRecord>()),
            )
        })?;
        if total_annots > MAX_ANNOTATIONS_PER_PAGE {
            tracing::warn!(
                page_index = page_index.as_u32(),
                total_annotations = total_annots,
                limit = MAX_ANNOTATIONS_PER_PAGE,
                "Truncating page annotations to safety limit"
            );
        }

        for annot in annots.iter().take(MAX_ANNOTATIONS_PER_PAGE) {
            match annot.annotation_type() {
                PdfPageAnnotationType::Highlight => {
                    let quads = extract_quads_from_annotation(&annot, page_index, page_w, page_h)?;
                    let contents = annot.contents();
                    records.push(AnnotationRecord::Highlight {
                        page: page_index,
                        quads,
                        contents,
                    });
                }
                PdfPageAnnotationType::Underline => {
                    let quads = extract_quads_from_annotation(&annot, page_index, page_w, page_h)?;
                    let contents = annot.contents();
                    records.push(AnnotationRecord::Underline {
                        page: page_index,
                        quads,
                        contents,
                    });
                }
                PdfPageAnnotationType::FreeText => {
                    let rect = extract_crop_rect(&annot, page_index);
                    let text = annot.contents().unwrap_or_default();
                    records.push(AnnotationRecord::FreeText {
                        page: page_index,
                        rect,
                        text,
                    });
                }
                PdfPageAnnotationType::Stamp => {
                    let rect = extract_crop_rect(&annot, page_index);
                    records.push(AnnotationRecord::Stamp {
                        page: page_index,
                        rect,
                    });
                }
                other => {
                    records.push(AnnotationRecord::Unknown {
                        page: page_index,
                        raw_type: format!("{other:?}"),
                    });
                }
            }
        }

        Ok(records)
    }

    fn write_annotations(&mut self, annotations: &DocumentAnnotations) -> Result<(), PdfError> {
        let _ffi_guard = acquire_pdfium_ffi(FfiPriority::Interactive)?;
        crate::operations::write_annotations_to_pdfium_doc(self.doc_mut()?, annotations)
    }

    fn form_fields(&self) -> Result<Vec<FormFieldRecord>, PdfError> {
        let _ffi_guard = acquire_pdfium_ffi(FfiPriority::Interactive)?;
        let pages = self.doc()?.pages();
        let page_count = pages.len();
        let mut records = Vec::new();

        'pages: for page_idx in 0..page_count {
            let page = match pages.get(page_idx) {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!(page_idx, error = %e, "Failed to load page while scanning form fields");
                    continue;
                }
            };
            let raw_page_idx = u32::try_from(page_idx).map_err(|err| {
                PdfError::InvalidPdfReason(format!(
                    "Page index exceeds supported document range: {err}"
                ))
            })?;
            let core_page_index = PageIndex::try_from_raw(raw_page_idx).map_err(|err| {
                PdfError::InvalidPdfReason(format!(
                    "Page index exceeds supported document page limit: {err}"
                ))
            })?;
            let annotations = page.annotations();
            let remaining = MAX_FORM_FIELDS_PER_DOCUMENT.saturating_sub(records.len());
            let page_reserve = annotations.len().min(remaining).min(256);
            records.try_reserve(page_reserve).map_err(|err| {
                tracing::warn!(error = %err, page_reserve, "Failed to reserve FormFieldRecord storage");
                PdfError::OutOfMemoryBudget(
                    page_reserve.saturating_mul(std::mem::size_of::<FormFieldRecord>()),
                )
            })?;

            let scan_limit = MAX_ANNOTATIONS_PER_PAGE.saturating_add(remaining);
            for annot in annotations.iter().take(scan_limit) {
                let is_widget = annot.annotation_type() == PdfPageAnnotationType::Widget
                    || annot.annotation_type() == PdfPageAnnotationType::XfaWidget;
                let form_field_opt = annot.as_form_field();

                if !is_widget && form_field_opt.is_none() {
                    continue;
                }

                if records.len() >= MAX_FORM_FIELDS_PER_DOCUMENT {
                    tracing::warn!(
                        limit = MAX_FORM_FIELDS_PER_DOCUMENT,
                        "Truncating document form fields to safety limit"
                    );
                    break 'pages;
                }

                let record = extract_form_field_record(&annot, form_field_opt, core_page_index)?;

                if records.len() == records.capacity() {
                    records.try_reserve(1).map_err(|err| {
                        tracing::warn!(error = %err, "Failed to grow FormFieldRecord storage");
                        PdfError::OutOfMemoryBudget(std::mem::size_of::<FormFieldRecord>())
                    })?;
                }
                records.push(record);
            }
        }

        Ok(records)
    }

    fn set_form_field_value(&mut self, name: &str, value: &str) -> Result<(), PdfError> {
        validate_form_field_text_bytes("name", name)?;
        validate_form_field_text_bytes("value", value)?;
        let _ffi_guard = acquire_pdfium_ffi(FfiPriority::Interactive)?;
        let pages = self.doc()?.pages();
        let page_count = pages.len();
        let mut matched = false;

        for page_idx in 0..page_count {
            let page = match pages.get(page_idx) {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!(page_idx, error = %e, "Failed to load page while updating form field");
                    continue;
                }
            };

            let annotations = page.annotations();
            let annot_count = annotations.len().min(MAX_ANNOTATIONS_PER_PAGE);

            for annot_idx in 0..annot_count {
                let Ok(mut annot) = annotations.get(annot_idx) else {
                    continue;
                };

                let Some(field) = annot.as_form_field_mut() else {
                    continue;
                };

                if field.name().as_deref() == Some(name) {
                    matched = true;
                    if field.is_read_only() {
                        return Err(PdfError::InvalidPdfReason(format!(
                            "Form field '{name}' is read-only"
                        )));
                    }

                    match field {
                        PdfFormField::Text(text_field) => {
                            text_field
                                .set_value(value)
                                .map_err(|e| PdfError::InvalidPdf {
                                    source: Arc::new(e),
                                })?;
                        }
                        PdfFormField::Checkbox(checkbox_field) => {
                            let is_checked = value.eq_ignore_ascii_case("true")
                                || value == "1"
                                || value.eq_ignore_ascii_case("yes")
                                || value.eq_ignore_ascii_case("checked");
                            checkbox_field.set_checked(is_checked).map_err(|e| {
                                PdfError::InvalidPdf {
                                    source: Arc::new(e),
                                }
                            })?;
                        }
                        PdfFormField::RadioButton(radio_field) => {
                            let is_checked = value.eq_ignore_ascii_case("true")
                                || value == "1"
                                || value.eq_ignore_ascii_case("yes")
                                || radio_field.group_value().as_deref() == Some(value)
                                || radio_field.appearance_stream().as_deref() == Some(value);
                            if is_checked {
                                radio_field
                                    .set_checked()
                                    .map_err(|e| PdfError::InvalidPdf {
                                        source: Arc::new(e),
                                    })?;
                            }
                        }
                        other => {
                            tracing::warn!(
                                name,
                                field_type = ?other.field_type(),
                                "Attempted to set value on unsupported form field type"
                            );
                            return Err(PdfError::InvalidPdfReason(format!(
                                "Setting value for form field '{name}' of type {:?} is not supported",
                                other.field_type()
                            )));
                        }
                    }
                }
            }
        }

        if !matched {
            return Err(PdfError::InvalidPdfReason(format!(
                "Form field '{name}' not found"
            )));
        }

        Ok(())
    }

    fn save_to_bytes(&self) -> Result<Vec<u8>, PdfError> {
        Self::save_to_bytes(self)
    }
}

impl PdfiumDocumentOwned {
    fn get_page_text_geometry_with_priority(
        &self,
        page_index: PageIndex,
        priority: FfiPriority,
    ) -> Result<barepdf_core::PageTextGeometry, PdfError> {
        let p_idx = to_pdfium_index(page_index)?;
        let _ffi_guard = acquire_pdfium_ffi(priority)?;
        let pages = self.doc()?.pages();
        let page = pages
            .get(p_idx)
            .map_err(|e| PdfError::TextExtractionFailed {
                page_index,
                reason: e.to_string(),
            })?;

        let text_page = page.text().map_err(|e| PdfError::TextExtractionFailed {
            page_index,
            reason: e.to_string(),
        })?;

        extract_page_text_geometry_from_text_page(&page, &text_page, page_index)
    }
}

fn spans_from_text_page(
    page_index: PageIndex,
    text_page: &pdfium_render::prelude::PdfPageText<'_>,
) -> Result<Vec<TextSpan>, PdfError> {
    let chars = text_page.chars();
    validate_glyph_count(page_index, chars.len())?;

    let glyphs = chars.iter().filter_map(|char_info| {
        let rect = char_info.loose_bounds().ok()?;
        Some(RawGlyph {
            ch: char_info.unicode_char().unwrap_or(' '),
            x: rect.left().value,
            y: rect.bottom().value,
            width: rect.width().value,
            height: rect.height().value,
        })
    });

    Ok(coalesce_glyphs_into_spans(glyphs, chars.len()))
}

fn extract_page_text_geometry_from_text_page(
    page: &pdfium_render::prelude::PdfPage<'_>,
    text_page: &pdfium_render::prelude::PdfPageText<'_>,
    page_index: PageIndex,
) -> Result<barepdf_core::PageTextGeometry, PdfError> {
    let chars = text_page.chars();
    validate_glyph_count(page_index, chars.len())?;
    let mut glyphs = Vec::new();
    glyphs
        .try_reserve_exact(chars.len())
        .map_err(|err| PdfError::TextExtractionFailed {
            page_index,
            reason: format!("could not allocate page text geometry: {err}"),
        })?;
    for char_info in chars.iter() {
        let ch = char_info.unicode_char().unwrap_or(' ');
        if let Ok(rect) = char_info.loose_bounds() {
            let x1 = rect.left().value.min(rect.right().value);
            let x2 = rect.left().value.max(rect.right().value);
            let y1 = rect.bottom().value.min(rect.top().value);
            let y2 = rect.bottom().value.max(rect.top().value);
            glyphs.push(barepdf_core::GlyphRect {
                x: x1,
                y: y1,
                width: (x2 - x1).max(0.0),
                height: (y2 - y1).max(0.0),
                ch,
            });
        } else {
            glyphs.push(barepdf_core::GlyphRect {
                x: 0.0,
                y: 0.0,
                width: 0.0,
                height: 0.0,
                ch,
            });
        }
    }

    let links = extract_page_links(page, page_index)?;

    Ok(barepdf_core::PageTextGeometry {
        page_index,
        glyphs,
        links,
    })
}

fn extract_page_links(
    page: &pdfium_render::prelude::PdfPage<'_>,
    page_index: PageIndex,
) -> Result<Vec<barepdf_core::PageLink>, PdfError> {
    let page_links = page.links();
    let link_reserve = page_links.len().min(MAX_LINKS_PER_PAGE);
    let mut links = Vec::new();
    links.try_reserve(link_reserve).map_err(|err| {
        tracing::warn!(error = %err, link_reserve, "Failed to reserve PageLink storage");
        PdfError::OutOfMemoryBudget(
            link_reserve.saturating_mul(std::mem::size_of::<barepdf_core::PageLink>()),
        )
    })?;
    if page_links.len() > MAX_LINKS_PER_PAGE {
        tracing::warn!(
            page_index = page_index.as_u32(),
            total_links = page_links.len(),
            limit = MAX_LINKS_PER_PAGE,
            "Truncating page links to safety limit"
        );
    }
    for link in page_links.iter().take(MAX_LINKS_PER_PAGE) {
        let Ok(rect) = link.rect() else {
            continue;
        };
        let x1 = rect.left().value.min(rect.right().value);
        let x2 = rect.left().value.max(rect.right().value);
        let y1 = rect.bottom().value.min(rect.top().value);
        let y2 = rect.bottom().value.max(rect.top().value);

        let mut target = None;
        if let Some(action) = link.action() {
            if let Some(uri_action) = action.as_uri_action() {
                if let Ok(uri) = uri_action.uri() {
                    target = Some(barepdf_core::LinkTarget::Url(uri));
                }
            } else if let Some(local) = action.as_local_destination_action() {
                if let Ok(dest) = local.destination() {
                    if let Ok(idx) = dest.page_index() {
                        if let Some(page) = bounded_link_page_index(idx) {
                            target = Some(barepdf_core::LinkTarget::Page(page));
                        }
                    }
                }
            }
        }
        if target.is_none() {
            if let Some(dest) = link.destination() {
                if let Ok(idx) = dest.page_index() {
                    if let Some(page) = bounded_link_page_index(idx) {
                        target = Some(barepdf_core::LinkTarget::Page(page));
                    }
                }
            }
        }
        if let Some(target) = target {
            links.push(barepdf_core::PageLink {
                x: x1,
                y: y1,
                width: (x2 - x1).max(0.0),
                height: (y2 - y1).max(0.0),
                target,
            });
        }
    }
    Ok(links)
}

fn extract_form_field_record(
    annot: &PdfPageAnnotation<'_>,
    form_field_opt: Option<&PdfFormField<'_>>,
    core_page_index: PageIndex,
) -> Result<FormFieldRecord, PdfError> {
    let bounds = extract_crop_rect(annot, core_page_index);
    let Some(field) = form_field_opt else {
        let name = validated_field_string("name", annot.name().unwrap_or_default())?;
        let raw_type = format!("{:?}", annot.annotation_type());
        return Ok(FormFieldRecord {
            name,
            field_type: FormFieldType::Unknown(raw_type),
            page_index: core_page_index,
            bounds,
            value: None,
            is_read_only: false,
            options: Vec::new(),
        });
    };

    let name = validated_field_string("name", field.name().unwrap_or_default())?;
    let is_read_only = field.is_read_only();
    let (field_type, value, options) = match field.field_type() {
        PdfFormFieldType::Text => {
            let val = validated_optional_field_value(
                field
                    .as_text_field()
                    .and_then(pdfium_render::prelude::PdfFormTextField::value),
            )?;
            (FormFieldType::Text, val, Vec::new())
        }
        PdfFormFieldType::Checkbox => {
            let val = field.as_checkbox_field().map(|cb| {
                if cb.is_checked().unwrap_or(false) {
                    "true".to_string()
                } else {
                    "false".to_string()
                }
            });
            (FormFieldType::Checkbox, val, Vec::new())
        }
        PdfFormFieldType::RadioButton => {
            let val = if let Some(rb) = field.as_radio_button_field() {
                if rb.is_checked().unwrap_or(false) {
                    let group_val = validated_optional_field_value(rb.group_value())?;
                    Some(group_val.unwrap_or_else(|| "true".to_string()))
                } else {
                    Some("false".to_string())
                }
            } else {
                None
            };
            (FormFieldType::RadioButton, val, Vec::new())
        }
        PdfFormFieldType::ComboBox => {
            let combo = field.as_combo_box_field();
            let val = validated_optional_field_value(
                combo.and_then(pdfium_render::prelude::PdfFormComboBoxField::value),
            )?;
            let opts = combo.map_or_else(Vec::new, |cb| {
                cb.options()
                    .iter()
                    .filter_map(|opt| opt.label().cloned())
                    .collect()
            });
            (FormFieldType::ComboBox, val, opts)
        }
        PdfFormFieldType::ListBox => {
            let list = field.as_list_box_field();
            let val = validated_optional_field_value(
                list.and_then(pdfium_render::prelude::PdfFormListBoxField::value),
            )?;
            let opts = list.map_or_else(Vec::new, |lb| {
                lb.options()
                    .iter()
                    .filter_map(|opt| opt.label().cloned())
                    .collect()
            });
            (FormFieldType::ListBox, val, opts)
        }
        PdfFormFieldType::Signature => (FormFieldType::Signature, None, Vec::new()),
        PdfFormFieldType::PushButton => (
            FormFieldType::Unknown("PushButton".to_string()),
            None,
            Vec::new(),
        ),
        PdfFormFieldType::Unknown => (
            FormFieldType::Unknown("Unknown".to_string()),
            None,
            Vec::new(),
        ),
    };

    Ok(FormFieldRecord {
        name,
        field_type,
        page_index: core_page_index,
        bounds,
        value,
        is_read_only,
        options,
    })
}

fn validate_loaded_page_count(raw_len: PdfPageIndex) -> Result<PageCount, PdfError> {
    let count = u32::try_from(raw_len).map_err(|err| {
        PdfError::InvalidPdfReason(format!("PDF page count exceeds supported range: {err}"))
    })?;
    let page_count = PageCount::new(count)
        .ok_or_else(|| PdfError::InvalidPdfReason("PDF contains no pages".into()))?;
    barepdf_core::validate_document_page_count(page_count).map_err(|error| {
        PdfError::InvalidPdf {
            source: Arc::new(error),
        }
    })?;
    Ok(page_count)
}

#[derive(Debug, Clone, Copy)]
struct RawGlyph {
    ch: char,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

fn coalesce_glyphs_into_spans(
    glyphs: impl IntoIterator<Item = RawGlyph>,
    char_count_hint: usize,
) -> Vec<TextSpan> {
    let mut spans: Vec<TextSpan> = Vec::with_capacity(char_count_hint.min(1024));
    for glyph in glyphs {
        let can_merge = spans.last().is_some_and(|prev| {
            let line_height = prev.height.max(glyph.height).max(1.0);
            let same_baseline = (glyph.y - prev.y).abs() <= line_height * 0.5;
            let prev_right = prev.x + prev.width;
            let horizontal_gap = glyph.x - prev_right;
            same_baseline && (-line_height * 0.25..=line_height * 1.5).contains(&horizontal_gap)
        });
        if can_merge {
            if let Some(prev) = spans.last_mut() {
                prev.text.push(glyph.ch);
                let left = prev.x.min(glyph.x);
                let right = (prev.x + prev.width).max(glyph.x + glyph.width);
                let bottom = prev.y.min(glyph.y);
                let top = (prev.y + prev.height).max(glyph.y + glyph.height);
                prev.x = left;
                prev.y = bottom;
                prev.width = (right - left).max(0.0);
                prev.height = (top - bottom).max(0.0);
            }
        } else {
            let mut text = String::with_capacity(16);
            text.push(glyph.ch);
            spans.push(TextSpan {
                text,
                x: glyph.x,
                y: glyph.y,
                width: glyph.width,
                height: glyph.height,
            });
        }
    }
    spans
}

fn to_pdfium_index(index: PageIndex) -> Result<i32, PdfError> {
    if !index.is_within_limit() {
        return Err(PdfError::InvalidPdfReason(
            "Page index exceeds supported document page limit".into(),
        ));
    }
    i32::try_from(index.get()).map_err(|err| {
        PdfError::InvalidPdfReason(format!(
            "Page index exceeds PDFium's supported range: {err}"
        ))
    })
}

fn map_load_error(error: PdfiumError, password_supplied: bool) -> PdfError {
    match error {
        PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::PasswordError) => {
            tracing::debug!(
                password_supplied,
                "PDFium document open requires or rejected password"
            );
            if password_supplied {
                PdfError::IncorrectPassword
            } else {
                PdfError::PasswordRequired
            }
        }
        error @ PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::FileError) => {
            tracing::warn!("PDFium reported file access error while opening document");
            PdfError::FileAccess {
                source: Arc::new(error),
            }
        }
        error @ PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::FormatError) => {
            tracing::warn!("PDFium reported invalid PDF format error while opening document");
            PdfError::InvalidPdf {
                source: Arc::new(error),
            }
        }
        error @ PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::SecurityError) => {
            tracing::warn!("PDFium reported unsupported encryption while opening document");
            PdfError::UnsupportedEncryption {
                source: Arc::new(error),
            }
        }
        error => {
            tracing::warn!("PDFium reported backend error while opening document");
            PdfError::Backend {
                source: Arc::new(error),
            }
        }
    }
}

fn validate_glyph_count(page_index: PageIndex, count: usize) -> Result<(), PdfError> {
    if count > MAX_TEXT_GLYPHS_PER_PAGE {
        return Err(PdfError::TextExtractionFailed {
            page_index,
            reason: "page text geometry exceeds limit".into(),
        });
    }

    Ok(())
}

fn bounded_outline(root: &PdfBookmark<'_>, visited: &mut usize) -> Result<OutlineNode, PdfError> {
    let mut stack = vec![OutlineFrame::new(root, 0, visited)?];

    loop {
        let Some(frame) = stack.last_mut() else {
            return Err(PdfError::InvalidPdfReason(
                "PDF outline traversal ended unexpectedly".into(),
            ));
        };

        if let Some(bookmark) = frame.next_child.take() {
            frame.next_child = bookmark.next_sibling();
            let depth = frame.depth.saturating_add(1);
            stack.push(OutlineFrame::new(&bookmark, depth, visited)?);
            continue;
        }

        let node = stack.pop().map(|frame| frame.node).ok_or_else(|| {
            PdfError::InvalidPdfReason("PDF outline traversal ended unexpectedly".into())
        })?;
        if let Some(parent) = stack.last_mut() {
            parent.node.children.push(node);
        } else {
            return Ok(node);
        }
    }
}

struct OutlineFrame<'a> {
    node: OutlineNode,
    next_child: Option<PdfBookmark<'a>>,
    depth: usize,
}

impl<'a> OutlineFrame<'a> {
    fn new(
        bookmark: &PdfBookmark<'a>,
        depth: usize,
        visited: &mut usize,
    ) -> Result<Self, PdfError> {
        validate_outline_limits(depth, *visited)?;
        *visited = visited.saturating_add(1);
        let next_child = bookmark.iter_direct_children().next();
        let node = OutlineNode {
            title: bookmark.title().unwrap_or_default(),
            page_index: bookmark_page_index(bookmark),
            children: Vec::new(),
        };

        Ok(Self {
            node,
            next_child,
            depth,
        })
    }
}

fn validate_outline_limits(depth: usize, visited: usize) -> Result<(), PdfError> {
    if depth > MAX_OUTLINE_DEPTH || visited >= MAX_OUTLINE_ITEMS {
        return Err(PdfError::InvalidPdfReason(
            "PDF outline exceeds limits".into(),
        ));
    }

    Ok(())
}

fn bookmark_page_index(bookmark: &PdfBookmark<'_>) -> Option<u32> {
    if let Some(index) = bookmark
        .destination()
        .and_then(|destination| destination.page_index().ok())
        .and_then(|index| u32::try_from(index).ok())
    {
        return Some(index);
    }
    bookmark
        .action()?
        .as_local_destination_action()?
        .destination()
        .ok()?
        .page_index()
        .ok()
        .and_then(|index| u32::try_from(index).ok())
}

fn validate_form_field_text_bytes(kind: &str, text: &str) -> Result<(), PdfError> {
    if text.len() > MAX_FORM_FIELD_VALUE_BYTES {
        return Err(PdfError::InvalidPdfReason(format!(
            "Form field {kind} exceeds maximum allowed length of {MAX_FORM_FIELD_VALUE_BYTES} bytes"
        )));
    }
    Ok(())
}

fn validated_field_string(kind: &str, text: String) -> Result<String, PdfError> {
    validate_form_field_text_bytes(kind, &text)?;
    Ok(text)
}

fn validated_optional_field_value(value: Option<String>) -> Result<Option<String>, PdfError> {
    value
        .map(|text| validated_field_string("value", text))
        .transpose()
}

fn normalized_quad(
    page: PageIndex,
    page_w: f32,
    page_h: f32,
    x_min: f32,
    x_max: f32,
    y_min: f32,
    y_max: f32,
) -> HighlightQuad {
    let x_norm = (x_min / page_w).clamp(0.0, 1.0);
    let y_norm = ((page_h - y_max) / page_h).clamp(0.0, 1.0);
    let w_norm = ((x_max - x_min) / page_w).clamp(0.0001, 1.0 - x_norm);
    let h_norm = ((y_max - y_min) / page_h).clamp(0.0001, 1.0 - y_norm);

    HighlightQuad {
        page,
        x_norm,
        y_norm,
        w_norm,
        h_norm,
    }
}

fn extract_quads_from_annotation(
    annot: &PdfPageAnnotation<'_>,
    page: PageIndex,
    page_w: f32,
    page_h: f32,
) -> Result<Vec<HighlightQuad>, PdfError> {
    let pw = page_w.max(1.0);
    let ph = page_h.max(1.0);
    let points = annot.attachment_points();
    let total_points = points.len();
    let reserve_len = total_points.min(MAX_ANNOTATION_QUADS);
    let mut quads = Vec::new();
    quads.try_reserve(reserve_len).map_err(|err| {
        tracing::warn!(error = %err, reserve_len, "Failed to reserve HighlightQuad storage");
        PdfError::OutOfMemoryBudget(
            reserve_len.saturating_mul(std::mem::size_of::<HighlightQuad>()),
        )
    })?;
    if total_points > MAX_ANNOTATION_QUADS {
        tracing::warn!(
            page_index = page.as_u32(),
            total_quads = total_points,
            limit = MAX_ANNOTATION_QUADS,
            "Truncating annotation quads to safety limit"
        );
    }

    for i in (0..total_points).take(MAX_ANNOTATION_QUADS) {
        if let Ok(qp) = points.get(i) {
            let left = qp.left().value.min(qp.right().value);
            let right = qp.left().value.max(qp.right().value);
            let bottom = qp.bottom().value.min(qp.top().value);
            let top = qp.bottom().value.max(qp.top().value);
            quads.push(normalized_quad(page, pw, ph, left, right, bottom, top));
        }
    }

    if quads.is_empty() {
        if let Ok(bounds) = annot.bounds() {
            quads.try_reserve(1).map_err(|err| {
                tracing::warn!(error = %err, "Failed to reserve fallback HighlightQuad storage");
                PdfError::OutOfMemoryBudget(std::mem::size_of::<HighlightQuad>())
            })?;
            let left = bounds.left().value.min(bounds.right().value);
            let right = bounds.left().value.max(bounds.right().value);
            let bottom = bounds.bottom().value.min(bounds.top().value);
            let top = bounds.bottom().value.max(bounds.top().value);
            quads.push(normalized_quad(page, pw, ph, left, right, bottom, top));
        }
    }

    Ok(quads)
}

fn extract_crop_rect(annot: &PdfPageAnnotation<'_>, page: PageIndex) -> PageCropRect {
    let (left, bottom, right, top) = if let Ok(bounds) = annot.bounds() {
        (
            bounds.left().value.min(bounds.right().value),
            bounds.bottom().value.min(bounds.top().value),
            bounds.left().value.max(bounds.right().value),
            bounds.bottom().value.max(bounds.top().value),
        )
    } else {
        (0.0, 0.0, 0.0, 0.0)
    };

    PageCropRect {
        page_index: page,
        left,
        bottom,
        right,
        top,
    }
}

fn bounded_link_page_index(raw_page_index: i32) -> Option<PageIndex> {
    if let Some(page) = u32::try_from(raw_page_index)
        .ok()
        .and_then(PageIndex::checked_new)
    {
        Some(page)
    } else {
        tracing::debug!(
            raw_page = raw_page_index,
            "Ignoring out-of-range link destination"
        );
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{
        bounded_link_page_index, coalesce_glyphs_into_spans, validate_form_field_text_bytes,
        validate_glyph_count, validate_loaded_page_count, validate_outline_limits, PdfiumEngine,
        RawGlyph, ZeroizingFfiPassword,
    };
    use crate::backend::PdfBackend;
    use barepdf_core::limits::{
        sanitize_render_dimensions, MAX_DOCUMENT_PAGES, MAX_FORM_FIELD_VALUE_BYTES,
        MAX_PASSWORD_BYTES, MAX_TEXT_GLYPHS_PER_PAGE,
    };
    use barepdf_core::{PageIndex, PdfError, MAX_OUTLINE_DEPTH, MAX_OUTLINE_ITEMS};
    use pdfium_render::prelude::PdfPageIndex;

    #[test]
    fn outline_limits_accept_boundary_and_reject_excess() {
        assert!(validate_outline_limits(MAX_OUTLINE_DEPTH, MAX_OUTLINE_ITEMS - 1).is_ok());
        assert!(validate_outline_limits(MAX_OUTLINE_DEPTH + 1, 0).is_err());
        assert!(validate_outline_limits(0, MAX_OUTLINE_ITEMS).is_err());
    }

    #[test]
    fn glyph_limit_rejects_oversized_page_geometry() {
        assert!(validate_glyph_count(PageIndex::zero(), MAX_TEXT_GLYPHS_PER_PAGE).is_ok());
        assert!(validate_glyph_count(PageIndex::zero(), MAX_TEXT_GLYPHS_PER_PAGE + 1).is_err());
    }

    #[test]
    fn render_dimensions_reject_zero_and_oversized_bounds() {
        assert!(matches!(
            sanitize_render_dimensions(8193, 100),
            Err(PdfError::RenderingFailed { .. })
        ));
        assert!(matches!(
            sanitize_render_dimensions(0, 100),
            Err(PdfError::RenderingFailed { .. })
        ));
        assert_eq!(sanitize_render_dimensions(8192, 100).unwrap(), (8192, 100));
    }

    #[test]
    fn loaded_page_count_enforces_max_document_pages() {
        assert!(validate_loaded_page_count(0).is_err());
        let max_valid = PdfPageIndex::try_from(MAX_DOCUMENT_PAGES).expect("fits in PdfPageIndex");
        assert_eq!(
            validate_loaded_page_count(max_valid)
                .expect("at limit")
                .get(),
            MAX_DOCUMENT_PAGES
        );
        let over_limit =
            PdfPageIndex::try_from(MAX_DOCUMENT_PAGES + 1).expect("fits in PdfPageIndex");
        let err = validate_loaded_page_count(over_limit)
            .expect_err("page count exceeding MAX_DOCUMENT_PAGES must fail");
        assert!(matches!(err, PdfError::InvalidPdf { .. }));
        assert!(std::error::Error::source(&err).is_some());
    }

    #[test]
    fn coalesce_glyphs_into_spans_buffers_adjacent_characters_per_line() {
        let glyphs = [
            RawGlyph {
                ch: 'H',
                x: 10.0,
                y: 100.0,
                width: 6.0,
                height: 12.0,
            },
            RawGlyph {
                ch: 'i',
                x: 16.5,
                y: 100.0,
                width: 3.0,
                height: 12.0,
            },
            RawGlyph {
                ch: '!',
                x: 20.0,
                y: 100.0,
                width: 3.0,
                height: 12.0,
            },
            RawGlyph {
                ch: 'N',
                x: 10.0,
                y: 80.0,
                width: 7.0,
                height: 12.0,
            },
            RawGlyph {
                ch: 'e',
                x: 17.0,
                y: 80.0,
                width: 5.0,
                height: 12.0,
            },
            RawGlyph {
                ch: 'w',
                x: 22.0,
                y: 80.0,
                width: 7.0,
                height: 12.0,
            },
        ];

        let spans = coalesce_glyphs_into_spans(glyphs, glyphs.len());
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].text, "Hi!");
        assert!((spans[0].x - 10.0).abs() < f32::EPSILON);
        assert!((spans[0].width - 13.0).abs() < f32::EPSILON);
        assert_eq!(spans[1].text, "New");
        assert!((spans[1].y - 80.0).abs() < f32::EPSILON);
    }

    #[test]
    fn ffi_password_rejects_interior_nul_and_zeroizes_on_clear() {
        assert!(ZeroizingFfiPassword::new(None)
            .expect("none password")
            .is_none());
        assert!(matches!(
            ZeroizingFfiPassword::new(Some("bad\0password")),
            Err(PdfError::IncorrectPassword)
        ));

        let at_limit = "a".repeat(MAX_PASSWORD_BYTES);
        let over_limit = "a".repeat(MAX_PASSWORD_BYTES + 1);
        let boundary = ZeroizingFfiPassword::new(Some(&at_limit))
            .expect("boundary password")
            .expect("some boundary password");
        assert_eq!(boundary.expose().len(), MAX_PASSWORD_BYTES);
        assert!(matches!(
            ZeroizingFfiPassword::new(Some(&over_limit)),
            Err(PdfError::IncorrectPassword)
        ));

        let mut ffi_password = ZeroizingFfiPassword::new(Some("top-secret-pass"))
            .expect("valid password")
            .expect("some password");
        assert_eq!(ffi_password.expose(), "top-secret-pass");
        assert_eq!(ffi_password.bytes_for_test(), b"top-secret-pass");
        ffi_password.clear();
        assert_eq!(ffi_password.bytes_for_test(), &[] as &[u8]);
        assert_eq!(ffi_password.expose(), "");
    }

    #[test]
    fn form_field_text_byte_limit_accepts_boundary_and_rejects_excess() {
        let at_limit = "x".repeat(MAX_FORM_FIELD_VALUE_BYTES);
        let over_limit = "x".repeat(MAX_FORM_FIELD_VALUE_BYTES + 1);

        assert!(validate_form_field_text_bytes("value", &at_limit).is_ok());
        assert!(matches!(
            validate_form_field_text_bytes("value", &over_limit),
            Err(PdfError::InvalidPdfReason(_))
        ));
    }

    #[test]
    fn bounded_link_page_index_accepts_in_bounds_and_skips_out_of_range() {
        assert_eq!(bounded_link_page_index(0), Some(PageIndex::zero()));
        assert_eq!(
            bounded_link_page_index(i32::try_from(MAX_DOCUMENT_PAGES - 1).unwrap()),
            PageIndex::checked_new(MAX_DOCUMENT_PAGES - 1)
        );
        assert_eq!(bounded_link_page_index(-1), None);
        assert_eq!(
            bounded_link_page_index(i32::try_from(MAX_DOCUMENT_PAGES).unwrap()),
            None
        );
        assert_eq!(
            bounded_link_page_index(i32::try_from(MAX_DOCUMENT_PAGES + 50).unwrap()),
            None
        );
        assert_eq!(bounded_link_page_index(i32::MAX), None);
    }

    #[test]
    fn validate_loaded_page_count_preserves_source_chain_on_limit_error() {
        use std::error::Error as _;

        let over_limit = i32::try_from(barepdf_core::MAX_DOCUMENT_PAGES + 1).expect("fits in i32");
        let err = validate_loaded_page_count(over_limit)
            .expect_err("page count exceeding MAX_DOCUMENT_PAGES must fail");
        assert!(matches!(err, PdfError::InvalidPdf { .. }));
        assert!(err.source().is_some());
    }

    #[test]
    fn extract_text_and_spans_matches_separate_calls() {
        let engine = PdfiumEngine::new().expect("PDFium engine initializes");
        let pdf = b"%PDF-1.4\n\
1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n\
2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n\
3 0 obj\n<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 4 0 R >> >> /MediaBox [0 0 300 200] /Contents 5 0 R >>\nendobj\n\
4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n\
5 0 obj\n<< /Length 44 >>\nstream\nBT /F1 12 Tf 20 100 Td (BarePDF Test) Tj ET\nendstream\nendobj\n\
xref\n0 6\n\
0000000000 65535 f \n\
0000000009 00000 n \n\
0000000058 00000 n \n\
0000000115 00000 n \n\
0000000241 00000 n \n\
0000000311 00000 n \n\
trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n405\n%%EOF\n"
            .to_vec();
        let doc = engine.open_bytes(pdf, None).expect("open synthetic pdf");
        let (combined_text, combined_spans) = doc
            .extract_text_and_spans(PageIndex::zero())
            .expect("extract_text_and_spans succeeds");
        let separate_text = doc
            .extract_text(PageIndex::zero())
            .expect("extract_text succeeds");
        let separate_spans = doc
            .extract_text_spans(PageIndex::zero())
            .expect("extract_text_spans succeeds");
        assert_eq!(combined_text, separate_text);
        assert_eq!(combined_spans, separate_spans);
        assert!(combined_text.contains("BarePDF Test"));
    }
}
