mod crop_reorder;
mod events;
mod i18n;
#[cfg(test)]
mod tests;

pub(crate) use events::handle_tool_event;
pub(crate) use i18n::sync_tools_i18n;

use crate::application::ToolControllerError;
use crate::infrastructure::platform::{open_url, PlatformFileDialogs};
use crate::infrastructure::{ConversionDpi, ConversionFormat, ToolJobKey, ToolOperation};
use barepdf_core::{page_range::PageRangeSelection, CompressionMode, PageCount, Rotation};
use barepdf_i18n::{t, LanguageExt as _, ResolvedLanguage};
use barepdf_render::{RenderKind, RenderScheduler};
use barepdf_ui::{AppWindow, ToolLogItem, ToolsState};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use super::super::models::{refresh_thumbnail_model, refresh_tool_thumbnails};
use super::super::state::AppState;
use super::super::ui::{
    begin_open, queue_thumbnail_render, request_crop_preview_render, reset_crop_preview,
    sync_crop_preview_after_source_change, update_crop_preview_metrics,
    update_crop_preview_page_dimensions,
};
use super::{clear_tool_password_ui, consume_ui_password, window_language, ToolKind};
use crop_reorder::{
    apply_crop_preset_margins, compute_crop_boxes, format_margin_value, format_reorder_sequence,
    initialize_tool_panel, margins_to_points, parse_crop_margin, refresh_compress_source_size,
    reset_reorder_model,
};
use events::{append_tool_log, show_background_tool_progress_toast};

pub(crate) fn refresh_merge_files(window: &AppWindow, app: &mut AppState) {
    let files = app
        .tools
        .tools_merge_files
        .iter()
        .map(|path| {
            path.file_name().map_or_else(
                || SharedString::from(path.display().to_string()),
                |name| SharedString::from(name.to_string_lossy().as_ref()),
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
    PageRangeSelection::parse(input, page_count).map_or_else(
        |_| Vec::new(),
        |pages| pages.into_iter().map(|page| page.get() + 1).collect(),
    )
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
    ToolJobKey::new(id, app.generation.get(), app.tools.tool_source_token)
}

fn queue_tool_operation(
    operation: ToolOperation,
    state: &Rc<RefCell<AppState>>,
    window: &AppWindow,
) {
    let result = (|| -> Result<ResolvedLanguage, String> {
        let mut app = state.borrow_mut();
        let language = app.preferences.language.resolve();
        if app.tool_controller.is_busy() {
            Err(barepdf_i18n::t(language, "tools.error.busy").to_owned())
        } else {
            let key = next_tool_job_key(&mut app);
            app.tool_controller
                .submit(key, operation)
                .map_err(|err| match err {
                    ToolControllerError::Busy => {
                        barepdf_i18n::t(language, "tools.error.busy").to_owned()
                    }
                    other => crate::infrastructure::format_error_with_source(&other),
                })?;
            app.tools.tool_password_source = None;
            app.wake_pump();
            Ok(language)
        }
    })();
    match result {
        Ok(language) => {
            let tools = window.global::<ToolsState>();
            tools.set_tools_error(SharedString::default());
            tools.set_tools_working(true);
            tools.set_tools_progress(0.0);
            tools.set_tools_progress_status(SharedString::from(t(
                language,
                "tools.log.stage.preparing",
            )));
            tools.set_tools_running_in_background(false);
            tools.set_tools_background_output_path(SharedString::default());
            append_tool_log(window, 0, t(language, "tools.log.started"));
        }
        Err(error) => window
            .global::<ToolsState>()
            .set_tools_error(SharedString::from(error)),
    }
}

fn cancel_active_tool(state: &Rc<RefCell<AppState>>, window: &AppWindow) {
    let mut app = state.borrow_mut();
    if !app.tool_controller.cancel() {
        return;
    }
    clear_tool_password_ui(window);
    window.set_tool_password_prompt_open(false);
    app.tools.tool_password_source = None;
    window.global::<ToolsState>().set_tools_working(false);
    app.wake_pump();
}

fn file_stem_or_default(path: &std::path::Path) -> std::borrow::Cow<'_, str> {
    path.file_stem().map_or(
        std::borrow::Cow::Borrowed("document"),
        std::ffi::OsStr::to_string_lossy,
    )
}

pub(super) fn connect_tools_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
    dialogs: &Arc<PlatformFileDialogs>,
) {
    sync_tools_i18n(window, window_language(window));
    connect_tool_shell_callbacks(window, state, scheduler);
    connect_merge_callbacks(window, state, dialogs);
    connect_split_delete_rotate_callbacks(window, state, dialogs);
    connect_crop_callbacks(window, state, scheduler, dialogs);
    connect_reorder_callbacks(window, state, dialogs);
    connect_drop_and_selection_callbacks(window, state, scheduler);
    connect_convert_and_compress_callbacks(window, state, scheduler, dialogs);
    connect_tool_password_callbacks(window, state);
}

fn connect_tool_shell_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
) {
    connect_tool_visibility_callbacks(window, state, scheduler);
    connect_tool_lifecycle_callbacks(window, state, scheduler);
}

