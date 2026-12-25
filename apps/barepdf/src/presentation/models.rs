#![allow(clippy::cast_possible_wrap, clippy::cast_precision_loss)]

use super::state::{ActiveStrokeStamp, AppState, CommittedOverlayCache};
use super::ui::{
    compute_search_highlights, compute_selection_boxes, ensure_layout, visible_page_indices,
};
use barepdf_core::{InkStroke, SignaturePayload, ViewingMode};
use barepdf_i18n::{t, LanguageExt as _, ResolvedLanguage};
use barepdf_render::RenderKind;
use barepdf_ui::{AppWindow, CustomThemeItem, FreeTextItem, PageItem, TabItem, ThumbnailItem};
use slint::{Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};

pub(crate) const PAGE_ANNOTATION_BUDGET: usize = 8 * 1024 * 1024;

pub(crate) fn compute_overlay_dimensions(page_w_pt: f32, page_height_pt: f32) -> (u32, u32) {
    let pw = page_w_pt.max(1.0);
    let ph = page_height_pt.max(1.0);
    let (mut w, mut h) = if pw <= ph {
        let w = 1200.0_f32;
        let ratio = ph / pw;
        let h = if (ratio - std::f32::consts::SQRT_2).abs() < 0.002 {
            1697.0
        } else {
            (w * ratio).round()
        };
        (w, h)
    } else {
        let h = 1200.0_f32;
        let ratio = pw / ph;
        let w = if (ratio - std::f32::consts::SQRT_2).abs() < 0.002 {
            1697.0
        } else {
            (h * ratio).round()
        };
        (w, h)
    };
    let max_pixels = (PAGE_ANNOTATION_BUDGET / 4) as f32;
    let total_pixels = w * h;
    if total_pixels > max_pixels {
        let scale = (max_pixels / total_pixels).sqrt();
        w = (w * scale).floor().max(1.0);
        h = (h * scale).floor().max(1.0);
    }
    let to_u32 = |val: f32| -> u32 {
        let max_u32 = f32::from(u16::MAX);
        let mut lo = 1_u32;
        let mut hi = u32::from(u16::MAX);
        let clamped = val.clamp(1.0, max_u32);
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            if f32::from(u16::try_from(mid).unwrap_or(u16::MAX)) <= clamped {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        lo
    };
    (to_u32(w), to_u32(h))
}

fn spread_pages(
    viewing_mode: ViewingMode,
    current_page: u32,
    page_count: u32,
) -> (u32, Option<u32>) {
    match viewing_mode {
        ViewingMode::TwoPageSpread => {
            let first = current_page & !1;
            let second = (first + 1 < page_count).then_some(first + 1);
            (first, second)
        }
        ViewingMode::BookMode => {
            if current_page == 0 {
                (0, None)
            } else {
                let first = 1 + ((current_page - 1) & !1);
                let second = (first + 1 < page_count).then_some(first + 1);
                (first, second)
            }
        }
        ViewingMode::ContinuousVertical | ViewingMode::SinglePage => (current_page, None),
    }
}

fn clamped_f32_to_u32(val: f32, max_val: u32) -> u32 {
    let clamped_hi = max_val.min(u32::from(u16::MAX));
    let mut lo = 0_u32;
    let mut hi = clamped_hi;
    let rounded = val.round().max(0.0);
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if f32::from(u16::try_from(mid).unwrap_or(u16::MAX)) <= rounded {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

fn clamped_f32_to_u8(val: f32) -> u8 {
    let rounded = val.round().clamp(0.0, 255.0);
    let mut lo = 0_u8;
    let mut hi = 255_u8;
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if f32::from(mid) <= rounded {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

fn f32_to_i32_clamped(val: f32, limit: u32) -> i32 {
    let clamped_u32 = clamped_f32_to_u32(val, limit);
    i32::try_from(clamped_u32).unwrap_or(i32::MAX)
}

pub(crate) fn apply_rotation_to_dimensions(
    dimensions: (f32, f32),
    rotation: barepdf_core::Rotation,
) -> (f32, f32) {
    let (w, h) = dimensions;
    let pw = if w.is_finite() && w > 0.0 {
        w.max(1.0)
    } else {
        612.0
    };
    let ph = if h.is_finite() && h > 0.0 {
        h.max(1.0)
    } else {
        792.0
    };
    match rotation {
        barepdf_core::Rotation::Degrees90 | barepdf_core::Rotation::Degrees270 => (ph, pw),
        barepdf_core::Rotation::Degrees0 | barepdf_core::Rotation::Degrees180 => (pw, ph),
    }
}

pub(crate) fn sync_presentation_page_dimensions(app: &AppState, window: &AppWindow) {
    let raw_dims = app
        .page_dimensions
        .get(app.current_page as usize)
        .copied()
        .unwrap_or(app.first_page_dimensions);
    let (pw, ph) = apply_rotation_to_dimensions(raw_dims, app.rotation);
    window.set_presentation_page_width(pw);
    window.set_presentation_page_height(ph);
}

fn sync_spread_page_properties(app: &mut AppState, window: &AppWindow) {
    let (first_page, second_page) =
        spread_pages(app.viewing_mode, app.current_page, app.page_count());
    if let Some(page) = app.layout.pages.get(first_page as usize) {
        window.set_page_display_width(page.width as f32);
        window.set_page_display_height(page.height as f32);
        let page_width = app
            .page_dimensions
            .get(first_page as usize)
            .map_or(app.first_page_dimensions.0, |dimensions| dimensions.0)
            .max(1.0);
        let effective_zoom = page.width as f32 / page_width;
        window.set_zoom_str(SharedString::from(format!(
            "{}%",
            (effective_zoom * 100.0).round()
        )));
    }

    if let Some(second_page) = second_page {
        window.set_has_second_spread_page(true);
        window.set_second_page_index(second_page as i32);
        if let Some(second_layout) = app.layout.pages.get(second_page as usize) {
            window.set_second_page_width(second_layout.width as f32);
            window.set_second_page_height(second_layout.height as f32);
        }
        let second_image = app
            .active_document()
            .and_then(|doc| app.page_images.get(doc, second_page, RenderKind::Page))
            .unwrap_or_default();
        window.set_second_page_image(second_image);
    } else {
        window.set_has_second_spread_page(false);
    }

    if let Some(doc) = app.active_document() {
        if let Some(img) = app.page_images.get(doc, first_page, RenderKind::Page) {
            window.set_page_bitmap(img);
        }
    }
}

pub(crate) fn refresh_page_model(app: &mut AppState, window: &AppWindow) {
    ensure_layout(app);
    let indices = visible_page_indices(app, window);
    app.visible_page_indices.clone_from(&indices);

    let existing_model = window.get_visible_pages();
    let reuse_in_place = existing_model.row_count() == indices.len();
    let mut new_items = (!reuse_in_place).then(|| Vec::with_capacity(indices.len()));
    for (row, &index) in indices.iter().enumerate() {
        let Some((page_w, page_h, y_offset)) = app
            .layout
            .pages
            .get(index as usize)
            .map(|p| (p.width as f32, p.height as f32, p.y_offset))
        else {
            continue;
        };
        let image = app
            .active_document()
            .and_then(|document| app.page_images.get(document, index, RenderKind::Page));
        let has_bitmap = image.is_some();
        let selection_boxes = compute_selection_boxes(app, index, page_w, page_h);
        let search_highlights = compute_search_highlights(app, index, page_w, page_h);
        let selection_model = if selection_boxes.is_empty() {
            ModelRc::default()
        } else {
            ModelRc::new(VecModel::from(selection_boxes))
        };
        let search_model = if search_highlights.is_empty() {
            ModelRc::default()
        } else {
            ModelRc::new(VecModel::from(search_highlights))
        };
        let page_index = index as i32;
        let existing_number = reuse_in_place
            .then(|| existing_model.row_data(row))
            .flatten()
            .filter(|prev| prev.page_index == page_index)
            .map(|prev| prev.page_number);
        let item = PageItem {
            page_index,
            page_number: existing_number
                .unwrap_or_else(|| SharedString::from((index + 1).to_string())),
            width: page_w,
            height: page_h,
            y_offset,
            bitmap: image.unwrap_or_default(),
            has_bitmap,
            selection_boxes: selection_model,
            search_highlights: search_model,
        };
        if let Some(items) = new_items.as_mut() {
            items.push(item);
        } else {
            existing_model.set_row_data(row, item);
        }
    }
    if let Some(items) = new_items {
        window.set_visible_pages(ModelRc::new(VecModel::from(items)));
    }
    sync_spread_page_properties(app, window);
    sync_presentation_page_dimensions(app, window);
    refresh_annotation_overlays(app, window);
}

fn collect_touched_pages(
    doc_annotations: Option<&barepdf_core::DocumentAnnotations>,
) -> std::collections::BTreeSet<u32> {
    doc_annotations.map_or_else(std::collections::BTreeSet::new, |ann| {
        let mut pages = std::collections::BTreeSet::new();
        for stroke in &ann.strokes {
            pages.insert(stroke.page.get());
        }
        for quad in &ann.highlights {
            pages.insert(quad.page.get());
        }
        for stamp in &ann.signatures {
            pages.insert(stamp.page.get());
        }
        pages
    })
}

fn build_free_texts_model(
    app: &AppState,
    doc_annotations: Option<&barepdf_core::DocumentAnnotations>,
) -> ModelRc<FreeTextItem> {
    let Some(ann) = doc_annotations else {
        return ModelRc::new(VecModel::default());
    };
    let items: Vec<FreeTextItem> = ann
        .free_texts
        .iter()
        .map(|ft| {
            let (pw, ph) = app
                .page_dimensions
                .get(ft.page_index.get() as usize)
                .copied()
                .unwrap_or(app.first_page_dimensions);
            let x_ratio = if pw > 0.0 {
                (ft.x / pw).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let y_ratio = if ph > 0.0 {
                ((ph - ft.y) / ph).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let [r, g, b, a] = ft.color_rgba;
            FreeTextItem {
                page_index: ft.page_index.get() as i32,
                x_ratio,
                y_ratio,
                text: SharedString::from(ft.text.as_str()),
                font_size: ft.font_size,
                color: slint::Color::from_argb_u8(a, r, g, b),
            }
        })
        .collect();
    ModelRc::new(VecModel::from(items))
}

fn set_second_overlay(app: &mut AppState, window: &AppWindow, second_page: Option<u32>) {
    if let Some(page) = second_page {
        let second_overlay = render_page_annotation_overlay(app, page, None);
        window.set_second_page_has_annotation_overlay(second_overlay.size().width > 0);
        window.set_second_page_annotation_overlay(second_overlay);
    } else {
        window.set_second_page_has_annotation_overlay(false);
        window.set_second_page_annotation_overlay(Image::default());
    }
}

pub(crate) fn refresh_annotation_overlays(app: &mut AppState, window: &AppWindow) {
    let doc_annotations = app
        .active_document()
        .and_then(|doc| app.drawing.annotations.get(&doc));
    let has_unsaved = doc_annotations.is_some_and(|a| !a.is_empty());
    window.set_has_unsaved_annotations(has_unsaved);

    let (first_page, second_page) =
        spread_pages(app.viewing_mode, app.current_page, app.page_count());
    if let Some(stroke) = app.drawing.active_stroke.clone() {
        let stroke_page = stroke.page.get();
        window.set_current_annotation_page_index(stroke_page as i32);
        // Drop the UI property's reference first so `working_buffer` can be
        // updated in place when uniquely owned instead of cloning the whole frame.
        window.set_current_page_annotation_overlay(Image::default());
        let overlay = render_page_annotation_overlay(app, stroke_page, Some(&stroke));
        window.set_current_page_has_annotation_overlay(overlay.size().width > 0);
        window.set_current_page_annotation_overlay(overlay);

        if app.viewing_mode == ViewingMode::TwoPageSpread
            || app.viewing_mode == ViewingMode::BookMode
        {
            let other = second_page.map(|sp| {
                if stroke_page == first_page {
                    sp
                } else {
                    first_page
                }
            });
            set_second_overlay(app, window, other);
        }
        return;
    }

    let has_free_texts = doc_annotations.is_some_and(|a| !a.free_texts.is_empty());
    if has_free_texts || window.get_page_free_texts().row_count() != 0 {
        window.set_page_free_texts(build_free_texts_model(app, doc_annotations));
    }

    let touched = (app.viewing_mode == ViewingMode::ContinuousVertical && has_unsaved)
        .then(|| collect_touched_pages(doc_annotations));

    window.set_current_annotation_page_index(first_page as i32);
    let current_overlay = render_page_annotation_overlay(app, first_page, None);
    window.set_current_page_has_annotation_overlay(current_overlay.size().width > 0);
    window.set_current_page_annotation_overlay(current_overlay);
    set_second_overlay(app, window, second_page);

    if let Some(touched) = touched {
        let visible = if touched.is_empty() {
            Vec::new()
        } else {
            visible_page_indices(app, window)
        };
        let page_count = app.page_count();
        let mut overlays = Vec::with_capacity(page_count as usize);
        for page_idx in 0..page_count {
            if page_idx == first_page {
                overlays.push(Image::default());
            } else if touched.contains(&page_idx) && visible.contains(&page_idx) {
                overlays.push(committed_overlay_cached(app, page_idx));
            } else {
                overlays.push(Image::default());
            }
        }
        window.set_page_annotation_overlays(ModelRc::new(VecModel::from(overlays)));
    } else if !has_unsaved && window.get_page_annotation_overlays().row_count() != 0 {
        window.set_page_annotation_overlays(ModelRc::default());
    }
}

/// Returns the committed (no active stroke) overlay for `page`, serving an
/// unchanged page from the per-page overlay cache and re-rendering + storing
/// it otherwise. Used by the continuous-mode overlay list refresh.
fn committed_overlay_cached(app: &mut AppState, page: u32) -> Image {
    let (width, height) = overlay_dimensions_for_page(app, page);
    if width == 0 || height == 0 {
        return render_page_annotation_overlay(app, page, None);
    }
    if let Some(doc_id) = app.active_document() {
        if let Some(cached) = app
            .drawing
            .page_overlay_cache
            .get(doc_id, page, width, height)
        {
            return cached;
        }
        let image = render_page_annotation_overlay(app, page, None);
        app.drawing
            .page_overlay_cache
            .insert(doc_id, page, width, height, image.clone());
        image
    } else {
        render_page_annotation_overlay(app, page, None)
    }
}

fn overlay_dimensions_for_page(app: &AppState, page: u32) -> (u32, u32) {
    let (pw, ph) = app
        .page_dimensions
        .get(page as usize)
        .copied()
        .unwrap_or(app.first_page_dimensions);
    compute_overlay_dimensions(pw, ph)
}

fn draw_highlights_on_overlay(
    bytes: &mut [u8],
    width: u32,
    height: u32,
    annotations: &barepdf_core::DocumentAnnotations,
    page: u32,
) {
    for h_rect in annotations
        .highlights
        .iter()
        .filter(|h_rect| h_rect.page.get() == page)
    {
        let x0 = clamped_f32_to_u32(h_rect.x_norm * width as f32, width);
        let y0 = clamped_f32_to_u32(h_rect.y_norm * height as f32, height);
        let x1 = clamped_f32_to_u32((h_rect.x_norm + h_rect.w_norm) * width as f32, width);
        let y1 = clamped_f32_to_u32((h_rect.y_norm + h_rect.h_norm) * height as f32, height);
        for y in y0..y1 {
            for x in x0..x1 {
                blend_pixel_safe(bytes, width, x, y, (250, 204, 21, 96));
            }
        }
    }
}

fn draw_signature_image_in_box(
    bytes: &mut [u8],
    canvas_w: u32,
    canvas_h: u32,
    rect: (i32, i32, i32, i32),
    img_w: u32,
    img_h: u32,
    rgba: &[u8],
) {
    let (bx, by, bw, bh) = rect;
    let expected_len = usize::try_from(img_w)
        .ok()
        .and_then(|w_px| w_px.checked_mul(usize::try_from(img_h).ok()?))
        .and_then(|px| px.checked_mul(4));
    if img_w == 0 || img_h == 0 || expected_len.is_none_or(|need| rgba.len() < need) {
        return;
    }
    let Ok(img_w_usize) = usize::try_from(img_w) else {
        return;
    };
    let src_width_u64 = u64::from(img_w);
    let src_height_u64 = u64::from(img_h);
    let max_src_x = src_width_u64 - 1;
    let max_src_y = src_height_u64 - 1;
    let dst_width_u64 = u64::from(bw.unsigned_abs().max(1));
    let dst_height_u64 = u64::from(bh.unsigned_abs().max(1));
    for dy in 0..bh {
        let py = by + dy;
        if py < 0 || py >= canvas_h as i32 {
            continue;
        }
        let Ok(sy) = usize::try_from(
            (u64::from(dy.unsigned_abs()) * src_height_u64 / dst_height_u64).min(max_src_y),
        ) else {
            continue;
        };
        let Some(row_offset) = sy.checked_mul(img_w_usize) else {
            continue;
        };
        for dx in 0..bw {
            let px = bx + dx;
            if px < 0 || px >= canvas_w as i32 {
                continue;
            }
            let Ok(sx) = usize::try_from(
                (u64::from(dx.unsigned_abs()) * src_width_u64 / dst_width_u64).min(max_src_x),
            ) else {
                continue;
            };
            let Some(idx) = row_offset.checked_add(sx).and_then(|p| p.checked_mul(4)) else {
                continue;
            };
            let Some(pixel) = idx.checked_add(4).and_then(|end| rgba.get(idx..end)) else {
                continue;
            };
            let c = (pixel[0], pixel[1], pixel[2], pixel[3]);
            blend_pixel_safe(bytes, canvas_w, px.cast_unsigned(), py.cast_unsigned(), c);
        }
    }
}

fn draw_signatures_on_overlay(
    bytes: &mut [u8],
    canvas_w: u32,
    canvas_h: u32,
    annotations: &barepdf_core::DocumentAnnotations,
    page: u32,
) {
    for sig in annotations
        .signatures
        .iter()
        .filter(|s| s.page.get() == page)
    {
        let bx = f32_to_i32_clamped(sig.x_norm * canvas_w as f32, canvas_w);
        let by = f32_to_i32_clamped(sig.y_norm * canvas_h as f32, canvas_h);
        let bw = f32_to_i32_clamped((sig.w_norm * canvas_w as f32).max(1.0), canvas_w);
        let bh = f32_to_i32_clamped((sig.h_norm * canvas_h as f32).max(1.0), canvas_h);
        match &sig.payload {
            SignaturePayload::Drawn(polylines) => {
                for line in polylines {
                    draw_normalized_polyline_in_box(
                        bytes,
                        canvas_w,
                        canvas_h,
                        (bx, by, bw, bh),
                        line,
                        (20, 20, 40, 255),
                        2.5,
                    );
                }
            }
            SignaturePayload::Image {
                width: img_w,
                height: img_h,
                rgba,
            } => draw_signature_image_in_box(
                bytes,
                canvas_w,
                canvas_h,
                (bx, by, bw, bh),
                *img_w,
                *img_h,
                rgba,
            ),
        }
    }
}

fn update_cached_active_stroke(
    cached: &mut CommittedOverlayCache,
    page: u32,
    w: u32,
    h: u32,
    active_stroke: Option<&InkStroke>,
) {
    let Some(stroke) = active_stroke.filter(|s| s.page.get() == page) else {
        if let Some(rect) = cached.dirty_rect.take() {
            restore_dirty_rect(
                cached.working_buffer.make_mut_bytes(),
                &cached.pixels,
                w,
                rect,
            );
        }
        cached.rendered_stroke = None;
        return;
    };

    let color = stroke.color.rgba();
    let radius = ink_stroke_radius(w, stroke.width_pts);
    let can_append = cached.rendered_stroke.as_ref().and_then(|prev| {
        let same_stroke = !prev.is_dot
            && prev.points_len >= 2
            && stroke.points.len() >= prev.points_len
            && prev.page == page
            && prev.color == color
            && prev.width_pts_bits == stroke.width_pts.to_bits()
            && stroke
                .points
                .first()
                .map(|p| (p.0.to_bits(), p.1.to_bits()))
                == Some(prev.first_point_bits)
            && stroke
                .points
                .get(prev.points_len - 1)
                .map(|p| (p.0.to_bits(), p.1.to_bits()))
                == Some(prev.last_point_bits);
        same_stroke.then_some(prev.points_len)
    });
    if let Some(prev_len) = can_append {
        if stroke.points.len() > prev_len {
            let bytes = cached.working_buffer.make_mut_bytes();
            let bw = f32::from(u16::try_from(w).unwrap_or(u16::MAX));
            let bh = f32::from(u16::try_from(h).unwrap_or(u16::MAX));
            for pair in stroke.points[(prev_len - 1)..].windows(2) {
                let p0 = (pair[0].0 * bw, pair[0].1 * bh);
                let p1 = (pair[1].0 * bw, pair[1].1 * bh);
                draw_capsule_segment_aa(bytes, w, h, p0, p1, radius, color);
                let seg_bounds = capsule_segment_bounds(w, h, p0, p1, radius);
                cached.dirty_rect = union_bounds(cached.dirty_rect, seg_bounds);
            }
            cached.rendered_stroke = active_stroke_stamp(page, stroke);
        }
    } else {
        let bytes = cached.working_buffer.make_mut_bytes();
        if let Some(rect) = cached.dirty_rect.take() {
            restore_dirty_rect(bytes, &cached.pixels, w, rect);
        }
        cached.dirty_rect = draw_ink_stroke_with_bounds(bytes, w, h, stroke);
        cached.rendered_stroke = active_stroke_stamp(page, stroke);
    }
}

pub(crate) fn render_page_annotation_overlay(
    app: &mut AppState,
    page: u32,
    active_stroke: Option<&InkStroke>,
) -> Image {
    let doc_id = app.active_document();
    let doc_annotations = doc_id.and_then(|doc| app.drawing.annotations.get(&doc));
    let has_page_annotations = doc_annotations.is_some_and(|a| {
        a.highlights.iter().any(|h| h.page.get() == page)
            || a.strokes.iter().any(|s| s.page.get() == page)
            || a.signatures.iter().any(|s| s.page.get() == page)
    }) || active_stroke.is_some_and(|s| s.page.get() == page);

    if !has_page_annotations {
        return Image::default();
    }

    let (w, h) = overlay_dimensions_for_page(app, page);
    let doc_id = doc_id.unwrap_or_else(|| barepdf_core::DocumentId::new(1));

    if active_stroke.is_some() {
        let matches = app
            .drawing
            .committed_overlay_cache
            .as_ref()
            .is_some_and(|c| {
                c.document_id == doc_id && c.page == page && c.width == w && c.height == h
            });
        if matches {
            if let Some(cached) = app.drawing.committed_overlay_cache.as_mut() {
                update_cached_active_stroke(cached, page, w, h, active_stroke);
                return Image::from_rgba8(cached.working_buffer.clone());
            }
        }
    }

    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
    let bytes = buffer.make_mut_bytes();

    if let Some(annotations) = doc_annotations {
        draw_highlights_on_overlay(bytes, w, h, annotations, page);
        for stroke in annotations.strokes.iter().filter(|s| s.page.get() == page) {
            draw_ink_stroke(bytes, w, h, stroke);
        }
        draw_signatures_on_overlay(bytes, w, h, annotations, page);
    }

    if active_stroke.is_some() {
        let committed_pixels = bytes.to_vec();
        let (dirty_rect, rendered_stroke) =
            if let Some(stroke) = active_stroke.filter(|s| s.page.get() == page) {
                (
                    draw_ink_stroke_with_bounds(bytes, w, h, stroke),
                    active_stroke_stamp(page, stroke),
                )
            } else {
                (None, None)
            };
        app.drawing.committed_overlay_cache = Some(CommittedOverlayCache {
            document_id: doc_id,
            page,
            width: w,
            height: h,
            pixels: committed_pixels,
            working_buffer: buffer.clone(),
            dirty_rect,
            rendered_stroke,
        });
    }

    Image::from_rgba8(buffer)
}

pub(crate) fn render_signature_pad_preview(
    strokes: &[Vec<barepdf_core::NormalizedPoint>],
    active: Option<&Vec<barepdf_core::NormalizedPoint>>,
    uploaded: Option<&(u32, u32, Vec<u8>)>,
    stroke_width: f32,
) -> Image {
    const PAD_W: u32 = 360;
    const PAD_H: u32 = 160;
    if let Some((w, h, rgba)) = uploaded {
        let expected_len = usize::try_from(*w)
            .ok()
            .and_then(|w_px| w_px.checked_mul(usize::try_from(*h).ok()?))
            .and_then(|px| px.checked_mul(4));
        if *w > 0 && *h > 0 && expected_len == Some(rgba.len()) {
            let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(rgba, *w, *h);
            return Image::from_rgba8(buffer);
        }
    }
    if strokes.is_empty() && active.is_none_or(Vec::is_empty) {
        return Image::default();
    }
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(PAD_W, PAD_H);
    let bytes = buffer.make_mut_bytes();
    let radius = stroke_width.max(0.5);
    for line in strokes {
        draw_normalized_polyline_in_box(
            bytes,
            PAD_W,
            PAD_H,
            (0, 0, PAD_W as i32, PAD_H as i32),
            line,
            (20, 20, 40, 255),
            radius,
        );
    }
    if let Some(line) = active {
        draw_normalized_polyline_in_box(
            bytes,
            PAD_W,
            PAD_H,
            (0, 0, PAD_W as i32, PAD_H as i32),
            line,
            (20, 20, 40, 255),
            radius,
        );
    }
    Image::from_rgba8(buffer)
}

fn ink_stroke_radius(w: u32, width_pts: f32) -> f32 {
    let scale = (w as f32 / 600.0).max(0.5);
    (width_pts * scale * 0.45).clamp(1.0, 32.0)
}

fn active_stroke_stamp(page: u32, stroke: &InkStroke) -> Option<ActiveStrokeStamp> {
    let first = stroke.points.first()?;
    let last = stroke.points.last()?;
    Some(ActiveStrokeStamp {
        page,
        color: stroke.color.rgba(),
        width_pts_bits: stroke.width_pts.to_bits(),
        first_point_bits: (first.0.to_bits(), first.1.to_bits()),
        last_point_bits: (last.0.to_bits(), last.1.to_bits()),
        points_len: stroke.points.len(),
        is_dot: stroke.points.len() == 1,
    })
}

fn union_bounds(
    a: Option<(u32, u32, u32, u32)>,
    b: Option<(u32, u32, u32, u32)>,
) -> Option<(u32, u32, u32, u32)> {
    match (a, b) {
        (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn restore_dirty_rect(dst: &mut [u8], src: &[u8], w: u32, rect: (u32, u32, u32, u32)) {
    let (min_x, min_y, max_x, max_y) = rect;
    let row_start_byte = (min_x as usize) * 4;
    let row_end_byte = ((max_x as usize) + 1) * 4;
    let stride = (w as usize) * 4;
    for y in min_y..=max_y {
        let base = (y as usize) * stride;
        let start = base + row_start_byte;
        let end = base + row_end_byte;
        if end <= dst.len() && end <= src.len() {
            dst[start..end].copy_from_slice(&src[start..end]);
        }
    }
}

fn draw_ink_stroke_with_bounds(
    bytes: &mut [u8],
    w: u32,
    h: u32,
    stroke: &InkStroke,
) -> Option<(u32, u32, u32, u32)> {
    if stroke.points.is_empty() {
        return None;
    }
    let color = stroke.color.rgba();
    let radius = ink_stroke_radius(w, stroke.width_pts);
    let bw = w as i32 as f32;
    let bh = h as i32 as f32;
    if stroke.points.len() == 1 {
        let p = (stroke.points[0].0 * bw, stroke.points[0].1 * bh);
        draw_capsule_segment_aa(bytes, w, h, p, p, radius, color);
        return capsule_segment_bounds(w, h, p, p, radius);
    }
    let mut dirty = None;
    for pair in stroke.points.windows(2) {
        let p0 = (pair[0].0 * bw, pair[0].1 * bh);
        let p1 = (pair[1].0 * bw, pair[1].1 * bh);
        draw_capsule_segment_aa(bytes, w, h, p0, p1, radius, color);
        dirty = union_bounds(dirty, capsule_segment_bounds(w, h, p0, p1, radius));
    }
    dirty
}

fn draw_ink_stroke(bytes: &mut [u8], w: u32, h: u32, stroke: &InkStroke) {
    let _ = draw_ink_stroke_with_bounds(bytes, w, h, stroke);
}

fn draw_normalized_polyline_in_box(
    bytes: &mut [u8],
    canvas_w: u32,
    canvas_h: u32,
    rect: (i32, i32, i32, i32),
    points: &[barepdf_core::NormalizedPoint],
    color: (u8, u8, u8, u8),
    radius: f32,
) {
    let (bx, by, bw, bh) = rect;
    if points.is_empty() {
        return;
    }
    if points.len() == 1 {
        let x = bx as f32 + points[0].x * bw as f32;
        let y = by as f32 + points[0].y * bh as f32;
        draw_capsule_segment_aa(bytes, canvas_w, canvas_h, (x, y), (x, y), radius, color);
        return;
    }
    for pair in points.windows(2) {
        let x0 = bx as f32 + pair[0].x * bw as f32;
        let y0 = by as f32 + pair[0].y * bh as f32;
        let x1 = bx as f32 + pair[1].x * bw as f32;
        let y1 = by as f32 + pair[1].y * bh as f32;
        draw_capsule_segment_aa(bytes, canvas_w, canvas_h, (x0, y0), (x1, y1), radius, color);
    }
}

fn capsule_segment_bounds(
    canvas_w: u32,
    canvas_h: u32,
    p0: (f32, f32),
    p1: (f32, f32),
    radius: f32,
) -> Option<(u32, u32, u32, u32)> {
    if canvas_w == 0 || canvas_h == 0 || radius <= 0.0 {
        return None;
    }
    let r_pad = radius + 1.5;
    let min_x = clamped_f32_to_u32((p0.0.min(p1.0) - r_pad).floor(), canvas_w.saturating_sub(1));
    let max_x = clamped_f32_to_u32((p0.0.max(p1.0) + r_pad).ceil(), canvas_w.saturating_sub(1));
    let min_y = clamped_f32_to_u32((p0.1.min(p1.1) - r_pad).floor(), canvas_h.saturating_sub(1));
    let max_y = clamped_f32_to_u32((p0.1.max(p1.1) + r_pad).ceil(), canvas_h.saturating_sub(1));
    Some((min_x, min_y, max_x, max_y))
}

pub(crate) fn draw_capsule_segment_aa(
    bytes: &mut [u8],
    canvas_w: u32,
    canvas_h: u32,
    p0: (f32, f32),
    p1: (f32, f32),
    radius: f32,
    color: (u8, u8, u8, u8),
) {
    if color.3 == 0 {
        return;
    }
    let Some((min_x, min_y, max_x, max_y)) =
        capsule_segment_bounds(canvas_w, canvas_h, p0, p1, radius)
    else {
        return;
    };

    let vx = p1.0 - p0.0;
    let vy = p1.1 - p0.1;
    let seg_len_sq = vx * vx + vy * vy;

    for py in min_y..=max_y {
        let y = py as f32 + 0.5;
        for px in min_x..=max_x {
            let x = px as f32 + 0.5;
            let dist = if seg_len_sq < 1e-6 {
                (x - p0.0).hypot(y - p0.1)
            } else {
                let t = (((x - p0.0) * vx + (y - p0.1) * vy) / seg_len_sq).clamp(0.0, 1.0);
                let proj_x = p0.0 + t * vx;
                let proj_y = p0.1 + t * vy;
                (x - proj_x).hypot(y - proj_y)
            };

            let coverage = (radius + 0.5 - dist).clamp(0.0, 1.0);
            if coverage > 0.0 {
                let pixel_color = if coverage >= 1.0 {
                    color
                } else {
                    let a = clamped_f32_to_u8(f32::from(color.3) * coverage);
                    (color.0, color.1, color.2, a)
                };
                blend_pixel_safe(bytes, canvas_w, px, py, pixel_color);
            }
        }
    }
}

pub(crate) fn blend_pixel_safe(
    bytes: &mut [u8],
    width: u32,
    x: u32,
    y: u32,
    color: (u8, u8, u8, u8),
) {
    let idx = ((y * width + x) * 4) as usize;
    if idx + 3 >= bytes.len() || color.3 == 0 {
        return;
    }
    let dst_a = bytes[idx + 3];
    if dst_a == 0 {
        bytes[idx] = color.0;
        bytes[idx + 1] = color.1;
        bytes[idx + 2] = color.2;
        bytes[idx + 3] = color.3;
        return;
    }
    if color.3 == 255 {
        bytes[idx] = color.0;
        bytes[idx + 1] = color.1;
        bytes[idx + 2] = color.2;
        bytes[idx + 3] = 255;
        return;
    }
    let sa = f32::from(color.3) / 255.0;
    let da = f32::from(dst_a) / 255.0;
    let inv_sa = 1.0 - sa;
    let out_a = sa + da * inv_sa;
    if out_a <= 0.0 {
        return;
    }
    let blend_c = |sc: u8, dc: u8| -> u8 {
        clamped_f32_to_u8((f32::from(sc) * sa + f32::from(dc) * da * inv_sa) / out_a)
    };
    bytes[idx] = blend_c(color.0, bytes[idx]);
    bytes[idx + 1] = blend_c(color.1, bytes[idx + 1]);
    bytes[idx + 2] = blend_c(color.2, bytes[idx + 2]);
    bytes[idx + 3] = clamped_f32_to_u8(out_a * 255.0);
}

pub(crate) fn refresh_thumbnail_model(app: &mut AppState, window: &AppWindow) {
    let count = app.page_count() as usize;
    let active_doc = app.active_document();
    let existing_model = window.get_thumbnail_items();
    if active_doc.is_some()
        && app.tools.sidebar_thumbnails_document == active_doc
        && existing_model.row_count() == count
    {
        for index in 0..app.page_count() {
            let existing = existing_model.row_data(index as usize);
            let item = build_thumbnail_item_preserving(
                app,
                index,
                index == app.current_page,
                existing.as_ref(),
            );
            if existing.as_ref().is_none_or(|prev| {
                prev.is_selected != item.is_selected
                    || prev.has_bitmap != item.has_bitmap
                    || (prev.width - item.width).abs() > 0.01
                    || (prev.height - item.height).abs() > 0.01
                    || prev.page_number != item.page_number
            }) {
                existing_model.set_row_data(index as usize, item);
            }
        }
        return;
    }
    let mut items = Vec::with_capacity(count);
    for index in 0..app.page_count() {
        items.push(thumbnail_item(app, index));
    }
    app.tools.sidebar_thumbnails_document = active_doc;
    window.set_thumbnail_items(ModelRc::new(VecModel::from(items)));
}

pub(crate) fn refresh_tool_thumbnails(
    window: &AppWindow,
    app: &mut AppState,
    selected_range: &str,
) {
    let selected: std::collections::HashSet<u32> =
        super::callbacks::selected_tool_pages(selected_range, app.page_count())
            .into_iter()
            .collect();
    let count = app.page_count() as usize;
    let active_doc = app.active_document();
    let existing_model = window.get_tool_thumbnails();
    if active_doc.is_some()
        && app.tools.tool_thumbnails_document == active_doc
        && existing_model.row_count() == count
    {
        for index in 0..app.page_count() {
            let existing = existing_model.row_data(index as usize);
            let item = build_thumbnail_item_preserving(
                app,
                index,
                selected.contains(&(index + 1)),
                existing.as_ref(),
            );
            if existing.as_ref().is_none_or(|prev| {
                prev.is_selected != item.is_selected
                    || prev.has_bitmap != item.has_bitmap
                    || (prev.width - item.width).abs() > 0.01
                    || (prev.height - item.height).abs() > 0.01
                    || prev.page_number != item.page_number
            }) {
                existing_model.set_row_data(index as usize, item);
            }
        }
        return;
    }
    let mut items = Vec::with_capacity(count);
    for index in 0..app.page_count() {
        items.push(build_thumbnail_item(
            app,
            index,
            selected.contains(&(index + 1)),
        ));
    }
    app.tools.tool_thumbnails_document = active_doc;
    window.set_tool_thumbnails(ModelRc::new(VecModel::from(items)));
}

pub(crate) fn refresh_tab_model(app: &AppState, window: &AppWindow) {
    let active = app.application.tabs.active_id();
    let items = app
        .application
        .tabs
        .tabs()
        .iter()
        .map(|tab| TabItem {
            id: tab.id.to_slint_id().unwrap_or(i32::MAX),
            title: SharedString::from(tab.title.as_str()),
            is_active: active == Some(tab.id),
            is_loading: tab.is_loading(),
        })
        .collect::<Vec<_>>();
    window.set_tab_items(ModelRc::new(VecModel::from(items)));
}

pub(crate) fn is_current_page_bookmarked(app: &AppState) -> bool {
    let Some(page) = barepdf_core::types::PageIndex::checked_new(app.current_page) else {
        return false;
    };
    let Some(path) = app
        .application
        .tabs
        .active()
        .and_then(|tab| tab.path.as_ref())
    else {
        return false;
    };
    app.preferences
        .open_tabs
        .iter()
        .find(|session| &session.path == path)
        .is_some_and(|session| {
            crate::application::bookmark_controller::is_bookmarked(&session.bookmarks, page)
        })
}

pub(crate) fn sync_current_page_bookmarked(app: &AppState, window: &AppWindow) {
    window.set_current_page_bookmarked(is_current_page_bookmarked(app));
}

pub(crate) fn refresh_bookmark_model(app: &AppState, window: &AppWindow) {
    use barepdf_ui::BookmarkItem;
    let model = VecModel::default();

    if let Some(active_tab) = app.application.tabs.active() {
        if let Some(path) = &active_tab.path {
            if let Some(session) = app.preferences.open_tabs.iter().find(|s| &s.path == path) {
                for bookmark in &session.bookmarks {
                    model.push(BookmarkItem {
                        title: SharedString::from(bookmark.title.as_str()),
                        page_index: bookmark.page_index.get() as i32,
                        page_number: SharedString::from(
                            (bookmark.page_index.get() + 1).to_string(),
                        ),
                    });
                }
            }
        }
    }

    window.set_bookmark_items(ModelRc::new(model));
    sync_current_page_bookmarked(app, window);
}

pub(crate) fn refresh_thumbnail_row(app: &mut AppState, window: &AppWindow, index: u32) {
    let model = window.get_thumbnail_items();
    if index < app.page_count() && (index as usize) < model.row_count() {
        let existing = model.row_data(index as usize);
        let item = build_thumbnail_item_preserving(
            app,
            index,
            index == app.current_page,
            existing.as_ref(),
        );
        model.set_row_data(index as usize, item);
    }
}

pub(crate) fn refresh_tool_thumbnail_row(app: &mut AppState, window: &AppWindow, index: u32) {
    let tool_model = window.get_tool_thumbnails();
    if index < app.page_count() && (index as usize) < tool_model.row_count() {
        let existing = tool_model.row_data(index as usize);
        let is_selected = existing.as_ref().is_some_and(|item| item.is_selected);
        let item = build_thumbnail_item_preserving(app, index, is_selected, existing.as_ref());
        tool_model.set_row_data(index as usize, item);
    }

    let reorder_model = window.get_reorder_items();
    let reorder_len = reorder_model.row_count();
    if reorder_len > 0 {
        let image = app.active_document().and_then(|document| {
            app.thumbnail_images
                .get(document, index, RenderKind::Thumbnail)
        });
        if let Some(image) = image {
            for row_idx in 0..reorder_len {
                if let Some(mut item) = reorder_model.row_data(row_idx) {
                    if item.page_index == index as i32 {
                        item.bitmap = image.clone();
                        item.has_bitmap = true;
                        reorder_model.set_row_data(row_idx, item);
                    }
                }
            }
        }
    }
}

pub(crate) fn refresh_thumbnail_selection(
    app: &mut AppState,
    window: &AppWindow,
    previous_page: u32,
) {
    refresh_thumbnail_row(app, window, previous_page);
    if previous_page != app.current_page {
        refresh_thumbnail_row(app, window, app.current_page);
    }
}

pub(crate) fn compute_thumbnail_dimensions(width: f32, height: f32) -> (f32, f32) {
    let aspect_ratio = height / width.max(1.0);
    if aspect_ratio > 150.0 / 140.0 {
        let display_height = 150.0;
        let display_width = (150.0 * width / height.max(1.0)).min(140.0);
        (display_width, display_height)
    } else {
        let display_width = 140.0;
        let display_height = (140.0 * height / width.max(1.0)).min(150.0);
        (display_width, display_height)
    }
}

fn thumbnail_item(app: &mut AppState, index: u32) -> ThumbnailItem {
    build_thumbnail_item(app, index, index == app.current_page)
}

fn build_thumbnail_item_preserving(
    app: &mut AppState,
    index: u32,
    is_selected: bool,
    existing: Option<&ThumbnailItem>,
) -> ThumbnailItem {
    let mut item = build_thumbnail_item(app, index, is_selected);
    if !item.has_bitmap {
        if let Some(prev) =
            existing.filter(|prev| prev.has_bitmap && prev.page_index == index as i32)
        {
            item.bitmap = prev.bitmap.clone();
            item.has_bitmap = true;
        }
    }
    item
}

fn build_thumbnail_item(app: &mut AppState, index: u32, is_selected: bool) -> ThumbnailItem {
    let (width, height) = app
        .page_dimensions
        .get(index as usize)
        .copied()
        .unwrap_or(app.first_page_dimensions);
    let (display_width, display_height) = compute_thumbnail_dimensions(width, height);
    let image = app.active_document().and_then(|document| {
        app.thumbnail_images
            .get(document, index, RenderKind::Thumbnail)
    });
    ThumbnailItem {
        page_index: index as i32,
        page_number: thumbnail_page_label(app.preferences.language.resolve(), index),
        width: display_width,
        height: display_height,
        bitmap: image.clone().unwrap_or_default(),
        has_bitmap: image.is_some(),
        is_selected,
    }
}

fn thumbnail_page_label(language: ResolvedLanguage, index: u32) -> SharedString {
    SharedString::from(format!("{} {}", t(language, "page.thumbnail"), index + 1))
}

#[must_use]
pub(crate) fn studio_target_profile(
    preferences: &barepdf_core::UserPreferences,
) -> Option<&barepdf_core::CustomThemeProfile> {
    preferences
        .active_custom_theme()
        .or_else(|| preferences.custom_themes.first())
}

pub(crate) fn refresh_custom_theme_models(
    app: &AppState,
    window: &AppWindow,
    sync_picker_hsv: bool,
) {
    let active_id = app.preferences.active_custom_theme_id.as_deref();
    let items: Vec<CustomThemeItem> = app
        .preferences
        .custom_themes
        .iter()
        .map(|profile| {
            let (cr, cg, cb) = profile.resolved_slot_rgb(0);
            let (tr, tg, tb) = profile.resolved_slot_rgb(1);
            let (ar, ag, ab) = profile.resolved_slot_rgb(4);
            CustomThemeItem {
                id: SharedString::from(profile.id.as_str()),
                name: SharedString::from(profile.name.as_str()),
                is_dark: profile.is_dark,
                is_active: active_id == Some(profile.id.as_str()),
                canvas_color: slint::Color::from_argb_u8(255, cr, cg, cb),
                toolbar_color: slint::Color::from_argb_u8(255, tr, tg, tb),
                accent_color: slint::Color::from_argb_u8(255, ar, ag, ab),
            }
        })
        .collect();
    window.set_custom_theme_items(ModelRc::new(VecModel::from(items)));
    window.set_active_custom_theme_id(SharedString::from(active_id.unwrap_or("")));

    let total_slots = barepdf_core::CustomThemeProfile::TOTAL_SLOT_COUNT;
    let Some(profile) = studio_target_profile(&app.preferences) else {
        window.set_studio_theme_name(SharedString::default());
        window.set_studio_theme_is_dark(false);
        window.set_studio_slot_hexes(ModelRc::new(VecModel::from(vec![
            SharedString::default();
            total_slots
        ])));
        window.set_studio_slot_is_override(ModelRc::new(VecModel::from(vec![false; total_slots])));
        window.set_studio_slot_colors(ModelRc::new(VecModel::from(vec![
            slint::Color::default();
            total_slots
        ])));
        if sync_picker_hsv {
            window.set_studio_picker_h(0.0);
            window.set_studio_picker_s(0.0);
            window.set_studio_picker_v(0.0);
        }
        window.set_studio_picker_hex(SharedString::default());
        window.set_studio_contrast_note(SharedString::default());
        return;
    };

    window.set_studio_theme_name(SharedString::from(profile.name.as_str()));
    window.set_studio_theme_is_dark(profile.is_dark);

    let mut hexes = Vec::with_capacity(total_slots);
    let mut overrides = Vec::with_capacity(total_slots);
    let mut colors = Vec::with_capacity(total_slots);
    for slot in 0..total_slots {
        let (r, g, b) = profile.resolved_slot_rgb(slot);
        hexes.push(SharedString::from(profile.resolved_slot_hex(slot)));
        overrides.push(profile.is_slot_override(slot));
        colors.push(slint::Color::from_argb_u8(255, r, g, b));
    }
    window.set_studio_slot_hexes(ModelRc::new(VecModel::from(hexes)));
    window.set_studio_slot_is_override(ModelRc::new(VecModel::from(overrides)));
    window.set_studio_slot_colors(ModelRc::new(VecModel::from(colors)));

    let slot = usize::try_from(window.get_studio_selected_slot())
        .unwrap_or(0)
        .min(total_slots - 1);
    window.set_studio_selected_slot(i32::try_from(slot).unwrap_or(0));

    let (sr, sg, sb) = profile.resolved_slot_rgb(slot);
    window.set_studio_picker_hex(SharedString::from(profile.resolved_slot_hex(slot)));
    if sync_picker_hsv {
        let (h, s, v) = barepdf_core::rgb_to_hsv(sr, sg, sb);
        window.set_studio_picker_h(h);
        window.set_studio_picker_s(s);
        window.set_studio_picker_v(v);
    }

    let (fg, bg) = match slot {
        1 => (profile.resolved_slot_rgb(5), profile.resolved_slot_rgb(1)),
        2 => (profile.resolved_slot_rgb(5), profile.resolved_slot_rgb(2)),
        4 => (
            profile.resolved_accent_content_rgb(),
            profile.resolved_slot_rgb(4),
        ),
        6 => (profile.resolved_slot_rgb(6), profile.resolved_slot_rgb(3)),
        _ => (profile.resolved_slot_rgb(5), profile.resolved_slot_rgb(3)),
    };
    let ratio = barepdf_core::contrast_ratio(fg, bg);
    let ratio_str = format!("{ratio:.1}");
    let lang = app.preferences.language.resolve();
    let note_key = if ratio >= 4.5 {
        "theme.studio.contrast_ok"
    } else {
        "theme.studio.contrast_low"
    };
    window.set_studio_contrast_note(SharedString::from(
        t(lang, note_key).replace("{ratio}", &ratio_str),
    ));
}

#[cfg(test)]
#[allow(deprecated)]
mod tests {
    use super::*;
    use crate::application::{DocumentState, ReadyDocument};
    use crate::presentation::test_support::run_on_ui_thread;
    use slint::Model;
    use std::path::PathBuf;
    use std::time::Instant;

    fn sketch_500_page_continuous_app() -> AppState {
        let mut app = AppState::new(barepdf_core::UserPreferences::default());
        let doc_id = barepdf_core::DocumentId::new(42);
        app.application
            .tabs
            .open(PathBuf::from("doc.pdf"), "doc.pdf".to_string());
        if let Some(tab) = app.application.tabs.active_mut() {
            tab.document = Some(DocumentState::Ready(ReadyDocument::new(
                doc_id,
                PathBuf::from("doc.pdf"),
                barepdf_core::PageCount::new(500).expect("500 <= MAX_DOCUMENT_PAGES"),
                Instant::now(),
            )));
        }
        app.viewport_width = 1200;
        app.viewport_height = 900;
        app.first_page_dimensions = (600.0, 800.0);
        app.page_dimensions = std::sync::Arc::new(vec![(600.0, 800.0); 500]);
        app.viewing_mode = ViewingMode::ContinuousVertical;
        let pages = app.drawing.annotations.entry(doc_id).or_default();
        for page_index in [0u32, 1u32] {
            pages.strokes.push(barepdf_core::InkStroke {
                page: barepdf_core::PageIndex::from_raw(page_index),
                points: vec![(0.1, 0.1), (0.6, 0.6)],
                color: barepdf_core::InkColor::Black,
                width_pts: 2.0,
            });
        }
        pages.strokes.push(barepdf_core::InkStroke {
            page: barepdf_core::PageIndex::from_raw(499),
            points: vec![(0.2, 0.2), (0.7, 0.7)],
            color: barepdf_core::InkColor::Black,
            width_pts: 2.0,
        });
        app
    }

    #[test]
    fn unchanged_visible_touched_overlays_are_served_from_page_cache() {
        run_on_ui_thread(move || {
            let mut app = sketch_500_page_continuous_app();
            let window = barepdf_ui::AppWindow::new().expect("slint app window");

            refresh_page_model(&mut app, &window);
            let warmup_misses = app.drawing.page_overlay_cache.misses;
            assert!(
                warmup_misses > 0,
                "warm-up pass must have rendered overlays"
            );

            refresh_annotation_overlays(&mut app, &window);

            assert!(
                app.drawing.page_overlay_cache.hits > 0,
                "unchanged visible touched page must be served from the page cache"
            );
            let overlays = window.get_page_annotation_overlays();
            assert_eq!(overlays.row_count(), 500);
            assert!(
                overlays.row_data(1).unwrap_or_default().size().width > 0,
                "cached overlay must keep the rendered image"
            );
        });
    }

    #[test]
    fn continuous_overlay_model_only_renders_visible_touched_pages() {
        run_on_ui_thread(move || {
            let mut app = sketch_500_page_continuous_app();
            let window = barepdf_ui::AppWindow::new().expect("slint app window");

            refresh_page_model(&mut app, &window);

            let overlays = window.get_page_annotation_overlays();
            assert_eq!(overlays.row_count(), 500);
            assert_eq!(
                overlays.row_data(0).unwrap_or_default().size().width,
                0,
                "current page overlay comes from the current-page property, not the list"
            );
            assert!(
                overlays.row_data(1).unwrap_or_default().size().width > 0,
                "visible touched page keeps a rendered overlay"
            );
            assert_eq!(
                overlays.row_data(250).unwrap_or_default().size().width,
                0,
                "untouched page must stay empty"
            );
            assert_eq!(
                overlays.row_data(499).unwrap_or_default().size().width,
                0,
                "offscreen touched page must not be rendered"
            );
            assert!(window.get_has_unsaved_annotations());
        });
    }

    #[test]
    fn compute_thumbnail_dimensions_scales_within_bounding_box() {
        // A4 portrait (595 x 842): aspect ratio > 150/140, height should be 150.0, width scaled down proportionally (~106.0)
        let (w_port, h_port) = compute_thumbnail_dimensions(595.0, 842.0);
        assert_eq!(h_port, 150.0);
        let expected_w = (150.0 * 595.0 / 842.0_f32).min(140.0);
        assert!((w_port - expected_w).abs() < 1e-3);
        assert!(w_port < 140.0);

        // Landscape (842 x 595): aspect ratio < 150/140, width should be 140.0, height scaled down proportionally (~98.9)
        let (w_land, h_land) = compute_thumbnail_dimensions(842.0, 595.0);
        assert_eq!(w_land, 140.0);
        let expected_h = (140.0 * 595.0 / 842.0_f32).min(150.0);
        assert!((h_land - expected_h).abs() < 1e-3);
        assert!(h_land < 150.0);

        // Square (500 x 500): aspect ratio 1.0 < 150/140 (~1.071), width should be 140.0, height should be 140.0
        let (w_sq, h_sq) = compute_thumbnail_dimensions(500.0, 500.0);
        assert_eq!(w_sq, 140.0);
        assert_eq!(h_sq, 140.0);
    }

    #[test]
    fn thumbnail_page_label_uses_the_selected_language() {
        assert_eq!(
            thumbnail_page_label(ResolvedLanguage::Turkish, 1).as_str(),
            "Sayfa 2"
        );
    }

    #[test]
    fn compute_overlay_dimensions_matches_aspect_ratio_and_caps_budget() {
        let (w, h) = compute_overlay_dimensions(595.0, 842.0);
        assert_eq!((w, h), (1200, 1697));
        assert!((w * h * 4) as usize <= PAGE_ANNOTATION_BUDGET);

        let (w_let, h_let) = compute_overlay_dimensions(612.0, 792.0);
        assert_eq!((w_let, h_let), (1200, 1553));
        assert!((w_let * h_let * 4) as usize <= PAGE_ANNOTATION_BUDGET);

        let (w_huge, h_huge) = compute_overlay_dimensions(4000.0, 4000.0);
        assert!((w_huge * h_huge * 4) as usize <= PAGE_ANNOTATION_BUDGET);
        assert_eq!(w_huge, h_huge);
    }

    #[test]
    fn blend_pixel_safe_preserves_translucent_yellow_on_transparent_canvas() {
        let mut pixels = [0u8; 4];
        let yellow = (250, 204, 21, 96);
        blend_pixel_safe(&mut pixels, 1, 0, 0, yellow);
        assert_eq!(pixels, [250, 204, 21, 96]);

        let red = (255, 0, 0, 255);
        blend_pixel_safe(&mut pixels, 1, 0, 0, red);
        assert_eq!(pixels, [255, 0, 0, 255]);
    }

    #[test]
    fn draw_capsule_segment_aa_renders_anti_aliased_segment() {
        let mut pixels = [0u8; 20 * 20 * 4];
        draw_capsule_segment_aa(
            &mut pixels,
            20,
            20,
            (5.0, 10.0),
            (15.0, 10.0),
            2.0,
            (0, 0, 0, 255),
        );
        let center_idx = (10 * 20 + 10) * 4;
        assert_eq!(pixels[center_idx + 3], 255);
        assert_eq!(pixels[center_idx], 0);

        let outside_idx = 0;
        assert_eq!(pixels[outside_idx + 3], 0);
    }

    #[test]
    fn refresh_tool_thumbnails_writes_tool_model_and_preserves_sidebar_selection() {
        run_on_ui_thread(move || {
            let mut app = AppState::new(barepdf_core::UserPreferences::default());
            let doc_id = barepdf_core::DocumentId::new(77);
            app.application
                .tabs
                .open(PathBuf::from("a4.pdf"), "a4.pdf".to_string());
            if let Some(tab) = app.application.tabs.active_mut() {
                tab.document = Some(DocumentState::Ready(ReadyDocument::new(
                    doc_id,
                    PathBuf::from("a4.pdf"),
                    barepdf_core::PageCount::new(4).expect("4 pages"),
                    Instant::now(),
                )));
            }
            app.current_page = 0;
            app.first_page_dimensions = (595.0, 842.0);
            app.page_dimensions = std::sync::Arc::new(vec![(595.0, 842.0); 4]);

            let window = barepdf_ui::AppWindow::new().expect("slint app window");
            refresh_thumbnail_model(&mut app, &window);
            refresh_tool_thumbnails(&window, &mut app, "3");

            let sidebar = window.get_thumbnail_items();
            let tools = window.get_tool_thumbnails();
            assert_eq!(sidebar.row_count(), 4);
            assert_eq!(tools.row_count(), 4);

            // Sidebar stays selected on current_page (0), not overwritten by tool range "3".
            assert!(sidebar.row_data(0).unwrap().is_selected);
            assert!(!sidebar.row_data(2).unwrap().is_selected);

            // Tool thumbnails select page 3 (index 2) and use compute_thumbnail_dimensions (~106x150).
            assert!(!tools.row_data(0).unwrap().is_selected);
            assert!(tools.row_data(2).unwrap().is_selected);
            let (expected_w, expected_h) = compute_thumbnail_dimensions(595.0, 842.0);
            let tool_row = tools.row_data(0).unwrap();
            assert!((tool_row.width - expected_w).abs() < 1e-3);
            assert!((tool_row.height - expected_h).abs() < 1e-3);
            assert!(tool_row.width < 140.0);
        });
    }

    #[test]
    fn refresh_tool_thumbnail_row_preserves_selection_and_updates_reorder_items() {
        run_on_ui_thread(move || {
            let mut app = AppState::new(barepdf_core::UserPreferences::default());
            let doc_id = barepdf_core::DocumentId::new(88);
            app.application
                .tabs
                .open(PathBuf::from("doc.pdf"), "doc.pdf".to_string());
            if let Some(tab) = app.application.tabs.active_mut() {
                tab.document = Some(DocumentState::Ready(ReadyDocument::new(
                    doc_id,
                    PathBuf::from("doc.pdf"),
                    barepdf_core::PageCount::new(3).expect("3 pages"),
                    Instant::now(),
                )));
            }
            app.first_page_dimensions = (612.0, 792.0);
            app.page_dimensions = std::sync::Arc::new(vec![(612.0, 792.0); 3]);

            let window = barepdf_ui::AppWindow::new().expect("slint app window");
            refresh_tool_thumbnails(&window, &mut app, "3");
            // Populate reorder_items with page 2 moved to row 0.
            let reorder_seed = vec![
                ThumbnailItem {
                    page_index: 2,
                    page_number: SharedString::from("Sayfa 3"),
                    ..Default::default()
                },
                ThumbnailItem {
                    page_index: 0,
                    page_number: SharedString::from("Sayfa 1"),
                    ..Default::default()
                },
            ];
            window.set_reorder_items(ModelRc::new(VecModel::from(reorder_seed)));

            let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(2, 2);
            buf.make_mut_bytes().fill(200);
            app.thumbnail_images.insert(
                doc_id,
                2,
                RenderKind::Thumbnail,
                Image::from_rgba8(buf),
                16,
            );

            refresh_tool_thumbnail_row(&mut app, &window, 2);

            let tool_row = window.get_tool_thumbnails().row_data(2).unwrap();
            assert!(tool_row.has_bitmap);
            assert!(tool_row.is_selected);

            let reorder_row = window.get_reorder_items().row_data(0).unwrap();
            assert_eq!(reorder_row.page_index, 2);
            assert!(reorder_row.has_bitmap);
            assert_eq!(reorder_row.bitmap.size().width, 2);
        });
    }

    #[test]
    fn refresh_thumbnail_selection_and_rows_preserve_existing_bitmap_on_cache_miss() {
        run_on_ui_thread(move || {
            let mut app = AppState::new(barepdf_core::UserPreferences::default());
            let doc_id = barepdf_core::DocumentId::new(89);
            app.application.tabs.open(
                PathBuf::from("keep-bitmap.pdf"),
                "keep-bitmap.pdf".to_string(),
            );
            if let Some(tab) = app.application.tabs.active_mut() {
                tab.document = Some(DocumentState::Ready(ReadyDocument::new(
                    doc_id,
                    PathBuf::from("keep-bitmap.pdf"),
                    barepdf_core::PageCount::new(3).expect("3 pages"),
                    Instant::now(),
                )));
            }
            app.first_page_dimensions = (612.0, 792.0);
            app.page_dimensions = std::sync::Arc::new(vec![(612.0, 792.0); 3]);

            let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(2, 2);
            buf.make_mut_bytes().fill(180);
            let image = Image::from_rgba8(buf);
            for page in 0..3 {
                app.thumbnail_images
                    .insert(doc_id, page, RenderKind::Thumbnail, image.clone(), 16);
            }

            let window = barepdf_ui::AppWindow::new().expect("slint app window");
            refresh_thumbnail_model(&mut app, &window);
            refresh_tool_thumbnails(&window, &mut app, "");

            // Evict page 1 from thumbnail_images, simulating transient resize/eviction miss.
            app.thumbnail_images.remove_page(doc_id, 1);
            assert!(!app
                .thumbnail_images
                .contains_key(doc_id, 1, RenderKind::Thumbnail));

            app.current_page = 1;
            refresh_thumbnail_selection(&mut app, &window, 0);
            refresh_tool_thumbnails(&window, &mut app, "2");
            refresh_tool_thumbnail_row(&mut app, &window, 1);

            let sidebar_prev = window.get_thumbnail_items().row_data(0).unwrap();
            assert!(!sidebar_prev.is_selected);
            assert!(sidebar_prev.has_bitmap);

            let sidebar_selected = window.get_thumbnail_items().row_data(1).unwrap();
            assert!(sidebar_selected.is_selected);
            assert!(sidebar_selected.has_bitmap);
            assert_eq!(sidebar_selected.bitmap.size().width, 2);

            let tool_selected = window.get_tool_thumbnails().row_data(1).unwrap();
            assert!(tool_selected.is_selected);
            assert!(tool_selected.has_bitmap);
            assert_eq!(tool_selected.bitmap.size().width, 2);
        });
    }

    #[test]
    fn refresh_page_model_updates_presentation_page_dimensions_with_rotation() {
        run_on_ui_thread(move || {
            let mut app = AppState::new(barepdf_core::UserPreferences::default());
            let doc_id = barepdf_core::DocumentId::new(90);
            app.application
                .tabs
                .open(PathBuf::from("present.pdf"), "present.pdf".to_string());
            if let Some(tab) = app.application.tabs.active_mut() {
                tab.document = Some(DocumentState::Ready(ReadyDocument::new(
                    doc_id,
                    PathBuf::from("present.pdf"),
                    barepdf_core::PageCount::new(2).expect("2 pages"),
                    Instant::now(),
                )));
            }
            app.first_page_dimensions = (600.0, 800.0);
            app.page_dimensions = std::sync::Arc::new(vec![(600.0, 800.0), (400.0, 900.0)]);
            let window = barepdf_ui::AppWindow::new().expect("slint app window");

            app.current_page = 0;
            app.rotation = barepdf_core::Rotation::Degrees0;
            refresh_page_model(&mut app, &window);
            assert!((window.get_presentation_page_width() - 600.0).abs() < 0.01);
            assert!((window.get_presentation_page_height() - 800.0).abs() < 0.01);

            app.rotation = barepdf_core::Rotation::Degrees90;
            refresh_page_model(&mut app, &window);
            assert!((window.get_presentation_page_width() - 800.0).abs() < 0.01);
            assert!((window.get_presentation_page_height() - 600.0).abs() < 0.01);

            app.current_page = 1;
            app.rotation = barepdf_core::Rotation::Degrees270;
            refresh_page_model(&mut app, &window);
            assert!((window.get_presentation_page_width() - 900.0).abs() < 0.01);
            assert!((window.get_presentation_page_height() - 400.0).abs() < 0.01);

            app.rotation = barepdf_core::Rotation::Degrees180;
            refresh_page_model(&mut app, &window);
            assert!((window.get_presentation_page_width() - 400.0).abs() < 0.01);
            assert!((window.get_presentation_page_height() - 900.0).abs() < 0.01);
        });
    }

    #[test]
    fn signature_image_with_overflowing_dimensions_does_not_panic() {
        run_on_ui_thread(|| {
            let mut app = AppState::new(barepdf_core::UserPreferences::default());
            let doc_id = barepdf_core::DocumentId::new(91);
            app.application
                .tabs
                .open(PathBuf::from("sig.pdf"), "sig.pdf".to_string());
            if let Some(tab) = app.application.tabs.active_mut() {
                tab.document = Some(DocumentState::Ready(ReadyDocument::new(
                    doc_id,
                    PathBuf::from("sig.pdf"),
                    barepdf_core::PageCount::new(1).expect("1 page"),
                    Instant::now(),
                )));
            }
            app.first_page_dimensions = (200.0, 200.0);
            app.page_dimensions = std::sync::Arc::new(vec![(200.0, 200.0)]);

            let cases = [
                (65_536u32, 65_536u32),
                (32_768u32, 32_768u32),
                (u32::MAX, 2u32),
                (u32::MAX, u32::MAX),
            ];
            for (width, height) in cases {
                let mut annotations = barepdf_core::DocumentAnnotations::default();
                annotations.signatures.push(barepdf_core::SignatureStamp {
                    page: barepdf_core::PageIndex::zero(),
                    x_norm: 0.1,
                    y_norm: 0.1,
                    w_norm: 0.5,
                    h_norm: 0.3,
                    payload: SignaturePayload::Image {
                        width,
                        height,
                        rgba: Vec::new(),
                    },
                    stroke_width: 2.0,
                });
                app.drawing.annotations.insert(doc_id, annotations);
                let _ = render_page_annotation_overlay(&mut app, 0, None);
                let _ = render_signature_pad_preview(
                    &[],
                    None,
                    Some(&(width, height, Vec::new())),
                    2.0,
                );
            }

            // A valid 1x1 opaque red pixel still renders cleanly.
            let mut valid = barepdf_core::DocumentAnnotations::default();
            valid.signatures.push(barepdf_core::SignatureStamp {
                page: barepdf_core::PageIndex::zero(),
                x_norm: 0.0,
                y_norm: 0.0,
                w_norm: 1.0,
                h_norm: 1.0,
                payload: SignaturePayload::Image {
                    width: 1,
                    height: 1,
                    rgba: vec![255, 0, 0, 255],
                },
                stroke_width: 2.0,
            });
            app.drawing.annotations.insert(doc_id, valid);
            let rendered = render_page_annotation_overlay(&mut app, 0, None);
            assert!(rendered.size().width > 0);
            assert!(rendered.size().height > 0);
            let preview =
                render_signature_pad_preview(&[], None, Some(&(1, 1, vec![255, 0, 0, 255])), 2.0);
            assert_eq!(preview.size().width, 1);
            assert_eq!(preview.size().height, 1);
        });
    }

    #[test]
    fn incremental_active_stroke_overlay_matches_full_redraw_byte_for_byte() {
        run_on_ui_thread(|| {
            let mut app = AppState::new(barepdf_core::UserPreferences::default());
            let doc_id = barepdf_core::DocumentId::new(92);
            app.application
                .tabs
                .open(PathBuf::from("ink.pdf"), "ink.pdf".to_string());
            if let Some(tab) = app.application.tabs.active_mut() {
                tab.document = Some(DocumentState::Ready(ReadyDocument::new(
                    doc_id,
                    PathBuf::from("ink.pdf"),
                    barepdf_core::PageCount::new(1).expect("1 page"),
                    Instant::now(),
                )));
            }
            app.first_page_dimensions = (300.0, 400.0);
            app.page_dimensions = std::sync::Arc::new(vec![(300.0, 400.0)]);

            let mut committed = barepdf_core::DocumentAnnotations::default();
            committed.strokes.push(barepdf_core::InkStroke {
                page: barepdf_core::PageIndex::zero(),
                points: vec![(0.1, 0.2), (0.8, 0.25)],
                color: barepdf_core::InkColor::Blue,
                width_pts: 4.0,
            });
            app.drawing.annotations.insert(doc_id, committed.clone());

            let (overlay_w, overlay_h) = overlay_dimensions_for_page(&app, 0);
            let render_fresh = |stroke: &InkStroke| -> Vec<u8> {
                let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(overlay_w, overlay_h);
                let bytes = buf.make_mut_bytes();
                draw_highlights_on_overlay(bytes, overlay_w, overlay_h, &committed, 0);
                for s in &committed.strokes {
                    draw_ink_stroke(bytes, overlay_w, overlay_h, s);
                }
                draw_signatures_on_overlay(bytes, overlay_w, overlay_h, &committed, 0);
                draw_ink_stroke(bytes, overlay_w, overlay_h, stroke);
                bytes.to_vec()
            };

            let image_bytes = |img: Image| -> Vec<u8> {
                img.to_rgba8().expect("rgba8 buffer").as_bytes().to_vec()
            };

            // 1. Single dot, 2. dot -> 2-point segment, 3. incremental multi-point stroke
            //    (using semi-transparent yellow to catch any double-blending mismatch).
            let mut stroke = InkStroke {
                page: barepdf_core::PageIndex::zero(),
                points: vec![(0.2, 0.4)],
                color: barepdf_core::InkColor::Yellow,
                width_pts: 6.0,
            };
            let first_img = render_page_annotation_overlay(&mut app, 0, Some(&stroke));
            let first_expected = render_fresh(&stroke);
            assert_eq!(image_bytes(first_img), first_expected, "dot mismatch");

            for next_pt in [(0.3, 0.45), (0.4, 0.42), (0.55, 0.6), (0.65, 0.58)] {
                stroke.points.push(next_pt);
                let inc_img = render_page_annotation_overlay(&mut app, 0, Some(&stroke));
                let expected = render_fresh(&stroke);
                assert_eq!(
                    image_bytes(inc_img),
                    expected,
                    "incremental mismatch at len={}",
                    stroke.points.len()
                );
            }

            // 4. Replacing with a completely different stroke must restore the dirty rect
            //    so zero pixels from the previous stroke remain.
            let replacement = InkStroke {
                page: barepdf_core::PageIndex::zero(),
                points: vec![(0.15, 0.8), (0.35, 0.85)],
                color: barepdf_core::InkColor::Red,
                width_pts: 3.0,
            };
            let replaced_img = render_page_annotation_overlay(&mut app, 0, Some(&replacement));
            assert_eq!(
                image_bytes(replaced_img),
                render_fresh(&replacement),
                "dirty-rect restore left ghost pixels after stroke replacement"
            );

            // 5. Same-length repeated call must remain identical.
            let same_img = render_page_annotation_overlay(&mut app, 0, Some(&replacement));
            assert_eq!(image_bytes(same_img), render_fresh(&replacement));
        });
    }
}
