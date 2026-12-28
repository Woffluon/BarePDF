use super::super::format_error_with_source;
use super::staging::{move_staging_to_unique_dir, parent_directory, persist_file};
use super::{ExecutionResult, ToolOperation, ToolOutcome, ToolRequest};
use crate::infrastructure::platform::{PlatformImageDecoder, PlatformImageEncoder};
use barepdf_core::{CompressionMode, PageCount, PageIndex, PageRangeSelection, PdfError, Rotation};
use barepdf_pdf::conversion::{
    convert_pdf_with_progress, CancellationToken, ConversionDpi, ConversionFormat,
    ConversionRequest, JobPassword,
};
use barepdf_pdf::{
    ImagePageSizing, OperationContext, PdfBackend, PdfOperationInput, PdfOperations, PdfiumEngine,
    ProgressCallback,
};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub(super) enum ToolFailure {
    PasswordRequired {
        source: PathBuf,
        wrong_password: bool,
    },
    Cancelled,
    Failed(String),
}

pub(super) fn execute_request(
    request: &mut ToolRequest,
    progress: Option<ProgressCallback<'_>>,
) -> ExecutionResult {
    if request.is_cancelled() {
        return ExecutionResult::Cancelled;
    }
    match execute_request_inner(request, progress) {
        Ok(outcome) if request.is_cancelled() => {
            drop(outcome);
            ExecutionResult::Cancelled
        }
        Ok(outcome) => ExecutionResult::Completed(outcome),
        Err(ToolFailure::PasswordRequired {
            source,
            wrong_password,
        }) => ExecutionResult::PasswordRequired {
            source,
            wrong_password,
        },
        Err(ToolFailure::Cancelled) => ExecutionResult::Cancelled,
        Err(ToolFailure::Failed(message)) => ExecutionResult::Failed(message),
    }
}

fn run_with_ctx<T>(
    cancellation: &CancellationToken,
    mut progress: Option<ProgressCallback<'_>>,
    op: impl FnOnce(OperationContext<'_>) -> Result<T, PdfError>,
) -> Result<T, PdfError> {
    let has_progress = progress.is_some();
    let mut forward = |p| {
        if let Some(cb) = progress.as_deref_mut() {
            cb(p);
        }
    };
    let progress_cb: Option<ProgressCallback<'_>> =
        has_progress.then_some(&mut forward as ProgressCallback<'_>);
    op(OperationContext::new(Some(cancellation), progress_cb))
}

fn execute_request_inner(
    request: &ToolRequest,
    progress: Option<ProgressCallback<'_>>,
) -> Result<ToolOutcome, ToolFailure> {
    match request.operation() {
        ToolOperation::Merge { inputs, output } => execute_merge(request, inputs, output, progress),
        ToolOperation::Extract {
            source,
            range,
            output,
        } => execute_extract(request, source, range, output, progress),
        ToolOperation::SplitAll {
            source,
            output_parent,
            base_name,
        } => execute_split_all(request, source, output_parent, base_name, progress),
        ToolOperation::SplitByRanges {
            source,
            range_specs,
            output_parent,
            base_name,
        } => execute_split_ranges(
            request,
            source,
            range_specs,
            output_parent,
            base_name,
            progress,
        ),
        ToolOperation::ImagesToPdf {
            image_paths,
            output,
            sizing,
        } => execute_images_to_pdf(request, image_paths, output, *sizing, progress),
        ToolOperation::Delete {
            source,
            range,
            output,
        } => execute_delete(request, source, range, output, progress),
        ToolOperation::Rotate {
            source,
            range,
            rotation,
            output,
        } => execute_rotate(request, source, range, *rotation, output, progress),
        ToolOperation::Convert {
            source,
            output_parent,
            range,
            format,
            dpi,
        } => execute_convert(
            request,
            source,
            output_parent,
            range,
            *format,
            *dpi,
            progress,
        ),
        ToolOperation::Crop {
            source,
            crops,
            output,
        } => execute_crop(request, source, crops, output, progress),
        ToolOperation::Reorder {
            source,
            new_order,
            output,
        } => execute_reorder(request, source, new_order, output, progress),
        ToolOperation::Compress {
            source,
            mode,
            output,
        } => execute_compress(request, source, *mode, output, progress),
        #[cfg(test)]
        ToolOperation::Test => Ok(ToolOutcome::Test),
    }
}

fn execute_merge(
    request: &ToolRequest,
    inputs: &[PathBuf],
    output: &Path,
    progress: Option<ProgressCallback<'_>>,
) -> Result<ToolOutcome, ToolFailure> {
    let backend = new_backend()?;
    for source in inputs {
        preflight(&backend, source, request.password_for(source))?;
        check_cancel(request)?;
    }
    let staged = tempfile::NamedTempFile::new_in(parent_directory(output))
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))?;
    let entries = inputs
        .iter()
        .map(|source| PdfOperationInput::new(source, request.password_for(source)))
        .collect::<Vec<_>>();
    run_with_ctx(&request.cancellation(), progress, |ctx| {
        PdfOperations::merge_files_with_context(&entries, staged.path(), ctx)
    })
    .map_err(|error| operation_error(inputs.first().map(PathBuf::as_path), error))?;
    check_cancel(request)?;
    persist_file(staged, output)?;
    Ok(ToolOutcome::Pdf {
        output: output.to_path_buf(),
    })
}

