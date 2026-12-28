use crate::infrastructure::platform::{decode_image_rgba, PlatformFileDialogs};
use barepdf_core::{selection::SelectionEngine, PageIndex};
use barepdf_i18n::LanguageExt as _;
use barepdf_render::RenderScheduler;
use barepdf_ui::AppWindow;
use slint::{ComponentHandle, Image, SharedString};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use super::super::models::{
    refresh_annotation_overlays, refresh_page_model, render_signature_pad_preview,
};
use super::super::state::{
    AppState, BackgroundUiEvent, DrawingTool, NormalizedPoint, ERASER_RADII,
};
use super::super::ui::{begin_open, show_banner};
use super::print::populate_print_preview_printers;

fn eraser_radius(index: usize) -> f32 {
    ERASER_RADII.get(index).copied().unwrap_or(0.028)
}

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

fn drawing_undo_redo_flags(app: &AppState) -> (bool, bool) {
    if let Some(doc_id) = app.active_document() {
        if let Some(history) = app.drawing.annotation_history.get(&doc_id) {
            return (history.can_undo(), history.can_redo());
        }
    }
    (false, false)
}

fn apply_drawing_undo_redo_ui(window: &AppWindow, can_undo: bool, can_redo: bool) {
    window.set_drawing_can_undo(can_undo);
    window.set_drawing_can_redo(can_redo);
}

fn apply_drawing_tool_flags(
    window: &AppWindow,
    is_pan: bool,
    is_eraser: bool,
    is_typewriter: bool,
) {
    window.set_pan_mode_active(is_pan);
    window.set_drawing_eraser_active(is_eraser);
    window.set_drawing_typewriter_active(is_typewriter);
}

fn drawing_tool_flags(app: &AppState) -> (bool, bool, bool) {
    (
        app.drawing.is_pan(),
        app.drawing.is_eraser(),
        app.drawing.is_typewriter(),
    )
}

