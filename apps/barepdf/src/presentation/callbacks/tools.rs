use crate::infrastructure::{
    ToolEvent, ToolJobKey, ToolOperation, ToolOutcome, ToolRequest, ToolWorker,
};
use barepdf_core::{page_range::PageRangeSelection, CompressionMode, PageCount, Rotation};
use barepdf_i18n::{t, ResolvedLanguage};
use barepdf_pdf::conversion::{ConversionDpi, ConversionFormat};
use barepdf_pdf::PdfOperationStage;
use barepdf_platform_windows::{open_url, WindowsFileDialogs};
use barepdf_render::{RenderKind, RenderScheduler};
use barepdf_ui::{AppWindow, ThumbnailItem, ToolLogItem};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use super::super::models::{refresh_thumbnail_model, refresh_tool_thumbnails};
use super::super::state::{ActiveToolJob, AppState};
use super::super::ui::{
    begin_open, queue_thumbnail_render, request_crop_preview_render, reset_crop_preview,
    show_banner, sync_crop_preview_after_source_change, update_crop_preview_metrics,
    update_crop_preview_page_dimensions,
};
use super::{clear_tool_password_ui, consume_ui_password, window_language, ToolKind};

pub(crate) fn refresh_merge_files(window: &AppWindow, app: &mut AppState) {
    let files = app
        .tools
        .tools_merge_files
        .iter()
        .map(|path| {
            SharedString::from(
                path.file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.display().to_string()),
            )
        })
        .collect::<Vec<_>>();
    let active = app
        .application
        .ready_document()
        .map(|document| (document.id(), document.path().to_path_buf()));
    let previews = app
        .tools
        .tools_merge_files
        .iter()
        .map(|path| {
            active
                .as_ref()
                .filter(|(_, active_path)| active_path == path)
                .and_then(|(document, _)| {
                    app.thumbnail_images
                        .get(*document, 0, RenderKind::Thumbnail)
                })
                .unwrap_or_default()
        })
        .collect::<Vec<_>>();
    window.set_merge_files(ModelRc::new(VecModel::from(files)));
    window.set_merge_first_page_images(ModelRc::new(VecModel::from(previews)));
}

fn current_tool_source(app: &AppState) -> Option<PathBuf> {
    app.tools.tools_source_path.clone().or_else(|| {
        app.application
            .ready_document()
            .map(|document| document.path().to_path_buf())
    })
}

pub(crate) fn set_tool_source(app: &mut AppState, source: PathBuf) {
    let source_changed = current_tool_source(app).as_ref() != Some(&source);
    if app.tools.tools_source_path.as_ref() != Some(&source) {
        app.tools.tools_source_path = Some(source);
        app.tools.tool_source_token = app.tools.tool_source_token.wrapping_add(1).max(1);
    }
    if source_changed {
        app.tools.crop_preview.reset();
    }
}

pub(super) fn tool_drop_paths(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(PathBuf::from)
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"))
        })
        .collect()
}

pub(crate) fn selected_tool_pages(input: &str, total: u32) -> Vec<u32> {
    let Some(page_count) = PageCount::new(total) else {
        return Vec::new();
    };
    PageRangeSelection::parse(input, page_count)
        .map(|pages| pages.into_iter().map(|page| page.get() + 1).collect())
        .unwrap_or_default()
}

pub(super) fn toggle_tool_page_selection(
    existing: &str,
    page: u32,
    total: u32,
    shift: bool,
) -> String {
    if shift {
        let anchor = existing
            .split([',', '-'])
            .find_map(|item| item.trim().parse::<u32>().ok())
            .unwrap_or(page);
        format!("{}-{}", anchor.min(page), anchor.max(page))
    } else {
        let mut pages = selected_tool_pages(existing, total);
        if let Some(index) = pages.iter().position(|selected| *selected == page) {
            pages.remove(index);
        } else {
            pages.push(page);
            pages.sort_unstable();
        }
        pages
            .into_iter()
            .map(|selected| selected.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn next_tool_job_key(app: &mut AppState) -> ToolJobKey {
    let id = app.tools.next_tool_job_id;
    app.tools.next_tool_job_id = app.tools.next_tool_job_id.wrapping_add(1).max(1);
    ToolJobKey::new(id, app.generation, app.tools.tool_source_token)
}

const TOOL_LOG_LIMIT: usize = 500;
const PX_PER_PT: f32 = 96.0 / 72.0;

#[must_use]
pub(super) fn pt_to_px(pt: f32) -> f32 {
    pt * PX_PER_PT
}

#[cfg(test)]
pub(super) fn px_to_pt(px: f32) -> f32 {
    px / PX_PER_PT
}

fn format_margin_value(pts: f32, is_px: bool) -> String {
    let raw = if is_px { pt_to_px(pts) } else { pts };
    let val = if raw.is_finite() {
        raw.clamp(0.0, 2000.0)
    } else {
        0.0
    };
    if (val - val.round()).abs() < 0.05 {
        format!("{}", val.round() as i32)
    } else {
        format!("{val:.1}")
    }
}

fn format_log_timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
        % 86_400;
    let hours = secs / 3600;
    let minutes = (secs % 3600) / 60;
    let seconds = secs % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}")
}

fn push_bounded_log(entries: &mut Vec<ToolLogItem>, item: ToolLogItem) {
    entries.push(item);
    if entries.len() > TOOL_LOG_LIMIT {
        let excess = entries.len() - TOOL_LOG_LIMIT;
        entries.drain(0..excess);
    }
}

fn append_tool_log(window: &AppWindow, level: i32, message: impl Into<String>) {
    let message = message.into();
    let model = window.get_tools_logs();
    let mut entries = Vec::with_capacity(model.row_count().min(TOOL_LOG_LIMIT) + 1);
    for idx in 0..model.row_count() {
        if let Some(entry) = model.row_data(idx) {
            entries.push(entry);
        }
    }
    push_bounded_log(
        &mut entries,
        ToolLogItem {
            timestamp: SharedString::from(format_log_timestamp()),
            level,
            message: SharedString::from(message),
        },
    );
    window.set_tools_logs(ModelRc::new(VecModel::from(entries)));
}

fn stage_label(language: ResolvedLanguage, stage: PdfOperationStage) -> &'static str {
    match stage {
        PdfOperationStage::Preparing => t(language, "tools.log.stage.preparing"),
        PdfOperationStage::ReadingSource => t(language, "tools.log.stage.reading"),
        PdfOperationStage::ProcessingPage => t(language, "tools.log.stage.processing"),
        PdfOperationStage::EncodingOutput => t(language, "tools.log.stage.encoding"),
        PdfOperationStage::Finalizing => t(language, "tools.log.stage.finalizing"),
    }
}

fn show_background_tool_progress_toast(
    window: &AppWindow,
    language: ResolvedLanguage,
    status: &str,
    progress: f32,
) {
    window.set_toast_title(SharedString::from(t(language, "tools.toast.running_title")));
    window.set_toast_message(SharedString::from(status));
    window.set_toast_kind(1);
    window.set_toast_version_diff(SharedString::default());
    window.set_toast_progress(progress.clamp(0.0, 1.0));
    window.set_toast_show_progress(true);
    window.set_toast_action_label(SharedString::from(t(language, "tools.toast.cancel")));
    window.set_toast_action_enabled(true);
    window.set_toast_visible(true);
}

fn show_background_tool_result_toast(
    window: &AppWindow,
    language: ResolvedLanguage,
    title: &str,
    message: &str,
    output_path: Option<String>,
    is_error: bool,
) {
    window.set_tools_running_in_background(false);
    if let Some(path) = output_path {
        window.set_tools_background_output_path(SharedString::from(path));
        window.set_toast_action_label(SharedString::from(t(language, "tools.toast.open_result")));
        window.set_toast_action_enabled(true);
    } else {
        window.set_tools_background_output_path(SharedString::default());
        window.set_toast_action_label(SharedString::default());
        window.set_toast_action_enabled(false);
    }
    window.set_toast_title(SharedString::from(title));
    window.set_toast_message(SharedString::from(message));
    window.set_toast_kind(if is_error { 2 } else { 3 });
    window.set_toast_version_diff(SharedString::default());
    window.set_toast_progress(if is_error { 0.0 } else { 1.0 });
    window.set_toast_show_progress(false);
    window.set_toast_visible(true);
}

