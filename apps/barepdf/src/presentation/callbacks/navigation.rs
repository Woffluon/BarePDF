use crate::diagnostics::{self, DiagnosticEvent};
use crate::infrastructure::platform::{open_url, PlatformClipboard};
use barepdf_core::{
    selection::SelectionEngine, PageIndex, TextPosition, TextSelection, ViewingMode, WindowMode,
    ZoomFactor, ZoomMode,
};
use barepdf_i18n::LanguageExt as _;
use barepdf_render::{RenderCommand, RenderScheduler};
use barepdf_ui::{AppWindow, ToolsState};
use slint::{ComponentHandle, SharedString};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::super::models::refresh_page_model;
use super::super::state::AppState;
use super::super::ui::{
    begin_open, invalidate_layout_and_render, is_pdf_path, navigate_to_page, pointer_to_pdf,
    render_visible_pages, request_visible_thumbnails, save_zoom_preference, send_render_command,
    sync_effective_zoom, update_zoom_ui, validated_page_input, view_mode_index, view_mode_label,
    zoom_mode_index, zoom_percentage,
};

fn navigation_target_page(app: &AppState, target: NavigationTarget) -> u32 {
    let current_page = app.current_page().get();
    match target {
        NavigationTarget::Previous => {
            if app.viewing_mode == ViewingMode::TwoPageSpread {
                current_page.saturating_sub(2)
            } else if app.viewing_mode == ViewingMode::BookMode {
                if current_page <= 2 {
                    0
                } else {
                    current_page.saturating_sub(2)
                }
            } else {
                current_page.saturating_sub(1)
            }
        }
        NavigationTarget::Next => {
            if app.viewing_mode == ViewingMode::TwoPageSpread {
                (current_page + 2).min(app.page_count().saturating_sub(1))
            } else if app.viewing_mode == ViewingMode::BookMode {
                if current_page == 0 {
                    1.min(app.page_count().saturating_sub(1))
                } else {
                    (current_page + 2).min(app.page_count().saturating_sub(1))
                }
            } else {
                (current_page + 1).min(app.page_count().saturating_sub(1))
            }
        }
        NavigationTarget::First => 0,
        NavigationTarget::Last => app.page_count().saturating_sub(1),
    }
}

fn navigation_handler(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
    target: NavigationTarget,
) -> impl Fn() + 'static {
    let weak = window.as_weak();
    let state = state.clone();
    let scheduler = scheduler.clone();
    move || {
        if let Some(window) = weak.upgrade() {
            let page = navigation_target_page(&state.borrow(), target);
            navigate_to_page(page, &state, &scheduler, &window);
        }
    }
}

pub(super) fn connect_navigation_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
) {
    window.on_request_prev_page(navigation_handler(
        window,
        state,
        scheduler,
        NavigationTarget::Previous,
    ));
    window.on_request_next_page(navigation_handler(
        window,
        state,
        scheduler,
        NavigationTarget::Next,
    ));
    window.on_request_first_page(navigation_handler(
        window,
        state,
        scheduler,
        NavigationTarget::First,
    ));
    window.on_request_last_page(navigation_handler(
        window,
        state,
        scheduler,
        NavigationTarget::Last,
    ));

    let weak = window.as_weak();
    let state_select = state.clone();
    let scheduler_select = scheduler.clone();
    window.on_request_select_page(move |page| {
        if let Ok(page) = u32::try_from(page) {
            if let Some(window) = weak.upgrade() {
                navigate_to_page(page, &state_select, &scheduler_select, &window);
            }
        }
    });

    let weak = window.as_weak();
    let state_entry = state.clone();
    let scheduler_entry = scheduler.clone();
    window.on_request_go_to_page(move |text| {
        let count = state_entry.borrow().page_count();
        if let Some(page) = validated_page_input(text.as_str(), count) {
            if let Some(window) = weak.upgrade() {
                navigate_to_page(page, &state_entry, &scheduler_entry, &window);
            }
        } else if let Some(window) = weak.upgrade() {
            let current = state_entry.borrow().current_page().get() + 1;
            window.set_current_page_str(SharedString::from(current.to_string()));
        }
    });

    let weak = window.as_weak();
    let state_numpad = state.clone();
    let scheduler_numpad = scheduler.clone();
    window.on_submit_numpad_page(move |page_str| {
        let page_count = state_numpad.borrow().page_count();
        if let Some(page) = validated_page_input(page_str.as_str(), page_count) {
            if let Some(window) = weak.upgrade() {
                navigate_to_page(page, &state_numpad, &scheduler_numpad, &window);
            }
        }
    });
}