fn update_drawing_undo_redo_ui(app: &AppState, window: &AppWindow) {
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

fn record_pointer_move_frame_us(frame_us: u128) {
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

fn connect_drawing_tool_callbacks(window: &AppWindow, state: &Rc<RefCell<AppState>>) {
    connect_drawing_mode_and_kinetic_callbacks(window, state);
    connect_drawing_style_callbacks(window, state);
}

fn connect_drawing_mode_and_kinetic_callbacks(window: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let weak = window.as_weak();
    let state_draw_mode = state.clone();
    window.on_toggle_drawing_mode(move || {
        if let Some(window) = weak.upgrade() {
            let next = !window.get_drawing_mode_active();
            window.set_drawing_mode_active(next);
            let ((is_pan, is_eraser, is_typewriter), idx, toolbar_at_bottom, (can_undo, can_redo)) = {
                let mut app = state_draw_mode.borrow_mut();
                if next && app.drawing.is_pan() {
                    app.activate_drawing_tool(DrawingTool::Pen);
                }
                let (can_undo, can_redo) = drawing_undo_redo_flags(&app);
                (
                    drawing_tool_flags(&app),
                    app.drawing.drawing_eraser_size_index,
                    app.drawing.drawing_toolbar_at_bottom,
                    (can_undo, can_redo),
                )
            };
            apply_drawing_tool_flags(&window, is_pan, is_eraser, is_typewriter);
            window.set_drawing_eraser_size_index(i32::try_from(idx).unwrap_or(1));
            window.set_drawing_eraser_diameter_norm(eraser_radius(idx) * 2.0);
            window.set_drawing_toolbar_at_bottom(toolbar_at_bottom);
            apply_drawing_undo_redo_ui(&window, can_undo, can_redo);
        }
    });

    let weak = window.as_weak();
    let state_select_tool = state.clone();
    window.on_select_drawing_tool(move |tool_id| {
        let (is_pan, is_eraser, is_typewriter) = {
            let mut app = state_select_tool.borrow_mut();
            match tool_id {
                0 => app.activate_drawing_tool(DrawingTool::Pan),
                2 => app.activate_drawing_tool(DrawingTool::Eraser),
                3 => app.activate_drawing_tool(DrawingTool::Typewriter),
                _ => app.activate_drawing_tool(DrawingTool::Pen),
            }
            drawing_tool_flags(&app)
        };
        if let Some(window) = weak.upgrade() {
            apply_drawing_tool_flags(&window, is_pan, is_eraser, is_typewriter);
        }
    });

    let weak = window.as_weak();
    let state_pan = state.clone();
    window.on_toggle_pan_mode(move || {
        if let Some(window) = weak.upgrade() {
            let (is_pan, is_eraser, is_typewriter) = {
                let mut app = state_pan.borrow_mut();
                if app.drawing.is_pan() {
                    app.activate_drawing_tool(DrawingTool::Pen);
                } else {
                    app.activate_drawing_tool(DrawingTool::Pan);
                }
                drawing_tool_flags(&app)
            };
            apply_drawing_tool_flags(&window, is_pan, is_eraser, is_typewriter);
        }
    });

    let state_kinetic_cancel = state.clone();
    window.on_cancel_kinetic_scroll(move || {
        state_kinetic_cancel.borrow_mut().kinetic_scroll.cancel();
    });

    let state_kinetic_start = state.clone();
    window.on_start_kinetic_scroll(move |velocity_y| {
        let mut app = state_kinetic_start.borrow_mut();
        app.kinetic_scroll.start(velocity_y);
        app.wake_pump();
    });
}

fn connect_drawing_style_callbacks(window: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let weak = window.as_weak();
    let state_eraser = state.clone();
    window.on_set_drawing_eraser(move |active| {
        let ((is_pan, is_eraser, is_typewriter), idx) = {
            let mut app = state_eraser.borrow_mut();
            if active {
                app.activate_drawing_tool(DrawingTool::Eraser);
            } else {
                app.activate_drawing_tool(DrawingTool::Pen);
            }
            (
                drawing_tool_flags(&app),
                app.drawing.drawing_eraser_size_index,
            )
        };
        if let Some(window) = weak.upgrade() {
            apply_drawing_tool_flags(&window, is_pan, is_eraser, is_typewriter);
            let radius = eraser_radius(idx);
            window.set_drawing_eraser_size_index(i32::try_from(idx).unwrap_or(1));
            window.set_drawing_eraser_diameter_norm(radius * 2.0);
        }
    });

    let weak = window.as_weak();
    let state_eraser_size = state.clone();
    window.on_set_drawing_eraser_size(move |idx| {
        let clamped_idx = {
            let mut app = state_eraser_size.borrow_mut();
            let clamped_idx = usize::try_from(idx.max(0))
                .unwrap_or(0)
                .min(ERASER_RADII.len().saturating_sub(1));
            app.drawing.drawing_eraser_size_index = clamped_idx;
            clamped_idx
        };
        let radius = eraser_radius(clamped_idx);
        if let Some(window) = weak.upgrade() {
            window.set_drawing_eraser_size_index(i32::try_from(clamped_idx).unwrap_or(1));
            window.set_drawing_eraser_diameter_norm(radius * 2.0);
        }
    });

    let weak = window.as_weak();
    let state_toolbar_pos = state.clone();
    window.on_toggle_drawing_toolbar_position(move || {
        if let Some(window) = weak.upgrade() {
            let at_bottom = {
                let mut app = state_toolbar_pos.borrow_mut();
                app.drawing.drawing_toolbar_at_bottom = !app.drawing.drawing_toolbar_at_bottom;
                app.drawing.drawing_toolbar_at_bottom
            };
            window.set_drawing_toolbar_at_bottom(at_bottom);
        }
    });

    let weak = window.as_weak();
    let state_color = state.clone();
    window.on_set_drawing_color(move |idx| {
        let (is_pan, is_eraser, is_typewriter) = {
            let mut app = state_color.borrow_mut();
            app.drawing.drawing_color = match idx {
                1 => barepdf_core::InkColor::Red,
                2 => barepdf_core::InkColor::Blue,
                3 => barepdf_core::InkColor::Yellow,
                _ => barepdf_core::InkColor::Black,
            };
            app.activate_drawing_tool(DrawingTool::Pen);
            drawing_tool_flags(&app)
        };
        if let Some(window) = weak.upgrade() {
            window.set_drawing_color_index(idx.clamp(0, 3));
            apply_drawing_tool_flags(&window, is_pan, is_eraser, is_typewriter);
        }
    });

    let weak = window.as_weak();
    let state_width = state.clone();
    window.on_set_drawing_width(move |idx| {
        let (is_pan, is_eraser, is_typewriter) = {
            let mut app = state_width.borrow_mut();
            app.drawing.drawing_width_pts = match idx {
                0 => 2.0,
                1 => 4.0,
                _ => 8.0,
            };
            app.activate_drawing_tool(DrawingTool::Pen);
            drawing_tool_flags(&app)
        };
        if let Some(window) = weak.upgrade() {
            window.set_drawing_width_index(idx.clamp(0, 2));
            apply_drawing_tool_flags(&window, is_pan, is_eraser, is_typewriter);
        }
    });
}

fn handle_drawing_pointer_down(
    app: &mut AppState,
    window: &AppWindow,
    page: i32,
    nx: f32,
    ny: f32,
) {
    let Some(doc_id) = app.active_document() else {
        return;
    };
    let Some(page_idx) = u32::try_from(page).ok().and_then(PageIndex::checked_new) else {
        return;
    };
    let pt = NormalizedPoint::clamped(nx, ny);
    if app.drawing.is_pan() {
        return;
    }
    if app.drawing.is_typewriter() {
        open_text_note_dialog(app, window, page_idx, pt);
        return;
    }
    if app.drawing.is_eraser() {
        erase_at_pointer_down(app, window, doc_id, page_idx, pt);
    } else {
        app.drawing.stroke_start_time = Some(std::time::Instant::now());
        app.drawing.stroke_start_point = Some(pt);
        app.drawing.active_stroke = Some(barepdf_core::InkStroke {
            page: page_idx,
            points: vec![pt.as_tuple()],
            color: app.drawing.drawing_color,
            width_pts: app.drawing.drawing_width_pts,
        });
        refresh_annotation_overlays(app, window);
    }
}

fn open_text_note_dialog(
    app: &AppState,
    window: &AppWindow,
    page_idx: PageIndex,
    pt: NormalizedPoint,
) {
    let color_index = match app.drawing.drawing_color {
        barepdf_core::InkColor::Black => 0,
        barepdf_core::InkColor::Red => 1,
        barepdf_core::InkColor::Blue => 2,
        barepdf_core::InkColor::Yellow => 3,
    };
    window.set_text_note_page_index(i32::try_from(page_idx.get()).unwrap_or(0));
    window.set_text_note_norm_x(pt.x);
    window.set_text_note_norm_y(pt.y);
    window.set_text_note_content("".into());
    window.set_text_note_color_index(color_index);
    window.set_text_note_dialog_open(true);
}

fn erase_at_pointer_down(
    app: &mut AppState,
    window: &AppWindow,
    doc_id: barepdf_core::DocumentId,
    page_idx: PageIndex,
    pt: NormalizedPoint,
) {
    app.drawing.last_eraser_point = Some((page_idx, pt));
    let radius = eraser_radius(app.drawing.drawing_eraser_size_index);
    let mut modified = false;
    let mut before = None;
    if let Some(ann) = app.drawing.annotations.get_mut(&doc_id) {
        if barepdf_core::would_erase_ink_stroke(
            &ann.strokes,
            page_idx,
            pt.as_tuple(),
            pt.as_tuple(),
            radius,
            radius,
        ) {
            let snapshot = ann.clone();
            modified = barepdf_core::erase_ink_strokes_along_segment(
                &mut ann.strokes,
                page_idx,
                pt.as_tuple(),
                pt.as_tuple(),
                radius,
                radius,
            );
            if modified {
                before = Some(snapshot);
            }
        }
    }
    if let Some(before) = before {
        app.drawing
            .annotation_history
            .entry(doc_id)
            .or_default()
            .push_snapshot(before);
    }
    if modified {
        app.drawing.committed_overlay_cache = None;
        app.drawing
            .page_overlay_cache
            .remove_page(doc_id, page_idx.get());
        update_drawing_undo_redo_ui(app, window);
        refresh_annotation_overlays(app, window);
    }
}

fn handle_drawing_pointer_move(
    app: &mut AppState,
    window: &AppWindow,
    page: i32,
    nx: f32,
    ny: f32,
) {
    if app.drawing.is_pan() || app.drawing.is_typewriter() {
        return;
    }
    let Some(doc_id) = app.active_document() else {
        return;
    };
    let Some(page_idx) = u32::try_from(page).ok().and_then(PageIndex::checked_new) else {
        return;
    };
    let pt = NormalizedPoint::clamped(nx, ny);
    if app.drawing.is_eraser() {
        let prev_pt = app
            .drawing
            .last_eraser_point
            .filter(|(p, _)| *p == page_idx)
            .map_or(pt, |(_, prev)| prev);
        app.drawing.last_eraser_point = Some((page_idx, pt));
        let radius = eraser_radius(app.drawing.drawing_eraser_size_index);
        if let Some(ann) = app.drawing.annotations.get_mut(&doc_id) {
            if barepdf_core::would_erase_ink_stroke(
                &ann.strokes,
                page_idx,
                prev_pt.as_tuple(),
                pt.as_tuple(),
                radius,
                radius,
            ) && barepdf_core::erase_ink_strokes_along_segment(
                &mut ann.strokes,
                page_idx,
                prev_pt.as_tuple(),
                pt.as_tuple(),
                radius,
                radius,
            ) {
                app.drawing.committed_overlay_cache = None;
                app.drawing
                    .page_overlay_cache
                    .remove_page(doc_id, page_idx.get());
                update_drawing_undo_redo_ui(app, window);
                let frame_started = std::time::Instant::now();
                refresh_annotation_overlays(app, window);
                record_pointer_move_frame_us(frame_started.elapsed().as_micros());
            }
        }
    } else {
        let start_pt = app.drawing.stroke_start_point;
        if let Some(stroke) = app.drawing.active_stroke.as_mut() {
            if stroke.page == page_idx && stroke.points.len() < 4096 {
                if stroke.points.len() == 1 {
                    let start = start_pt.map_or_else(
                        || stroke.points.first().copied().unwrap_or(pt.as_tuple()),
                        NormalizedPoint::as_tuple,
                    );
                    let dx = pt.x - start.0;
                    let dy = pt.y - start.1;
                    if (dx * dx + dy * dy).sqrt() < 0.002 {
                        return;
                    }
                }
                stroke.points.push(pt.as_tuple());
                let frame_started = std::time::Instant::now();
                refresh_annotation_overlays(app, window);
                record_pointer_move_frame_us(frame_started.elapsed().as_micros());
            }
        }
    }
}

fn handle_drawing_pointer_up(app: &mut AppState, window: &AppWindow, nx: f32, ny: f32) {
    if app.drawing.is_pan() || app.drawing.is_typewriter() {
        return;
    }
    let Some(doc_id) = app.active_document() else {
        return;
    };
    app.drawing.last_eraser_point = None;
    if app.drawing.is_eraser() {
        if let Some(ann) = app.drawing.annotations.get(&doc_id).cloned() {
            if let Some(history) = app.drawing.annotation_history.get_mut(&doc_id) {
                if history.undo_stack.last() == Some(&ann) {
                    history.undo_stack.pop();
                }
            }
        }
        update_drawing_undo_redo_ui(app, window);
        return;
    }
    finish_ink_stroke(app, window, doc_id, nx, ny);
}

fn finish_ink_stroke(
    app: &mut AppState,
    window: &AppWindow,
    doc_id: barepdf_core::DocumentId,
    nx: f32,
    ny: f32,
) {
    let start_time = app.drawing.stroke_start_time.take();
    let start_point = app.drawing.stroke_start_point.take();
    let Some(mut stroke) = app.drawing.active_stroke.take() else {
        return;
    };
    let duration_ms = start_time.map_or(u128::MAX, |t| t.elapsed().as_millis());
    let pt_up = NormalizedPoint::clamped(nx, ny);
    let total_movement = start_point.map_or(1.0, |sp| {
        let dx = pt_up.x - sp.x;
        let dy = pt_up.y - sp.y;
        (dx * dx + dy * dy).sqrt()
    });
    if duration_ms <= 120 && (stroke.points.len() <= 1 || total_movement < 0.004) {
        refresh_annotation_overlays(app, window);
        return;
    }
    if stroke.points.is_empty() {
        stroke.points.push(pt_up.as_tuple());
    }
    stroke.points = barepdf_core::smooth_ink_points(&stroke.points);
    let stroke_page = stroke.page;
    let ann = app.drawing.annotations.entry(doc_id).or_default();
    let before = ann.clone();
    ann.strokes.push(stroke);
    app.drawing
        .annotation_history
        .entry(doc_id)
        .or_default()
        .push_snapshot(before);
    app.drawing.committed_overlay_cache = None;
    app.drawing
        .page_overlay_cache
        .remove_page(doc_id, stroke_page.get());
    update_drawing_undo_redo_ui(app, window);
    refresh_annotation_overlays(app, window);
}

fn connect_drawing_pointer_callbacks(window: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let weak = window.as_weak();
    let state_down = state.clone();
    window.on_drawing_pointer_down(move |page, nx, ny| {
        if let Some(window) = weak.upgrade() {
            handle_drawing_pointer_down(&mut state_down.borrow_mut(), &window, page, nx, ny);
        }
    });

    let weak = window.as_weak();
    let state_move = state.clone();
    window.on_drawing_pointer_move(move |page, nx, ny| {
        if let Some(window) = weak.upgrade() {
            handle_drawing_pointer_move(&mut state_move.borrow_mut(), &window, page, nx, ny);
        }
    });

    let weak = window.as_weak();
    let state_up = state.clone();
    window.on_drawing_pointer_up(move |_page, nx, ny| {
        if let Some(window) = weak.upgrade() {
            handle_drawing_pointer_up(&mut state_up.borrow_mut(), &window, nx, ny);
        }
    });
}

fn connect_drawing_history_and_save_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
    dialogs: &Arc<PlatformFileDialogs>,
) {
    connect_drawing_history_callbacks(window, state);
    connect_drawing_discard_callback(window, state);
    connect_drawing_save_callbacks(window, state, scheduler, dialogs);
}

fn connect_drawing_history_callbacks(window: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let weak = window.as_weak();
    let state_undo = state.clone();
    window.on_drawing_undo(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let mut app = state_undo.borrow_mut();
        let Some(doc_id) = app.active_document() else {
            return;
        };
        let current_ann = app
            .drawing
            .annotations
            .get(&doc_id)
            .cloned()
            .unwrap_or_default();
        if let Some(history) = app.drawing.annotation_history.get_mut(&doc_id) {
            if let Some(prev) = history.undo(current_ann) {
                app.drawing.annotations.insert(doc_id, prev);
                app.drawing.committed_overlay_cache = None;
                app.drawing.page_overlay_cache.clear_document(doc_id);
                update_drawing_undo_redo_ui(&app, &window);
                refresh_annotation_overlays(&mut app, &window);
            }
        }
    });

    let weak = window.as_weak();
    let state_redo = state.clone();
    window.on_drawing_redo(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let mut app = state_redo.borrow_mut();
        let Some(doc_id) = app.active_document() else {
            return;
        };
        let current_ann = app
            .drawing
            .annotations
            .get(&doc_id)
            .cloned()
            .unwrap_or_default();
        if let Some(history) = app.drawing.annotation_history.get_mut(&doc_id) {
            if let Some(next) = history.redo(current_ann) {
                app.drawing.annotations.insert(doc_id, next);
                app.drawing.committed_overlay_cache = None;
                app.drawing.page_overlay_cache.clear_document(doc_id);
                update_drawing_undo_redo_ui(&app, &window);
                refresh_annotation_overlays(&mut app, &window);
            }
        }
    });

    let weak = window.as_weak();
    let state_clear_page = state.clone();
    window.on_drawing_clear_page(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let mut app = state_clear_page.borrow_mut();
        let current_page = app.current_page().get();
        let Some(doc_id) = app.active_document() else {
            return;
        };
        let has_page_annotations = app.drawing.annotations.get(&doc_id).is_some_and(|ann| {
            ann.strokes.iter().any(|s| s.page.get() == current_page)
                || ann.highlights.iter().any(|h| h.page.get() == current_page)
                || ann.signatures.iter().any(|s| s.page.get() == current_page)
                || ann
                    .free_texts
                    .iter()
                    .any(|ft| ft.page_index.get() == current_page)
        });
        if has_page_annotations {
            if let Some(ann) = app.drawing.annotations.get_mut(&doc_id) {
                let before = ann.clone();
                ann.strokes.retain(|s| s.page.get() != current_page);
                ann.highlights.retain(|h| h.page.get() != current_page);
                ann.signatures.retain(|s| s.page.get() != current_page);
                ann.free_texts
                    .retain(|ft| ft.page_index.get() != current_page);
                app.drawing
                    .annotation_history
                    .entry(doc_id)
                    .or_default()
                    .push_snapshot(before);
                app.drawing.committed_overlay_cache = None;
                app.drawing
                    .page_overlay_cache
                    .remove_page(doc_id, current_page);
                update_drawing_undo_redo_ui(&app, &window);
                refresh_annotation_overlays(&mut app, &window);
            }
        }
    });
}

