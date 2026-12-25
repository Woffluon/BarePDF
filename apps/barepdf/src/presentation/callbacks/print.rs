use crate::application::{PrintController, PrintControllerError};
use crate::infrastructure::platform::{
    enumerate_installed_printers, InstalledPrinter, PlatformPrinterSink,
};
use crate::infrastructure::PrintEvent;
use barepdf_core::{PageCount, PageIndex, Rotation};
use barepdf_platform::printing::{
    Copies, PrintDuplex, PrintError, PrintJobId, PrintOrientation, PrintPage, PrintRange,
    PrinterSink,
};
use barepdf_render::{Priority, RenderCommand, RenderJob, RenderKind, RenderScheduler};
use barepdf_ui::AppWindow;
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, Timer, VecModel};
use std::cell::RefCell;
use std::rc::Rc;

use super::super::state::{
    next_print_preview_request_id, AppState, BackgroundUiEvent, PRINT_PREVIEW_MAX_EDGE,
};
use super::super::ui::{send_render_command, show_banner};
use super::window_language;

pub(super) fn parse_print_preview_pages(
    input: &str,
    page_count: PageCount,
) -> Result<Vec<PageIndex>, &'static str> {
    let input = input.trim();
    if input.is_empty() {
        return (0..page_count.get())
            .map(PageIndex::try_from_raw)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "out_of_bounds");
    }
    let mut pages = Vec::new();
    for segment in input.split(',') {
        let segment = segment.trim();
        if segment.is_empty() {
            return Err("invalid");
        }
        let (first_str, last_str) = segment.split_once('-').unwrap_or((segment, segment));
        if first_str.contains('-') || last_str.contains('-') {
            return Err("invalid");
        }
        let first_str = first_str.trim();
        let last_str = last_str.trim();
        if first_str.is_empty() || last_str.is_empty() {
            return Err("invalid");
        }
        let first = first_str.parse::<u32>().map_err(|_| "invalid")?;
        let last = last_str.parse::<u32>().map_err(|_| "invalid")?;
        if first < 1 || last < 1 {
            return Err("out_of_bounds");
        }
        if first > last {
            return Err("invalid");
        }
        if first > page_count.get() || last > page_count.get() {
            return Err("out_of_bounds");
        }
        for p in first..=last {
            let page_index = PageIndex::try_from_raw(p - 1).map_err(|_| "out_of_bounds")?;
            pages.push(page_index);
        }
    }
    pages.sort_unstable();
    pages.dedup();
    Ok(pages)
}

pub(super) fn print_preview_dimensions(dimensions: (f32, f32), rotation: Rotation) -> (u32, u32) {
    let (mut width, mut height) = dimensions;
    if matches!(rotation, Rotation::Degrees90 | Rotation::Degrees270) {
        std::mem::swap(&mut width, &mut height);
    }
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return (PRINT_PREVIEW_MAX_EDGE, PRINT_PREVIEW_MAX_EDGE);
    }
    let scale_minor = |major: f32, minor: f32| -> u32 {
        let ratio = (minor / major).clamp(0.0, 1.0);
        // Scale through integer tenths-of-percent steps to stay exact and panic-free.
        let mut lo = 0_u32;
        let mut hi = PRINT_PREVIEW_MAX_EDGE;
        let target = ratio * f32::from(u16::try_from(PRINT_PREVIEW_MAX_EDGE).unwrap_or(960));
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if f32::from(u16::try_from(mid).unwrap_or(960)) + 0.5 < target {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo.max(1)
    };
    if width >= height {
        (PRINT_PREVIEW_MAX_EDGE, scale_minor(width, height))
    } else {
        (scale_minor(height, width), PRINT_PREVIEW_MAX_EDGE)
    }
}

