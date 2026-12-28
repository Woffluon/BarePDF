use super::super::super::models::refresh_annotation_overlays;
use super::super::super::state::{AppState, NormalizedPoint, ERASER_RADII};
use super::{record_pointer_move_frame_us, update_drawing_undo_redo_ui};
use barepdf_core::PageIndex;
use barepdf_ui::AppWindow;

pub(super) fn eraser_radius(index: usize) -> f32 {
    ERASER_RADII.get(index).copied().unwrap_or(0.028)
}

pub(super) fn erase_at_pointer_down(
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

pub(super) fn erase_at_pointer_move(
    app: &mut AppState,
    window: &AppWindow,
    doc_id: barepdf_core::DocumentId,
    page_idx: PageIndex,
    pt: NormalizedPoint,
) {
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
}

pub(super) fn finish_eraser_stroke(
    app: &mut AppState,
    window: &AppWindow,
    doc_id: barepdf_core::DocumentId,
) {
    if let Some(ann) = app.drawing.annotations.get(&doc_id).cloned() {
        if let Some(history) = app.drawing.annotation_history.get_mut(&doc_id) {
            if history.undo_stack.last() == Some(&ann) {
                history.undo_stack.pop();
            }
        }
    }
    update_drawing_undo_redo_ui(app, window);
}

#[cfg(test)]
pub(in crate::presentation::callbacks) fn erase_strokes_near(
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
