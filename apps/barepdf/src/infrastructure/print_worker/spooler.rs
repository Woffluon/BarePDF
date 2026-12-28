use super::super::format_error_with_source;
use super::{PrintEvent, PrintRequest};
use barepdf_core::{PdfError, Rotation, SecretPassword};
use barepdf_pdf::PdfBackend;
use barepdf_platform::printing::{PrintError, PrintJobId, PrintPage, PrinterSink};
use crossbeam_channel::Sender;
use std::sync::atomic::{AtomicBool, Ordering};

const POINTS_PER_INCH: f64 = 72.0;
const MAX_TARGET_DPI: u16 = 600;
const MAX_PRINT_BITMAP_BYTES: u64 = 256 * 1024 * 1024;
const MAX_MULTI_COPY_CACHE_BYTES: usize = 128 * 1024 * 1024;

pub(super) enum JobFailure {
    Cancelled,
    Failed(String),
}

pub(super) fn run_job<B: PdfBackend>(
    backend: &B,
    request: PrintRequest,
    progress: &Sender<PrintEvent>,
    shutdown: &AtomicBool,
) -> PrintEvent {
    let job_id = request.id;
    match execute_job(backend, request, progress, shutdown) {
        Ok(()) => {
            tracing::info!(job_id = %job_id.get(), "Print job completed successfully");
            PrintEvent::Finished { job_id }
        }
        Err(JobFailure::Cancelled) => {
            tracing::info!(job_id = %job_id.get(), "Print job cancelled by user");
            PrintEvent::Cancelled { job_id }
        }
        Err(JobFailure::Failed(message)) => {
            let redacted = crate::diagnostics::redact_sensitive_info(&message);
            tracing::error!(job_id = %job_id.get(), error = %redacted, "Print job failed");
            PrintEvent::Failed { job_id, message }
        }
    }
}

pub(super) fn execute_job<B: PdfBackend>(
    backend: &B,
    request: PrintRequest,
    progress: &Sender<PrintEvent>,
    shutdown: &AtomicBool,
) -> Result<(), JobFailure> {
    execute_job_with_cache_budget(
        backend,
        request,
        progress,
        shutdown,
        MAX_MULTI_COPY_CACHE_BYTES,
    )
}

fn spool_page(
    sink: &mut dyn PrinterSink,
    job_id: PrintJobId,
    page_index: barepdf_core::PageIndex,
    width: u32,
    height: u32,
    pixels: &[u8],
) -> Result<(), JobFailure> {
    let page = PrintPage::new(width, height, pixels).map_err(|error| print_failure(&error))?;
    let spool_start = std::time::Instant::now();
    sink.write_page(page)
        .map_err(|error| print_failure(&error))?;
    let spool_duration = spool_start.elapsed();
    tracing::info!(
        job_id = %job_id.get(),
        page = page_index.get() + 1,
        duration_ms = spool_duration.as_millis(),
        "Spooled page to printer sink"
    );
    Ok(())
}

fn render_print_page_pixels(
    document: &dyn barepdf_pdf::PdfDocument,
    job_id: PrintJobId,
    page_index: barepdf_core::PageIndex,
    dpi: u16,
) -> Result<(u32, u32, Vec<u8>), JobFailure> {
    let (width_points, height_points) = document
        .page_dimensions(page_index)
        .map_err(|error| pdf_failure(&error))?;
    let (target_width, target_height) = raster_dimensions(width_points, height_points, dpi)?;

    let render_start = std::time::Instant::now();
    let bitmap = document
        .render_page_background(page_index, target_width, target_height, Rotation::Degrees0)
        .map_err(|error| pdf_failure(&error))?;
    let (width, height, mut pixels) = bitmap.into_parts();
    rgba_to_bgra(&mut pixels);
    let render_duration = render_start.elapsed();
    tracing::info!(
        job_id = %job_id.get(),
        page = page_index.get() + 1,
        duration_ms = render_duration.as_millis(),
        "Rendered print page"
    );
    Ok((width, height, pixels))
}

pub(super) fn open_and_clear_password<B: PdfBackend>(
    backend: &B,
    request: &mut PrintRequest,
) -> Result<Box<dyn barepdf_pdf::PdfDocument>, JobFailure> {
    let open_result = backend.open_path(
        &request.path,
        request.password.as_ref().map(SecretPassword::expose),
    );
    if let Some(mut password) = request.password.take() {
        password.clear();
    }
    open_result.map_err(|error| pdf_failure(&error))
}

