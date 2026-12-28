mod eraser;
mod history;
mod ink;
mod signature;

#[cfg(test)]
mod tests;

use self::eraser::eraser_radius;
use self::history::connect_drawing_history_and_save_callbacks;
use self::ink::{
    connect_drawing_pointer_callbacks, connect_drawing_tool_callbacks, connect_free_text_callbacks,
};
use self::signature::connect_signature_callbacks;
use crate::infrastructure::platform::PlatformFileDialogs;
use barepdf_core::{selection::SelectionEngine, PageIndex};
use barepdf_i18n::LanguageExt as _;
use barepdf_render::RenderScheduler;
use barepdf_ui::AppWindow;
use slint::{ComponentHandle, SharedString};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use super::super::models::{
    refresh_annotation_overlays, refresh_page_model, render_signature_pad_preview,
};
use super::super::state::{AppState, BackgroundUiEvent};
use super::super::ui::{begin_open, show_banner};
use super::print::populate_print_preview_printers;

#[cfg(test)]
pub(super) use self::eraser::erase_strokes_near;
#[cfg(test)]
pub(crate) use self::ink::add_free_text_annotation;

pub(crate) fn sync_drawing_tool_ui(app: &AppState, window: &AppWindow) {
    window.set_pan_mode_active(app.drawing.is_pan());
    window.set_drawing_eraser_active(app.drawing.is_eraser());
    window.set_drawing_typewriter_active(app.drawing.is_typewriter());
}

fn handle_annotations_saved_event(
    doc_id: barepdf_core::DocumentId,
    output_path: PathBuf,
    result: Result<(), barepdf_core::PdfError>,
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
) {
    let lang = {
        let mut app = state.borrow_mut();
        app.in_flight.set_annotation_save(false);
        app.preferences.language.resolve()
    };
    match result {
        Ok(()) => {
            let saved_password = {
                let mut app = state.borrow_mut();
                app.drawing.annotations.remove(&doc_id);
                app.drawing.active_stroke = None;
                app.page_images.remove_document(doc_id);
                app.thumbnail_images.remove_document(doc_id);
                app.text_geometries.remove_document(doc_id);
                refresh_annotation_overlays(&mut app, window);
                app.document_password(doc_id).cloned()
            };
            window.set_drawing_mode_active(false);
            let name = output_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("document.pdf");
            let msg = barepdf_i18n::t(lang, "status.saved").replace("{name}", name);
            window.set_status_text(SharedString::from(msg.as_str()));
            show_banner(window, msg, false);
            begin_open(output_path, saved_password, state, scheduler, window);
        }
        Err(err) => {
            let detail = crate::infrastructure::format_error_with_source(&err);
            tracing::warn!(error = %detail, "Failed to save annotations");
            show_banner(
                window,
                format!("Failed to save annotations: {detail}"),
                false,
            );
        }
    }
}