fn connect_tool_visibility_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
) {
    window.on_request_open_url(move |url| {
        if super::navigation::is_safe_external_link_url(url.as_str()) {
            if let Err(error) = open_url(url.as_str()) {
                tracing::warn!(error = %error, "Failed to open external URL from tools");
            }
        }
    });

    let weak = window.as_weak();
    let state_hide = state.clone();
    window.on_request_hide_tools_to_background(move || {
        if let Some(window) = weak.upgrade() {
            let (lang, is_busy) = {
                let mut app = state_hide.borrow_mut();
                app.tools.tool_thumbnail_window = None;
                app.tools.last_tool_thumbnail_visible = None;
                reset_crop_preview(&mut app, &window);
                (
                    app.preferences.language.resolve(),
                    app.tool_controller.is_busy(),
                )
            };
            let tools = window.global::<ToolsState>();
            tools.set_tools_open(false);
            if is_busy {
                tools.set_tools_running_in_background(true);
                let status = tools.get_tools_progress_status().to_string();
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
                    tools.get_tools_progress(),
                );
            }
            refresh_thumbnail_model(&mut state_hide.borrow_mut(), &window);
        }
    });

    let weak = window.as_weak();
    let state_toggle_tools = state.clone();
    let scheduler_toggle_tools = scheduler.clone();
    window.on_request_toggle_tools(move || {
        if let Some(window) = weak.upgrade() {
            let tools = window.global::<ToolsState>();
            let next_open = !tools.get_tools_open();
            if next_open {
                let mut app = state_toggle_tools.borrow_mut();
                if app.tool_controller.is_busy() {
                    tools.set_tools_running_in_background(false);
                    window.set_toast_visible(false);
                    tools.set_tools_open(true);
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
                        let preview_idx =
                            u32::try_from(window.get_crop_preview_page_index().max(0)).unwrap_or(0);
                        request_crop_preview_render(
                            &mut app,
                            &scheduler_toggle_tools,
                            &window,
                            preview_idx,
                        );
                    }
                } else {
                    tools.set_tools_background_output_path(SharedString::default());
                    tools.set_tools_progress(0.0);
                    tools.set_tools_progress_status(SharedString::default());
                    tools.set_tools_open(true);
                    initialize_tool_panel(&window, &mut app, &scheduler_toggle_tools, 0);
                }
            } else if tools.get_tools_working() {
                window.invoke_request_hide_tools_to_background();
            } else {
                window.invoke_request_close_tools();
            }
        }
    });
}