#[derive(Clone, Copy)]
enum NavigationTarget {
    Previous,
    Next,
    First,
    Last,
}

pub(super) fn connect_zoom_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
) {
    let weak = window.as_weak();
    let state_in = state.clone();
    let scheduler_in = scheduler.clone();
    window.on_request_zoom_in(move || {
        if let Some(window) = weak.upgrade() {
            let (zoom_mode, zoom_factor) = {
                let mut app = state_in.borrow_mut();
                sync_effective_zoom(&mut app);
                let new_zoom = app.zoom_factor().zoom_in();
                app.set_zoom_factor(new_zoom);
                app.set_zoom_mode(ZoomMode::Custom(new_zoom));
                app.update_cache_budget_for_zoom(new_zoom);
                save_zoom_preference(&mut app);
                invalidate_layout_and_render(&mut app, &scheduler_in, &window, false);
                (app.zoom_mode(), app.zoom_factor())
            };
            update_zoom_ui(&window, zoom_mode, zoom_factor);
        }
    });

    let weak = window.as_weak();
    let state_out = state.clone();
    let scheduler_out = scheduler.clone();
    window.on_request_zoom_out(move || {
        if let Some(window) = weak.upgrade() {
            let (zoom_mode, zoom_factor) = {
                let mut app = state_out.borrow_mut();
                sync_effective_zoom(&mut app);
                let new_zoom = app.zoom_factor().zoom_out();
                app.set_zoom_factor(new_zoom);
                app.set_zoom_mode(ZoomMode::Custom(new_zoom));
                app.update_cache_budget_for_zoom(new_zoom);
                save_zoom_preference(&mut app);
                invalidate_layout_and_render(&mut app, &scheduler_out, &window, false);
                (app.zoom_mode(), app.zoom_factor())
            };
            update_zoom_ui(&window, zoom_mode, zoom_factor);
        }
    });

    let weak = window.as_weak();
    let state_set = state.clone();
    let scheduler_set = scheduler.clone();
    window.on_request_set_zoom(move |input| {
        let Some(window) = weak.upgrade() else {
            return SharedString::default();
        };
        let result = {
            let mut app = state_set.borrow_mut();
            sync_effective_zoom(&mut app);
            let current = zoom_percentage(app.zoom_factor());
            let Some(percent) = parse_zoom_percent(input.as_str()) else {
                return SharedString::from(current);
            };
            let percent_u16 = u16::try_from(percent).unwrap_or(100);
            let new_zoom = ZoomFactor::new(f32::from(percent_u16) / 100.0);
            app.set_zoom_factor(new_zoom);
            app.set_zoom_mode(ZoomMode::Custom(new_zoom));
            app.update_cache_budget_for_zoom(new_zoom);
            save_zoom_preference(&mut app);
            invalidate_layout_and_render(&mut app, &scheduler_set, &window, false);
            (app.zoom_mode(), app.zoom_factor())
        };
        update_zoom_ui(&window, result.0, result.1);
        SharedString::from(zoom_percentage(result.1))
    });

    window.on_request_fit_width(zoom_mode_handler(
        window,
        state,
        scheduler,
        ZoomMode::FitWidth,
    ));
    window.on_request_fit_page(zoom_mode_handler(
        window,
        state,
        scheduler,
        ZoomMode::FitPage,
    ));
    window.on_request_actual_size(zoom_mode_handler(
        window,
        state,
        scheduler,
        ZoomMode::ActualSize,
    ));
}