pub(crate) fn handle_background_ui_event(
    event: BackgroundUiEvent,
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
) {
    match event {
        BackgroundUiEvent::PrintersEnumerated(printers) => {
            if window.get_print_preview_open() {
                populate_print_preview_printers(window, &printers);
            }
            let mut app = state.borrow_mut();
            app.in_flight.set_printer_enum(false);
            app.print.cached_printers = printers;
        }
        BackgroundUiEvent::AnnotationsSaved {
            doc_id,
            output_path,
            result,
        } => handle_annotations_saved_event(doc_id, output_path, result, window, state, scheduler),
        BackgroundUiEvent::SignatureImageDecoded { result } => match result {
            Ok((w, h, pixels)) => {
                let preview = {
                    let mut app = state.borrow_mut();
                    app.drawing.sign_uploaded_image = Some((w, h, pixels));
                    render_signature_pad_preview(
                        &[],
                        None,
                        app.drawing.sign_uploaded_image.as_ref(),
                        app.drawing.sign_pen_thickness,
                    )
                };
                window.set_sign_pad_preview(preview);
                window.set_sign_has_preview(true);
            }
            Err(err) => {
                show_banner(
                    window,
                    format!("Could not load signature image: {err}"),
                    false,
                );
            }
        },
        BackgroundUiEvent::ThemeExported { lang, ok } => {
            let msg_key = if ok {
                "theme.studio.status.exported"
            } else {
                "theme.studio.status.export_error"
            };
            window.set_studio_status_message(SharedString::from(barepdf_i18n::t(lang, msg_key)));
        }
        BackgroundUiEvent::ThemeFileRead {
            lang,
            raw,
            preferences_path,
        } => {
            let Some(raw) = raw else {
                window.set_studio_status_message(SharedString::from(barepdf_i18n::t(
                    lang,
                    "theme.studio.status.import_error",
                )));
                return;
            };
            let Ok(profile) = barepdf_core::import_custom_theme_json(&raw) else {
                window.set_studio_status_message(SharedString::from(barepdf_i18n::t(
                    lang,
                    "theme.studio.status.import_error",
                )));
                return;
            };
            let mut app = state.borrow_mut();
            if app.preferences.custom_themes.len() >= barepdf_core::MAX_CUSTOM_THEMES {
                window.set_studio_status_message(SharedString::from(barepdf_i18n::t(
                    lang,
                    "theme.studio.status.limit",
                )));
                return;
            }
            let msg = barepdf_i18n::t(lang, "theme.studio.status.imported")
                .replace("{name}", &profile.name);
            super::themes::insert_and_activate_imported_theme(
                &mut app,
                window,
                &preferences_path,
                profile,
                msg,
            );
        }
        BackgroundUiEvent::CompressSourceSizeReady { token, size_text } => {
            if state.borrow().tools.tool_source_token == token {
                window.set_compress_source_size(SharedString::from(size_text));
            }
        }
        BackgroundUiEvent::WelcomeDocumentReady(path) => {
            if let Some(path) = path {
                if state.borrow().application.tabs.tabs().is_empty() {
                    super::super::ui::begin_open(path, None, state, scheduler, window);
                }
            }
        }
    }
}

pub(super) fn drawing_undo_redo_flags(app: &AppState) -> (bool, bool) {
    if let Some(doc_id) = app.active_document() {
        if let Some(history) = app.drawing.annotation_history.get(&doc_id) {
            return (history.can_undo(), history.can_redo());
        }
    }
    (false, false)
}

pub(super) fn apply_drawing_undo_redo_ui(window: &AppWindow, can_undo: bool, can_redo: bool) {
    window.set_drawing_can_undo(can_undo);
    window.set_drawing_can_redo(can_redo);
}

pub(super) fn apply_drawing_tool_flags(
    window: &AppWindow,
    is_pan: bool,
    is_eraser: bool,
    is_typewriter: bool,
) {
    window.set_pan_mode_active(is_pan);
    window.set_drawing_eraser_active(is_eraser);
    window.set_drawing_typewriter_active(is_typewriter);
}

pub(super) fn drawing_tool_flags(app: &AppState) -> (bool, bool, bool) {
    (
        app.drawing.is_pan(),
        app.drawing.is_eraser(),
        app.drawing.is_typewriter(),
    )
}

pub(super) fn update_drawing_undo_redo_ui(app: &AppState, window: &AppWindow) {
    let (can_undo, can_redo) = drawing_undo_redo_flags(app);
    apply_drawing_undo_redo_ui(window, can_undo, can_redo);
}

const PROFILE_QUEUE_CAPACITY: usize = 256;

fn write_profile_lines<W: std::io::Write>(
    writer: &mut W,
    receiver: &std::sync::mpsc::Receiver<String>,
) {
    while let Ok(payload) = receiver.recv() {
        let _ = writer.write_all(payload.as_bytes());
        for _ in 0..64 {
            match receiver.try_recv() {
                Ok(next) => {
                    let _ = writer.write_all(next.as_bytes());
                }
                Err(_) => break,
            }
        }
        let _ = writer.flush();
    }
}