fn connect_tool_lifecycle_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
) {
    let weak = window.as_weak();
    let state_open_tool = state.clone();
    let scheduler_open_tool = scheduler.clone();
    window.on_request_open_tool(move |tool_id| {
        if let Some(window) = weak.upgrade() {
            let mut app = state_open_tool.borrow_mut();
            if !app.tool_controller.is_busy() {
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
            let tools = window.global::<ToolsState>();
            tools.set_tools_open(false);
            window.set_current_tool(0);
            tools.set_tools_error(SharedString::new());
            tools.set_tools_working(false);
            tools.set_tools_running_in_background(false);
            tools.set_tools_progress(0.0);
            tools.set_tools_progress_status(SharedString::default());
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
            let tools = window.global::<ToolsState>();
            tools.set_tools_running_in_background(false);
            tools.set_tools_progress(0.0);
            tools.set_tools_progress_status(SharedString::from(t(lang, "tools.log.cancelled")));
            window.set_toast_visible(false);
            append_tool_log(&window, 0, t(lang, "tools.log.cancelled"));
        }
    });

    let weak = window.as_weak();
    window.on_request_clear_tools_log(move || {
        if let Some(window) = weak.upgrade() {
            window
                .global::<ToolsState>()
                .set_tools_logs(ModelRc::new(VecModel::<ToolLogItem>::default()));
        }
    });

    let weak = window.as_weak();
    let state_tool_thumbs = state.clone();
    let scheduler_tool_thumbs = scheduler.clone();
    window.on_request_tool_thumbnails_visible(move |first, count| {
        let mut app = state_tool_thumbs.borrow_mut();
        let first_visible = u32::try_from(first.max(0)).unwrap_or(0);
        let visible_count = u32::try_from(count.max(0)).unwrap_or(0);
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
}

fn connect_merge_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    dialogs: &Arc<PlatformFileDialogs>,
) {
    connect_merge_list_callbacks(window, state, dialogs);
    connect_merge_order_and_execute_callbacks(window, state, dialogs);
}

fn connect_merge_list_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    dialogs: &Arc<PlatformFileDialogs>,
) {
    let weak = window.as_weak();
    let state_merge_add = state.clone();
    let dialogs_merge_add = Arc::clone(dialogs);
    window.on_request_merge_add_files(move || {
        let picked = dialogs_merge_add.pick_multiple_files();
        if !picked.is_empty() {
            if let Some(window) = weak.upgrade() {
                {
                    let mut app = state_merge_add.borrow_mut();
                    app.tools.tools_merge_files.extend(picked);
                    refresh_merge_files(&window, &mut app);
                }
                window
                    .global::<ToolsState>()
                    .set_tools_error(SharedString::new());
            } else {
                state_merge_add
                    .borrow_mut()
                    .tools
                    .tools_merge_files
                    .extend(picked);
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
        let Ok(idx) = usize::try_from(idx) else {
            return;
        };
        if idx == 0 {
            return;
        }
        let moved = {
            let mut app = state_move_up.borrow_mut();
            if idx < app.tools.tools_merge_files.len() {
                app.tools.tools_merge_files.swap(idx, idx - 1);
                if let Some(window) = weak.upgrade() {
                    refresh_merge_files(&window, &mut app);
                    Some((window, i32::try_from(idx - 1).unwrap_or(0)))
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some((window, new_idx)) = moved {
            window.set_selected_merge_index(new_idx);
        }
    });

    let weak = window.as_weak();
    let state_move_down = state.clone();
    window.on_request_merge_move_down(move |idx| {
        let Ok(idx) = usize::try_from(idx) else {
            return;
        };
        let moved = {
            let mut app = state_move_down.borrow_mut();
            if idx + 1 < app.tools.tools_merge_files.len() {
                app.tools.tools_merge_files.swap(idx, idx + 1);
                if let Some(window) = weak.upgrade() {
                    refresh_merge_files(&window, &mut app);
                    Some((window, i32::try_from(idx + 1).unwrap_or(i32::MAX)))
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some((window, new_idx)) = moved {
            window.set_selected_merge_index(new_idx);
        }
    });

    let weak = window.as_weak();
    let state_remove = state.clone();
    window.on_request_merge_remove_file(move |idx| {
        let Ok(idx) = usize::try_from(idx) else {
            return;
        };
        let removed = {
            let mut app = state_remove.borrow_mut();
            if idx < app.tools.tools_merge_files.len() {
                app.tools.tools_merge_files.remove(idx);
                let new_selected = if app.tools.tools_merge_files.is_empty() {
                    -1
                } else if idx >= app.tools.tools_merge_files.len() {
                    i32::try_from(app.tools.tools_merge_files.len() - 1).unwrap_or(0)
                } else {
                    i32::try_from(idx).unwrap_or(0)
                };
                weak.upgrade().map(|window| {
                    refresh_merge_files(&window, &mut app);
                    (window, new_selected)
                })
            } else {
                None
            }
        };
        if let Some((window, new_selected)) = removed {
            window.set_selected_merge_index(new_selected);
        }
    });

    let weak = window.as_weak();
    let state_clear = state.clone();
    window.on_request_merge_clear(move || {
        let window = {
            let mut app = state_clear.borrow_mut();
            app.tools.tools_merge_files.clear();
            weak.upgrade().inspect(|window| {
                refresh_merge_files(window, &mut app);
            })
        };
        if let Some(window) = window {
            window.set_selected_merge_index(-1);
        }
    });
}

fn connect_merge_order_and_execute_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    dialogs: &Arc<PlatformFileDialogs>,
) {
    let weak = window.as_weak();
    let state_merge_exec = state.clone();
    let dialogs_merge_exec = Arc::clone(dialogs);
    window.on_request_merge_execute(move || {
        let files = state_merge_exec.borrow().tools.tools_merge_files.clone();
        let language = state_merge_exec.borrow().preferences.language.resolve();
        if files.len() < 2 {
            if let Some(window) = weak.upgrade() {
                window
                    .global::<ToolsState>()
                    .set_tools_error(SharedString::from(barepdf_i18n::t(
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
    let state_reorder = state.clone();
    window.on_request_merge_reorder(move |from, to| {
        let (Ok(from), Ok(to)) = (usize::try_from(from), usize::try_from(to)) else {
            return;
        };
        let window = {
            let mut app = state_reorder.borrow_mut();
            if from >= app.tools.tools_merge_files.len()
                || to >= app.tools.tools_merge_files.len()
                || from == to
            {
                return;
            }
            let moved = app.tools.tools_merge_files.remove(from);
            app.tools.tools_merge_files.insert(to, moved);
            weak.upgrade().inspect(|window| {
                refresh_merge_files(window, &mut app);
            })
        };
        if let Some(window) = window {
            window.set_selected_merge_index(i32::try_from(to).unwrap_or(0));
        }
    });
}

fn connect_split_delete_rotate_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    dialogs: &Arc<PlatformFileDialogs>,
) {
    connect_split_callback(window, state, dialogs);
    connect_delete_and_rotate_callbacks(window, state, dialogs);
}

fn connect_split_callback(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    dialogs: &Arc<PlatformFileDialogs>,
) {
    let weak = window.as_weak();
    let state_split_exec = state.clone();
    let dialogs_split_exec = Arc::clone(dialogs);
    window.on_request_split_execute(move |range_str, mode| {
        let source_path = {
            let app = state_split_exec.borrow();
            let lang = app.preferences.language.resolve();
            let Some(source) = current_tool_source(&app) else {
                if let Some(window) = weak.upgrade() {
                    window
                        .global::<ToolsState>()
                        .set_tools_error(SharedString::from(barepdf_i18n::t(
                            lang,
                            "tools.error.no_files",
                        )));
                }
                return;
            };
            source
        };
        if mode == 0 {
            let default_name = format!("{}_extracted.pdf", file_stem_or_default(&source_path));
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
            let base_name = file_stem_or_default(&source_path).into_owned();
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
}

fn connect_delete_and_rotate_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    dialogs: &Arc<PlatformFileDialogs>,
) {
    let weak = window.as_weak();
    let state_del_exec = state.clone();
    let dialogs_del_exec = Arc::clone(dialogs);
    window.on_request_delete_pages_execute(move |range_str| {
        let source_path = {
            let app = state_del_exec.borrow();
            let lang = app.preferences.language.resolve();
            let Some(source) = current_tool_source(&app) else {
                if let Some(window) = weak.upgrade() {
                    window
                        .global::<ToolsState>()
                        .set_tools_error(SharedString::from(barepdf_i18n::t(
                            lang,
                            "tools.error.no_files",
                        )));
                }
                return;
            };
            source
        };
        let default_name = format!("{}_modified.pdf", file_stem_or_default(&source_path));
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
    let dialogs_rot_exec = Arc::clone(dialogs);
    window.on_request_rotate_pages_execute(move |range_str, rot_val| {
        let source_path = {
            let app = state_rot_exec.borrow();
            let lang = app.preferences.language.resolve();
            let Some(source) = current_tool_source(&app) else {
                if let Some(window) = weak.upgrade() {
                    window
                        .global::<ToolsState>()
                        .set_tools_error(SharedString::from(barepdf_i18n::t(
                            lang,
                            "tools.error.no_files",
                        )));
                }
                return;
            };
            source
        };
        let target_rot = match rot_val {
            2 => Rotation::Degrees180,
            3 => Rotation::Degrees270,
            _ => Rotation::Degrees90,
        };
        let default_name = format!("{}_rotated.pdf", file_stem_or_default(&source_path));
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
}

fn connect_crop_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
    dialogs: &Arc<PlatformFileDialogs>,
) {
    connect_crop_preview_callbacks(window, state, scheduler);
    connect_crop_execute_callback(window, state, dialogs);
}

fn connect_crop_preview_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
) {
    let weak = window.as_weak();
    window.on_request_crop_preset(move |preset| {
        if let Some(window) = weak.upgrade() {
            apply_crop_preset_margins(&window, preset);
            window
                .global::<ToolsState>()
                .set_tools_error(SharedString::new());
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
            window
                .global::<ToolsState>()
                .set_tools_error(SharedString::new());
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
        let max_idx = i32::try_from(total - 1).unwrap_or(i32::MAX);
        let target = u32::try_from(page_idx.clamp(0, max_idx)).unwrap_or(0);
        update_crop_preview_page_dimensions(&window, &app, target);
        request_crop_preview_render(&mut app, &scheduler_crop_preview, &window, target);
        match app.tools.tool_thumbnail_window {
            Some((start, end)) if (start..=end).contains(&target) => {}
            Some(_) => {
                if let Some(doc_id) = app
                    .application
                    .ready_document()
                    .map(crate::application::ReadyDocument::id)
                {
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
}

fn connect_crop_execute_callback(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    dialogs: &Arc<PlatformFileDialogs>,
) {
    let weak = window.as_weak();
    let state_crop_exec = state.clone();
    let dialogs_crop_exec = Arc::clone(dialogs);
    window.on_request_crop_pages_execute(
        move |range_str, left_str, bottom_str, right_str, top_str| {
            let (source_path, page_count, page_dimensions, fallback_dimensions, lang) = {
                let app = state_crop_exec.borrow();
                let lang = app.preferences.language.resolve();
                let Some(source) = current_tool_source(&app) else {
                    if let Some(window) = weak.upgrade() {
                        window
                            .global::<ToolsState>()
                            .set_tools_error(SharedString::from(t(lang, "tools.error.no_files")));
                    }
                    return;
                };
                (
                    source,
                    app.page_count(),
                    app.page_dimensions().clone(),
                    app.first_page_dimensions(),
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
                        .global::<ToolsState>()
                        .set_tools_error(SharedString::from(t(lang, "tools.error.invalid_range")));
                }
                return;
            };

            let is_px = weak.upgrade().is_some_and(|w| w.get_crop_unit_px());
            let margins_pt = margins_to_points((ml, mb, mr, mt), is_px);
            let crops = match compute_crop_boxes(
                &range_str,
                margins_pt,
                &page_dimensions,
                fallback_dimensions,
                page_count,
            ) {
                Ok(crops) => crops,
                Err(error_key) => {
                    if let Some(window) = weak.upgrade() {
                        window
                            .global::<ToolsState>()
                            .set_tools_error(SharedString::from(t(lang, error_key)));
                    }
                    return;
                }
            };

            let default_name = format!("{}_cropped.pdf", file_stem_or_default(&source_path));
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
}

fn connect_reorder_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    dialogs: &Arc<PlatformFileDialogs>,
) {
    connect_reorder_ui_callbacks(window, state);
    connect_reorder_execute_callback(window, state, dialogs);
}

fn connect_reorder_ui_callbacks(window: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let weak = window.as_weak();
    window.on_request_reorder_move(move |from, to| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let (Ok(from_idx), Ok(to_idx)) = (usize::try_from(from), usize::try_from(to)) else {
            return;
        };
        if from_idx == to_idx {
            return;
        }
        let model = window.get_reorder_items();
        let len = model.row_count();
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
        window.set_selected_reorder_index(i32::try_from(to_idx).unwrap_or(0));
        window.set_reorder_sequence_input(SharedString::from(sequence));
        window
            .global::<ToolsState>()
            .set_tools_error(SharedString::new());
    });

    let weak = window.as_weak();
    let state_reorder_reset = state.clone();
    window.on_request_reorder_reset(move || {
        if let Some(window) = weak.upgrade() {
            reset_reorder_model(&window, &mut state_reorder_reset.borrow_mut());
            window
                .global::<ToolsState>()
                .set_tools_error(SharedString::new());
        }
    });
}

fn connect_reorder_execute_callback(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    dialogs: &Arc<PlatformFileDialogs>,
) {
    let weak = window.as_weak();
    let state_reorder_exec = state.clone();
    let dialogs_reorder_exec = Arc::clone(dialogs);
    window.on_request_reorder_pages_execute(move |order_str| {
        let (source_path, page_count) = {
            let app = state_reorder_exec.borrow();
            let lang = app.preferences.language.resolve();
            let Some(source) = current_tool_source(&app) else {
                if let Some(window) = weak.upgrade() {
                    window
                        .global::<ToolsState>()
                        .set_tools_error(SharedString::from(barepdf_i18n::t(
                            lang,
                            "tools.error.no_files",
                        )));
                }
                return;
            };
            (source, app.page_count())
        };

        let parsed_indices: Result<Vec<u32>, _> = order_str
            .trim()
            .split([',', ' '])
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().parse::<u32>())
            .collect();

        let Ok(indices) = parsed_indices else {
            if let Some(window) = weak.upgrade() {
                window
                    .global::<ToolsState>()
                    .set_tools_error(SharedString::from(
                        "Invalid page order. Enter comma-separated page numbers.",
                    ));
            }
            return;
        };

        if indices.len() != page_count as usize {
            if let Some(window) = weak.upgrade() {
                window
                    .global::<ToolsState>()
                    .set_tools_error(SharedString::from(format!(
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
                    window
                        .global::<ToolsState>()
                        .set_tools_error(SharedString::from(
                            "Order contains invalid or duplicate page numbers.",
                        ));
                }
                return;
            }
            let Ok(page_index) = barepdf_core::PageIndex::try_from_raw(idx - 1) else {
                if let Some(window) = weak.upgrade() {
                    window
                        .global::<ToolsState>()
                        .set_tools_error(SharedString::from(
                            "Order contains invalid or duplicate page numbers.",
                        ));
                }
                return;
            };
            new_order.push(page_index);
        }

        let default_name = format!("{}_reordered.pdf", file_stem_or_default(&source_path));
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
}

fn connect_drop_and_selection_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
) {
    connect_tool_drop_callback(window, state, scheduler);
    connect_tool_page_selection_callbacks(window, state, scheduler);
}

fn connect_tool_drop_callback(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
) {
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
            window
                .global::<ToolsState>()
                .set_tools_error(SharedString::from(barepdf_i18n::t(
                    window_language(&window),
                    "tools.error.drop_pdf",
                )));
            return;
        }
        let error_key = {
            let mut app = state_drop.borrow_mut();
            if app.tool_controller.is_busy() {
                Some("tools.error.busy")
            } else {
                match ToolKind::from_slint_id(tool_id) {
                    ToolKind::Merge => {
                        app.tools.tools_merge_files.extend(paths);
                        refresh_merge_files(&window, &mut app);
                        None
                    }
                    ToolKind::SingleSource => {
                        if let [source] = paths.as_slice() {
                            set_tool_source(&mut app, source.clone());
                            sync_crop_preview_after_source_change(
                                &mut app,
                                &scheduler_drop,
                                &window,
                            );
                            refresh_compress_source_size(&window, &mut app);
                            None
                        } else {
                            Some("tools.error.single_source")
                        }
                    }
                }
            }
        };
        if let Some(key) = error_key {
            window
                .global::<ToolsState>()
                .set_tools_error(SharedString::from(barepdf_i18n::t(
                    window_language(&window),
                    key,
                )));
        } else {
            if matches!(ToolKind::from_slint_id(tool_id), ToolKind::SingleSource) {
                window.set_compress_has_result(false);
            }
            window
                .global::<ToolsState>()
                .set_tools_error(SharedString::default());
        }
    });
}

fn connect_tool_page_selection_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
) {
    let weak = window.as_weak();
    let state_selection = state.clone();
    let scheduler_selection = scheduler.clone();
    window.on_request_select_page_range(move |page, _ctrl, shift| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let page = u32::try_from(page).unwrap_or(0).saturating_add(1);
        let total = state_selection.borrow().page_count();
        if page == 0 || page > total {
            return;
        }
        let tools = window.global::<ToolsState>();
        let existing = tools.get_tools_page_range().to_string();
        let range = toggle_tool_page_selection(&existing, page, total, shift);
        tools.set_tools_page_range(SharedString::from(range.clone()));
        let mut app = state_selection.borrow_mut();
        app.tools.last_tools_page_range.clone_from(&range);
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
        let count = state_select_all.borrow().page_count();
        if count > 0 {
            let range = if count == 1 {
                "1".to_string()
            } else {
                format!("1-{count}")
            };
            window
                .global::<ToolsState>()
                .set_tools_page_range(SharedString::from(range.clone()));
            let mut app = state_select_all.borrow_mut();
            app.tools.last_tools_page_range.clone_from(&range);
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
        window
            .global::<ToolsState>()
            .set_tools_page_range(SharedString::default());
        let mut app = state_clear_pages.borrow_mut();
        app.tools.last_tools_page_range.clear();
        refresh_tool_thumbnails(&window, &mut app, "");
        if window.get_current_tool() == 5 {
            let preview_idx = update_crop_preview_metrics(&window, &app, "");
            request_crop_preview_render(&mut app, &scheduler_clear_pages, &window, preview_idx);
        }
        app.wake_pump();
    });
}

fn connect_convert_and_compress_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
    dialogs: &Arc<PlatformFileDialogs>,
) {
    connect_convert_callback(window, state, dialogs);
    connect_compress_callbacks(window, state, scheduler, dialogs);
}

fn connect_convert_callback(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    dialogs: &Arc<PlatformFileDialogs>,
) {
    let weak = window.as_weak();
    let state_convert = state.clone();
    let dialogs_convert = Arc::clone(dialogs);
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
                window
                    .global::<ToolsState>()
                    .set_tools_error(SharedString::from(barepdf_i18n::t(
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
                window
                    .global::<ToolsState>()
                    .set_tools_error(SharedString::from(barepdf_i18n::t(
                        window_language(&window),
                        "tools.error.resolution",
                    )));
                return;
            }
        };
        let source = current_tool_source(&state_convert.borrow());
        let Some(source) = source else {
            window
                .global::<ToolsState>()
                .set_tools_error(SharedString::from(barepdf_i18n::t(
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
}

fn connect_compress_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
    dialogs: &Arc<PlatformFileDialogs>,
) {
    let weak = window.as_weak();
    let state_compress_exec = state.clone();
    let dialogs_compress_exec = Arc::clone(dialogs);
    window.on_request_compress_execute(move |mode_idx| {
        let source_path = {
            let app = state_compress_exec.borrow();
            let lang = app.preferences.language.resolve();
            let Some(source) = current_tool_source(&app) else {
                if let Some(window) = weak.upgrade() {
                    window
                        .global::<ToolsState>()
                        .set_tools_error(SharedString::from(t(lang, "tools.error.no_files")));
                }
                return;
            };
            source
        };
        let mode = CompressionMode::from_slint_index(mode_idx).unwrap_or(CompressionMode::Balanced);
        let default_name = format!("{}_compressed.pdf", file_stem_or_default(&source_path));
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
        window.global::<ToolsState>().set_tools_open(false);
        window.set_current_tool(0);
        begin_open(
            path,
            None,
            &state_open_compressed,
            &scheduler_open_compressed,
            &window,
        );
    });
}

fn connect_tool_password_callbacks(window: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let weak = window.as_weak();
    let state_password = state.clone();
    window.on_request_submit_tool_password(move |password| {
        let Ok(mut password) = consume_ui_password(password.as_str()) else {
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
            let Some(source) = app
                .tools
                .tool_password_source
                .clone()
                .or_else(|| app.tools.tools_source_path.clone())
            else {
                password.clear();
                return;
            };
            app.tool_controller.provide_password(source, password)
        };
        match result {
            Ok(true) => {
                window.set_tool_password_error(SharedString::default());
                window.set_tool_password_prompt_open(false);
                state_password.borrow_mut().wake_pump();
            }
            Ok(false) => {}
            Err(error) => window.set_tool_password_error(SharedString::from(
                crate::infrastructure::format_error_with_source(&error),
            )),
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
