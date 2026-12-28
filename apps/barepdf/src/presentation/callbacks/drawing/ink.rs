use super::super::super::models::refresh_annotation_overlays;
use super::super::super::state::{AppState, DrawingTool, NormalizedPoint, ERASER_RADII};
use super::eraser::{
    erase_at_pointer_down, erase_at_pointer_move, eraser_radius, finish_eraser_stroke,
};
use super::{
    apply_drawing_tool_flags, apply_drawing_undo_redo_ui, drawing_tool_flags,
    drawing_undo_redo_flags, record_pointer_move_frame_us, sync_drawing_tool_ui,
    update_drawing_undo_redo_ui,
};
use barepdf_core::PageIndex;
use barepdf_ui::AppWindow;
use slint::ComponentHandle;
use std::cell::RefCell;
use std::rc::Rc;

pub(super) fn connect_drawing_tool_callbacks(window: &AppWindow, state: &Rc<RefCell<AppState>>) {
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
        erase_at_pointer_move(app, window, doc_id, page_idx, pt);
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
        finish_eraser_stroke(app, window, doc_id);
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

pub(super) fn connect_drawing_pointer_callbacks(window: &AppWindow, state: &Rc<RefCell<AppState>>) {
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

pub(super) fn connect_free_text_callbacks(window: &AppWindow, state: &Rc<RefCell<AppState>>) {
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