fn spawn_profile_writer(path: PathBuf) -> Option<std::sync::mpsc::SyncSender<String>> {
    let (sender, receiver) = std::sync::mpsc::sync_channel::<String>(PROFILE_QUEUE_CAPACITY);
    let spawned = std::thread::Builder::new()
        .name("barepdf-profile-io".into())
        .spawn(move || {
            if let Ok(file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
            {
                let mut writer = std::io::BufWriter::new(file);
                write_profile_lines(&mut writer, &receiver);
            }
        });
    spawned.is_ok().then_some(sender)
}

/// Records one JSONL line to `BAREPDF_PROFILE_FILE` through a single serialized,
/// bounded background writer thread so startup and pointer-move profile lines
/// never race on the same file. Enabled only when the env var is set.
pub(crate) fn record_profile_line(line: String) {
    static PROFILE_WRITER: std::sync::OnceLock<Option<std::sync::mpsc::SyncSender<String>>> =
        std::sync::OnceLock::new();
    let Some(sender) = PROFILE_WRITER.get_or_init(|| {
        let path = std::env::var_os("BAREPDF_PROFILE_FILE").map(PathBuf::from)?;
        spawn_profile_writer(path)
    }) else {
        return;
    };
    let _ = sender.try_send(line);
}

pub(super) fn record_pointer_move_frame_us(frame_us: u128) {
    record_profile_line(format!("{{\"pointer_move_frame_us\":{frame_us}}}\n"));
}

pub(crate) fn connect_annotation_and_signature_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
    dialogs: Arc<PlatformFileDialogs>,
) {
    let init_snapshot = {
        let app = state.borrow();
        let idx = app.drawing.drawing_eraser_size_index;
        let (can_undo, can_redo) = drawing_undo_redo_flags(&app);
        (
            drawing_tool_flags(&app),
            idx,
            app.drawing.drawing_toolbar_at_bottom,
            app.drawing.sign_pen_thickness,
            can_undo,
            can_redo,
        )
    };
    let (
        (is_pan, is_eraser, is_typewriter),
        idx,
        toolbar_at_bottom,
        sign_thickness,
        can_undo,
        can_redo,
    ) = init_snapshot;
    apply_drawing_tool_flags(window, is_pan, is_eraser, is_typewriter);
    window.set_drawing_eraser_size_index(i32::try_from(idx).unwrap_or(1));
    window.set_drawing_eraser_diameter_norm(eraser_radius(idx) * 2.0);
    window.set_drawing_toolbar_at_bottom(toolbar_at_bottom);
    window.set_sign_pen_thickness(sign_thickness);
    apply_drawing_undo_redo_ui(window, can_undo, can_redo);
    connect_context_menu_callbacks(window, state);
    connect_drawing_tool_callbacks(window, state);
    connect_drawing_pointer_callbacks(window, state);
    connect_drawing_history_and_save_callbacks(window, state, scheduler, &dialogs);
    connect_free_text_callbacks(window, state);
    connect_signature_callbacks(window, state, dialogs);
}

fn highlight_current_selection(app: &mut AppState, window: &AppWindow) {
    let Some(selection) = app.selection else {
        return;
    };
    if selection.is_empty() {
        return;
    }
    let Some(doc_id) = app.active_document() else {
        return;
    };
    let (first_page, last_page) = selection.start_and_end();
    let mut new_quads = Vec::new();
    for p in first_page.page.get()..=last_page.page.get() {
        let Some(page_index) = PageIndex::checked_new(p) else {
            continue;
        };
        let Some((start, end)) = selection.range_for_page(page_index) else {
            continue;
        };
        let (pw, ph) = app
            .page_dimensions()
            .get(p as usize)
            .copied()
            .unwrap_or_else(|| app.first_page_dimensions());
        if let Some(geom) = app.text_geometries.get(doc_id, p) {
            new_quads.extend(selection_to_highlight_quads(
                &geom, page_index, start, end, pw, ph,
            ));
        }
    }
    if !new_quads.is_empty() {
        let before = app
            .drawing
            .annotations
            .get(&doc_id)
            .cloned()
            .unwrap_or_default();
        app.drawing
            .annotations
            .entry(doc_id)
            .or_default()
            .highlights
            .extend(new_quads);
        app.drawing
            .annotation_history
            .entry(doc_id)
            .or_default()
            .push_snapshot(before);
        app.selection = None;
        app.drawing.committed_overlay_cache = None;
        app.drawing.page_overlay_cache.clear_document(doc_id);
        refresh_page_model(app, window);
        window.set_has_selection(false);
        update_drawing_undo_redo_ui(app, window);
    }
}