fn queue_tool_operation(
    operation: ToolOperation,
    state: &Rc<RefCell<AppState>>,
    window: &AppWindow,
) {
    let result = (|| -> Result<ResolvedLanguage, String> {
        let mut app = state.borrow_mut();
        let language = app.preferences.language.resolve();
        if app.tools.active_tool_job.is_some() {
            Err(barepdf_i18n::t(language, "tools.error.busy").to_owned())
        } else {
            if app.tools.tool_worker.is_none() {
                app.tools.tool_worker =
                    Some(ToolWorker::spawn().map_err(|error| error.to_string())?);
            }
            let key = next_tool_job_key(&mut app);
            let request = ToolRequest::new(key, operation);
            let Some(worker) = app.tools.tool_worker.as_ref() else {
                return Err("PDF tool worker is unavailable".to_owned());
            };
            let cancellation = worker.submit(request).map_err(|error| error.to_string())?;
            app.tools.active_tool_job = Some(ActiveToolJob { key, cancellation });
            app.tools.tool_password_source = None;
            app.wake_pump();
            Ok(language)
        }
    })();
    match result {
        Ok(language) => {
            window.set_tools_error(SharedString::default());
            window.set_tools_working(true);
            window.set_tools_progress(0.0);
            window.set_tools_progress_status(SharedString::from(t(
                language,
                "tools.log.stage.preparing",
            )));
            window.set_tools_running_in_background(false);
            window.set_tools_background_output_path(SharedString::default());
            append_tool_log(window, 0, t(language, "tools.log.started"));
        }
        Err(error) => window.set_tools_error(SharedString::from(error)),
    }
}

fn cancel_active_tool(state: &Rc<RefCell<AppState>>, window: &AppWindow) {
    let mut app = state.borrow_mut();
    let Some(active) = app.tools.active_tool_job.as_ref() else {
        return;
    };
    if let Some(worker) = app.tools.tool_worker.as_ref() {
        worker.cancel(active.key, &active.cancellation);
    }
    clear_tool_password_ui(window);
    window.set_tool_password_prompt_open(false);
    app.tools.tool_password_source = None;
    window.set_tools_working(false);
    app.wake_pump();
}

pub(crate) fn handle_tool_event(
    event: ToolEvent,
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
) {
    let key = event.key();
    let current = {
        let app = state.borrow();
        app.tools.active_tool_job.as_ref().is_some_and(|active| {
            active.key == key && key.is_current(app.generation, app.tools.tool_source_token)
        })
    };
    if !current {
        if event.is_terminal() {
            let mut app = state.borrow_mut();
            if app
                .tools
                .active_tool_job
                .as_ref()
                .is_some_and(|active| active.key == key)
            {
                app.tools.active_tool_job = None;
                app.tools.tool_thumbnail_window = None;
                window.set_tools_working(false);
                window.set_tools_running_in_background(false);
                clear_tool_password_ui(window);
                window.set_tool_password_prompt_open(false);
            }
        }
        return;
    }
    match event {
        ToolEvent::PasswordRequired {
            source,
            wrong_password,
            ..
        } => {
            let error = barepdf_i18n::t(
                window_language(window),
                if wrong_password {
                    "tools.password.incorrect"
                } else {
                    "tools.password.required"
                },
            );
            state.borrow_mut().tools.tool_password_source = Some(source);
            clear_tool_password_ui(window);
            window.set_tool_password_error(SharedString::from(error));
            window.set_tool_password_prompt_open(true);
            if window.get_tools_running_in_background() {
                window.set_tools_running_in_background(false);
                window.set_toast_visible(false);
                window.set_tools_open(true);
            }
        }
        ToolEvent::Progress {
            stage,
            current,
            total,
            detail,
            ..
        } => {
            let lang = window_language(window);
            let fraction = if total > 0 {
                (current as f32 / total as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let clamped = fraction.max(window.get_tools_progress()).clamp(0.0, 1.0);
            let stage_text = stage_label(lang, stage);
            let status_text = if total > 0 {
                format!("{stage_text} ({current}/{total})")
            } else if !detail.is_empty() {
                format!("{stage_text}: {detail}")
            } else {
                stage_text.to_owned()
            };
            let log_msg = if detail.is_empty() {
                status_text.clone()
            } else if total > 0 {
                format!("{stage_text} ({current}/{total}): {detail}")
            } else {
                format!("{stage_text}: {detail}")
            };

            window.set_tools_progress(clamped);
            window.set_tools_progress_status(SharedString::from(&status_text));
            let logs = window.get_tools_logs();
            let last_matches = logs
                .row_count()
                .checked_sub(1)
                .and_then(|idx| logs.row_data(idx))
                .is_some_and(|last| last.message.as_str() == log_msg);
            if !last_matches {
                append_tool_log(window, 0, log_msg);
            }
            if window.get_tools_running_in_background() {
                show_background_tool_progress_toast(window, lang, &status_text, clamped);
            }
        }
        ToolEvent::Completed { outcome, .. } => {
            let lang = window_language(window);
            let running_in_bg = window.get_tools_running_in_background();
            {
                let mut app = state.borrow_mut();
                app.tools.active_tool_job = None;
                app.tools.tool_password_source = None;
                app.tools.tool_thumbnail_window = None;
                refresh_thumbnail_model(&mut app, window);
            }
            window.set_tools_working(false);
            window.set_tools_progress(1.0);
            clear_tool_password_ui(window);
            window.set_tool_password_prompt_open(false);
            match outcome {
                ToolOutcome::Pdf { output } => {
                    let display = output.display().to_string();
                    append_tool_log(
                        window,
                        1,
                        format!("{} ({display})", t(lang, "tools.log.completed")),
                    );
                    if running_in_bg {
                        show_background_tool_result_toast(
                            window,
                            lang,
                            t(lang, "tools.status.success"),
                            &display,
                            Some(display.clone()),
                            false,
                        );
                    } else {
                        window.set_tools_open(false);
                        window.set_current_tool(0);
                        show_banner(window, t(lang, "tools.status.success"), false);
                        begin_open(output, None, state, scheduler, window);
                    }
                }
                ToolOutcome::Split {
                    output_directory,
                    file_count,
                } => {
                    let msg = format!(
                        "Created {file_count} PDF files in {}.",
                        output_directory.display()
                    );
                    append_tool_log(
                        window,
                        1,
                        format!("{} ({msg})", t(lang, "tools.log.completed")),
                    );
                    if running_in_bg {
                        show_background_tool_result_toast(
                            window,
                            lang,
                            t(lang, "tools.status.success"),
                            &msg,
                            Some(output_directory.display().to_string()),
                            false,
                        );
                    } else {
                        window.set_tools_open(false);
                        window.set_current_tool(0);
                        show_banner(window, msg, false);
                    }
                }
                ToolOutcome::Conversion(report) => {
                    let msg = format!(
                        "Converted {} file(s) in {}.",
                        report.files.len(),
                        report.output_directory.display()
                    );
                    append_tool_log(
                        window,
                        1,
                        format!("{} ({msg})", t(lang, "tools.log.completed")),
                    );
                    if running_in_bg {
                        show_background_tool_result_toast(
                            window,
                            lang,
                            t(lang, "tools.status.success"),
                            &msg,
                            Some(report.output_directory.display().to_string()),
                            false,
                        );
                    } else {
                        window.set_tools_open(false);
                        window.set_current_tool(0);
                        show_banner(window, msg, false);
                    }
                }
                ToolOutcome::Compress { output, report } => {
                    let before_str = format_byte_size(report.original_bytes);
                    let after_str = format_byte_size(report.compressed_bytes);
                    let saved_str = format!("{:.1}%", report.saved_percent);
                    let msg = format!("{before_str} -> {after_str} (-{saved_str})");
                    let output_str = output.display().to_string();
                    window.set_compress_has_result(true);
                    window.set_compress_unchanged(report.compressed_bytes >= report.original_bytes);
                    window.set_compress_before_size(SharedString::from(&before_str));
                    window.set_compress_after_size(SharedString::from(&after_str));
                    window.set_compress_saved_percent(SharedString::from(&saved_str));
                    window.set_compress_output_path(SharedString::from(&output_str));
                    append_tool_log(
                        window,
                        1,
                        format!("{} ({msg})", t(lang, "tools.log.completed")),
                    );
                    if running_in_bg {
                        show_background_tool_result_toast(
                            window,
                            lang,
                            t(lang, "tools.compress.result_title"),
                            &msg,
                            Some(output_str),
                            false,
                        );
                    } else {
                        show_banner(window, msg, false);
                    }
                }
                #[cfg(test)]
                ToolOutcome::Test => {
                    append_tool_log(window, 1, t(lang, "tools.log.completed"));
                    if running_in_bg {
                        show_background_tool_result_toast(
                            window,
                            lang,
                            t(lang, "tools.status.success"),
                            t(lang, "tools.log.completed"),
                            None,
                            false,
                        );
                    } else {
                        window.set_tools_open(false);
                        window.set_current_tool(0);
                    }
                }
            }
        }
        ToolEvent::Cancelled { .. } => {
            let lang = window_language(window);
            let running_in_bg = window.get_tools_running_in_background();
            {
                let mut app = state.borrow_mut();
                app.tools.active_tool_job = None;
                app.tools.tool_password_source = None;
                app.tools.tool_thumbnail_window = None;
            }
            window.set_tools_working(false);
            window.set_tools_running_in_background(false);
            window.set_tools_progress(0.0);
            window.set_tools_progress_status(SharedString::from(t(lang, "tools.log.cancelled")));
            clear_tool_password_ui(window);
            window.set_tool_password_prompt_open(false);
            append_tool_log(window, 0, t(lang, "tools.log.cancelled"));
            if running_in_bg {
                window.set_toast_visible(false);
                show_banner(window, t(lang, "tools.log.cancelled"), false);
            }
        }
        ToolEvent::Failed { message, .. } => {
            let lang = window_language(window);
            let running_in_bg = window.get_tools_running_in_background();
            {
                let mut app = state.borrow_mut();
                app.tools.active_tool_job = None;
                app.tools.tool_password_source = None;
                app.tools.tool_thumbnail_window = None;
            }
            window.set_tools_working(false);
            clear_tool_password_ui(window);
            window.set_tool_password_prompt_open(false);
            window.set_tools_error(SharedString::from(&message));
            window.set_tools_progress_status(SharedString::from(t(lang, "tools.log.failed")));
            append_tool_log(
                window,
                2,
                format!("{}: {message}", t(lang, "tools.log.failed")),
            );
            if running_in_bg {
                show_background_tool_result_toast(
                    window,
                    lang,
                    t(lang, "tools.log.failed"),
                    &message,
                    None,
                    true,
                );
            }
        }
    }
}

pub(crate) fn sync_tools_i18n(window: &AppWindow, language: ResolvedLanguage) {
    window.set_text_tools_split_extract_short(SharedString::from(t(
        language,
        "tools.split_mode.extract_short",
    )));
    window.set_text_tools_split_separate_short(SharedString::from(t(
        language,
        "tools.split_mode.separate_short",
    )));
    window.set_text_tools_rotation_90_short(SharedString::from(t(
        language,
        "tools.rotation.90_short",
    )));
    window.set_text_tools_rotation_180_short(SharedString::from(t(
        language,
        "tools.rotation.180_short",
    )));
    window.set_text_tools_rotation_270_short(SharedString::from(t(
        language,
        "tools.rotation.270_short",
    )));
    window.set_text_tools_drop_crop(SharedString::from(t(language, "tools.drop.crop")));
    window.set_text_tools_drop_reorder(SharedString::from(t(language, "tools.drop.reorder")));
    window.set_text_tools_drop_compress(SharedString::from(t(language, "tools.drop.compress")));
    window
        .set_text_tools_crop_placeholder(SharedString::from(t(language, "tools.crop.placeholder")));
    window.set_text_tools_crop_preset(SharedString::from(t(language, "tools.crop.preset")));
    window.set_text_tools_crop_preset_narrow(SharedString::from(t(
        language,
        "tools.crop.preset.narrow",
    )));
    window.set_text_tools_crop_preset_normal(SharedString::from(t(
        language,
        "tools.crop.preset.normal",
    )));
    window
        .set_text_tools_crop_preset_wide(SharedString::from(t(language, "tools.crop.preset.wide")));
    window.set_text_tools_crop_preset_custom(SharedString::from(t(
        language,
        "tools.crop.preset.custom",
    )));
    window.set_text_tools_crop_preview(SharedString::from(t(language, "tools.crop.preview")));
    window.set_text_tools_crop_left(SharedString::from(t(language, "tools.crop.left")));
    window.set_text_tools_crop_right(SharedString::from(t(language, "tools.crop.right")));
    window.set_text_tools_crop_top(SharedString::from(t(language, "tools.crop.top")));
    window.set_text_tools_crop_bottom(SharedString::from(t(language, "tools.crop.bottom")));
    window.set_text_tools_reorder_hint(SharedString::from(t(language, "tools.reorder.hint")));
    window.set_text_tools_reorder_move_earlier(SharedString::from(t(
        language,
        "tools.reorder.move_earlier",
    )));
    window.set_text_tools_reorder_move_later(SharedString::from(t(
        language,
        "tools.reorder.move_later",
    )));
    window.set_text_tools_reorder_reset(SharedString::from(t(language, "tools.reorder.reset")));
    window.set_text_tools_reorder_sequence_label(SharedString::from(t(
        language,
        "tools.reorder.sequence_label",
    )));
    window.set_text_tools_compress(SharedString::from(t(language, "tools.compress")));
    window.set_text_tools_compress_desc(SharedString::from(t(language, "tools.compress.desc")));
    window.set_text_tools_compress_mode(SharedString::from(t(language, "tools.compress.mode")));
    window.set_text_tools_compress_light(SharedString::from(t(
        language,
        "tools.compress.mode.light",
    )));
    window.set_text_tools_compress_balanced(SharedString::from(t(
        language,
        "tools.compress.mode.balanced",
    )));
    window.set_text_tools_compress_maximum(SharedString::from(t(
        language,
        "tools.compress.mode.maximum",
    )));
    window.set_text_tools_compress_light_detail(SharedString::from(t(
        language,
        "tools.compress.mode.light_detail",
    )));
    window.set_text_tools_compress_balanced_detail(SharedString::from(t(
        language,
        "tools.compress.mode.balanced_detail",
    )));
    window.set_text_tools_compress_maximum_detail(SharedString::from(t(
        language,
        "tools.compress.mode.maximum_detail",
    )));
    window.set_text_tools_compress_vector_note(SharedString::from(t(
        language,
        "tools.compress.vector_note",
    )));
    window
        .set_text_tools_compress_btn_run(SharedString::from(t(language, "tools.compress.btn_run")));
    window.set_text_tools_compress_result_title(SharedString::from(t(
        language,
        "tools.compress.result_title",
    )));
    window.set_text_tools_compress_result_unchanged(SharedString::from(t(
        language,
        "tools.compress.result_unchanged",
    )));
    window.set_text_tools_compress_before(SharedString::from(t(language, "tools.compress.before")));
    window.set_text_tools_compress_after(SharedString::from(t(language, "tools.compress.after")));
    window.set_text_tools_compress_saved(SharedString::from(t(language, "tools.compress.saved")));
    window.set_text_tools_compress_open_output(SharedString::from(t(
        language,
        "tools.compress.open_output",
    )));
    window.set_text_tools_hide_background(SharedString::from(t(language, "tools.log.background")));
    window.set_text_tools_log_title(SharedString::from(t(language, "tools.log.title")));
    window.set_text_tools_log_clear(SharedString::from(t(language, "tools.log.clear")));
    window.set_text_tools_log_empty(SharedString::from(t(language, "tools.log.empty")));
    window.set_text_tools_crop_unit_pt(SharedString::from(t(language, "tools.crop.unit_pt")));
    window.set_text_tools_crop_unit_px(SharedString::from(t(language, "tools.crop.unit_px")));
    window
        .set_text_tools_crop_canvas_hint(SharedString::from(t(language, "tools.crop.canvas_hint")));
    window.set_text_tools_crop_preview_prev(SharedString::from(t(
        language,
        "tools.crop.preview_prev",
    )));
    window.set_text_tools_crop_preview_next(SharedString::from(t(
        language,
        "tools.crop.preview_next",
    )));
}

pub(super) fn format_byte_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", b / KB)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.2} MB", b / MB)
    } else {
        format!("{:.2} GB", b / GB)
    }
}