fn execute_extract(
    request: &ToolRequest,
    source: &Path,
    range: &str,
    output: &Path,
    progress: Option<ProgressCallback<'_>>,
) -> Result<ToolOutcome, ToolFailure> {
    let backend = new_backend()?;
    let page_count = preflight(&backend, source, request.password_for(source))?;
    let pages = PageRangeSelection::parse(range, page_count)
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))?;
    let staged = tempfile::NamedTempFile::new_in(parent_directory(output))
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))?;
    run_with_ctx(&request.cancellation(), progress, |ctx| {
        PdfOperations::extract_pages_with_context(
            source,
            &pages,
            staged.path(),
            request.password_for(source),
            ctx,
        )
    })
    .map_err(|error| operation_error(Some(source), error))?;
    check_cancel(request)?;
    persist_file(staged, output)?;
    Ok(ToolOutcome::Pdf {
        output: output.to_path_buf(),
    })
}

fn execute_split_all(
    request: &ToolRequest,
    source: &Path,
    output_parent: &Path,
    base_name: &str,
    progress: Option<ProgressCallback<'_>>,
) -> Result<ToolOutcome, ToolFailure> {
    let backend = new_backend()?;
    preflight(&backend, source, request.password_for(source))?;
    let staging = tempfile::Builder::new()
        .prefix(".barepdf-split-")
        .tempdir_in(output_parent)
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))?;
    let paths = run_with_ctx(&request.cancellation(), progress, |ctx| {
        PdfOperations::split_into_single_pages_with_context(
            source,
            staging.path(),
            base_name,
            request.password_for(source),
            ctx,
        )
    })
    .map_err(|error| operation_error(Some(source), error))?;
    check_cancel(request)?;
    let output_directory = move_staging_to_unique_dir(staging, output_parent, base_name)?;
    Ok(ToolOutcome::Split {
        output_directory,
        file_count: paths.len(),
    })
}

fn execute_split_ranges(
    request: &ToolRequest,
    source: &Path,
    range_specs: &[String],
    output_parent: &Path,
    base_name: &str,
    progress: Option<ProgressCallback<'_>>,
) -> Result<ToolOutcome, ToolFailure> {
    let backend = new_backend()?;
    preflight(&backend, source, request.password_for(source))?;
    let staging = tempfile::Builder::new()
        .prefix(".barepdf-split-ranges-")
        .tempdir_in(output_parent)
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))?;
    let spec_refs = range_specs.iter().map(String::as_str).collect::<Vec<_>>();
    let paths = run_with_ctx(&request.cancellation(), progress, |ctx| {
        PdfOperations::split_by_ranges_with_context(
            source,
            &spec_refs,
            staging.path(),
            base_name,
            request.password_for(source),
            ctx,
        )
    })
    .map_err(|error| operation_error(Some(source), error))?;
    check_cancel(request)?;
    let output_directory = move_staging_to_unique_dir(staging, output_parent, base_name)?;
    Ok(ToolOutcome::Split {
        output_directory,
        file_count: paths.len(),
    })
}

