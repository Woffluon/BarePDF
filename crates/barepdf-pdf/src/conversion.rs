use std::collections::HashSet;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use barepdf_core::{
    validate_page_selection, MemoryBudget, PageIndex, PdfError, Rotation, SecretPassword,
};
pub use barepdf_core::{CancellationToken, EncodedImageFormat, ImageEncodeError, ImageEncoder};

use crate::backend::PdfBackend;
use crate::text;
use crate::{display_file_name, emit_progress, PdfOperationStage, ProgressCallback};

const POINTS_PER_INCH: f64 = 72.0;
const JPEG_QUALITY: u8 = 90;
const MAX_UNIQUE_ATTEMPTS: u32 = 10_000;

static STAGING_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversionFormat {
    Text,
    Markdown,
    Png,
    Jpeg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConversionDpi {
    Dpi150,
    #[default]
    Dpi300,
}

impl ConversionDpi {
    #[must_use]
    pub const fn get(self) -> u16 {
        match self {
            Self::Dpi150 => 150,
            Self::Dpi300 => 300,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct JobPassword(SecretPassword);

impl JobPassword {
    #[must_use]
    pub fn new(password: impl Into<String>) -> Self {
        Self(SecretPassword::new(password.into()))
    }

    #[must_use]
    pub fn expose(&self) -> &str {
        self.0.expose()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[must_use]
    pub fn bytes_for_test(&self) -> &[u8] {
        self.0.bytes_for_test()
    }
}

impl std::fmt::Debug for JobPassword {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("JobPassword")
            .field(&format_args!("[REDACTED]"))
            .finish()
    }
}

#[derive(Debug)]
pub struct ConversionRequest {
    source: PathBuf,
    output_parent: PathBuf,
    pages: Vec<PageIndex>,
    format: ConversionFormat,
    dpi: ConversionDpi,
    password: Option<JobPassword>,
    cancellation: CancellationToken,
}

impl ConversionRequest {
    #[must_use]
    pub fn new(
        source: PathBuf,
        output_parent: PathBuf,
        pages: Vec<PageIndex>,
        format: ConversionFormat,
    ) -> Self {
        Self {
            source,
            output_parent,
            pages,
            format,
            dpi: ConversionDpi::default(),
            password: None,
            cancellation: CancellationToken::default(),
        }
    }

    #[must_use]
    pub fn with_dpi(mut self, dpi: ConversionDpi) -> Self {
        self.dpi = dpi;
        self
    }

    #[must_use]
    pub fn with_password(mut self, password: JobPassword) -> Self {
        self.password = Some(password);
        self
    }

    #[must_use]
    pub fn with_cancellation(mut self, cancellation: CancellationToken) -> Self {
        self.cancellation = cancellation;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConversionWarning {
    PagesWithoutEmbeddedText(Vec<PageIndex>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversionReport {
    pub output_directory: PathBuf,
    pub files: Vec<PathBuf>,
    pub warnings: Vec<ConversionWarning>,
}

#[derive(Debug)]
pub enum ConversionError {
    Pdf(PdfError),
    InvalidPageSelection(String),
    DuplicatePage(PageIndex),
    OcrNotSupported {
        pages: Vec<PageIndex>,
    },
    ImageEncoderUnavailable,
    ImageEncoding {
        page_index: PageIndex,
        source: ImageEncodeError,
    },
    Cancelled,
    Io {
        operation: &'static str,
        source: io::Error,
    },
}

impl fmt::Display for ConversionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pdf(error) => write!(formatter, "{error}"),
            Self::InvalidPageSelection(reason) => {
                write!(formatter, "invalid conversion page selection: {reason}")
            }
            Self::DuplicatePage(page) => {
                write!(
                    formatter,
                    "conversion page {page} was selected more than once"
                )
            }
            Self::OcrNotSupported { .. } => formatter.write_str(
                "selected pages contain no embedded text; OCR conversion is not supported",
            ),
            Self::ImageEncoderUnavailable => {
                formatter.write_str("image conversion is unavailable on this platform")
            }
            Self::ImageEncoding { page_index, source } => {
                write!(formatter, "could not encode page {page_index}: {source}")
            }
            Self::Cancelled => formatter.write_str("conversion cancelled"),
            Self::Io { operation, source } => write!(formatter, "{operation}: {source}"),
        }
    }
}

impl std::error::Error for ConversionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Pdf(error) => Some(error),
            Self::ImageEncoding { source, .. } => Some(source),
            Self::Io { source, .. } => Some(source),
            Self::InvalidPageSelection(_)
            | Self::DuplicatePage(_)
            | Self::OcrNotSupported { .. }
            | Self::ImageEncoderUnavailable
            | Self::Cancelled => None,
        }
    }
}

impl From<PdfError> for ConversionError {
    fn from(error: PdfError) -> Self {
        Self::Pdf(error)
    }
}

impl From<barepdf_core::PageRangeError> for ConversionError {
    fn from(error: barepdf_core::PageRangeError) -> Self {
        Self::InvalidPageSelection(error.to_string())
    }
}

impl From<ConversionError> for PdfError {
    fn from(error: ConversionError) -> Self {
        match error {
            ConversionError::Pdf(pdf_error) => pdf_error,
            ConversionError::Io { source, .. } => Self::FileAccess {
                source: Arc::new(source),
            },
            ConversionError::ImageEncoding { page_index, source } => Self::RenderingFailed {
                page_index: page_index.get(),
                reason: source.to_string(),
            },
            other @ (ConversionError::InvalidPageSelection(_)
            | ConversionError::DuplicatePage(_)
            | ConversionError::OcrNotSupported { .. }
            | ConversionError::ImageEncoderUnavailable
            | ConversionError::Cancelled) => Self::Backend {
                source: Arc::new(other),
            },
        }
    }
}

/// Converts selected pages without publishing partial output.
///
/// This function performs PDF, raster, and file-system work synchronously. Callers must run it on
/// a worker thread rather than the UI thread. Text formats do not require an image encoder.
///
/// # Errors
///
/// Returns an error for invalid page selections, PDF/password failures, missing embedded text,
/// cancellation, image encoding failures, or file-system failures. All staged output is removed on
/// every error path.
pub fn convert_pdf(
    backend: &dyn PdfBackend,
    image_encoder: Option<&dyn ImageEncoder>,
    request: ConversionRequest,
) -> Result<ConversionReport, ConversionError> {
    convert_pdf_with_progress(backend, image_encoder, request, None)
}

/// Converts selected pages while reporting structured stage and page progress.
///
/// This function performs PDF, raster, and file-system work synchronously. Callers must run it on
/// a worker thread rather than the UI thread. Text formats do not require an image encoder.
///
/// # Errors
///
/// Returns an error for invalid page selections, PDF/password failures, missing embedded text,
/// cancellation, image encoding failures, or file-system failures. All staged output is removed on
/// every error path.
pub fn convert_pdf_with_progress(
    backend: &dyn PdfBackend,
    image_encoder: Option<&dyn ImageEncoder>,
    mut request: ConversionRequest,
    mut progress: Option<ProgressCallback<'_>>,
) -> Result<ConversionReport, ConversionError> {
    check_cancel(&request.cancellation)?;
    if !request.source.is_file() {
        return Err(PdfError::FileNotFound(request.source.display().to_string()).into());
    }
    if !request.output_parent.is_dir() {
        return Err(io_failure(
            "conversion output parent is not a directory",
            io::Error::new(io::ErrorKind::NotFound, "output directory does not exist"),
        ));
    }

    let total_pages = u32::try_from(request.pages.len()).unwrap_or(u32::MAX);
    emit_progress(
        &mut progress,
        PdfOperationStage::Preparing,
        0,
        total_pages,
        format!("Preparing conversion of {total_pages} page(s)"),
    );
    emit_progress(
        &mut progress,
        PdfOperationStage::ReadingSource,
        0,
        total_pages,
        format!("Reading {}", display_file_name(&request.source)),
    );

    let document_result = backend.open_path(
        &request.source,
        request.password.as_ref().map(JobPassword::expose),
    );
    request.password = None;
    let document = document_result?;
    check_cancel(&request.cancellation)?;

    let page_count = document.page_count()?;
    validate_page_selection(&request.pages, page_count)?;
    validate_no_duplicates(&request.pages)?;

    let output_stem = safe_output_stem(&request.source);
    let staging = StagingDirectory::create(&request.output_parent, &output_stem)?;
    let (file_names, warnings) = match request.format {
        ConversionFormat::Text | ConversionFormat::Markdown => {
            convert_text(&*document, &request, staging.path()?, &mut progress)?
        }
        ConversionFormat::Png | ConversionFormat::Jpeg => convert_images(
            &*document,
            image_encoder.ok_or(ConversionError::ImageEncoderUnavailable)?,
            &request,
            staging.path()?,
            &mut progress,
        )?,
    };
    check_cancel(&request.cancellation)?;
    let output_directory = staging.publish()?;
    let files: Vec<PathBuf> = file_names
        .into_iter()
        .map(|name| output_directory.join(name))
        .collect();
    emit_progress(
        &mut progress,
        PdfOperationStage::Finalizing,
        total_pages,
        total_pages,
        format!("Published {} converted file(s)", files.len()),
    );
    Ok(ConversionReport {
        output_directory,
        files,
        warnings,
    })
}

fn validate_no_duplicates(pages: &[PageIndex]) -> Result<(), ConversionError> {
    let mut seen = HashSet::with_capacity(pages.len());
    for page in pages {
        if !seen.insert(page.get()) {
            return Err(ConversionError::DuplicatePage(*page));
        }
    }
    Ok(())
}

fn convert_text(
    document: &dyn crate::backend::PdfDocument,
    request: &ConversionRequest,
    staging: &Path,
    progress: &mut Option<ProgressCallback<'_>>,
) -> Result<(Vec<PathBuf>, Vec<ConversionWarning>), ConversionError> {
    let total_pages = u32::try_from(request.pages.len()).unwrap_or(u32::MAX);
    let mut pages = Vec::with_capacity(request.pages.len());
    let mut blank_pages = Vec::new();
    for (idx, page_index) in request.pages.iter().enumerate() {
        check_cancel(&request.cancellation)?;
        let embedded_text = document.extract_text(*page_index)?;
        if embedded_text.trim().is_empty() {
            blank_pages.push(*page_index);
        }
        pages.push((*page_index, embedded_text));
        let step = u32::try_from(idx).unwrap_or(0).saturating_add(1);
        let display_page = page_index.get().saturating_add(1);
        emit_progress(
            progress,
            PdfOperationStage::ProcessingPage,
            step,
            total_pages,
            format!("Extracted text from page {display_page} ({step}/{total_pages})"),
        );
    }
    if blank_pages.len() == pages.len() {
        return Err(ConversionError::OcrNotSupported { pages: blank_pages });
    }

    let (file_name, contents) = match request.format {
        ConversionFormat::Text => (PathBuf::from("converted.txt"), text::plain_text(&pages)),
        ConversionFormat::Markdown => (PathBuf::from("converted.md"), text::markdown(&pages)),
        ConversionFormat::Png | ConversionFormat::Jpeg => {
            return Err(ConversionError::InvalidPageSelection(
                "image format routed to text conversion".into(),
            ));
        }
    };
    emit_progress(
        progress,
        PdfOperationStage::EncodingOutput,
        total_pages,
        total_pages,
        format!("Writing {}", file_name.display()),
    );
    write_new_file(&staging.join(&file_name), contents.as_bytes())?;
    let warnings = if blank_pages.is_empty() {
        Vec::new()
    } else {
        vec![ConversionWarning::PagesWithoutEmbeddedText(blank_pages)]
    };
    Ok((vec![file_name], warnings))
}

fn convert_images(
    document: &dyn crate::backend::PdfDocument,
    image_encoder: &dyn ImageEncoder,
    request: &ConversionRequest,
    staging: &Path,
    progress: &mut Option<ProgressCallback<'_>>,
) -> Result<(Vec<PathBuf>, Vec<ConversionWarning>), ConversionError> {
    let (extension, encoded_format) = match request.format {
        ConversionFormat::Png => ("png", EncodedImageFormat::Png),
        ConversionFormat::Jpeg => (
            "jpg",
            EncodedImageFormat::Jpeg {
                quality: JPEG_QUALITY,
            },
        ),
        ConversionFormat::Text | ConversionFormat::Markdown => {
            return Err(ConversionError::InvalidPageSelection(
                "text format routed to image conversion".into(),
            ));
        }
    };
    let dpi = request.dpi.get();
    let total_pages = u32::try_from(request.pages.len()).unwrap_or(u32::MAX);
    let mut file_names = Vec::with_capacity(request.pages.len());
    for (idx, page_index) in request.pages.iter().enumerate() {
        check_cancel(&request.cancellation)?;
        let (width_points, height_points) = document.page_dimensions(*page_index)?;
        let (width, height) = raster_dimensions(width_points, height_points, dpi)?;
        let bitmap = document.render_page(*page_index, width, height, Rotation::Degrees0)?;
        check_cancel(&request.cancellation)?;
        let step = u32::try_from(idx).unwrap_or(0).saturating_add(1);
        let display_page = page_index.get().saturating_add(1);
        emit_progress(
            progress,
            PdfOperationStage::ProcessingPage,
            step,
            total_pages,
            format!("Rendered page {display_page} at {dpi} DPI ({step}/{total_pages})"),
        );
        let file_name = PathBuf::from(format!("page-{display_page:04}.{extension}"));
        image_encoder
            .encode_rgba(&staging.join(&file_name), &bitmap, encoded_format, dpi)
            .map_err(|source| ConversionError::ImageEncoding {
                page_index: *page_index,
                source,
            })?;
        check_cancel(&request.cancellation)?;
        emit_progress(
            progress,
            PdfOperationStage::EncodingOutput,
            step,
            total_pages,
            format!("Encoded {} ({step}/{total_pages})", file_name.display()),
        );
        file_names.push(file_name);
    }
    Ok((file_names, Vec::new()))
}

fn raster_dimensions(
    width_points: f32,
    height_points: f32,
    dpi: u16,
) -> Result<(u32, u32), ConversionError> {
    fn pixels(points: f32, dpi: u16) -> Option<u32> {
        let value = f64::from(points) * f64::from(dpi) / POINTS_PER_INCH;
        if !value.is_finite() || value <= 0.0 || value > f64::from(u32::MAX) {
            return None;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Some(value.ceil() as u32)
    }

    let width = pixels(width_points, dpi).ok_or_else(|| {
        ConversionError::Pdf(PdfError::InvalidPdfReason(
            "invalid PDF page width for conversion".into(),
        ))
    })?;
    let height = pixels(height_points, dpi).ok_or_else(|| {
        ConversionError::Pdf(PdfError::InvalidPdfReason(
            "invalid PDF page height for conversion".into(),
        ))
    })?;
    let bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| ConversionError::Pdf(PdfError::OutOfMemoryBudget(usize::MAX)))?;
    let budget = MemoryBudget::DEFAULT_BYTES as u64;
    if bytes > budget {
        return Err(ConversionError::Pdf(PdfError::OutOfMemoryBudget(
            usize::try_from(bytes).unwrap_or(usize::MAX),
        )));
    }
    Ok((width, height))
}

fn check_cancel(cancellation: &CancellationToken) -> Result<(), ConversionError> {
    if cancellation.is_cancelled() {
        Err(ConversionError::Cancelled)
    } else {
        Ok(())
    }
}

fn safe_output_stem(source: &Path) -> String {
    let mut stem = source
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .chars()
        .take(80)
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    while stem.ends_with(['.', ' ', '_']) {
        stem.pop();
    }
    if stem.is_empty() {
        "document".into()
    } else {
        stem
    }
}

fn write_new_file(path: &Path, contents: &[u8]) -> Result<(), ConversionError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|source| io_failure("could not create staged conversion file", source))?;
    file.write_all(contents)
        .map_err(|source| io_failure("could not write staged conversion file", source))?;
    file.sync_all()
        .map_err(|source| io_failure("could not flush staged conversion file", source))
}