fn connect_drawing_discard_callback(window: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let weak = window.as_weak();
    let state_discard = state.clone();
    window.on_discard_annotations(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        window.set_drawing_mode_active(false);
        let mut app = state_discard.borrow_mut();
        if let Some(doc_id) = app.active_document() {
            app.drawing.annotations.remove(&doc_id);
            app.drawing.annotation_history.remove(&doc_id);
        }
        app.drawing.active_stroke = None;
        app.drawing.committed_overlay_cache = None;
        if let Some(doc_id) = app.active_document() {
            app.drawing.page_overlay_cache.clear_document(doc_id);
        }
        update_drawing_undo_redo_ui(&app, &window);
        refresh_annotation_overlays(&mut app, &window);
    });
}

fn connect_drawing_save_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
    dialogs: &Arc<PlatformFileDialogs>,
) {
    let weak = window.as_weak();
    let state_save = state.clone();
    let scheduler_save = scheduler.clone();
    window.on_save_annotations(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        save_active_annotations(&state_save, &scheduler_save, &window, None);
    });

    let weak = window.as_weak();
    let state_save_as = state.clone();
    let scheduler_save_as = scheduler.clone();
    let dialogs_save_as = Arc::clone(dialogs);
    window.on_save_annotations_as(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let default_name = {
            let app = state_save_as.borrow();
            let Some(doc) = app.application.ready_document() else {
                return;
            };
            format!(
                "{}_annotated.pdf",
                doc.path()
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("document")
            )
        };
        let Some(output_path) = dialogs_save_as.save_file(&default_name) else {
            return;
        };
        save_active_annotations(
            &state_save_as,
            &scheduler_save_as,
            &window,
            Some(output_path),
        );
    });
}