fn execute_images_to_pdf(
    request: &ToolRequest,
    image_paths: &[PathBuf],
    output: &Path,
    sizing: ImagePageSizing,
    progress: Option<ProgressCallback<'_>>,
) -> Result<ToolOutcome, ToolFailure> {
    check_cancel(request)?;
    let staged = tempfile::NamedTempFile::new_in(parent_directory(output))
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))?;
    let decoder = PlatformImageDecoder;
    run_with_ctx(&request.cancellation(), progress, |ctx| {
        PdfOperations::images_to_pdf_with_context(
            image_paths,
            staged.path(),
            sizing,
            Some(&decoder),
            ctx,
        )
    })
    .map_err(|error| operation_error(image_paths.first().map(PathBuf::as_path), error))?;
    check_cancel(request)?;
    persist_file(staged, output)?;
    Ok(ToolOutcome::Pdf {
        output: output.to_path_buf(),
    })
}

fn execute_delete(
    request: &ToolRequest,
    source: &Path,
    range: &str,
    output: &Path,
    progress: Option<ProgressCallback<'_>>,
) -> Result<ToolOutcome, ToolFailure> {
    let backend = new_backend()?;
    let page_count = preflight(&backend, source, request.password_for(source))?;
    let pages = PageRangeSelection::parse(range, page_count)
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))?;
    let staged = tempfile::NamedTempFile::new_in(parent_directory(output))
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))?;
    run_with_ctx(&request.cancellation(), progress, |ctx| {
        PdfOperations::delete_pages_with_context(
            source,
            &pages,
            staged.path(),
            request.password_for(source),
            ctx,
        )
    })
    .map_err(|error| operation_error(Some(source), error))?;
    check_cancel(request)?;
    persist_file(staged, output)?;
    Ok(ToolOutcome::Pdf {
        output: output.to_path_buf(),
    })
}

fn execute_rotate(
    request: &ToolRequest,
    source: &Path,
    range: &str,
    rotation: Rotation,
    output: &Path,
    progress: Option<ProgressCallback<'_>>,
) -> Result<ToolOutcome, ToolFailure> {
    let backend = new_backend()?;
    let page_count = preflight(&backend, source, request.password_for(source))?;
    let pages = parse_pages_or_all(range, page_count)?;
    let rotations = pages
        .into_iter()
        .map(|page| (page, rotation))
        .collect::<Vec<_>>();
    let staged = tempfile::NamedTempFile::new_in(parent_directory(output))
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))?;
    run_with_ctx(&request.cancellation(), progress, |ctx| {
        PdfOperations::rotate_pages_with_context(
            source,
            &rotations,
            staged.path(),
            request.password_for(source),
            ctx,
        )
    })
    .map_err(|error| operation_error(Some(source), error))?;
    check_cancel(request)?;
    persist_file(staged, output)?;
    Ok(ToolOutcome::Pdf {
        output: output.to_path_buf(),
    })
}

fn execute_convert(
    request: &ToolRequest,
    source: &Path,
    output_parent: &Path,
    range: &str,
    format: ConversionFormat,
    dpi: ConversionDpi,
    progress: Option<ProgressCallback<'_>>,
) -> Result<ToolOutcome, ToolFailure> {
    let backend = new_backend()?;
    let page_count = preflight(&backend, source, request.password_for(source))?;
    let pages = parse_pages_or_all(range, page_count)?;
    let mut conversion = ConversionRequest::new(
        source.to_path_buf(),
        output_parent.to_path_buf(),
        pages,
        format,
    )
    .with_dpi(dpi)
    .with_cancellation(request.cancellation());
    if let Some(password) = request.password_for(source) {
        conversion = conversion.with_password(JobPassword::new(password.to_owned()));
    }
    convert_pdf_with_progress(&backend, Some(&PlatformImageEncoder), conversion, progress)
        .map(ToolOutcome::Conversion)
        .map_err(|error| match error {
            barepdf_pdf::conversion::ConversionError::Pdf(pdf_error) => {
                operation_error(Some(source), pdf_error)
            }
            barepdf_pdf::conversion::ConversionError::OcrNotSupported { pages } => {
                operation_error(Some(source), PdfError::OcrNotSupported { pages })
            }
            barepdf_pdf::conversion::ConversionError::Cancelled => ToolFailure::Cancelled,
            other => ToolFailure::Failed(format_error_with_source(&other)),
        })
}

