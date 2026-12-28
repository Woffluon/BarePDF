use super::super::super::models::refresh_annotation_overlays;
use super::super::super::state::{AppState, BackgroundUiEvent};
use super::update_drawing_undo_redo_ui;
use crate::infrastructure::platform::PlatformFileDialogs;
use barepdf_render::RenderScheduler;
use barepdf_ui::AppWindow;
use slint::ComponentHandle;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

pub(super) fn connect_drawing_history_and_save_callbacks(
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

pub(super) fn save_active_annotations(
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