fn connect_free_text_callbacks(window: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let weak = window.as_weak();
    let state_free_text = state.clone();
    window.on_request_add_free_text(move |page_idx, nx, ny, text, font_size, color_index| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let Ok(page_usize) = usize::try_from(page_idx) else {
            return;
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let mut app = state_free_text.borrow_mut();
        app.activate_drawing_tool(DrawingTool::Typewriter);
        sync_drawing_tool_ui(&app, &window);
        let color = match color_index {
            1 => [230, 50, 50, 255],
            2 => [30, 100, 220, 255],
            3 => [220, 180, 20, 255],
            _ => [0, 0, 0, 255],
        };
        add_free_text_annotation(
            &mut app,
            page_usize,
            nx,
            ny,
            text.to_string(),
            font_size,
            color,
        );
        update_drawing_undo_redo_ui(&app, &window);
        refresh_annotation_overlays(&mut app, &window);
    });
}

fn connect_signature_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    dialogs: Arc<PlatformFileDialogs>,
) {
    connect_signature_pad_callbacks(window, state);
    connect_signature_placement_callbacks(window, state, dialogs);
}

fn connect_signature_pad_callbacks(window: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let weak = window.as_weak();
    let state_open_sign = state.clone();
    window.on_open_sign_modal(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let thickness = {
            let mut app = state_open_sign.borrow_mut();
            app.drawing.sign_pad_strokes.clear();
            app.drawing.sign_pad_active_stroke = None;
            app.drawing.sign_uploaded_image = None;
            app.drawing.sign_pen_thickness
        };
        window.set_sign_pen_thickness(thickness);
        window.set_sign_pad_preview(Image::default());
        window.set_sign_has_preview(false);
        window.set_sign_tab_index(0);
        window.set_sign_modal_open(true);
    });

    let weak = window.as_weak();
    let state_sign_thick = state.clone();
    window.on_sign_pen_thickness_changed(move |thickness| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let preview = {
            let mut app = state_sign_thick.borrow_mut();
            app.drawing.sign_pen_thickness = thickness.clamp(0.5, 6.0);
            render_signature_pad_preview(
                &app.drawing.sign_pad_strokes,
                app.drawing.sign_pad_active_stroke.as_ref(),
                app.drawing.sign_uploaded_image.as_ref(),
                app.drawing.sign_pen_thickness,
            )
        };
        window.set_sign_pad_preview(preview);
    });

    connect_signature_pad_pointer_callbacks(window, state);
}