fn zoom_mode_handler(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
    mode: ZoomMode,
) -> impl Fn() + 'static {
    let weak = window.as_weak();
    let state = state.clone();
    let scheduler = scheduler.clone();
    move || {
        if let Some(window) = weak.upgrade() {
            let zoom_mode = {
                let mut app = state.borrow_mut();
                app.set_zoom_mode(mode);
                save_zoom_preference(&mut app);
                invalidate_layout_and_render(&mut app, &scheduler, &window, false);
                app.zoom_mode()
            };
            window.set_zoom_mode(zoom_mode_index(zoom_mode));
        }
    }
}

pub(super) fn parse_zoom_percent(input: &str) -> Option<i32> {
    let input = input.trim();
    let value = input
        .strip_suffix('%')
        .map_or(input, |without_percent| without_percent.trim());
    value
        .parse::<i32>()
        .ok()
        .map(|percent| percent.clamp(25, 800))
}

pub(super) fn connect_view_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
) {
    let weak = window.as_weak();
    let state_view = state.clone();
    let scheduler_view = scheduler.clone();
    window.on_request_toggle_view_mode(move || {
        if let Some(window) = weak.upgrade() {
            let (viewing_mode, lang, current_page) = {
                let mut app = state_view.borrow_mut();
                app.viewing_mode = match app.viewing_mode {
                    ViewingMode::ContinuousVertical => ViewingMode::SinglePage,
                    ViewingMode::SinglePage => ViewingMode::TwoPageSpread,
                    ViewingMode::TwoPageSpread => ViewingMode::BookMode,
                    ViewingMode::BookMode => ViewingMode::ContinuousVertical,
                };
                app.preferences.viewing_mode = app.viewing_mode;
                app.layout_key = None;
                (
                    app.viewing_mode,
                    app.preferences.language.resolve(),
                    app.current_page().get(),
                )
            };
            window.set_view_mode(view_mode_index(viewing_mode));
            window.set_view_mode_label(SharedString::from(view_mode_label(viewing_mode, lang)));
            navigate_to_page(current_page, &state_view, &scheduler_view, &window);
        }
    });

    let weak = window.as_weak();
    let state_clockwise = state.clone();
    let scheduler_clockwise = scheduler.clone();
    window.on_rotate_view_cw(move || {
        if let Some(window) = weak.upgrade() {
            let mut app = state_clockwise.borrow_mut();
            let rotated = app.rotation().rotate_cw();
            app.set_rotation(rotated);
            invalidate_layout_and_render(&mut app, &scheduler_clockwise, &window, true);
        }
    });

    let weak = window.as_weak();
    let state_counter_cw = state.clone();
    let scheduler_counter_cw = scheduler.clone();
    window.on_rotate_view_ccw(move || {
        if let Some(window) = weak.upgrade() {
            let mut app = state_counter_cw.borrow_mut();
            let rotated = app.rotation().rotate_ccw();
            app.set_rotation(rotated);
            invalidate_layout_and_render(&mut app, &scheduler_counter_cw, &window, true);
        }
    });

    let weak = window.as_weak();
    let state_sidebar = state.clone();
    let scheduler_sidebar = scheduler.clone();
    window.on_request_toggle_sidebar(move || {
        if let Some(window) = weak.upgrade() {
            let visible = !window.get_sidebar_visible();
            window.set_sidebar_visible(visible);
            let mut app = state_sidebar.borrow_mut();
            app.preferences.sidebar_visible = visible;
            app.layout_key = None;
            if visible {
                request_visible_thumbnails(&mut app, &scheduler_sidebar, &window);
            }
        }
    });

    let weak = window.as_weak();
    let state_fullscreen = state.clone();
    window.on_request_toggle_fullscreen(move || {
        if let Some(window) = weak.upgrade() {
            let enabled = {
                let mut app = state_fullscreen.borrow_mut();
                let new_mode = app.request_toggle_fullscreen();
                let enabled = new_mode == WindowMode::FullScreen;
                super::super::window_chrome::apply_fullscreen_state(&window, &mut app, enabled);
                enabled
            };
            window.set_window_mode(i32::from(enabled));
            window.invoke_focus_main();
        }
    });

    let weak = window.as_weak();
    let state_presentation = state.clone();
    let scheduler_presentation = scheduler.clone();
    window.on_request_presentation_mode(move || {
        if let Some(window) = weak.upgrade() {
            let entered = {
                let mut app = state_presentation.borrow_mut();
                if app.request_presentation_mode() {
                    super::super::window_chrome::apply_fullscreen_state(&window, &mut app, true);
                    app.generation = scheduler_presentation.bump_generation();
                    render_visible_pages(&mut app, &scheduler_presentation, &window);
                    true
                } else {
                    false
                }
            };
            if entered {
                window.set_window_mode(2);
            }
            window.invoke_focus_main();
        }
    });

    let weak = window.as_weak();
    let state_exit = state.clone();
    window.on_request_exit_special_mode(move || {
        if let Some(window) = weak.upgrade() {
            let exited = {
                let mut app = state_exit.borrow_mut();
                if app.request_exit_special_mode() {
                    super::super::window_chrome::apply_fullscreen_state(&window, &mut app, false);
                    true
                } else {
                    false
                }
            };
            if exited {
                window.set_window_mode(0);
            }
            window.invoke_focus_main();
        }
    });
}