pub(super) fn execute_job_with_cache_budget<B: PdfBackend>(
    backend: &B,
    mut request: PrintRequest,
    progress: &Sender<PrintEvent>,
    shutdown: &AtomicBool,
    cache_budget_bytes: usize,
) -> Result<(), JobFailure> {
    check_cancel(&request.cancel, shutdown)?;
    let document = open_and_clear_password(backend, &mut request)?;
    let page_count = document.page_count().map_err(|error| pdf_failure(&error))?;
    if request.range.is_empty()
        || request
            .range
            .pages()
            .any(|page| page.get() >= page_count.get())
    {
        return Err(print_failure(&PrintError::InvalidRange));
    }
    let pages_per_copy = u32::try_from(request.range.len())
        .map_err(|_| JobFailure::Failed("print page count overflow".into()))?;
    let total = pages_per_copy
        .checked_mul(u32::from(request.copies.get()))
        .ok_or_else(|| JobFailure::Failed("print page count overflow".into()))?;

    let job_id = request.id;
    let copies = request.copies.get();
    let range = request.range.clone();
    let title = std::mem::take(&mut request.title);
    let cancel = request.cancel.clone();

    tracing::info!(
        job_id = %job_id.get(),
        path = "[redacted]",
        copies,
        total_pages = total,
        "Starting print job"
    );

    let mut sink = request.into_sink();
    let dpi = sink.target_dpi();
    if dpi == 0 || dpi > MAX_TARGET_DPI {
        return Err(print_failure(&PrintError::InvalidDpi(dpi)));
    }
    sink.begin(&title).map_err(|error| print_failure(&error))?;

    let cache_enabled = copies > 1 && cache_budget_bytes > 0;
    let mut page_cache: Vec<Option<(u32, u32, Vec<u8>)>> = if cache_enabled {
        let mut cache = Vec::with_capacity(range.len());
        cache.resize_with(range.len(), || None);
        cache
    } else {
        Vec::new()
    };
    let mut cached_bytes = 0_usize;

    let mut completed = 0_u32;
    for copy_index in 0..copies {
        let is_last_copy = copy_index + 1 == copies;
        for (slot, page_index) in range.pages().enumerate() {
            check_cancel(&cancel, shutdown)?;

            if cache_enabled && page_cache[slot].is_some() {
                if is_last_copy {
                    if let Some((width, height, pixels)) = page_cache[slot].take() {
                        cached_bytes = cached_bytes.saturating_sub(pixels.len());
                        spool_page(&mut *sink, job_id, page_index, width, height, &pixels)?;
                    }
                } else if let Some((width, height, pixels)) = page_cache[slot].as_ref() {
                    spool_page(&mut *sink, job_id, page_index, *width, *height, pixels)?;
                }
            } else {
                let (width, height, pixels) =
                    render_print_page_pixels(&*document, job_id, page_index, dpi)?;
                spool_page(&mut *sink, job_id, page_index, width, height, &pixels)?;

                if cache_enabled
                    && !is_last_copy
                    && cached_bytes
                        .checked_add(pixels.len())
                        .is_some_and(|next_bytes| next_bytes <= cache_budget_bytes)
                {
                    cached_bytes += pixels.len();
                    page_cache[slot] = Some((width, height, pixels));
                }
            }

            completed = completed.saturating_add(1);
            let _ = progress.try_send(PrintEvent::Progress {
                job_id,
                completed,
                total,
            });
            check_cancel(&cancel, shutdown)?;
        }
    }
    sink.finish().map_err(|error| print_failure(&error))
}

fn check_cancel(cancel: &AtomicBool, shutdown: &AtomicBool) -> Result<(), JobFailure> {
    if cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
        Err(JobFailure::Cancelled)
    } else {
        Ok(())
    }
}

fn raster_dimensions(width: f32, height: f32, dpi: u16) -> Result<(u32, u32), JobFailure> {
    fn pixels(points: f32, dpi: u16) -> Option<u32> {
        let value = f64::from(points) * f64::from(dpi) / POINTS_PER_INCH;
        if !value.is_finite() || value <= 0.0 || value > f64::from(u32::MAX) {
            return None;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let pixels = value.ceil() as u32;
        Some(pixels)
    }

    let width = pixels(width, dpi)
        .ok_or_else(|| JobFailure::Failed("invalid PDF page width for printing".into()))?;
    let height = pixels(height, dpi)
        .ok_or_else(|| JobFailure::Failed("invalid PDF page height for printing".into()))?;
    let bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| JobFailure::Failed("print bitmap size overflow".into()))?;
    if bytes > MAX_PRINT_BITMAP_BYTES {
        return Err(JobFailure::Failed(
            "print bitmap exceeds the 256 MiB page limit".into(),
        ));
    }
    Ok((width, height))
}

fn rgba_to_bgra(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
}

fn pdf_failure(error: &PdfError) -> JobFailure {
    JobFailure::Failed(format_error_with_source(error))
}

fn print_failure(error: &PrintError) -> JobFailure {
    JobFailure::Failed(format_error_with_source(error))
}