fn execute_crop(
    request: &ToolRequest,
    source: &Path,
    crops: &[barepdf_core::PageCropRect],
    output: &Path,
    progress: Option<ProgressCallback<'_>>,
) -> Result<ToolOutcome, ToolFailure> {
    let backend = new_backend()?;
    preflight(&backend, source, request.password_for(source))?;
    let staged = tempfile::NamedTempFile::new_in(parent_directory(output))
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))?;
    run_with_ctx(&request.cancellation(), progress, |ctx| {
        PdfOperations::crop_pages_with_context(
            source,
            crops,
            staged.path(),
            request.password_for(source),
            ctx,
        )
    })
    .map_err(|error| operation_error(Some(source), error))?;
    check_cancel(request)?;
    persist_file(staged, output)?;
    Ok(ToolOutcome::Pdf {
        output: output.to_path_buf(),
    })
}

fn execute_reorder(
    request: &ToolRequest,
    source: &Path,
    new_order: &[PageIndex],
    output: &Path,
    progress: Option<ProgressCallback<'_>>,
) -> Result<ToolOutcome, ToolFailure> {
    let backend = new_backend()?;
    preflight(&backend, source, request.password_for(source))?;
    let staged = tempfile::NamedTempFile::new_in(parent_directory(output))
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))?;
    run_with_ctx(&request.cancellation(), progress, |ctx| {
        PdfOperations::reorder_pages_with_context(
            source,
            new_order,
            staged.path(),
            request.password_for(source),
            ctx,
        )
    })
    .map_err(|error| operation_error(Some(source), error))?;
    check_cancel(request)?;
    persist_file(staged, output)?;
    Ok(ToolOutcome::Pdf {
        output: output.to_path_buf(),
    })
}

fn execute_compress(
    request: &ToolRequest,
    source: &Path,
    mode: CompressionMode,
    output: &Path,
    progress: Option<ProgressCallback<'_>>,
) -> Result<ToolOutcome, ToolFailure> {
    let backend = new_backend()?;
    preflight(&backend, source, request.password_for(source))?;
    check_cancel(request)?;
    let staged = tempfile::NamedTempFile::new_in(parent_directory(output))
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))?;
    let report = run_with_ctx(&request.cancellation(), progress, |ctx| {
        PdfOperations::compress_pdf_with_context(
            source,
            mode,
            staged.path(),
            request.password_for(source),
            ctx,
        )
    })
    .map_err(|error| operation_error(Some(source), error))?;
    check_cancel(request)?;
    persist_file(staged, output)?;
    Ok(ToolOutcome::Compress {
        output: output.to_path_buf(),
        report,
    })
}

fn new_backend() -> Result<PdfiumEngine, ToolFailure> {
    PdfiumEngine::new().map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))
}

fn preflight(
    backend: &dyn PdfBackend,
    source: &Path,
    password: Option<&str>,
) -> Result<PageCount, ToolFailure> {
    backend
        .open_path(source, password)
        .and_then(|document| document.page_count())
        .map_err(|error| operation_error(Some(source), error))
}

pub(super) fn operation_error(source: Option<&Path>, error: PdfError) -> ToolFailure {
    match error {
        PdfError::Cancelled => ToolFailure::Cancelled,
        PdfError::PasswordRequired => ToolFailure::PasswordRequired {
            source: source.map_or_else(PathBuf::new, Path::to_path_buf),
            wrong_password: false,
        },
        PdfError::IncorrectPassword => ToolFailure::PasswordRequired {
            source: source.map_or_else(PathBuf::new, Path::to_path_buf),
            wrong_password: true,
        },
        PdfError::OcrNotSupported { pages } => {
            ToolFailure::Failed(format_ocr_not_supported_message(&pages))
        }
        other => ToolFailure::Failed(format_error_with_source(&other)),
    }
}

fn format_ocr_not_supported_message(pages: &[PageIndex]) -> String {
    if pages.is_empty() {
        return "Selected pages contain no embedded text; OCR conversion is not supported for scanned PDFs.".to_owned();
    }
    let page_list = pages
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "No embedded text found on page(s) {page_list}. OCR conversion is not supported for scanned PDFs."
    )
}

fn check_cancel(request: &ToolRequest) -> Result<(), ToolFailure> {
    if request.is_cancelled() {
        Err(ToolFailure::Cancelled)
    } else {
        Ok(())
    }
}

fn parse_pages_or_all(range: &str, page_count: PageCount) -> Result<Vec<PageIndex>, ToolFailure> {
    if range.trim().is_empty() || matches!(range.trim(), "all" | "*") {
        (0..page_count.get())
            .map(PageIndex::try_from_raw)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))
    } else {
        PageRangeSelection::parse(range, page_count)
            .map_err(|error| ToolFailure::Failed(format_error_with_source(&error)))
    }
}