pub(super) fn connect_selection_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
    clipboard: Arc<PlatformClipboard>,
) {
    connect_clipboard_and_select_all_callbacks(window, state, scheduler, clipboard);
    connect_selection_pointer_callbacks(window, state, scheduler);
}

fn connect_clipboard_and_select_all_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
    clipboard: Arc<PlatformClipboard>,
) {
    let state_copy = state.clone();
    let clipboard_copy = Arc::clone(&clipboard);
    window.on_request_copy(move || {
        let app = state_copy.borrow();
        if let (Some(selection), Some(document)) = (app.selection, app.active_document()) {
            let geometries = app.text_geometries.in_page_order(document);
            let geom_refs: Vec<&barepdf_core::types::PageTextGeometry> =
                geometries.iter().map(AsRef::as_ref).collect();
            let text = SelectionEngine::get_selected_text_in_page_order(&selection, &geom_refs);
            if !text.is_empty() {
                if let Err(error) = clipboard_copy.set_text(&text) {
                    diagnostics::warn_redacted(DiagnosticEvent::ClipboardWrite, &error);
                }
            }
        }
    });

    let weak = window.as_weak();
    let state_paste = state.clone();
    let scheduler_paste = scheduler.clone();
    window.on_request_paste(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        if paste_blocked_by_overlay(&window) {
            return;
        }
        let Ok(raw_text) = clipboard.get_text() else {
            return;
        };
        let (has_ready_document, current_page) = {
            let app = state_paste.borrow();
            (app.active_document().is_some(), app.current_page().get())
        };
        match classify_clipboard_paste(&raw_text, has_ready_document) {
            ClipboardPasteAction::Ignore => {}
            ClipboardPasteAction::OpenPdf(path) => {
                begin_open(path, None, &state_paste, &scheduler_paste, &window);
            }
            ClipboardPasteAction::PrefillTextNote(text) => {
                window.set_text_note_page_index(i32::try_from(current_page).unwrap_or(0));
                window.set_text_note_norm_x(0.5);
                window.set_text_note_norm_y(0.5);
                window.set_text_note_content(SharedString::from(text));
                window.set_text_note_dialog_open(true);
            }
        }
    });

    let weak = window.as_weak();
    let state_all = state.clone();
    window.on_request_select_all(move || {
        let window = weak.upgrade();
        {
            let mut app = state_all.borrow_mut();
            if app.page_count() == 0 {
                return;
            }
            let Some(document) = app.active_document() else {
                return;
            };
            let last_page = app.page_count() - 1;
            let last_character = app
                .text_geometries
                .get(document, last_page)
                .map_or(u32::MAX, |geometry| {
                    u32::try_from(geometry.glyphs.len()).unwrap_or(u32::MAX)
                });
            let Some(last_page_idx) = PageIndex::checked_new(last_page) else {
                return;
            };
            app.selection = Some(TextSelection::new(
                TextPosition::new(PageIndex::zero(), 0),
                TextPosition::new(last_page_idx, last_character),
            ));
            if let Some(ref window) = window {
                refresh_page_model(&mut app, window);
            }
        }
        if let Some(window) = window {
            window.set_has_selection(true);
        }
    });
}