pub(super) fn format_reorder_sequence(items: &[ThumbnailItem]) -> String {
    items
        .iter()
        .map(|item| (item.page_index + 1).to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

fn parse_crop_margin(raw: &str) -> Result<f32, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(0.0);
    }
    trimmed
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .ok_or("tools.error.invalid_range")
}

pub(super) fn compute_crop_boxes(
    range_str: &str,
    margins: (f32, f32, f32, f32),
    page_dimensions: &[(f32, f32)],
    fallback_dimensions: (f32, f32),
    total_pages: u32,
) -> Result<Vec<barepdf_core::PageCropRect>, &'static str> {
    let (left_margin, bottom_margin, right_margin, top_margin) = margins;
    if !left_margin.is_finite()
        || !bottom_margin.is_finite()
        || !right_margin.is_finite()
        || !top_margin.is_finite()
        || left_margin < 0.0
        || bottom_margin < 0.0
        || right_margin < 0.0
        || top_margin < 0.0
    {
        return Err("tools.error.invalid_range");
    }

    if total_pages == 0 {
        return Err("tools.error.no_pages");
    }

    let trimmed_range = range_str.trim();
    let target_pages = if trimmed_range.is_empty() {
        (1..=total_pages).collect()
    } else {
        let selected = selected_tool_pages(trimmed_range, total_pages);
        if selected.is_empty() {
            return Err("tools.error.invalid_range");
        }
        selected
    };

    let mut crops = Vec::with_capacity(target_pages.len());
    for page in target_pages {
        let page_index = page.saturating_sub(1) as usize;
        let (raw_w, raw_h) = page_dimensions
            .get(page_index)
            .copied()
            .unwrap_or(fallback_dimensions);
        let pw = if raw_w.is_finite() && raw_w > 1.0 {
            raw_w
        } else {
            612.0
        };
        let ph = if raw_h.is_finite() && raw_h > 1.0 {
            raw_h
        } else {
            792.0
        };

        let left = left_margin;
        let bottom = bottom_margin;
        let right = pw - right_margin;
        let top = ph - top_margin;
        if right <= left + 1.0 || top <= bottom + 1.0 {
            return Err("tools.error.invalid_range");
        }

        crops.push(barepdf_core::PageCropRect {
            page_index,
            left,
            bottom,
            right,
            top,
        });
    }

    Ok(crops)
}