pub(super) fn request_print_preview_render(
    app: &mut AppState,
    scheduler: &RenderScheduler,
    window: &AppWindow,
) {
    let Some(document_id) = app.active_document() else {
        return;
    };
    if !app.print.print_preview.open
        || app.print.print_preview.document_id != Some(document_id)
        || app.print.print_preview.generation != app.generation
    {
        return;
    }
    let page_index = app.print.print_preview.page_index;
    let dimensions = app
        .page_dimensions
        .get(page_index.get() as usize)
        .copied()
        .unwrap_or(app.first_page_dimensions);

    // Dynamic orientation preview adaptation:
    // 0 = Auto: render with app.rotation
    // 1 = Portrait: if width > height with app.rotation, apply +90 degree rotation
    // 2 = Landscape: if height > width with app.rotation, apply +90 degree rotation
    let (effective_width, effective_height) = {
        let (w, h) = dimensions;
        if matches!(app.rotation, Rotation::Degrees90 | Rotation::Degrees270) {
            (h, w)
        } else {
            (w, h)
        }
    };
    let render_rotation = match app.print.print_preview.orientation {
        1 => {
            if effective_width > effective_height {
                app.rotation.rotate_cw()
            } else {
                app.rotation
            }
        }
        2 => {
            if effective_height > effective_width {
                app.rotation.rotate_cw()
            } else {
                app.rotation
            }
        }
        _ => app.rotation,
    };

    let (target_width, target_height) = print_preview_dimensions(dimensions, render_rotation);
    let request_id = next_print_preview_request_id();
    app.print
        .print_preview
        .expect_render(request_id, page_index);
    let command = RenderCommand::RenderPage(Box::new(RenderJob {
        request_id,
        generation: app.generation,
        document_id,
        page_index,
        target_width,
        target_height,
        rotation: render_rotation,
        priority: Priority::Visible,
        kind: RenderKind::Page,
    }));
    window.set_print_preview_has_image(false);
    if !send_render_command(app, scheduler, command)
        && app
            .print
            .print_preview
            .pending
            .is_some_and(|p| p.request_id == request_id)
    {
        app.print.print_preview.pending = None;
    }
}

pub(crate) fn requeue_print_preview_for_generation(
    app: &mut AppState,
    scheduler: &RenderScheduler,
    window: &AppWindow,
) {
    let document_id = app.active_document();
    if app.print.print_preview.open && app.print.print_preview.document_id == document_id {
        app.print.print_preview.generation = app.generation;
        app.print.print_preview.pending = None;
    } else if app.print.print_preview.open {
        close_print_preview(app, window);
        return;
    }
    request_print_preview_render(app, scheduler, window);
}

pub(super) fn close_print_preview(app: &mut AppState, window: &AppWindow) {
    app.print.print_preview.close();
    window.set_print_preview_open(false);
    window.set_print_preview_has_image(false);
    window.set_print_preview_image(Image::default());
}

pub(super) fn populate_print_preview_printers(window: &AppWindow, installed: &[InstalledPrinter]) {
    let mut names = Vec::new();
    let mut default_idx = 0;
    for (i, p) in installed.iter().enumerate() {
        names.push(SharedString::from(p.name.clone()));
        if p.is_default {
            default_idx = i;
        }
    }
    window.set_print_preview_printers(ModelRc::new(VecModel::from(names)));
    let selected = if installed.is_empty() {
        -1
    } else {
        i32::try_from(default_idx).unwrap_or(0)
    };
    window.set_print_preview_selected_printer(selected);
}

pub(super) struct DeferredPrinterSink<F> {
    job_id: PrintJobId,
    target_dpi: u16,
    factory: Option<F>,
    inner: Option<Box<dyn PrinterSink>>,
}

impl<F> DeferredPrinterSink<F>
where
    F: FnOnce() -> Result<Box<dyn PrinterSink>, PrintError> + Send,
{
    pub(super) fn new(job_id: PrintJobId, target_dpi: u16, factory: F) -> Self {
        Self {
            job_id,
            target_dpi,
            factory: Some(factory),
            inner: None,
        }
    }
}

impl<F> PrinterSink for DeferredPrinterSink<F>
where
    F: FnOnce() -> Result<Box<dyn PrinterSink>, PrintError> + Send,
{
    fn job_id(&self) -> PrintJobId {
        self.inner.as_ref().map_or(self.job_id, |s| s.job_id())
    }

    fn target_dpi(&self) -> u16 {
        self.inner
            .as_ref()
            .map_or(self.target_dpi, |s| s.target_dpi())
    }

    fn begin(&mut self, title: &str) -> Result<(), PrintError> {
        if self.inner.is_some() {
            return Err(PrintError::InvalidState);
        }
        let factory = self.factory.take().ok_or(PrintError::InvalidState)?;
        let mut sink = factory()?;
        sink.begin(title)?;
        self.inner = Some(sink);
        Ok(())
    }

    fn write_page(&mut self, page: PrintPage<'_>) -> Result<(), PrintError> {
        self.inner
            .as_mut()
            .ok_or(PrintError::InvalidState)?
            .write_page(page)
    }

    fn finish(mut self: Box<Self>) -> Result<(), PrintError> {
        self.inner.take().ok_or(PrintError::InvalidState)?.finish()
    }
}

pub(super) fn connect_print_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
    controller: Option<Rc<RefCell<PrintController>>>,
) {
    connect_open_print_preview_callback(window, state, scheduler, controller.clone());
    connect_print_preview_option_callbacks(window, state, scheduler);
    connect_print_execution_callbacks(window, state, controller);
}

