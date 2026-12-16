use crate::infrastructure::PdfOperationStage;
use crate::infrastructure::{ToolEvent, ToolOutcome};
use barepdf_i18n::{t, ResolvedLanguage};
use barepdf_render::RenderScheduler;
use barepdf_ui::{AppWindow, ToolLogItem};
use slint::{Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use super::crop_reorder::format_byte_size;
use super::{clear_tool_password_ui, window_language};
use crate::presentation::models::refresh_thumbnail_model;
use crate::presentation::state::AppState;
use crate::presentation::ui::{begin_open, show_banner};

pub(super) const TOOL_LOG_LIMIT: usize = 500;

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

pub(super) fn push_bounded_log(entries: &mut Vec<ToolLogItem>, item: ToolLogItem) {
    entries.push(item);
    if entries.len() > TOOL_LOG_LIMIT {
        let excess = entries.len() - TOOL_LOG_LIMIT;
        entries.drain(0..excess);
    }
}

pub(super) fn append_tool_log(window: &AppWindow, level: i32, message: impl Into<String>) {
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

pub(super) fn show_background_tool_progress_toast(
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
