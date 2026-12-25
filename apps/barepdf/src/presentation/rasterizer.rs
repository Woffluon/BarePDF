use super::state::{ActiveStrokeStamp, AppState, CommittedOverlayCache};
use barepdf_core::{InkStroke, SignaturePayload};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

pub(crate) const PAGE_ANNOTATION_BUDGET: usize = 8 * 1024 * 1024;

#[inline]
fn u32_to_f32_clamped(val: u32) -> f32 {
    f32::from(u16::try_from(val).unwrap_or(u16::MAX))
}

#[inline]
fn u32_to_i32_clamped(val: u32) -> i32 {
    i32::try_from(val).unwrap_or(i32::MAX)
}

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
    let max_pixels =
        f32::from(u16::try_from((PAGE_ANNOTATION_BUDGET / 4) / 1024).unwrap_or(u16::MAX)) * 1024.0;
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
            if u32_to_f32_clamped(mid) <= clamped {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        lo
    };
    (to_u32(w), to_u32(h))
}

fn clamped_f32_to_u32(val: f32, max_val: u32) -> u32 {
    let clamped_hi = max_val.min(u32::from(u16::MAX));
    let mut lo = 0_u32;
    let mut hi = clamped_hi;
    let rounded = val.round().max(0.0);
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if u32_to_f32_clamped(mid) <= rounded {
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
    u32_to_i32_clamped(clamped_f32_to_u32(val, limit))
}

pub(crate) fn overlay_dimensions_for_page(app: &AppState, page: u32) -> (u32, u32) {
    let (pw, ph) = app
        .page_dimensions
        .get(page as usize)
        .copied()
        .unwrap_or(app.first_page_dimensions);
    compute_overlay_dimensions(pw, ph)
}

pub(super) fn draw_highlights_on_overlay(
    bytes: &mut [u8],
    width: u32,
    height: u32,
    annotations: &barepdf_core::DocumentAnnotations,
    page: u32,
) {
    let wf = u32_to_f32_clamped(width);
    let hf = u32_to_f32_clamped(height);
    for h_rect in annotations
        .highlights
        .iter()
        .filter(|h_rect| h_rect.page.get() == page)
    {
        let x0 = clamped_f32_to_u32(h_rect.x_norm * wf, width);
        let y0 = clamped_f32_to_u32(h_rect.y_norm * hf, height);
        let x1 = clamped_f32_to_u32((h_rect.x_norm + h_rect.w_norm) * wf, width);
        let y1 = clamped_f32_to_u32((h_rect.y_norm + h_rect.h_norm) * hf, height);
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
    let canvas_width_i32 = u32_to_i32_clamped(canvas_w);
    let canvas_height_i32 = u32_to_i32_clamped(canvas_h);
    let src_width_u64 = u64::from(img_w);
    let src_height_u64 = u64::from(img_h);
    let max_src_x = src_width_u64 - 1;
    let max_src_y = src_height_u64 - 1;
    let dst_width_u64 = u64::from(bw.unsigned_abs().max(1));
    let dst_height_u64 = u64::from(bh.unsigned_abs().max(1));
    for dy in 0..bh {
        let py = by + dy;
        if py < 0 || py >= canvas_height_i32 {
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
            if px < 0 || px >= canvas_width_i32 {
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

pub(super) fn draw_signatures_on_overlay(
    bytes: &mut [u8],
    canvas_w: u32,
    canvas_h: u32,
    annotations: &barepdf_core::DocumentAnnotations,
    page: u32,
) {
    let cw = u32_to_f32_clamped(canvas_w);
    let ch = u32_to_f32_clamped(canvas_h);
    for sig in annotations
        .signatures
        .iter()
        .filter(|s| s.page.get() == page)
    {
        let bx = f32_to_i32_clamped(sig.x_norm * cw, canvas_w);
        let by = f32_to_i32_clamped(sig.y_norm * ch, canvas_h);
        let bw = f32_to_i32_clamped((sig.w_norm * cw).max(1.0), canvas_w);
        let bh = f32_to_i32_clamped((sig.h_norm * ch).max(1.0), canvas_h);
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
            let bw = u32_to_f32_clamped(w);
            let bh = u32_to_f32_clamped(h);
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
    let pad_width_i32 = u32_to_i32_clamped(PAD_W);
    let pad_height_i32 = u32_to_i32_clamped(PAD_H);
    for line in strokes {
        draw_normalized_polyline_in_box(
            bytes,
            PAD_W,
            PAD_H,
            (0, 0, pad_width_i32, pad_height_i32),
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
            (0, 0, pad_width_i32, pad_height_i32),
            line,
            (20, 20, 40, 255),
            radius,
        );
    }
    Image::from_rgba8(buffer)
}

fn ink_stroke_radius(w: u32, width_pts: f32) -> f32 {
    let scale = (u32_to_f32_clamped(w) / 600.0).max(0.5);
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
    let bw = u32_to_f32_clamped(w);
    let bh = u32_to_f32_clamped(h);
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

pub(super) fn draw_ink_stroke(bytes: &mut [u8], w: u32, h: u32, stroke: &InkStroke) {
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
    let bxf = f32::from(i16::try_from(bx).unwrap_or(i16::MAX));
    let byf = f32::from(i16::try_from(by).unwrap_or(i16::MAX));
    let bwf = f32::from(i16::try_from(bw).unwrap_or(i16::MAX));
    let bhf = f32::from(i16::try_from(bh).unwrap_or(i16::MAX));
    if points.len() == 1 {
        let x = bxf + points[0].x * bwf;
        let y = byf + points[0].y * bhf;
        draw_capsule_segment_aa(bytes, canvas_w, canvas_h, (x, y), (x, y), radius, color);
        return;
    }
    for pair in points.windows(2) {
        let x0 = bxf + pair[0].x * bwf;
        let y0 = byf + pair[0].y * bhf;
        let x1 = bxf + pair[1].x * bwf;
        let y1 = byf + pair[1].y * bhf;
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
        let y = u32_to_f32_clamped(py) + 0.5;
        for px in min_x..=max_x {
            let x = u32_to_f32_clamped(px) + 0.5;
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