fn io_failure(operation: &'static str, source: io::Error) -> ConversionError {
    ConversionError::Io { operation, source }
}

struct StagingDirectory {
    path: Option<PathBuf>,
    output_parent: PathBuf,
    output_stem: String,
}

impl StagingDirectory {
    fn create(output_parent: &Path, output_stem: &str) -> Result<Self, ConversionError> {
        for _ in 0..MAX_UNIQUE_ATTEMPTS {
            let sequence = STAGING_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let name = format!(
                ".{output_stem}-converted.staging-{}-{sequence}",
                std::process::id()
            );
            let path = output_parent.join(name);
            match fs::create_dir(&path) {
                Ok(()) => {
                    return Ok(Self {
                        path: Some(path),
                        output_parent: output_parent.to_owned(),
                        output_stem: output_stem.to_owned(),
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(source) => {
                    return Err(io_failure(
                        "could not create conversion staging directory",
                        source,
                    ));
                }
            }
        }
        Err(io_failure(
            "could not create conversion staging directory",
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                "unique name attempts exhausted",
            ),
        ))
    }

    fn path(&self) -> Result<&Path, ConversionError> {
        self.path.as_deref().ok_or_else(|| {
            io_failure(
                "conversion staging directory is unavailable",
                io::Error::new(io::ErrorKind::NotFound, "staging directory is unavailable"),
            )
        })
    }

    fn publish(mut self) -> Result<PathBuf, ConversionError> {
        for suffix in 1..=MAX_UNIQUE_ATTEMPTS {
            let name = if suffix == 1 {
                format!("{}-converted", self.output_stem)
            } else {
                format!("{}-converted-{suffix}", self.output_stem)
            };
            let destination = self.output_parent.join(name);
            if destination.exists() {
                continue;
            }
            let Some(staging) = self.path.as_ref() else {
                return Err(io_failure(
                    "conversion staging directory is unavailable",
                    io::Error::new(io::ErrorKind::NotFound, "staging directory is unavailable"),
                ));
            };
            match fs::rename(staging, &destination) {
                Ok(()) => {
                    self.path = None;
                    return Ok(destination);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(source) => {
                    return Err(io_failure(
                        "could not publish converted output atomically",
                        source,
                    ));
                }
            }
        }
        Err(io_failure(
            "could not publish converted output atomically",
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                "unique name attempts exhausted",
            ),
        ))
    }
}

impl Drop for StagingDirectory {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_dir_all(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{raster_dimensions, safe_output_stem, JobPassword};
    use barepdf_core::{MemoryBudget, PdfError};
    use std::path::Path;

    #[test]
    fn raster_dimensions_enforce_the_existing_memory_budget() {
        assert_eq!(raster_dimensions(72.0, 144.0, 150).unwrap(), (150, 300));
        let error = raster_dimensions(10_000.0, 10_000.0, 300).unwrap_err();
        assert!(matches!(
            error,
            super::ConversionError::Pdf(PdfError::OutOfMemoryBudget(bytes))
                if bytes > MemoryBudget::DEFAULT_BYTES
        ));
    }

    #[test]
    fn output_stem_is_bounded_and_does_not_preserve_path_punctuation() {
        let stem = safe_output_stem(Path::new("quarter:report?.pdf"));
        assert_eq!(stem, "quarter_report");
    }

    #[test]
    fn clearing_password_overwrites_its_utf8_buffer() {
        let mut password = JobPassword::new("sensitive".to_owned());
        password.clear();
        assert!(password.bytes_for_test().is_empty());
    }

    #[test]
    fn error_conversions_preserve_structural_sources_and_variants() {
        use super::{ConversionError, ImageEncodeError};
        use barepdf_core::PageIndex;
        use std::error::Error as _;
        use std::io;

        let io_err = io::Error::new(io::ErrorKind::PermissionDenied, "disk read-only");
        let encode_err = ImageEncodeError::from_io(io_err);
        assert!(encode_err.source().is_some());
        assert!(encode_err.to_string().contains("disk read-only"));

        let conv_pdf = ConversionError::from(PdfError::IncorrectPassword);
        assert!(matches!(
            PdfError::from(conv_pdf),
            PdfError::IncorrectPassword
        ));

        let conv_io = ConversionError::Io {
            operation: "write file",
            source: io::Error::new(io::ErrorKind::WriteZero, "disk full"),
        };
        let mapped_io = PdfError::from(conv_io);
        assert!(matches!(mapped_io, PdfError::FileAccess { .. }));
        assert!(mapped_io.source().is_some());

        let conv_encode = ConversionError::ImageEncoding {
            page_index: PageIndex::from_raw(3),
            source: encode_err,
        };
        assert!(matches!(
            PdfError::from(conv_encode),
            PdfError::RenderingFailed { page_index: 3, .. }
        ));
    }

    struct SinkBackend {
        texts: Vec<String>,
    }

    impl crate::backend::PdfBackend for SinkBackend {
        fn open_path(
            &self,
            _path: &Path,
            _password: Option<&str>,
        ) -> Result<Box<dyn crate::backend::PdfDocument>, PdfError> {
            Ok(Box::new(SinkDoc {
                texts: self.texts.clone(),
            }))
        }

        fn open_bytes(
            &self,
            _bytes: Vec<u8>,
            _password: Option<&str>,
        ) -> Result<Box<dyn crate::backend::PdfDocument>, PdfError> {
            Err(PdfError::InvalidPdfReason("unused".into()))
        }
    }

    struct SinkDoc {
        texts: Vec<String>,
    }

    impl crate::backend::PdfDocument for SinkDoc {
        fn page_count(&self) -> Result<barepdf_core::PageCount, PdfError> {
            barepdf_core::PageCount::new(u32::try_from(self.texts.len()).unwrap_or(0))
                .ok_or_else(|| PdfError::InvalidPdfReason("empty".into()))
        }

        fn page_dimensions(
            &self,
            _page_index: barepdf_core::PageIndex,
        ) -> Result<(f32, f32), PdfError> {
            Ok((72.0, 144.0))
        }

        fn render_page(
            &self,
            _page_index: barepdf_core::PageIndex,
            target_width: u32,
            target_height: u32,
            _rotation: barepdf_core::Rotation,
        ) -> Result<crate::backend::RawBitmap, PdfError> {
            let len = usize::try_from(target_width)
                .ok()
                .and_then(|w| usize::try_from(target_height).ok()?.checked_mul(w))
                .and_then(|px| px.checked_mul(4))
                .ok_or(PdfError::OutOfMemoryBudget(usize::MAX))?;
            crate::backend::RawBitmap::new(target_width, target_height, vec![255; len])
                .map_err(|e| PdfError::InvalidPdfReason(e.to_string()))
        }

        fn extract_text(&self, page_index: barepdf_core::PageIndex) -> Result<String, PdfError> {
            self.texts
                .get(page_index.get() as usize)
                .cloned()
                .ok_or_else(|| PdfError::InvalidPdfReason("out of range".into()))
        }

        fn extract_text_spans(
            &self,
            _page_index: barepdf_core::PageIndex,
        ) -> Result<Vec<crate::backend::TextSpan>, PdfError> {
            Ok(Vec::new())
        }

        fn get_page_text_geometry(
            &self,
            page_index: barepdf_core::PageIndex,
        ) -> Result<barepdf_core::PageTextGeometry, PdfError> {
            Ok(barepdf_core::PageTextGeometry {
                page_index,
                glyphs: Vec::new(),
                links: Vec::new(),
            })
        }

        fn annotations(
            &self,
            _page: barepdf_core::PageIndex,
        ) -> Result<Vec<barepdf_core::AnnotationRecord>, PdfError> {
            Ok(Vec::new())
        }

        fn get_outline(&self) -> Result<Vec<crate::backend::OutlineNode>, PdfError> {
            Ok(Vec::new())
        }
    }

    struct SinkImageEncoder;

    impl barepdf_core::ImageEncoder for SinkImageEncoder {
        fn encode_rgba(
            &self,
            output: &Path,
            _bitmap: &crate::backend::RawBitmap,
            _format: barepdf_core::EncodedImageFormat,
            _dpi: u16,
        ) -> Result<(), barepdf_core::ImageEncodeError> {
            std::fs::write(output, b"encoded").map_err(barepdf_core::ImageEncodeError::from_io)
        }
    }

    #[test]
    fn text_and_markdown_conversion_emits_monotone_progress_stages() {
        use super::{
            convert_pdf_with_progress, ConversionDpi, ConversionFormat, ConversionRequest,
        };
        use crate::{PdfOperationProgress, PdfOperationStage};
        use barepdf_core::PageIndex;

        let dir = tempfile::tempdir().expect("tempdir");
        let source = dir.path().join("sample.pdf");
        std::fs::write(&source, b"pdf").expect("write source");
        let backend = SinkBackend {
            texts: vec!["one".into(), "two".into(), "three".into()],
        };
        let request = ConversionRequest::new(
            source,
            dir.path().to_owned(),
            vec![PageIndex::from_raw(0), PageIndex::from_raw(2)],
            ConversionFormat::Markdown,
        )
        .with_dpi(ConversionDpi::Dpi150);

        let mut events: Vec<PdfOperationProgress> = Vec::new();
        let mut sink = |p: PdfOperationProgress| events.push(p);
        let report = convert_pdf_with_progress(&backend, None, request, Some(&mut sink))
            .expect("markdown conversion succeeds");
        assert_eq!(report.files.len(), 1);
        assert_eq!(
            events.iter().map(|e| e.stage).collect::<Vec<_>>(),
            vec![
                PdfOperationStage::Preparing,
                PdfOperationStage::ReadingSource,
                PdfOperationStage::ProcessingPage,
                PdfOperationStage::ProcessingPage,
                PdfOperationStage::EncodingOutput,
                PdfOperationStage::Finalizing,
            ]
        );
        assert_eq!(events[2].current, 1);
        assert_eq!(events[2].total, 2);
        assert_eq!(events[3].current, 2);
        assert_eq!(events[3].total, 2);
        assert!(events[4].detail.contains("converted.md"));
        assert_eq!(events[5].current, 2);
        assert_eq!(events[5].total, 2);
    }

    #[test]
    fn image_conversion_emits_page_render_and_encode_progress() {
        use super::{
            convert_pdf_with_progress, ConversionDpi, ConversionFormat, ConversionRequest,
        };
        use crate::{PdfOperationProgress, PdfOperationStage};
        use barepdf_core::PageIndex;

        let dir = tempfile::tempdir().expect("tempdir");
        let source = dir.path().join("slides.pdf");
        std::fs::write(&source, b"pdf").expect("write source");
        let backend = SinkBackend {
            texts: vec!["p1".into(), "p2".into()],
        };
        let request = ConversionRequest::new(
            source,
            dir.path().to_owned(),
            vec![PageIndex::from_raw(0), PageIndex::from_raw(1)],
            ConversionFormat::Png,
        )
        .with_dpi(ConversionDpi::Dpi150);

        let mut events: Vec<PdfOperationProgress> = Vec::new();
        let mut sink = |p: PdfOperationProgress| events.push(p);
        let report =
            convert_pdf_with_progress(&backend, Some(&SinkImageEncoder), request, Some(&mut sink))
                .expect("png conversion succeeds");
        assert_eq!(report.files.len(), 2);
        assert_eq!(
            events.iter().map(|e| e.stage).collect::<Vec<_>>(),
            vec![
                PdfOperationStage::Preparing,
                PdfOperationStage::ReadingSource,
                PdfOperationStage::ProcessingPage,
                PdfOperationStage::EncodingOutput,
                PdfOperationStage::ProcessingPage,
                PdfOperationStage::EncodingOutput,
                PdfOperationStage::Finalizing,
            ]
        );
        assert_eq!(events[2].current, 1);
        assert_eq!(events[3].current, 1);
        assert!(events[3].detail.contains("page-0001.png"));
        assert_eq!(events[4].current, 2);
        assert_eq!(events[5].current, 2);
        assert!(events[5].detail.contains("page-0002.png"));
        assert_eq!(events[6].current, 2);
        assert_eq!(events[6].total, 2);
    }
}