fn connect_open_print_preview_callback(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
    controller: Option<Rc<RefCell<PrintController>>>,
) {
    let weak = window.as_weak();
    let state_print = state.clone();
    let scheduler_print = scheduler.clone();
    window.on_request_print(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let language = window_language(&window);
        let Some(_controller) = controller.as_ref() else {
            show_banner(
                &window,
                barepdf_i18n::t(language, "print.unavailable"),
                false,
            );
            return;
        };
        let mut app = state_print.borrow_mut();
        let Some(document) = app.application.ready_document() else {
            show_banner(
                &window,
                barepdf_i18n::t(language, "print.open_document"),
                false,
            );
            return;
        };
        let doc_id = document.id();
        let page_count = document.page_count();
        let generation = app.generation;
        let current_page = PageIndex::clamped_from_raw(app.current_page);
        app.print
            .print_preview
            .open(doc_id, generation, page_count, current_page);
        window.set_print_preview_page(
            i32::try_from(app.print.print_preview.page_index.get()).unwrap_or(i32::MAX),
        );
        window.set_print_preview_range(SharedString::from(app.print.print_preview.range.clone()));
        window.set_print_preview_orientation(app.print.print_preview.orientation);
        window.set_print_preview_duplex(app.print.print_preview.duplex);
        window.set_print_preview_has_image(false);
        window.set_print_preview_image(Image::default());
        window.set_print_preview_open(true);

        populate_print_preview_printers(&window, &app.print.cached_printers);
        if !app.in_flight.printer_enum() {
            app.in_flight.set_printer_enum(true);
            if !app.spawn_background_io(|| {
                BackgroundUiEvent::PrintersEnumerated(enumerate_installed_printers())
            }) {
                app.in_flight.set_printer_enum(false);
            }
        }
        window.set_print_preview_copies(1);
        window.set_print_preview_range_mode(0);
        window.set_print_preview_range_valid(true);
        window.set_print_preview_range_error(SharedString::default());

        request_print_preview_render(&mut app, &scheduler_print, &window);
    });
}

fn connect_print_preview_option_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
) {
    let weak = window.as_weak();
    let state_page = state.clone();
    let scheduler_page = scheduler.clone();
    window.on_request_print_preview_page(move |target_page| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let page = {
            let mut app = state_page.borrow_mut();
            if app.print.print_preview.open {
                let current_page =
                    i32::try_from(app.print.print_preview.page_index.get()).unwrap_or(i32::MAX);
                match target_page.cmp(&current_page) {
                    std::cmp::Ordering::Greater => app.print.print_preview.step_next_page(),
                    std::cmp::Ordering::Less => app.print.print_preview.step_previous_page(),
                    std::cmp::Ordering::Equal => Some(app.print.print_preview.page_index),
                }
            } else {
                None
            }
        };
        let Some(page) = page else {
            return;
        };
        window.set_print_preview_page(i32::try_from(page.get()).unwrap_or(i32::MAX));
        request_print_preview_render(&mut state_page.borrow_mut(), &scheduler_page, &window);
    });

    let weak = window.as_weak();
    let state_range = state.clone();
    let scheduler_range = scheduler.clone();
    window.on_request_print_preview_range(move |range| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let mut app = state_range.borrow_mut();
        if !app.print.print_preview.open {
            return;
        }
        app.print.print_preview.range = range.to_string();
        let page_count = app.print.print_preview.page_count;
        match parse_print_preview_pages(&app.print.print_preview.range, page_count) {
            Ok(pages) => {
                app.print.print_preview.set_preview_pages(pages);
                window.set_print_preview_range_valid(true);
                window.set_print_preview_range_error(SharedString::default());
                window.set_print_preview_page(
                    i32::try_from(app.print.print_preview.page_index.get()).unwrap_or(i32::MAX),
                );
                request_print_preview_render(&mut app, &scheduler_range, &window);
            }
            Err(err_code) => {
                window.set_print_preview_range_valid(false);
                let err_msg = match err_code {
                    "out_of_bounds" => format!(
                        "Sayfa numarası 1 ile {} arasında olmalıdır",
                        page_count.get()
                    ),
                    _ => "Geçersiz sayfa aralığı formatı (örn: 1-3, 5, 8-10)".to_string(),
                };
                window.set_print_preview_range_error(SharedString::from(err_msg));
            }
        }
    });

    let weak = window.as_weak();
    let state_orientation = state.clone();
    let scheduler_orientation = scheduler.clone();
    window.on_request_print_preview_orientation(move |orientation| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let mut app = state_orientation.borrow_mut();
        if app.print.print_preview.open {
            app.print.print_preview.orientation = orientation.clamp(0, 2);
            request_print_preview_render(&mut app, &scheduler_orientation, &window);
        }
    });

    let state_duplex = state.clone();
    window.on_request_print_preview_duplex(move |duplex| {
        let mut app = state_duplex.borrow_mut();
        if app.print.print_preview.open {
            app.print.print_preview.duplex = duplex.clamp(0, 2);
        }
    });

    let weak = window.as_weak();
    let state_close = state.clone();
    window.on_request_close_print_preview(move || {
        if let Some(window) = weak.upgrade() {
            close_print_preview(&mut state_close.borrow_mut(), &window);
        }
    });
}