fn connect_signature_pad_pointer_callbacks(window: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let weak = window.as_weak();
    let state_sign_down = state.clone();
    window.on_sign_pad_pointer_down(move |nx, ny| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let preview = {
            let mut app = state_sign_down.borrow_mut();
            app.drawing.sign_uploaded_image = None;
            app.drawing.sign_pad_active_stroke =
                Some(vec![barepdf_core::NormalizedPoint::clamped(nx, ny)]);
            render_signature_pad_preview(
                &app.drawing.sign_pad_strokes,
                app.drawing.sign_pad_active_stroke.as_ref(),
                None,
                app.drawing.sign_pen_thickness,
            )
        };
        window.set_sign_pad_preview(preview);
        window.set_sign_has_preview(true);
    });

    let weak = window.as_weak();
    let state_sign_move = state.clone();
    window.on_sign_pad_pointer_move(move |nx, ny| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let preview = {
            let mut app = state_sign_move.borrow_mut();
            let thickness = app.drawing.sign_pen_thickness;
            let mut rendered = None;
            if let Some(stroke) = app.drawing.sign_pad_active_stroke.as_mut() {
                if stroke.len() < 2048 {
                    stroke.push(barepdf_core::NormalizedPoint::clamped(nx, ny));
                    rendered = Some(render_signature_pad_preview(
                        &app.drawing.sign_pad_strokes,
                        app.drawing.sign_pad_active_stroke.as_ref(),
                        None,
                        thickness,
                    ));
                }
            }
            rendered
        };
        if let Some(preview) = preview {
            window.set_sign_pad_preview(preview);
        }
    });

    let weak = window.as_weak();
    let state_sign_up = state.clone();
    window.on_sign_pad_pointer_up(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let outcome = {
            let mut app = state_sign_up.borrow_mut();
            app.drawing.sign_pad_active_stroke.take().map(|stroke| {
                if !stroke.is_empty() {
                    app.drawing.sign_pad_strokes.push(stroke);
                }
                let preview = render_signature_pad_preview(
                    &app.drawing.sign_pad_strokes,
                    None,
                    None,
                    app.drawing.sign_pen_thickness,
                );
                (preview, !app.drawing.sign_pad_strokes.is_empty())
            })
        };
        if let Some((preview, has_preview)) = outcome {
            window.set_sign_pad_preview(preview);
            window.set_sign_has_preview(has_preview);
        }
    });

    let weak = window.as_weak();
    let state_sign_clear = state.clone();
    window.on_sign_pad_clear(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        {
            let mut app = state_sign_clear.borrow_mut();
            app.drawing.sign_pad_strokes.clear();
            app.drawing.sign_pad_active_stroke = None;
            app.drawing.sign_uploaded_image = None;
        }
        window.set_sign_pad_preview(Image::default());
        window.set_sign_has_preview(false);
    });
}