fn apply_crop_preset_margins(window: &AppWindow, preset: i32) {
    let margin_pt = match preset {
        0 => Some(18.0_f32),
        1 => Some(36.0_f32),
        2 => Some(54.0_f32),
        _ => None,
    };
    window.set_crop_preset(preset.clamp(0, 3));
    if let Some(pt) = margin_pt {
        window.set_crop_left_pt(pt);
        window.set_crop_right_pt(pt);
        window.set_crop_top_pt(pt);
        window.set_crop_bottom_pt(pt);
        let formatted = SharedString::from(format_margin_value(pt, window.get_crop_unit_px()));
        window.set_crop_left_input(formatted.clone());
        window.set_crop_right_input(formatted.clone());
        window.set_crop_top_input(formatted.clone());
        window.set_crop_bottom_input(formatted);
    }
}

fn reset_reorder_model(window: &AppWindow, app: &mut AppState) {
    refresh_tool_thumbnails(window, app, "");
    let thumb_model = window.get_tool_thumbnails();
    let mut items = Vec::with_capacity(thumb_model.row_count());
    for idx in 0..thumb_model.row_count() {
        if let Some(mut item) = thumb_model.row_data(idx) {
            item.is_selected = false;
            items.push(item);
        }
    }
    let sequence = format_reorder_sequence(&items);
    let initial_sel = if items.is_empty() { -1 } else { 0 };
    window.set_reorder_items(ModelRc::new(VecModel::from(items)));
    window.set_reorder_sequence_input(SharedString::from(sequence));
    window.set_selected_reorder_index(initial_sel);
    window.set_reorder_drag_index(-1);
    window.set_reorder_hover_index(-1);
}

fn refresh_compress_source_size(window: &AppWindow, app: &AppState) {
    let size_text = current_tool_source(app)
        .and_then(|path| std::fs::metadata(path).ok())
        .map(|meta| format_byte_size(meta.len()))
        .unwrap_or_default();
    window.set_compress_source_size(SharedString::from(size_text));
}

fn initialize_tool_panel(
    window: &AppWindow,
    app: &mut AppState,
    scheduler: &RenderScheduler,
    tool_id: i32,
) {
    window.set_current_tool(tool_id);
    window.set_tools_error(SharedString::new());
    window.set_tools_working(app.tools.active_tool_job.is_some());
    refresh_compress_source_size(window, app);
    if tool_id != 5 {
        reset_crop_preview(app, window);
    }

    match tool_id {
        0 => {
            app.tools.tool_thumbnail_window = None;
            app.tools.last_tool_thumbnail_visible = None;
            app.tools.last_tools_page_range.clear();
            refresh_merge_files(window, app);
            window.set_selected_merge_index(-1);
            window.set_merge_drag_index(-1);
            window.set_merge_hover_index(-1);
        }
        1..=3 => {
            let range = if app.application.ready_document().is_some() {
                (app.current_page + 1).to_string()
            } else {
                String::new()
            };
            window.set_tools_page_range(SharedString::from(range.clone()));
            app.tools.last_tools_page_range = range.clone();
            app.tools.last_tool_thumbnail_scroll_y = 0.0;
            app.tools.last_tool_thumbnail_visible = Some((0, 12));
            window.set_tools_split_mode(0);
            window.set_tools_rotation(1);
            refresh_tool_thumbnails(window, app, &range);
            super::super::ui::request_visible_tool_thumbnails(app, scheduler, 0, 12);
        }
        4 => {
            let count = app.page_count();
            let range = if count == 0 {
                String::new()
            } else if count == 1 {
                "1".to_string()
            } else {
                format!("1-{count}")
            };
            window.set_tools_convert_scope(0);
            window.set_tools_page_range(SharedString::from(range.clone()));
            app.tools.last_tools_page_range = range.clone();
            app.tools.last_tool_thumbnail_scroll_y = 0.0;
            app.tools.last_tool_thumbnail_visible = Some((0, 12));
            refresh_tool_thumbnails(window, app, &range);
            super::super::ui::request_visible_tool_thumbnails(app, scheduler, 0, 12);
        }
        5 => {
            window.set_tools_page_range(SharedString::new());
            app.tools.last_tools_page_range.clear();
            app.tools.last_tool_thumbnail_scroll_y = 0.0;
            app.tools.last_tool_thumbnail_visible = Some((0, 12));
            apply_crop_preset_margins(window, window.get_crop_preset());
            refresh_tool_thumbnails(window, app, "");
            let preview_idx = update_crop_preview_metrics(window, app, "");
            super::super::ui::request_visible_tool_thumbnails(app, scheduler, 0, 12);
            request_crop_preview_render(app, scheduler, window, preview_idx);
        }
        6 => {
            app.tools.last_tools_page_range.clear();
            app.tools.last_tool_thumbnail_scroll_y = 0.0;
            app.tools.last_tool_thumbnail_visible = Some((0, 12));
            reset_reorder_model(window, app);
            super::super::ui::request_visible_tool_thumbnails(app, scheduler, 0, 12);
        }
        7 => {
            app.tools.tool_thumbnail_window = None;
            app.tools.last_tool_thumbnail_visible = None;
            app.tools.last_tools_page_range.clear();
            window.set_compress_has_result(false);
            window.set_compress_unchanged(false);
            window.set_compress_before_size(SharedString::new());
            window.set_compress_after_size(SharedString::new());
            window.set_compress_saved_percent(SharedString::new());
            window.set_compress_output_path(SharedString::new());
        }
        _ => {}
    }
}