fn resolve_print_range(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    range_input: &str,
    page_count: PageCount,
    language: barepdf_i18n::ResolvedLanguage,
) -> Option<PrintRange> {
    match window.get_print_preview_range_mode() {
        1 => {
            let cur = {
                let app = state.borrow();
                PageIndex::clamped_from_raw(
                    app.current_page.min(page_count.get().saturating_sub(1)),
                )
            };
            Some(
                PrintRange::new(cur, cur, page_count)
                    .unwrap_or_else(|_| PrintRange::all(page_count)),
            )
        }
        2 => {
            let Ok(pages) = parse_print_preview_pages(range_input, page_count) else {
                show_banner(
                    window,
                    barepdf_i18n::t(language, "print.start_failed"),
                    false,
                );
                return None;
            };
            let Ok(range) = PrintRange::from_pages(pages, page_count) else {
                show_banner(
                    window,
                    barepdf_i18n::t(language, "print.start_failed"),
                    false,
                );
                return None;
            };
            Some(range)
        }
        _ => Some(PrintRange::all(page_count)),
    }
}

fn resolve_print_target(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    language: barepdf_i18n::ResolvedLanguage,
) -> Option<(
    std::path::PathBuf,
    String,
    barepdf_core::DocumentId,
    u64,
    PageCount,
    String,
)> {
    let preview_target = {
        let app = state.borrow();
        app.print
            .print_preview
            .open
            .then_some(())
            .and(app.print.print_preview.document_id)
            .map(|document_id| {
                (
                    document_id,
                    app.print.print_preview.generation,
                    app.print.print_preview.page_count,
                    app.print.print_preview.range.clone(),
                )
            })
    }?;
    let (document_id, generation, page_count, range_input) = preview_target;
    let target = {
        let app = state.borrow();
        app.application
            .ready_document()
            .filter(|document| document.id() == document_id && app.generation == generation)
            .map(|document| {
                let path = document.path().to_path_buf();
                let title = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or(barepdf_i18n::t(language, "print.default_document"))
                    .to_string();
                (path, title)
            })
    };
    let Some((path, title)) = target else {
        close_print_preview(&mut state.borrow_mut(), window);
        return None;
    };
    Some((
        path,
        title,
        document_id,
        generation,
        page_count,
        range_input,
    ))
}

fn submit_print_job(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    controller: &Rc<RefCell<PrintController>>,
) {
    if !window.get_print_preview_range_valid() {
        return;
    }
    let language = window_language(window);
    let Some((path, title, _, _, page_count, range_input)) =
        resolve_print_target(window, state, language)
    else {
        return;
    };
    let selected_printer_raw = window.get_print_preview_selected_printer();
    let Some(printer_name) = usize::try_from(selected_printer_raw)
        .ok()
        .and_then(|idx| window.get_print_preview_printers().row_data(idx))
        .map(|s| s.to_string())
        .filter(|s| !s.trim().is_empty())
    else {
        show_banner(
            window,
            barepdf_i18n::t(language, "print.unavailable"),
            false,
        );
        return;
    };
    let Some(range) = resolve_print_range(window, state, &range_input, page_count, language) else {
        return;
    };
    let copies_num = u16::try_from(window.get_print_preview_copies().clamp(1, 99)).unwrap_or(1);
    let copies = Copies::new(copies_num).unwrap_or_default();
    let orientation = PrintOrientation::from_index(window.get_print_preview_orientation());
    let duplex = PrintDuplex::from_index(window.get_print_preview_duplex());
    let job_id = match controller.borrow_mut().reserve_job() {
        Ok(job_id) => job_id,
        Err(PrintControllerError::Busy) => {
            show_banner(window, barepdf_i18n::t(language, "print.busy"), false);
            return;
        }
        Err(_) => {
            show_banner(
                window,
                barepdf_i18n::t(language, "print.start_failed"),
                false,
            );
            return;
        }
    };
    let target_dpi = 300;
    let sink = DeferredPrinterSink::new(job_id, target_dpi, move || {
        // `print_worker` spools collated copies itself (and caches rendered pages once per copy set).
        // Passing `1` here prevents drivers from multiplying copies (`dmCopies` / `-n`) into `copies^2`.
        let sink =
            PlatformPrinterSink::direct(job_id, target_dpi, &printer_name, orientation, duplex, 1)?;
        Ok(Box::new(sink))
    });
    close_print_preview(&mut state.borrow_mut(), window);
    match controller
        .borrow_mut()
        .submit(job_id, path, title, range, copies, Box::new(sink))
    {
        Ok(()) => {
            window.set_print_active(true);
            window.set_print_progress(0.0);
            window.set_print_status(SharedString::from(barepdf_i18n::t(
                language,
                "print.status.preparing",
            )));
            state.borrow_mut().wake_pump();
        }
        Err(error) => {
            tracing::warn!(job_id = job_id.get(), %error, "Failed to submit print job");
            controller.borrow_mut().release_reservation(job_id);
            show_banner(
                window,
                barepdf_i18n::t(language, "print.queue_failed"),
                false,
            );
        }
    }
}