fn connect_selection_pointer_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
) {
    connect_selection_pointer_down_and_move(window, state, scheduler);
    connect_selection_pointer_up(window, state, scheduler);
}

fn connect_selection_pointer_down_and_move(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
) {
    let weak = window.as_weak();
    let state_down = state.clone();
    let scheduler_down = scheduler.clone();
    window.on_pointer_down(move |page, x, y, _| {
        let Ok(page) = u32::try_from(page) else {
            return;
        };
        let window = weak.upgrade();
        if window
            .as_ref()
            .is_some_and(AppWindow::get_drawing_mode_active)
        {
            return;
        }
        let has_selection = {
            let mut app = state_down.borrow_mut();
            let Some(page_index) = app.application.page_index(page) else {
                return;
            };
            if let Some(document_id) = app.active_document() {
                if !app.text_geometries.contains_key(document_id, page) {
                    let generation = app.generation;
                    send_render_command(
                        &mut app,
                        &scheduler_down,
                        RenderCommand::FetchTextGeometry {
                            document_id,
                            generation,
                            page_index,
                        },
                    );
                }
            }
            let (pdf_x, pdf_y) = pointer_to_pdf(&app, page, x, y);
            let now = Instant::now();
            app.click_count =
                if now.duration_since(app.last_click_time) < Duration::from_millis(400) {
                    app.click_count + 1
                } else {
                    1
                };
            app.last_click_time = now;
            let click_count = app.click_count;
            let geometry = app
                .active_document()
                .and_then(|document| app.text_geometries.get(document, page));
            if let Some(geometry) = geometry.as_deref() {
                let character = SelectionEngine::hit_test(geometry, pdf_x, pdf_y);
                app.selection = Some(match click_count {
                    2 => SelectionEngine::select_word(geometry, page_index, character),
                    count if count >= 3 => {
                        SelectionEngine::select_line(geometry, page_index, character)
                    }
                    _ => {
                        app.is_selecting = true;
                        let position = TextPosition::new(page_index, character);
                        TextSelection::new(position, position)
                    }
                });
            }
            if let Some(ref window) = window {
                refresh_page_model(&mut app, window);
            }
            app.selection.is_some_and(|selection| !selection.is_empty())
        };
        if let Some(window) = window {
            window.set_has_selection(has_selection);
        }
    });

    let weak = window.as_weak();
    let state_move = state.clone();
    window.on_pointer_move(move |page, x, y| {
        let Ok(page) = u32::try_from(page) else {
            return;
        };
        let window = weak.upgrade();
        if window
            .as_ref()
            .is_some_and(AppWindow::get_drawing_mode_active)
        {
            return;
        }
        let has_selection = {
            let mut app = state_move.borrow_mut();
            if !app.is_selecting {
                return;
            }
            let Some(page_index) = app.application.page_index(page) else {
                return;
            };
            let Some(document) = app.active_document() else {
                return;
            };
            let (pdf_x, pdf_y) = pointer_to_pdf(&app, page, x, y);
            let character = app
                .text_geometries
                .get(document, page)
                .map_or(0, |geometry| {
                    SelectionEngine::hit_test(&geometry, pdf_x, pdf_y)
                });
            if let Some(selection) = app.selection.as_mut() {
                selection.focus = TextPosition::new(page_index, character);
            }
            if let Some(ref window) = window {
                refresh_page_model(&mut app, window);
            }
            app.selection.is_some_and(|selection| !selection.is_empty())
        };
        if let Some(window) = window {
            window.set_has_selection(has_selection);
        }
    });
}