pub(super) fn connect_tools_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
    dialogs: Arc<WindowsFileDialogs>,
) {
    sync_tools_i18n(window, window_language(window));

    window.on_request_open_url(move |url| {
        let _ = open_url(url.as_str());
    });

    let weak = window.as_weak();
    let state_hide = state.clone();
    window.on_request_hide_tools_to_background(move || {
        if let Some(window) = weak.upgrade() {
            let mut app = state_hide.borrow_mut();
            app.tools.tool_thumbnail_window = None;
            app.tools.last_tool_thumbnail_visible = None;
            reset_crop_preview(&mut app, &window);
            let lang = app.preferences.language.resolve();
            window.set_tools_open(false);
            if app.tools.active_tool_job.is_some() {
                window.set_tools_running_in_background(true);
                let status = window.get_tools_progress_status().to_string();
                let msg = if status.is_empty() {
                    t(lang, "tools.log.background").to_owned()
                } else {
                    status
                };
                append_tool_log(&window, 0, t(lang, "tools.log.background"));
                show_background_tool_progress_toast(
                    &window,
                    lang,
                    &msg,
                    window.get_tools_progress(),
                );
            }
            refresh_thumbnail_model(&mut app, &window);
        }
    });

    let weak = window.as_weak();
    let state_toggle_tools = state.clone();
    let scheduler_toggle_tools = scheduler.clone();
    window.on_request_toggle_tools(move || {
        if let Some(window) = weak.upgrade() {
            let next_open = !window.get_tools_open();
            if next_open {
                let mut app = state_toggle_tools.borrow_mut();
                if app.tools.active_tool_job.is_some() {
                    window.set_tools_running_in_background(false);
                    window.set_toast_visible(false);
                    window.set_tools_open(true);
                    let current_tool = window.get_current_tool();
                    if (1..=6).contains(&current_tool) {
                        app.tools.last_tool_thumbnail_scroll_y =
                            window.get_tool_thumbnail_scroll_y();
                        app.tools.last_tool_thumbnail_visible = Some((0, 12));
                        super::super::ui::request_visible_tool_thumbnails(
                            &mut app,
                            &scheduler_toggle_tools,
                            0,
                            12,
                        );
                    }
                    if current_tool == 5 {
                        let preview_idx = window.get_crop_preview_page_index().max(0) as u32;
                        request_crop_preview_render(
                            &mut app,
                            &scheduler_toggle_tools,
                            &window,
                            preview_idx,
                        );
                    }
                } else {
                    window.set_tools_background_output_path(SharedString::default());
                    window.set_tools_progress(0.0);
                    window.set_tools_progress_status(SharedString::default());
                    window.set_tools_open(true);
                    initialize_tool_panel(&window, &mut app, &scheduler_toggle_tools, 0);
                }
            } else if window.get_tools_working() {
                window.invoke_request_hide_tools_to_background();
            } else {
                window.invoke_request_close_tools();
            }
        }
    });

    let weak = window.as_weak();
    let state_open_tool = state.clone();
    let scheduler_open_tool = scheduler.clone();
    window.on_request_open_tool(move |tool_id| {
        if let Some(window) = weak.upgrade() {
            let mut app = state_open_tool.borrow_mut();
            if app.tools.active_tool_job.is_none() {
                app.tools.tools_source_path = None;
                app.tools.tool_source_token = app.tools.tool_source_token.wrapping_add(1).max(1);
            }
            let clamped = tool_id.clamp(0, 7);
            initialize_tool_panel(&window, &mut app, &scheduler_open_tool, clamped);
        }
    });

    let weak = window.as_weak();
    let state_close_tools = state.clone();
    window.on_request_close_tools(move || {
        if let Some(window) = weak.upgrade() {
            cancel_active_tool(&state_close_tools, &window);
            window.set_tools_open(false);
            window.set_current_tool(0);
            window.set_tools_error(SharedString::new());
            window.set_tools_working(false);
            window.set_tools_running_in_background(false);
            window.set_tools_progress(0.0);
            window.set_tools_progress_status(SharedString::default());
            let mut app = state_close_tools.borrow_mut();
            app.tools.tool_thumbnail_window = None;
            app.tools.last_tool_thumbnail_visible = None;
            reset_crop_preview(&mut app, &window);
            refresh_thumbnail_model(&mut app, &window);
        }
    });

    let weak = window.as_weak();
    let state_cancel_tools = state.clone();
    window.on_request_cancel_tools(move || {
        if let Some(window) = weak.upgrade() {
            let lang = window_language(&window);
            cancel_active_tool(&state_cancel_tools, &window);
            window.set_tools_running_in_background(false);
            window.set_tools_progress(0.0);
            window.set_tools_progress_status(SharedString::from(t(lang, "tools.log.cancelled")));
            window.set_toast_visible(false);
            append_tool_log(&window, 0, t(lang, "tools.log.cancelled"));
        }
    });

    let weak = window.as_weak();
    window.on_request_clear_tools_log(move || {
        if let Some(window) = weak.upgrade() {
            window.set_tools_logs(ModelRc::new(VecModel::<ToolLogItem>::default()));
        }
    });

    let weak = window.as_weak();
    let state_tool_thumbs = state.clone();
    let scheduler_tool_thumbs = scheduler.clone();
    window.on_request_tool_thumbnails_visible(move |first, count| {
        let mut app = state_tool_thumbs.borrow_mut();
        let first_visible = first.max(0) as u32;
        let visible_count = count.max(0) as u32;
        if let Some(window) = weak.upgrade() {
            app.tools.last_tool_thumbnail_scroll_y = window.get_tool_thumbnail_scroll_y();
        }
        app.tools.last_tool_thumbnail_visible = Some((first_visible, visible_count));
        super::super::ui::request_visible_tool_thumbnails(
            &mut app,
            &scheduler_tool_thumbs,
            first_visible,
            visible_count,
        );
    });

    let weak = window.as_weak();
    let state_merge_add = state.clone();
    let dialogs_merge_add = dialogs.clone();
    window.on_request_merge_add_files(move || {
        let picked = dialogs_merge_add.pick_multiple_files();
        if !picked.is_empty() {
            let mut app = state_merge_add.borrow_mut();
            app.tools.tools_merge_files.extend(picked);
            if let Some(window) = weak.upgrade() {
                refresh_merge_files(&window, &mut app);
                window.set_tools_error(SharedString::new());
            }
        }
    });

    let weak = window.as_weak();
    window.on_request_merge_select_file(move |idx| {
        if let Some(window) = weak.upgrade() {
            window.set_selected_merge_index(idx);
        }
    });

    let weak = window.as_weak();
    let state_move_up = state.clone();
    window.on_request_merge_move_up(move |idx| {
        if idx > 0 {
            let idx = idx as usize;
            let mut app = state_move_up.borrow_mut();
            if idx < app.tools.tools_merge_files.len() {
                app.tools.tools_merge_files.swap(idx, idx - 1);
                if let Some(window) = weak.upgrade() {
                    refresh_merge_files(&window, &mut app);
                    window.set_selected_merge_index((idx - 1) as i32);
                }
            }
        }
    });

    let weak = window.as_weak();
    let state_move_down = state.clone();
    window.on_request_merge_move_down(move |idx| {
        if idx >= 0 {
            let idx = idx as usize;
            let mut app = state_move_down.borrow_mut();
            if idx + 1 < app.tools.tools_merge_files.len() {
                app.tools.tools_merge_files.swap(idx, idx + 1);
                if let Some(window) = weak.upgrade() {
                    refresh_merge_files(&window, &mut app);
                    window.set_selected_merge_index((idx + 1) as i32);
                }
            }
        }
    });

    let weak = window.as_weak();
    let state_remove = state.clone();
    window.on_request_merge_remove_file(move |idx| {
        if idx >= 0 {
            let idx = idx as usize;
            let mut app = state_remove.borrow_mut();
            if idx < app.tools.tools_merge_files.len() {
                app.tools.tools_merge_files.remove(idx);
                let new_selected = if app.tools.tools_merge_files.is_empty() {
                    -1
                } else if idx >= app.tools.tools_merge_files.len() {
                    (app.tools.tools_merge_files.len() - 1) as i32
                } else {
                    idx as i32
                };
                if let Some(window) = weak.upgrade() {
                    refresh_merge_files(&window, &mut app);
                    window.set_selected_merge_index(new_selected);
                }
            }
        }
    });

    let weak = window.as_weak();
    let state_clear = state.clone();
    window.on_request_merge_clear(move || {
        let mut app = state_clear.borrow_mut();
        app.tools.tools_merge_files.clear();
        if let Some(window) = weak.upgrade() {
            refresh_merge_files(&window, &mut app);
            window.set_selected_merge_index(-1);
        }
    });

    let weak = window.as_weak();
    let state_merge_exec = state.clone();
    let dialogs_merge_exec = dialogs.clone();
    window.on_request_merge_execute(move || {
        let files = state_merge_exec.borrow().tools.tools_merge_files.clone();
        let language = state_merge_exec.borrow().preferences.language.resolve();
        if files.len() < 2 {
            if let Some(window) = weak.upgrade() {
                window.set_tools_error(SharedString::from(barepdf_i18n::t(
                    language,
                    "tools.error.no_files",
                )));
            }
            return;
        }

        let Some(output_path) = dialogs_merge_exec.save_file("merged.pdf") else {
            return;
        };

        if let Some(window) = weak.upgrade() {
            queue_tool_operation(
                ToolOperation::Merge {
                    inputs: files,
                    output: output_path,
                },
                &state_merge_exec,
                &window,
            );
        }
    });

    let weak = window.as_weak();
    let state_split_exec = state.clone();
    let dialogs_split_exec = dialogs.clone();
    window.on_request_split_execute(move |range_str, mode| {
        let source_path = {
            let app = state_split_exec.borrow();
            let lang = app.preferences.language.resolve();
            let Some(source) = current_tool_source(&app) else {
                if let Some(window) = weak.upgrade() {
                    window.set_tools_error(SharedString::from(barepdf_i18n::t(
                        lang,
                        "tools.error.no_files",
                    )));
                }
                return;
            };
            let _ = lang;
            source
        };

        if mode == 0 {
            let default_name = format!(
                "{}_extracted.pdf",
                source_path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "document".to_string())
            );
            let Some(output_path) = dialogs_split_exec.save_file(&default_name) else {
                return;
            };

            if let Some(window) = weak.upgrade() {
                set_tool_source(&mut state_split_exec.borrow_mut(), source_path.clone());
                queue_tool_operation(
                    ToolOperation::Extract {
                        source: source_path,
                        range: range_str.to_string(),
                        output: output_path,
                    },
                    &state_split_exec,
                    &window,
                );
            }
        } else {
            let Some(output_dir) = dialogs_split_exec.pick_directory() else {
                return;
            };

            let base_name = source_path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "document".to_string());

            if let Some(window) = weak.upgrade() {
                set_tool_source(&mut state_split_exec.borrow_mut(), source_path.clone());
                queue_tool_operation(
                    ToolOperation::SplitAll {
                        source: source_path,
                        output_parent: output_dir,
                        base_name,
                    },
                    &state_split_exec,
                    &window,
                );
            }
        }
    });

    let weak = window.as_weak();
    let state_del_exec = state.clone();
    let dialogs_del_exec = dialogs.clone();
    window.on_request_delete_pages_execute(move |range_str| {
        let source_path = {
            let app = state_del_exec.borrow();
            let lang = app.preferences.language.resolve();
            let Some(source) = current_tool_source(&app) else {
                if let Some(window) = weak.upgrade() {
                    window.set_tools_error(SharedString::from(barepdf_i18n::t(
                        lang,
                        "tools.error.no_files",
                    )));
                }
                return;
            };
            source
        };

        let default_name = format!(
            "{}_modified.pdf",
            source_path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "document".to_string())
        );
        let Some(output_path) = dialogs_del_exec.save_file(&default_name) else {
            return;
        };

        if let Some(window) = weak.upgrade() {
            set_tool_source(&mut state_del_exec.borrow_mut(), source_path.clone());
            queue_tool_operation(
                ToolOperation::Delete {
                    source: source_path,
                    range: range_str.to_string(),
                    output: output_path,
                },
                &state_del_exec,
                &window,
            );
        }
    });

    let weak = window.as_weak();
    let state_rot_exec = state.clone();
    let dialogs_rot_exec = dialogs.clone();
    window.on_request_rotate_pages_execute(move |range_str, rot_val| {
        let source_path = {
            let app = state_rot_exec.borrow();
            let lang = app.preferences.language.resolve();
            let Some(source) = current_tool_source(&app) else {
                if let Some(window) = weak.upgrade() {
                    window.set_tools_error(SharedString::from(barepdf_i18n::t(
                        lang,
                        "tools.error.no_files",
                    )));
                }
                return;
            };
            source
        };

        let target_rot = match rot_val {
            1 => Rotation::Degrees90,
            2 => Rotation::Degrees180,
            3 => Rotation::Degrees270,
            _ => Rotation::Degrees90,
        };

        let default_name = format!(
            "{}_rotated.pdf",
            source_path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "document".to_string())
        );
        let Some(output_path) = dialogs_rot_exec.save_file(&default_name) else {
            return;
        };

        if let Some(window) = weak.upgrade() {
            set_tool_source(&mut state_rot_exec.borrow_mut(), source_path.clone());
            queue_tool_operation(
                ToolOperation::Rotate {
                    source: source_path,
                    range: range_str.to_string(),
                    rotation: target_rot,
                    output: output_path,
                },
                &state_rot_exec,
                &window,
            );
        }
    });

    let weak = window.as_weak();
    window.on_request_crop_preset(move |preset| {
        if let Some(window) = weak.upgrade() {
            apply_crop_preset_margins(&window, preset);
            window.set_tools_error(SharedString::new());
        }
    });

    let weak = window.as_weak();
    window.on_request_crop_unit_changed(move |is_px| {
        if let Some(window) = weak.upgrade() {
            window.set_crop_unit_px(is_px);
            window.set_crop_left_input(SharedString::from(format_margin_value(
                window.get_crop_left_pt(),
                is_px,
            )));
            window.set_crop_right_input(SharedString::from(format_margin_value(
                window.get_crop_right_pt(),
                is_px,
            )));
            window.set_crop_top_input(SharedString::from(format_margin_value(
                window.get_crop_top_pt(),
                is_px,
            )));
            window.set_crop_bottom_input(SharedString::from(format_margin_value(
                window.get_crop_bottom_pt(),
                is_px,
            )));
        }
    });

    let weak = window.as_weak();
    window.on_request_crop_margins_pt_changed(move |left_pt, right_pt, top_pt, bottom_pt| {
        if let Some(window) = weak.upgrade() {
            let sanitize = |v: f32| if v.is_finite() { v.max(0.0) } else { 0.0 };
            window.set_crop_left_pt(sanitize(left_pt));
            window.set_crop_right_pt(sanitize(right_pt));
            window.set_crop_top_pt(sanitize(top_pt));
            window.set_crop_bottom_pt(sanitize(bottom_pt));
            window.set_tools_error(SharedString::new());
        }
    });

    let weak = window.as_weak();
    let state_crop_preview = state.clone();
    let scheduler_crop_preview = scheduler.clone();
    window.on_request_crop_preview_page(move |page_idx| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let mut app = state_crop_preview.borrow_mut();
        let total = app.page_count();
        if total == 0 {
            window.set_crop_preview_page_index(0);
            reset_crop_preview(&mut app, &window);
            return;
        }
        let target = page_idx.max(0).min((total - 1) as i32) as u32;
        update_crop_preview_page_dimensions(&window, &app, target);
        request_crop_preview_render(&mut app, &scheduler_crop_preview, &window, target);
        match app.tools.tool_thumbnail_window {
            Some((start, end)) if (start..=end).contains(&target) => {}
            Some(_) => {
                if let Some(doc_id) = app.application.ready_document().map(|doc| doc.id()) {
                    queue_thumbnail_render(&mut app, &scheduler_crop_preview, doc_id, target);
                }
            }
            None => {
                super::super::ui::request_visible_tool_thumbnails(
                    &mut app,
                    &scheduler_crop_preview,
                    target,
                    1,
                );
            }
        }
    });

    let weak = window.as_weak();
    let state_crop_exec = state.clone();
    let dialogs_crop_exec = dialogs.clone();
    window.on_request_crop_pages_execute(
        move |range_str, left_str, bottom_str, right_str, top_str| {
            let (source_path, page_count, page_dimensions, fallback_dimensions, lang) = {
                let app = state_crop_exec.borrow();
                let lang = app.preferences.language.resolve();
                let Some(source) = current_tool_source(&app) else {
                    if let Some(window) = weak.upgrade() {
                        window.set_tools_error(SharedString::from(t(lang, "tools.error.no_files")));
                    }
                    return;
                };
                (
                    source,
                    app.page_count(),
                    app.page_dimensions.clone(),
                    app.first_page_dimensions,
                    lang,
                )
            };

            let margins = (
                parse_crop_margin(&left_str),
                parse_crop_margin(&bottom_str),
                parse_crop_margin(&right_str),
                parse_crop_margin(&top_str),
            );
            let Ok((ml, mb, mr, mt)) = (match margins {
                (Ok(l), Ok(b), Ok(r), Ok(t)) => Ok((l, b, r, t)),
                (Err(e), _, _, _) | (_, Err(e), _, _) | (_, _, Err(e), _) | (_, _, _, Err(e)) => {
                    Err(e)
                }
            }) else {
                if let Some(window) = weak.upgrade() {
                    window
                        .set_tools_error(SharedString::from(t(lang, "tools.error.invalid_range")));
                }
                return;
            };

            let crops = match compute_crop_boxes(
                &range_str,
                (ml, mb, mr, mt),
                &page_dimensions,
                fallback_dimensions,
                page_count,
            ) {
                Ok(crops) => crops,
                Err(error_key) => {
                    if let Some(window) = weak.upgrade() {
                        window.set_tools_error(SharedString::from(t(lang, error_key)));
                    }
                    return;
                }
            };

            let default_name = format!(
                "{}_cropped.pdf",
                source_path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "document".to_string())
            );
            let Some(output_path) = dialogs_crop_exec.save_file(&default_name) else {
                return;
            };

            if let Some(window) = weak.upgrade() {
                set_tool_source(&mut state_crop_exec.borrow_mut(), source_path.clone());
                queue_tool_operation(
                    ToolOperation::Crop {
                        source: source_path,
                        crops,
                        output: output_path,
                    },
                    &state_crop_exec,
                    &window,
                );
            }
        },
    );

    let weak = window.as_weak();
    window.on_request_reorder_move(move |from, to| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        if from < 0 || to < 0 || from == to {
            return;
        }
        let model = window.get_reorder_items();
        let len = model.row_count();
        let (from_idx, to_idx) = (from as usize, to as usize);
        if from_idx >= len || to_idx >= len {
            return;
        }
        let mut items = Vec::with_capacity(len);
        for idx in 0..len {
            if let Some(item) = model.row_data(idx) {
                items.push(item);
            }
        }
        if items.len() != len {
            return;
        }
        let moved = items.remove(from_idx);
        items.insert(to_idx, moved);
        let sequence = format_reorder_sequence(&items);
        window.set_reorder_items(ModelRc::new(VecModel::from(items)));
        window.set_selected_reorder_index(to_idx as i32);
        window.set_reorder_sequence_input(SharedString::from(sequence));
        window.set_tools_error(SharedString::new());
    });

    let weak = window.as_weak();
    let state_reorder_reset = state.clone();
    window.on_request_reorder_reset(move || {
        if let Some(window) = weak.upgrade() {
            reset_reorder_model(&window, &mut state_reorder_reset.borrow_mut());
            window.set_tools_error(SharedString::new());
        }
    });

    let weak = window.as_weak();
    let state_reorder_exec = state.clone();
    let dialogs_reorder_exec = dialogs.clone();
    window.on_request_reorder_pages_execute(move |order_str| {
        let (source_path, page_count) = {
            let app = state_reorder_exec.borrow();
            let lang = app.preferences.language.resolve();
            let Some(source) = current_tool_source(&app) else {
                if let Some(window) = weak.upgrade() {
                    window.set_tools_error(SharedString::from(barepdf_i18n::t(
                        lang,
                        "tools.error.no_files",
                    )));
                }
                return;
            };
            (source, app.page_count())
        };

        let trimmed = order_str.trim();
        let parsed_indices: Result<Vec<u32>, _> = trimmed
            .split([',', ' '])
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().parse::<u32>())
            .collect();

        let Ok(indices) = parsed_indices else {
            if let Some(window) = weak.upgrade() {
                window.set_tools_error(SharedString::from(
                    "Invalid page order. Enter comma-separated page numbers.",
                ));
            }
            return;
        };

        if indices.len() != page_count as usize {
            if let Some(window) = weak.upgrade() {
                window.set_tools_error(SharedString::from(format!(
                    "Order must contain exactly {} pages (found {}).",
                    page_count,
                    indices.len()
                )));
            }
            return;
        }

        let mut seen = std::collections::HashSet::new();
        let mut new_order = Vec::with_capacity(indices.len());
        for &idx in &indices {
            if idx < 1 || idx > page_count || !seen.insert(idx) {
                if let Some(window) = weak.upgrade() {
                    window.set_tools_error(SharedString::from(
                        "Order contains invalid or duplicate page numbers.",
                    ));
                }
                return;
            }
            new_order.push(barepdf_core::PageIndex::from_raw(idx - 1));
        }

        let default_name = format!(
            "{}_reordered.pdf",
            source_path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "document".to_string())
        );
        let Some(output_path) = dialogs_reorder_exec.save_file(&default_name) else {
            return;
        };

        if let Some(window) = weak.upgrade() {
            set_tool_source(&mut state_reorder_exec.borrow_mut(), source_path.clone());
            queue_tool_operation(
                ToolOperation::Reorder {
                    source: source_path,
                    new_order,
                    output: output_path,
                },
                &state_reorder_exec,
                &window,
            );
        }
    });

    let weak = window.as_weak();
    let state_reorder = state.clone();
    window.on_request_merge_reorder(move |from, to| {
        if from < 0 || to < 0 {
            return;
        }
        let mut app = state_reorder.borrow_mut();
        let (from, to) = (from as usize, to as usize);
        if from >= app.tools.tools_merge_files.len()
            || to >= app.tools.tools_merge_files.len()
            || from == to
        {
            return;
        }
        let moved = app.tools.tools_merge_files.remove(from);
        app.tools.tools_merge_files.insert(to, moved);
        if let Some(window) = weak.upgrade() {
            refresh_merge_files(&window, &mut app);
            window.set_selected_merge_index(to as i32);
        }
    });

    let weak = window.as_weak();
    let state_drop = state.clone();
    let scheduler_drop = scheduler.clone();
    window.on_request_tool_drop(move |transfer, tool_id| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let paths = transfer
            .plain_text()
            .ok()
            .map_or_else(Vec::new, |text| tool_drop_paths(text.as_str()));
        if paths.is_empty() {
            window.set_tools_error(SharedString::from(barepdf_i18n::t(
                window_language(&window),
                "tools.error.drop_pdf",
            )));
            return;
        }
        let mut app = state_drop.borrow_mut();
        if app.tools.active_tool_job.is_some() {
            window.set_tools_error(SharedString::from(barepdf_i18n::t(
                window_language(&window),
                "tools.error.busy",
            )));
            return;
        }
        match ToolKind::from_slint_id(tool_id) {
            ToolKind::Merge => {
                app.tools.tools_merge_files.extend(paths);
                refresh_merge_files(&window, &mut app);
                window.set_tools_error(SharedString::default());
            }
            ToolKind::SingleSource => {
                if let [source] = paths.as_slice() {
                    set_tool_source(&mut app, source.clone());
                    sync_crop_preview_after_source_change(&mut app, &scheduler_drop, &window);
                    refresh_compress_source_size(&window, &app);
                    window.set_compress_has_result(false);
                    window.set_tools_error(SharedString::default());
                } else {
                    window.set_tools_error(SharedString::from(barepdf_i18n::t(
                        window_language(&window),
                        "tools.error.single_source",
                    )));
                }
            }
        }
    });

    let weak = window.as_weak();
    let state_selection = state.clone();
    let scheduler_selection = scheduler.clone();
    window.on_request_select_page_range(move |page, _ctrl, shift| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let mut app = state_selection.borrow_mut();
        let page = u32::try_from(page).unwrap_or(0).saturating_add(1);
        let total = app.page_count();
        if page == 0 || page > total {
            return;
        }
        let existing = window.get_tools_page_range().to_string();
        let range = toggle_tool_page_selection(&existing, page, total, shift);
        window.set_tools_page_range(SharedString::from(range.clone()));
        app.tools.last_tools_page_range = range.clone();
        refresh_tool_thumbnails(&window, &mut app, &range);
        if window.get_current_tool() == 5 {
            let preview_idx = update_crop_preview_metrics(&window, &app, &range);
            request_crop_preview_render(&mut app, &scheduler_selection, &window, preview_idx);
        }
        app.wake_pump();
    });

    let weak = window.as_weak();
    let state_select_all = state.clone();
    let scheduler_select_all = scheduler.clone();
    window.on_request_select_all_tool_pages(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let mut app = state_select_all.borrow_mut();
        let count = app.page_count();
        if count > 0 {
            let range = if count == 1 {
                "1".to_string()
            } else {
                format!("1-{}", count)
            };
            window.set_tools_page_range(SharedString::from(range.clone()));
            app.tools.last_tools_page_range = range.clone();
            refresh_tool_thumbnails(&window, &mut app, &range);
            if window.get_current_tool() == 5 {
                let preview_idx = update_crop_preview_metrics(&window, &app, &range);
                request_crop_preview_render(&mut app, &scheduler_select_all, &window, preview_idx);
            }
            app.wake_pump();
        }
    });

    let weak = window.as_weak();
    let state_clear_pages = state.clone();
    let scheduler_clear_pages = scheduler.clone();
    window.on_request_clear_tool_pages(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let mut app = state_clear_pages.borrow_mut();
        window.set_tools_page_range(SharedString::default());
        app.tools.last_tools_page_range.clear();
        refresh_tool_thumbnails(&window, &mut app, "");
        if window.get_current_tool() == 5 {
            let preview_idx = update_crop_preview_metrics(&window, &app, "");
            request_crop_preview_render(&mut app, &scheduler_clear_pages, &window, preview_idx);
        }
        app.wake_pump();
    });

    let weak = window.as_weak();
    let state_convert = state.clone();
    let dialogs_convert = dialogs.clone();
    window.on_request_convert_execute(move |format, dpi, _quality, range| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let format = match format {
            0 => ConversionFormat::Text,
            1 => ConversionFormat::Markdown,
            2 => ConversionFormat::Png,
            3 => ConversionFormat::Jpeg,
            _ => {
                window.set_tools_error(SharedString::from(barepdf_i18n::t(
                    window_language(&window),
                    "tools.error.format",
                )));
                return;
            }
        };
        let dpi = match dpi {
            150 => ConversionDpi::Dpi150,
            300 => ConversionDpi::Dpi300,
            _ => {
                window.set_tools_error(SharedString::from(barepdf_i18n::t(
                    window_language(&window),
                    "tools.error.resolution",
                )));
                return;
            }
        };
        let source = {
            let app = state_convert.borrow();
            current_tool_source(&app)
        };
        let Some(source) = source else {
            window.set_tools_error(SharedString::from(barepdf_i18n::t(
                window_language(&window),
                "tools.error.source",
            )));
            return;
        };
        let Some(output_parent) = dialogs_convert.pick_directory() else {
            return;
        };
        set_tool_source(&mut state_convert.borrow_mut(), source.clone());
        queue_tool_operation(
            ToolOperation::Convert {
                source,
                output_parent,
                range: range.to_string(),
                format,
                dpi,
            },
            &state_convert,
            &window,
        );
    });

    let weak = window.as_weak();
    let state_compress_exec = state.clone();
    let dialogs_compress_exec = dialogs.clone();
    window.on_request_compress_execute(move |mode_idx| {
        let (source_path, lang) = {
            let app = state_compress_exec.borrow();
            let lang = app.preferences.language.resolve();
            let Some(source) = current_tool_source(&app) else {
                if let Some(window) = weak.upgrade() {
                    window.set_tools_error(SharedString::from(t(lang, "tools.error.no_files")));
                }
                return;
            };
            (source, lang)
        };
        let _ = lang;

        let mode = CompressionMode::from_slint_index(mode_idx).unwrap_or(CompressionMode::Balanced);
        let default_name = format!(
            "{}_compressed.pdf",
            source_path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "document".to_string())
        );
        let Some(output_path) = dialogs_compress_exec.save_file(&default_name) else {
            return;
        };

        if let Some(window) = weak.upgrade() {
            window.set_compress_has_result(false);
            window.set_compress_unchanged(false);
            set_tool_source(&mut state_compress_exec.borrow_mut(), source_path.clone());
            queue_tool_operation(
                ToolOperation::Compress {
                    source: source_path,
                    mode,
                    output: output_path,
                },
                &state_compress_exec,
                &window,
            );
        }
    });

    let weak = window.as_weak();
    let state_open_compressed = state.clone();
    let scheduler_open_compressed = scheduler.clone();
    window.on_request_open_compressed_file(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let raw_path = window.get_compress_output_path().to_string();
        if raw_path.is_empty() {
            return;
        }
        let path = PathBuf::from(raw_path);
        if !path.is_file() {
            return;
        }
        {
            let mut app = state_open_compressed.borrow_mut();
            app.tools.tool_thumbnail_window = None;
            app.tools.last_tool_thumbnail_visible = None;
            reset_crop_preview(&mut app, &window);
        }
        window.set_tools_open(false);
        window.set_current_tool(0);
        begin_open(
            path,
            None,
            &state_open_compressed,
            &scheduler_open_compressed,
            &window,
        );
    });

    let weak = window.as_weak();
    let state_password = state.clone();
    window.on_request_submit_tool_password(move |password| {
        let Ok(mut password) = consume_ui_password(password) else {
            if let Some(window) = weak.upgrade() {
                clear_tool_password_ui(&window);
                window.set_tool_password_error(SharedString::from(barepdf_i18n::t(
                    window_language(&window),
                    "password.error.too_long",
                )));
            }
            return;
        };
        let Some(window) = weak.upgrade() else {
            password.clear();
            return;
        };
        clear_tool_password_ui(&window);
        let result = {
            let app = state_password.borrow();
            let Some(active) = app.tools.active_tool_job.as_ref() else {
                password.clear();
                return;
            };
            let Some(source) = app
                .tools
                .tool_password_source
                .clone()
                .or_else(|| app.tools.tools_source_path.clone())
            else {
                password.clear();
                return;
            };
            let Some(worker) = app.tools.tool_worker.as_ref() else {
                password.clear();
                return;
            };
            worker.provide_password(active.key, source, password)
        };
        match result {
            Ok(()) => {
                window.set_tool_password_error(SharedString::default());
                window.set_tool_password_prompt_open(false);
                state_password.borrow_mut().wake_pump();
            }
            Err(error) => window.set_tool_password_error(SharedString::from(error.to_string())),
        }
    });

    let weak = window.as_weak();
    let state_cancel_password = state.clone();
    window.on_request_cancel_tool_password(move || {
        if let Some(window) = weak.upgrade() {
            clear_tool_password_ui(&window);
            window.set_tool_password_error(SharedString::default());
            cancel_active_tool(&state_cancel_password, &window);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{
        compute_crop_boxes, format_byte_size, format_margin_value, format_reorder_sequence,
        handle_tool_event, pt_to_px, push_bounded_log, px_to_pt, TOOL_LOG_LIMIT,
    };
    use crate::infrastructure::{ToolEvent, ToolJobKey, ToolOperation, ToolOutcome, ToolWorker};
    use crate::presentation::state::{ActiveToolJob, AppState};
    use barepdf_core::{
        PageCount, PageIndex, PageTextGeometry, PdfError, RawBitmap, Rotation, UserPreferences,
    };
    use barepdf_pdf::{OutlineNode, PdfBackend, PdfDocument, PdfOperationStage, TextSpan};
    use barepdf_render::RenderScheduler;
    use barepdf_ui::{AppWindow, ThumbnailItem, ToolLogItem};
    use slint::{Model, SharedString};
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;

    struct MockPdfDoc;
    impl PdfDocument for MockPdfDoc {
        fn page_count(&self) -> Result<PageCount, PdfError> {
            Ok(PageCount::ONE)
        }
        fn page_dimensions(&self, _page_index: PageIndex) -> Result<(f32, f32), PdfError> {
            Ok((612.0, 792.0))
        }
        fn render_page(
            &self,
            _page_index: PageIndex,
            _target_width: u32,
            _target_height: u32,
            _rotation: Rotation,
        ) -> Result<RawBitmap, PdfError> {
            RawBitmap::new(1, 1, vec![0, 0, 0, 255])
                .map_err(|e| PdfError::InvalidPdfReason(e.to_string()))
        }
        fn extract_text(&self, _page_index: PageIndex) -> Result<String, PdfError> {
            Ok(String::new())
        }
        fn extract_text_spans(&self, _page_index: PageIndex) -> Result<Vec<TextSpan>, PdfError> {
            Ok(Vec::new())
        }
        fn get_page_text_geometry(
            &self,
            page_index: PageIndex,
        ) -> Result<PageTextGeometry, PdfError> {
            Ok(PageTextGeometry {
                page_index,
                glyphs: Vec::new(),
                links: Vec::new(),
            })
        }
        fn get_outline(&self) -> Result<Vec<OutlineNode>, PdfError> {
            Ok(Vec::new())
        }
    }

    struct MockBackend;
    impl PdfBackend for MockBackend {
        fn open_path(
            &self,
            _path: &Path,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            Ok(Box::new(MockPdfDoc))
        }
        fn open_bytes(
            &self,
            _bytes: Vec<u8>,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            Ok(Box::new(MockPdfDoc))
        }
    }

    #[test]
    fn format_byte_size_formats_bytes_kb_and_mb() {
        assert_eq!(format_byte_size(512), "512 B");
        assert_eq!(format_byte_size(1_536), "1.5 KB");
        assert_eq!(format_byte_size(2 * 1024 * 1024), "2.00 MB");
    }

    #[test]
    fn compute_crop_boxes_converts_margins_against_page_dimensions() {
        let dims = vec![(612.0, 792.0), (595.0, 842.0)];
        let crops = compute_crop_boxes("", (18.0, 36.0, 18.0, 36.0), &dims, (612.0, 792.0), 2)
            .expect("valid margins produce crop boxes");
        assert_eq!(crops.len(), 2);
        assert_eq!(crops[0].left, 18.0);
        assert_eq!(crops[0].bottom, 36.0);
        assert_eq!(crops[0].right, 594.0);
        assert_eq!(crops[0].top, 756.0);
        assert_eq!(crops[1].right, 577.0);
        assert_eq!(crops[1].top, 806.0);

        assert!(
            compute_crop_boxes("1", (400.0, 36.0, 300.0, 36.0), &dims, (612.0, 792.0), 2).is_err()
        );
    }

    #[test]
    fn crop_pt_px_round_trip_and_formatting_are_exact() {
        assert!((pt_to_px(72.0) - 96.0).abs() < 1e-4);
        assert!((pt_to_px(36.0) - 48.0).abs() < 1e-4);
        assert!((px_to_pt(48.0) - 36.0).abs() < 1e-4);
        assert!((px_to_pt(24.0) - 18.0).abs() < 1e-4);
        assert_eq!(format_margin_value(36.0, false), "36");
        assert_eq!(format_margin_value(36.0, true), "48");
        assert_eq!(format_margin_value(18.0, true), "24");
    }

    #[test]
    fn tool_log_ring_buffer_caps_at_500_entries() {
        let mut entries = Vec::new();
        for idx in 0..(TOOL_LOG_LIMIT + 45) {
            push_bounded_log(
                &mut entries,
                ToolLogItem {
                    timestamp: SharedString::from("00:00:00"),
                    level: 0,
                    message: SharedString::from(format!("line-{idx}")),
                },
            );
        }
        assert_eq!(entries.len(), TOOL_LOG_LIMIT);
        assert_eq!(entries.first().map(|e| e.message.as_str()), Some("line-45"));
        assert_eq!(entries.last().map(|e| e.message.as_str()), Some("line-544"));
    }

    #[test]
    fn tool_event_progress_updates_modal_and_background_completion_preserves_tab() {
        crate::presentation::test_support::run_on_ui_thread(|| {
            let window = AppWindow::new().expect("headless AppWindow constructs");
            let scheduler = Rc::new(RenderScheduler::spawn(
                MockBackend,
                barepdf_core::MemoryBudget::new(1024 * 1024),
            ));
            let state = Rc::new(RefCell::new(AppState::new(UserPreferences::default())));

            let key = {
                let mut app = state.borrow_mut();
                let worker = ToolWorker::spawn().expect("tool worker constructs");
                let key = ToolJobKey::new(1, app.generation, app.tools.tool_source_token);
                let cancel = worker
                    .submit(crate::infrastructure::ToolRequest::new(
                        key,
                        ToolOperation::Test,
                    ))
                    .expect("test op submits");
                app.tools.active_tool_job = Some(ActiveToolJob {
                    key,
                    cancellation: cancel,
                });
                app.tools.tool_worker = Some(worker);
                app.tools.tool_thumbnail_window = Some((0, 4));
                key
            };

            window.set_tools_running_in_background(true);
            handle_tool_event(
                ToolEvent::Progress {
                    key,
                    stage: PdfOperationStage::ProcessingPage,
                    current: 2,
                    total: 4,
                    detail: "Page 2".to_owned(),
                },
                &window,
                &state,
                &scheduler,
            );

            assert!((window.get_tools_progress() - 0.5).abs() < 1e-4);
            assert!(window.get_toast_visible());
            assert!(window.get_toast_show_progress());
            assert!((window.get_toast_progress() - 0.5).abs() < 1e-4);
            assert_eq!(window.get_tools_logs().row_count(), 1);

            handle_tool_event(
                ToolEvent::Completed {
                    key,
                    outcome: ToolOutcome::Pdf {
                        output: PathBuf::from("merged-bg.pdf"),
                    },
                },
                &window,
                &state,
                &scheduler,
            );
            assert!(!window.get_tools_working());
            assert!(!window.get_tools_running_in_background());
            assert_eq!(state.borrow().tools.tool_thumbnail_window, None);
            assert_eq!(state.borrow().application.tabs.tabs().len(), 0);
            assert_eq!(
                window.get_tools_background_output_path().as_str(),
                "merged-bg.pdf"
            );
            assert!(window.get_toast_visible());
            assert!(!window.get_toast_show_progress());
            assert!(window.get_toast_action_enabled());

            let _ = scheduler.shutdown();
        });
    }

    #[test]
    fn format_reorder_sequence_builds_one_based_sequence() {
        let items = vec![
            ThumbnailItem {
                page_index: 2,
                ..Default::default()
            },
            ThumbnailItem {
                page_index: 0,
                ..Default::default()
            },
            ThumbnailItem {
                page_index: 1,
                ..Default::default()
            },
        ];
        assert_eq!(format_reorder_sequence(&items), "3, 1, 2");
    }
}