fn connect_print_execution_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    controller: Option<Rc<RefCell<PrintController>>>,
) {
    let weak = window.as_weak();
    let state_confirm = state.clone();
    let controller_confirm = controller.clone();
    window.on_request_confirm_print(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let Some(controller) = controller_confirm.as_ref() else {
            show_banner(
                &window,
                barepdf_i18n::t(window_language(&window), "print.unavailable"),
                false,
            );
            return;
        };
        submit_print_job(&window, &state_confirm, controller);
    });

    let weak = window.as_weak();
    let state_cancel = state.clone();
    window.on_request_cancel_print(move || {
        let Some(controller) = controller.as_ref() else {
            return;
        };
        if controller.borrow().cancel() {
            if let Some(window) = weak.upgrade() {
                window.set_print_status(SharedString::from(barepdf_i18n::t(
                    window_language(&window),
                    "print.status.cancelling",
                )));
                state_cancel.borrow_mut().wake_pump();
            }
        }
    });

    let weak = window.as_weak();
    window.on_request_dismiss_print_status(move || {
        if let Some(window) = weak.upgrade() {
            window.set_print_status(SharedString::default());
        }
    });
}

fn schedule_print_status_dismissal(window: &AppWindow) {
    let weak = window.as_weak();
    Timer::single_shot(std::time::Duration::from_secs(4), move || {
        if let Some(window) = weak.upgrade() {
            if !window.get_print_active() {
                window.set_print_status(SharedString::default());
            }
        }
    });
}

pub(crate) fn handle_print_event(event: PrintEvent, window: &AppWindow) {
    match event {
        PrintEvent::Progress {
            completed, total, ..
        } => {
            let progress = if total == 0 {
                0.0
            } else {
                let bp = ((u128::from(completed) * 10_000) / u128::from(total)).min(10_000);
                f32::from(u16::try_from(bp).unwrap_or(10_000)) / 10_000.0
            };
            window.set_print_progress(progress);
            window.set_print_status(SharedString::from(format!(
                "{} {completed} / {total}…",
                barepdf_i18n::t(window_language(window), "print.status.progress")
            )));
        }
        PrintEvent::Finished { .. } => {
            window.set_print_active(false);
            window.set_print_progress(1.0);
            window.set_print_status(SharedString::from(barepdf_i18n::t(
                window_language(window),
                "print.status.complete",
            )));
            schedule_print_status_dismissal(window);
        }
        PrintEvent::Cancelled { .. } => {
            window.set_print_active(false);
            window.set_print_progress(0.0);
            window.set_print_status(SharedString::from(barepdf_i18n::t(
                window_language(window),
                "print.status.cancelled",
            )));
            schedule_print_status_dismissal(window);
        }
        PrintEvent::Failed { job_id, message } => {
            window.set_print_active(false);
            window.set_print_progress(0.0);
            let safe_message = crate::diagnostics::redact_sensitive_info(&message);
            tracing::error!(
                job_id = %job_id.get(),
                error = %safe_message,
                "Print failed in event handler"
            );
            let formatted_error = format!(
                "{}: {safe_message}",
                barepdf_i18n::t(window_language(window), "print.status.failed")
            );
            window.set_print_status(SharedString::from(&formatted_error));
            show_banner(window, formatted_error, false);
            schedule_print_status_dismissal(window);
        }
    }
}