fn connect_selection_pointer_up(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
) {
    let weak = window.as_weak();
    let state_up = state.clone();
    let scheduler_up = scheduler.clone();
    window.on_pointer_up(move |page, x, y| {
        let window = weak.upgrade();
        if window
            .as_ref()
            .is_some_and(AppWindow::get_drawing_mode_active)
        {
            return;
        }
        let (has_non_empty_selection, link_target) = {
            let mut app = state_up.borrow_mut();
            app.is_selecting = false;
            let has_non_empty_selection =
                app.selection.is_some_and(|selection| !selection.is_empty());
            let link_target = if !has_non_empty_selection && app.click_count <= 1 {
                let Ok(page_u32) = u32::try_from(page) else {
                    return;
                };
                let (page_width, page_height) = app
                    .page_dimensions()
                    .get(page_u32 as usize)
                    .copied()
                    .unwrap_or_else(|| app.first_page_dimensions());
                let (display_width, display_height) = app
                    .layout
                    .pages
                    .get(page_u32 as usize)
                    .map_or((page_width, page_height), |p| {
                        (
                            f32::from(
                                u16::try_from(p.width.min(u32::from(u16::MAX))).unwrap_or(u16::MAX),
                            ),
                            f32::from(
                                u16::try_from(p.height.min(u32::from(u16::MAX)))
                                    .unwrap_or(u16::MAX),
                            ),
                        )
                    });
                let norm_x = (x / display_width.max(1.0)).clamp(0.0, 1.0);
                let norm_y = (y / display_height.max(1.0)).clamp(0.0, 1.0);
                app.active_document()
                    .and_then(|doc| app.text_geometries.get(doc, page_u32))
                    .and_then(|geom| {
                        barepdf_core::hit_test_link(&geom, page_width, page_height, norm_x, norm_y)
                            .cloned()
                    })
            } else {
                None
            };
            (has_non_empty_selection, link_target)
        };
        if let Some(ref window) = window {
            window.set_has_selection(has_non_empty_selection);
        }

        if let Some(target) = link_target {
            match target {
                barepdf_core::LinkTarget::Page(dest) => {
                    let dest_page = dest.get();
                    if let Some(window) = window {
                        navigate_to_page(dest_page, &state_up, &scheduler_up, &window);
                    }
                }
                barepdf_core::LinkTarget::Url(url) => {
                    if is_safe_external_link_url(&url) {
                        if let Err(error) = open_url(&url) {
                            tracing::warn!(error = %error, "Failed to open external link URL");
                        }
                    }
                }
            }
        }
    });
}

pub(super) fn is_safe_external_link_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:")
}

pub(super) const MAX_PASTE_NOTE_CHARS: usize = 4000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ClipboardPasteAction {
    Ignore,
    OpenPdf(PathBuf),
    PrefillTextNote(String),
}

fn paste_blocked_by_overlay(window: &AppWindow) -> bool {
    window.global::<ToolsState>().get_tools_open()
        || window.get_print_preview_open()
        || window.get_settings_open()
        || window.get_sign_modal_open()
        || window.get_text_note_dialog_open()
        || window.get_password_required()
        || window.get_tool_password_prompt_open()
        || window.get_command_palette_open()
        || window.get_onboarding_open()
        || window.get_unsaved_drawings_dialog_open()
}

pub(super) fn truncate_utf8_chars(text: &str, max_chars: usize) -> &str {
    match text.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => &text[..byte_idx],
        None => text,
    }
}

fn strip_matching_quotes(text: &str) -> &str {
    if text.len() >= 2
        && ((text.starts_with('"') && text.ends_with('"'))
            || (text.starts_with('\'') && text.ends_with('\'')))
    {
        &text[1..text.len() - 1]
    } else {
        text
    }
}

pub(super) fn parse_clipboard_pdf_candidate(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let unquoted = strip_matching_quotes(trimmed).trim();
    if unquoted.is_empty() || unquoted.contains(['\r', '\n']) {
        return None;
    }
    let candidate = if unquoted
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:///"))
    {
        let decoded = unquoted[8..].replace("%20", " ");
        if cfg!(windows) {
            decoded.replace('/', "\\")
        } else {
            format!("/{decoded}")
        }
    } else {
        unquoted.to_owned()
    };
    let path = PathBuf::from(candidate);
    is_pdf_path(&path).then_some(path)
}

pub(super) fn classify_clipboard_paste(
    raw: &str,
    has_ready_document: bool,
) -> ClipboardPasteAction {
    classify_clipboard_paste_with_exists(raw, has_ready_document, std::path::Path::is_file)
}