fn connect_signature_placement_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    dialogs: Arc<PlatformFileDialogs>,
) {
    let weak = window.as_weak();
    let state_sign_img = state.clone();
    let dialogs_sign_img = dialogs;
    window.on_sign_pick_image(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let Some(path) = dialogs_sign_img.pick_image_file() else {
            return;
        };
        let queued = state_sign_img.borrow_mut().spawn_background_io(move || {
            let result = decode_image_rgba(&path)
                .map(barepdf_core::RawBitmap::into_parts)
                .map_err(|err| crate::infrastructure::format_error_with_source(&err));
            BackgroundUiEvent::SignatureImageDecoded { result }
        });
        if !queued {
            tracing::warn!("background I/O queue unavailable; signature image decode skipped");
            let lang = state_sign_img.borrow().preferences.language.resolve();
            show_banner(&window, barepdf_i18n::t(lang, "tools.error.busy"), true);
        }
    });

    let weak = window.as_weak();
    let state_sign_place = state.clone();
    window.on_sign_start_placement(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let current_page = state_sign_place.borrow().current_page().get();
        window.set_sign_modal_open(false);
        window.set_signature_placement_page(i32::try_from(current_page).unwrap_or(0));
        window.set_signature_box_x(0.35);
        window.set_signature_box_y(0.72);
        window.set_signature_box_w(0.28);
        window.set_signature_box_h(0.10);
        window.set_signature_placement_active(true);
    });

    let weak = window.as_weak();
    let state_sign_apply = state.clone();
    window.on_signature_apply(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let page_raw = window.get_signature_placement_page().max(0);
        let box_x = window.get_signature_box_x().clamp(0.0, 0.95);
        let box_y = window.get_signature_box_y().clamp(0.0, 0.95);
        let box_w = window.get_signature_box_w().clamp(0.05, 1.0);
        let box_h = window.get_signature_box_h().clamp(0.03, 1.0);
        let applied = {
            let mut app = state_sign_apply.borrow_mut();
            let Some(doc_id) = app.active_document() else {
                return;
            };
            let Ok(page) = u32::try_from(page_raw) else {
                drop(app);
                window.set_signature_placement_active(false);
                return;
            };
            let Some(stamp_page) = PageIndex::checked_new(page) else {
                drop(app);
                window.set_signature_placement_active(false);
                return;
            };
            let payload =
                if let Some((width, height, rgba)) = app.drawing.sign_uploaded_image.take() {
                    barepdf_core::SignaturePayload::Image {
                        width,
                        height,
                        rgba: Arc::from(rgba),
                    }
                } else if !app.drawing.sign_pad_strokes.is_empty() {
                    barepdf_core::SignaturePayload::Drawn(std::mem::take(
                        &mut app.drawing.sign_pad_strokes,
                    ))
                } else {
                    drop(app);
                    window.set_signature_placement_active(false);
                    return;
                };
            app.drawing.sign_pad_active_stroke = None;
            let stamp = barepdf_core::SignatureStamp {
                page: stamp_page,
                x_norm: box_x,
                y_norm: box_y,
                w_norm: box_w,
                h_norm: box_h,
                payload,
                stroke_width: app.drawing.sign_pen_thickness,
            };
            let ann = app.drawing.annotations.entry(doc_id).or_default();
            let before = ann.clone();
            ann.signatures.push(stamp);
            let history = app.drawing.annotation_history.entry(doc_id).or_default();
            history.push_snapshot(before);
            app.drawing.committed_overlay_cache = None;
            app.drawing.page_overlay_cache.remove_page(doc_id, page);
            let (can_undo, can_redo) = drawing_undo_redo_flags(&app);
            (can_undo, can_redo)
        };
        window.set_signature_placement_active(false);
        window.set_sign_pad_preview(Image::default());
        window.set_sign_has_preview(false);
        apply_drawing_undo_redo_ui(&window, applied.0, applied.1);
        refresh_annotation_overlays(&mut state_sign_apply.borrow_mut(), &window);
    });

    let weak = window.as_weak();
    window.on_signature_cancel(move || {
        if let Some(window) = weak.upgrade() {
            window.set_signature_placement_active(false);
        }
    });
}

