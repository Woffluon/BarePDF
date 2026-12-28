use super::super::super::models::{refresh_annotation_overlays, render_signature_pad_preview};
use super::super::super::state::{AppState, BackgroundUiEvent};
use super::super::super::ui::show_banner;
use super::{apply_drawing_undo_redo_ui, drawing_undo_redo_flags};
use crate::infrastructure::platform::{decode_image_rgba, PlatformFileDialogs};
use barepdf_core::PageIndex;
use barepdf_i18n::LanguageExt as _;
use barepdf_ui::AppWindow;
use slint::{ComponentHandle, Image};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

pub(super) fn connect_signature_callbacks(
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