pub(super) fn classify_clipboard_paste_with_exists<F>(
    raw: &str,
    has_ready_document: bool,
    file_exists: F,
) -> ClipboardPasteAction
where
    F: FnOnce(&Path) -> bool,
{
    if let Some(path) = parse_clipboard_pdf_candidate(raw) {
        if file_exists(&path) {
            return ClipboardPasteAction::OpenPdf(path);
        }
    }
    let trimmed = raw.trim();
    if has_ready_document && !trimmed.is_empty() {
        let truncated = truncate_utf8_chars(trimmed, MAX_PASTE_NOTE_CHARS).to_owned();
        return ClipboardPasteAction::PrefillTextNote(truncated);
    }
    ClipboardPasteAction::Ignore
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_utf8_chars_respects_multibyte_boundaries() {
        let sample = "ğüşöç📄".repeat(700); // 6 chars * 700 = 4200 chars, multi-byte UTF-8
        let truncated = truncate_utf8_chars(&sample, MAX_PASTE_NOTE_CHARS);
        assert_eq!(truncated.chars().count(), MAX_PASTE_NOTE_CHARS);
        assert!(truncated.is_char_boundary(truncated.len()));

        let short = "Merhaba dünya!";
        assert_eq!(truncate_utf8_chars(short, MAX_PASTE_NOTE_CHARS), short);
    }

    #[test]
    fn parse_clipboard_pdf_candidate_normalizes_quotes_and_file_uris() {
        assert_eq!(
            parse_clipboard_pdf_candidate("  \"C:\\docs\\report.pdf\" \r\n"),
            Some(PathBuf::from("C:\\docs\\report.pdf"))
        );
        assert_eq!(
            parse_clipboard_pdf_candidate("'C:\\docs\\book.PDF'"),
            Some(PathBuf::from("C:\\docs\\book.PDF"))
        );
        let expected_uri_path = if cfg!(windows) {
            PathBuf::from("C:\\docs\\my book.pdf")
        } else {
            PathBuf::from("/C:/docs/my book.pdf")
        };
        assert_eq!(
            parse_clipboard_pdf_candidate("file:///C:/docs/my%20book.pdf"),
            Some(expected_uri_path)
        );
        assert_eq!(parse_clipboard_pdf_candidate("C:\\docs\\notes.txt"), None);
        assert_eq!(
            parse_clipboard_pdf_candidate("C:\\docs\\one.pdf\nC:\\docs\\two.pdf"),
            None
        );
        assert_eq!(parse_clipboard_pdf_candidate("   "), None);
    }

    #[test]
    fn classify_clipboard_paste_routes_existing_pdf_or_prefills_note_or_ignores() {
        // Existing PDF path opens document regardless of ready document state.
        assert_eq!(
            classify_clipboard_paste_with_exists("  \"C:\\book.pdf\" ", false, |_| true),
            ClipboardPasteAction::OpenPdf(PathBuf::from("C:\\book.pdf"))
        );

        // Non-existent PDF path falls back to pre-filling note when a document is ready, or ignores when empty.
        assert_eq!(
            classify_clipboard_paste_with_exists("C:\\missing.pdf", false, |_| false),
            ClipboardPasteAction::Ignore
        );
        assert_eq!(
            classify_clipboard_paste_with_exists("C:\\missing.pdf", true, |_| false),
            ClipboardPasteAction::PrefillTextNote("C:\\missing.pdf".to_string())
        );

        // Empty or whitespace-only clipboard is ignored even with a ready document.
        assert_eq!(
            classify_clipboard_paste_with_exists("   \t\n ", true, |_| false),
            ClipboardPasteAction::Ignore
        );

        // Plain text without a ready document is ignored.
        assert_eq!(
            classify_clipboard_paste_with_exists("Plain text note", false, |_| false),
            ClipboardPasteAction::Ignore
        );

        // Plain text with a ready document is trimmed and bounded to 4000 chars.
        let long_text = format!("  {}  ", "ş".repeat(4500));
        let action = classify_clipboard_paste_with_exists(&long_text, true, |_| false);
        match action {
            ClipboardPasteAction::PrefillTextNote(text) => {
                assert_eq!(text.chars().count(), MAX_PASTE_NOTE_CHARS);
                assert!(text.chars().all(|c| c == 'ş'));
            }
            other => panic!("expected PrefillTextNote, got {other:?}"),
        }
    }
}