fn save_active_annotations(
    state: &Rc<RefCell<AppState>>,
    _scheduler: &Rc<RenderScheduler>,
    _window: &AppWindow,
    save_as_path: Option<PathBuf>,
) {
    let (doc_id, source_path, annotations, password) = {
        let mut app = state.borrow_mut();
        if app.in_flight.annotation_save() {
            return;
        }
        let Some(doc) = app.application.ready_document() else {
            return;
        };
        let doc_id = doc.id();
        let Some(annotations) = app.drawing.annotations.get(&doc_id).cloned() else {
            return;
        };
        if annotations.is_empty() {
            return;
        }
        let source_path = doc.path().to_path_buf();
        let password = app.document_password(doc_id).cloned();
        app.in_flight.set_annotation_save(true);
        (doc_id, source_path, annotations, password)
    };
    let output_path = save_as_path.unwrap_or_else(|| source_path.clone());
    let queued = state.borrow_mut().spawn_background_io(move || {
        let result = crate::infrastructure::save_annotations_with_secret_password(
            &source_path,
            &annotations,
            &output_path,
            password.as_ref(),
        );
        BackgroundUiEvent::AnnotationsSaved {
            doc_id,
            output_path,
            result,
        }
    });
    if !queued {
        state.borrow_mut().in_flight.set_annotation_save(false);
    }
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

#[cfg(test)]
pub(super) fn erase_strokes_near(
    strokes: &mut Vec<barepdf_core::InkStroke>,
    page: PageIndex,
    nx: f32,
    ny: f32,
    radius: f32,
) -> bool {
    let r2 = radius * radius;
    let before = strokes.len();
    strokes.retain(|stroke| {
        if stroke.page != page {
            return true;
        }
        !stroke
            .points
            .iter()
            .any(|&(px, py)| (px - nx) * (px - nx) + (py - ny) * (py - ny) <= r2)
    });
    strokes.len() != before
}

pub(crate) fn add_free_text_annotation(
    app: &mut AppState,
    page_index: usize,
    norm_x: f32,
    norm_y: f32,
    text: String,
    font_size: f32,
    color_rgba: [u8; 4],
) {
    let Some(doc_id) = app.active_document() else {
        return;
    };
    let (pw, ph) = app
        .page_dimensions()
        .get(page_index)
        .copied()
        .unwrap_or_else(|| app.first_page_dimensions());

    let x = norm_x * pw;
    let y = (1.0 - norm_y) * ph;

    let Some(typed_page) = u32::try_from(page_index)
        .ok()
        .and_then(PageIndex::checked_new)
    else {
        return;
    };

    let annotation = barepdf_core::FreeTextAnnotation {
        id: uuid::Uuid::new_v4(),
        page_index: typed_page,
        x,
        y,
        text,
        font_size,
        color_rgba,
    };

    let before = app
        .drawing
        .annotations
        .get(&doc_id)
        .cloned()
        .unwrap_or_default();
    let ann = app.drawing.annotations.entry(doc_id).or_default();
    ann.free_texts.push(annotation);
    let history = app.drawing.annotation_history.entry(doc_id).or_default();
    history.push_snapshot(before);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::{OpenTab, ReadyDocument};
    use crate::infrastructure::pdf_runtime::{
        OutlineNode, PdfBackend, PdfDocument, TestPdfiumEngine as PdfiumEngine, TextSpan,
    };
    use barepdf_core::{
        DocumentId, FreeTextAnnotation, PageCount, PdfError, RawBitmap, Rotation, SecretPassword,
        UserPreferences,
    };
    use std::path::Path;
    use std::time::{Duration, Instant};

    fn decode_base64(value: &str) -> Vec<u8> {
        let mut output = Vec::with_capacity(value.len() * 3 / 4);
        let mut accumulator = 0_u32;
        let mut bits = 0_u8;
        for byte in value.bytes() {
            let chunk = match byte {
                b'A'..=b'Z' => byte - b'A',
                b'a'..=b'z' => byte - b'a' + 26,
                b'0'..=b'9' => byte - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                b'=' => break,
                _ => continue,
            };
            accumulator = (accumulator << 6) | u32::from(chunk);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                let byte = u8::try_from((accumulator >> bits) & 0xFF).unwrap_or(0);
                output.push(byte);
                accumulator &= (1_u32 << bits) - 1;
            }
        }
        output
    }

    fn create_encrypted_test_pdf(path: &Path) {
        const PDF: &str = "JVBERi0xLjMKJeLjz9MKMSAwIG9iago8PAovUHJvZHVjZXIgPDhjOGU0MjU5ZDc+Cj4+CmVuZG9iagoyIDAgb2JqCjw8Ci9UeXBlIC9QYWdlcwovQ291bnQgMQovS2lkcyBbIDQgMCBSIF0KPj4KZW5kb2JqCjMgMCBvYmoKPDwKL1R5cGUgL0NhdGFsb2cKL1BhZ2VzIDIgMCBSCj4+CmVuZG9iago0IDAgb2JqCjw8Ci9UeXBlIC9QYWdlCi9SZXNvdXJjZXMgPDwKPj4KL01lZGlhQm94IFsgMC4wIDAuMCA3MiA3MiBdCi9QYXJlbnQgMiAwIFIKPj4KZW5kb2JqCjUgMCBvYmoKPDwKL1YgMgovUiAzCi9MZW5ndGggMTI4Ci9QIDQyOTQ5NjcyOTIKL0ZpbHRlciAvU3RhbmRhcmQKL08gPDBjYzhjMzkyODQ4YzY0NTA5YTc1Zjk2ZjkwOTQ0MDk4NTZiNWJmYTRlMjA2ZDM5ZjNkYTQ3NjZkMzVhNDQzZTA+Ci9VIDwwMWQ5M2FhOGRhODk2ZDdmNmFkYjJlNmVhYTNlZjlmMDI4YmY0ZTVlNGU3NThhNDE2NDAwNGU1NmZmZmEwMTA4Pgo+PgplbmRvYmoKeHJlZgowIDYKMDAwMDAwMDAwMCA2NTUzNSBmIAowMDAwMDAwMDE1IDAwMDAwIG4gCjAwMDAwMDAwNTkgMDAwMDAgbiAKMDAwMDAwMDExOCAwMDAwMCBuIAowMDAwMDAwMTY3IDAwMDAwIG4gCjAwMDAwMDAyNTkgMDAwMDAgbiAKdHJhaWxlcgo8PAovU2l6ZSA2Ci9Sb290IDMgMCBSCi9JbmZvIDEgMCBSCi9JRCBbIDw2NDY2NjM2MTY2MzUzNDMyMzczOTMwMzMzMjMwMzY2NDY0MzEzMTM0MzQzMTY0MzA2MjM1NjI2MTM5MzYzMTYyPiA8NjQ2NjM2MTY2MzUzNDMyMzczOTMwMzMzMjMwMzY2NDY0MzEzMTM0MzQzMTY0MzA2MjM1NjI2MTM5MzYzMTYyPiBdCi9FbmNyeXB0IDUgMCBSCj4+CnN0YXJ0eHJlZgo0NzQKJSVFT0YK";
        std::fs::write(path, decode_base64(PDF)).expect("write encrypted PDF fixture");
    }

    struct MockPdfDoc;
    impl PdfDocument for MockPdfDoc {
        fn page_count(&self) -> Result<PageCount, PdfError> {
            Ok(PageCount::ONE)
        }
        fn page_dimensions(&self, _page_index: PageIndex) -> Result<(f32, f32), PdfError> {
            Ok((72.0, 72.0))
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
        ) -> Result<barepdf_core::PageTextGeometry, PdfError> {
            Ok(barepdf_core::PageTextGeometry {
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
    fn save_active_annotations_uses_active_document_password_in_background() {
        crate::presentation::test_support::run_on_ui_thread(|| {
            let dir = tempfile::tempdir().expect("tempdir");
            let source = dir.path().join("encrypted_active.pdf");
            let output = dir.path().join("encrypted_active_annotated.pdf");
            create_encrypted_test_pdf(&source);

            let window = AppWindow::new().expect("window");
            let state = Rc::new(RefCell::new(AppState::new(UserPreferences::default())));
            let scheduler = Rc::new(
                RenderScheduler::spawn(MockBackend, barepdf_core::MemoryBudget::default())
                    .expect("scheduler spawns"),
            );

            let OpenTab::Created(tab_id) = state
                .borrow_mut()
                .application
                .tabs
                .open(source.clone(), "encrypted_active.pdf".into())
            else {
                panic!("expected created tab");
            };
            let doc_id = DocumentId::new(tab_id.get()).expect("non-zero doc id");
            {
                let mut app = state.borrow_mut();
                if let Some(tab) = app.application.tabs.active_mut() {
                    tab.document.active = Some(ReadyDocument::new(
                        doc_id,
                        source.clone(),
                        PageCount::ONE,
                        Instant::now(),
                    ));
                }
                app.set_pending_document_password(
                    doc_id,
                    Some(SecretPassword::new("right-password".into())),
                );
                app.finalize_opened_document_password(doc_id);
                let ann = app.drawing.annotations.entry(doc_id).or_default();
                ann.free_texts.push(FreeTextAnnotation {
                    id: uuid::Uuid::new_v4(),
                    page_index: PageIndex::zero(),
                    x: 4.0,
                    y: 36.0,
                    text: "SAVED-OK".into(),
                    font_size: 6.0,
                    color_rgba: [0, 0, 0, 255],
                });
            }

            save_active_annotations(&state, &scheduler, &window, Some(output.clone()));
            assert!(state.borrow().in_flight.annotation_save());

            let deadline = Instant::now() + Duration::from_secs(10);
            let event = loop {
                if let Some(ev) = state.borrow().try_recv_background_io() {
                    break ev;
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for background annotation save"
                );
                std::thread::sleep(Duration::from_millis(5));
            };

            let BackgroundUiEvent::AnnotationsSaved {
                doc_id: saved_doc_id,
                output_path,
                result,
            } = event
            else {
                panic!("unexpected background event");
            };
            assert_eq!(saved_doc_id, doc_id);
            assert_eq!(output_path, output);
            assert!(result.is_ok(), "unexpected error: {result:?}");

            handle_background_ui_event(
                BackgroundUiEvent::AnnotationsSaved {
                    doc_id: saved_doc_id,
                    output_path,
                    result,
                },
                &window,
                &state,
                &scheduler,
            );
            assert!(!state.borrow().in_flight.annotation_save());
            // Save As opens the saved copy in a new tab while keeping the original source password
            // and seeding the pending password for the encrypted saved copy.
            assert_eq!(
                state
                    .borrow()
                    .document_password(doc_id)
                    .map(SecretPassword::expose),
                Some("right-password")
            );
            assert_saved_encrypted_pdf_and_password(&state, doc_id, &output, &scheduler);
        });
    }

    fn assert_saved_encrypted_pdf_and_password(
        state: &Rc<RefCell<AppState>>,
        doc_id: DocumentId,
        output: &Path,
        scheduler: &Rc<RenderScheduler>,
    ) {
        let new_doc_id = DocumentId::new(
            state
                .borrow()
                .application
                .tabs
                .active_id()
                .expect("new tab")
                .get(),
        )
        .expect("non-zero doc id");
        assert_ne!(new_doc_id, doc_id);
        assert_eq!(
            state
                .borrow()
                .pending_document_password(new_doc_id)
                .map(SecretPassword::expose),
            Some("right-password")
        );

        let engine = PdfiumEngine::new().expect("pdfium engine");
        assert!(matches!(
            engine.open_path(output, None),
            Err(PdfError::PasswordRequired)
        ));
        let saved_doc = engine
            .open_path(output, Some("right-password"))
            .expect("open annotated output with password");
        let annots = saved_doc
            .annotations(PageIndex::zero())
            .expect("read native annotations");
        assert!(
            annots.iter().any(|record| matches!(
                record,
                barepdf_core::AnnotationRecord::FreeText { text, .. } if text == "SAVED-OK"
            )),
            "expected callback-saved native annotation text, got: {annots:?}"
        );

        let _ = scheduler.shutdown();
    }

    #[test]
    fn profile_writer_serializes_lines_in_order_without_corruption() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("profile.jsonl");
        let (sender, receiver) = std::sync::mpsc::sync_channel::<String>(PROFILE_QUEUE_CAPACITY);
        let writer_path = path.clone();
        let handle = std::thread::Builder::new()
            .name("barepdf-profile-io-test".into())
            .spawn(move || {
                let file = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&writer_path)
                    .expect("open profile file");
                let mut writer = std::io::BufWriter::new(file);
                write_profile_lines(&mut writer, &receiver);
            })
            .expect("spawn test writer");

        sender
            .try_send("{\"first_bitmap_ms\":12.34}\n".to_string())
            .expect("send first line");
        for i in 0..10u128 {
            sender
                .try_send(format!("{{\"pointer_move_frame_us\":{i}}}\n"))
                .expect("send frame line");
        }
        drop(sender);
        handle.join().expect("join test writer");

        let content = std::fs::read_to_string(&path).expect("read profile file");
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 11);
        assert_eq!(lines[0], "{\"first_bitmap_ms\":12.34}");
        for i in 0..10 {
            assert_eq!(lines[i + 1], format!("{{\"pointer_move_frame_us\":{i}}}"));
        }
    }
}