fn connect_context_menu_callbacks(window: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let weak = window.as_weak();
    let state_ctx = state.clone();
    window.on_page_right_clicked(move |page_idx, _norm_x, _norm_y, win_x, win_y| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let has_sel = {
            let mut app = state_ctx.borrow_mut();
            if let Ok(page_u32) = u32::try_from(page_idx) {
                if app.page_count() > 0 {
                    let clamped = page_u32.min(app.page_count().saturating_sub(1));
                    app.set_current_page(PageIndex::clamped_from_raw(clamped));
                }
            }
            app.selection.is_some_and(|s| !s.is_empty())
        };
        window.set_context_menu_has_selection(has_sel);
        window.set_context_menu_x(win_x);
        window.set_context_menu_y(win_y);
        window.set_context_menu_open(true);
    });

    let weak = window.as_weak();
    let state_find_sel = state.clone();
    window.on_context_find_selection(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let selected_text = {
            let app = state_find_sel.borrow();
            if let (Some(selection), Some(document)) = (app.selection, app.active_document()) {
                let geometries = app.text_geometries.in_page_order(document);
                let geom_refs: Vec<&barepdf_core::types::PageTextGeometry> =
                    geometries.iter().map(AsRef::as_ref).collect();
                SelectionEngine::get_selected_text_in_page_order(&selection, &geom_refs)
            } else {
                String::new()
            }
        };
        let query = selected_text.trim().to_string();
        if !query.is_empty() {
            window.set_search_open(true);
            window.set_search_query(SharedString::from(query.as_str()));
            window.invoke_request_search_query(SharedString::from(query));
        }
    });

    let weak = window.as_weak();
    let state_hl = state.clone();
    window.on_context_highlight_selection(move || {
        if let Some(window) = weak.upgrade() {
            highlight_current_selection(&mut state_hl.borrow_mut(), &window);
        }
    });
}

pub(super) fn selection_to_highlight_quads(
    geometry: &barepdf_core::PageTextGeometry,
    page_index: PageIndex,
    start: u32,
    end: u32,
    page_width: f32,
    page_height: f32,
) -> Vec<barepdf_core::HighlightQuad> {
    let pw = page_width.max(1.0);
    let ph = page_height.max(1.0);
    let start = (start as usize).min(geometry.glyphs.len());
    let end = (end as usize).min(geometry.glyphs.len());
    let mut quads: Vec<barepdf_core::HighlightQuad> = Vec::new();

    for glyph in &geometry.glyphs[start..end] {
        if glyph.width <= 0.0 || glyph.height <= 0.0 {
            continue;
        }
        let x_norm = (glyph.x / pw).clamp(0.0, 1.0);
        let y_norm = ((ph - glyph.y - glyph.height) / ph).clamp(0.0, 1.0);
        let w_norm = (glyph.width / pw).clamp(0.001, 1.0 - x_norm);
        let h_norm = (glyph.height / ph).clamp(0.001, 1.0 - y_norm);

        if let Some(last) = quads.last_mut() {
            if (last.y_norm - y_norm).abs() < 0.015
                && (last.h_norm - h_norm).abs() < 0.015
                && (x_norm - (last.x_norm + last.w_norm)).abs() < 0.025
            {
                let new_right = (x_norm + w_norm).max(last.x_norm + last.w_norm);
                last.w_norm = (new_right - last.x_norm).clamp(0.001, 1.0 - last.x_norm);
                continue;
            }
        }
        quads.push(barepdf_core::HighlightQuad {
            page: page_index,
            x_norm,
            y_norm,
            w_norm,
            h_norm,
        });
    }
    quads
}
