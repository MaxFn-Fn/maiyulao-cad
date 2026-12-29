//! Set-of-Mark (SoM) raster overlays and high-density numbered contact sheets
//! for multimodal VLM visual handoff without external font dependencies.

use super::doc_handle::{parse_bbox_opt, parse_string_list};
use crate::CadError;
use crate::render::{
    check_scene_outputs, encode_pixmap, render_scene_pixmap, PixelProjector, RenderBackend,
    RenderMemOpts, Viewport,
};
use serde_json::{json, Map, Value};
use std::path::Path;
use tiny_skia::Pixmap;

const MAX_MARKS: usize = 256;
const MAX_CONTACT_ITEMS: usize = 64;
const HEADER_H: u32 = 24;
const PALETTE: [[u8; 3]; 6] = [
    [225, 29, 72],
    [2, 132, 199],
    [5, 150, 105],
    [217, 119, 6],
    [124, 58, 237],
    [219, 39, 119],
];

struct MarkItem {
    id: String,
    bbox: [f64; 4],
    color: [u8; 3],
}

struct ContactItem {
    id: String,
    bbox: [f64; 4],
    crop_bbox: (f64, f64, f64, f64),
    label: String,
    color: [u8; 3],
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        ' ' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '"' => [0x0A, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x00],
        '#' => [0x0A, 0x0A, 0x1F, 0x0A, 0x1F, 0x0A, 0x0A],
        '$' => [0x04, 0x0F, 0x14, 0x0E, 0x05, 0x1E, 0x04],
        '%' => [0x18, 0x19, 0x02, 0x04, 0x08, 0x13, 0x03],
        '&' => [0x0C, 0x12, 0x14, 0x08, 0x15, 0x12, 0x0D],
        '\'' => [0x04, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '*' => [0x00, 0x04, 0x15, 0x0E, 0x15, 0x04, 0x00],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x04, 0x04, 0x08],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        '/' => [0x01, 0x01, 0x02, 0x04, 0x08, 0x10, 0x10],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        ';' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x04, 0x08],
        '<' => [0x02, 0x04, 0x08, 0x10, 0x08, 0x04, 0x02],
        '=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
        '>' => [0x08, 0x04, 0x02, 0x01, 0x02, 0x04, 0x08],
        '?' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04],
        '@' => [0x0E, 0x11, 0x17, 0x15, 0x17, 0x10, 0x0E],
        'A' | 'a' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' | 'b' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' | 'c' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' | 'd' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' | 'e' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' | 'f' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' | 'g' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' | 'h' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' | 'i' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' | 'j' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C],
        'K' | 'k' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' | 'l' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' | 'm' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' | 'n' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' | 'o' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' | 'p' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' | 'q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' | 'r' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' | 's' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' | 't' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' | 'u' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' | 'v' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' | 'w' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' | 'x' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' | 'y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' | 'z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '[' => [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E],
        '\\' => [0x10, 0x10, 0x08, 0x04, 0x02, 0x01, 0x01],
        ']' => [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E],
        '^' => [0x04, 0x0A, 0x11, 0x00, 0x00, 0x00, 0x00],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        '`' => [0x08, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00],
        '{' => [0x02, 0x04, 0x04, 0x08, 0x04, 0x04, 0x02],
        '|' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        '}' => [0x08, 0x04, 0x04, 0x02, 0x04, 0x04, 0x08],
        '~' => [0x00, 0x08, 0x15, 0x02, 0x00, 0x00, 0x00],
        _ => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04],
    }
}

fn put_pixel_rgba(pixmap: &mut Pixmap, x: i32, y: i32, rgba: [u8; 4]) {
    if x < 0 || y < 0 {
        return;
    }
    let (ux, uy) = (x as u32, y as u32);
    let w = pixmap.width();
    let h = pixmap.height();
    if ux >= w || uy >= h {
        return;
    }
    let idx = ((uy * w + ux) * 4) as usize;
    let data = pixmap.data_mut();
    if idx + 3 < data.len() {
        data[idx] = rgba[0];
        data[idx + 1] = rgba[1];
        data[idx + 2] = rgba[2];
        data[idx + 3] = rgba[3];
    }
}

fn fill_rect_rgba(pixmap: &mut Pixmap, rect: [i32; 4], rgba: [u8; 4]) {
    let w = pixmap.width() as i32;
    let h = pixmap.height() as i32;
    let x0 = rect[0].clamp(0, w);
    let y0 = rect[1].clamp(0, h);
    let x1 = rect[2].clamp(0, w);
    let y1 = rect[3].clamp(0, h);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let stride = pixmap.width() as usize * 4;
    let data = pixmap.data_mut();
    for y in y0..y1 {
        let row = y as usize * stride;
        for x in x0..x1 {
            let idx = row + x as usize * 4;
            data[idx] = rgba[0];
            data[idx + 1] = rgba[1];
            data[idx + 2] = rgba[2];
            data[idx + 3] = rgba[3];
        }
    }
}

fn stroke_rect_rgba(pixmap: &mut Pixmap, rect: [i32; 4], thickness: i32, rgba: [u8; 4]) {
    let [x0, y0, x1, y1] = rect;
    let t = thickness.max(1);
    fill_rect_rgba(pixmap, [x0, y0, x1, y0 + t], rgba);
    fill_rect_rgba(pixmap, [x0, y1 - t, x1, y1], rgba);
    fill_rect_rgba(pixmap, [x0, y0, x0 + t, y1], rgba);
    fill_rect_rgba(pixmap, [x1 - t, y0, x1, y1], rgba);
}

fn draw_ascii_text(pixmap: &mut Pixmap, origin: [i32; 2], text: &str, scale: i32, rgba: [u8; 4]) {
    let s = scale.max(1);
    let mut cx = origin[0];
    let cy = origin[1];
    for ch in text.chars() {
        let bits = glyph_5x7(if ch.is_ascii() { ch } else { '?' });
        for (ry, row) in bits.iter().enumerate() {
            for rx in 0..5 {
                if (row >> (4 - rx)) & 1 == 1 {
                    let px = cx + rx * s;
                    let py = cy + (ry as i32) * s;
                    for dy in 0..s {
                        for dx in 0..s {
                            put_pixel_rgba(pixmap, px + dx, py + dy, rgba);
                        }
                    }
                }
            }
        }
        cx += 6 * s;
    }
}

fn parse_rgb(val: Option<&Value>, idx: usize) -> [u8; 3] {
    if let Some(arr) = val.and_then(Value::as_array) {
        if arr.len() == 3 {
            let r = arr[0].as_u64().and_then(|n| u8::try_from(n).ok());
            let g = arr[1].as_u64().and_then(|n| u8::try_from(n).ok());
            let b = arr[2].as_u64().and_then(|n| u8::try_from(n).ok());
            if let (Some(r), Some(g), Some(b)) = (r, g, b) {
                return [r, g, b];
            }
        }
    }
    PALETTE[idx % PALETTE.len()]
}

fn parse_bbox_array(val: Option<&Value>, ctx: &str) -> Result<[f64; 4], CadError> {
    let arr = val
        .and_then(Value::as_array)
        .filter(|a| a.len() == 4)
        .ok_or_else(|| CadError::invalid_args(format!("{ctx} bbox must be [xmin, ymin, xmax, ymax]")))?;
    let mut out = [0.0f64; 4];
    for (i, v) in arr.iter().enumerate() {
        let n = v
            .as_f64()
            .filter(|n| n.is_finite())
            .ok_or_else(|| CadError::invalid_args(format!("{ctx} bbox values must be finite numbers")))?;
        out[i] = n;
    }
    if out[2] < out[0] || out[3] < out[1] {
        return Err(CadError::invalid_args(format!("{ctx} bbox must satisfy min <= max")));
    }
    Ok(out)
}

fn is_raster_ext(path: &str) -> bool {
    matches!(
        Path::new(path)
            .extension()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("jpg" | "jpeg" | "png")
    )
}

fn rects_overlap(a: [i32; 4], b: [i32; 4]) -> bool {
    a[0] < b[2] && a[2] > b[0] && a[1] < b[3] && a[3] > b[1]
}

fn parse_marks(marks_val: &Value) -> Result<Vec<MarkItem>, CadError> {
    let arr = marks_val
        .as_array()
        .ok_or_else(|| CadError::invalid_args("marks must be an array of { id, bbox, color? }"))?;
    if arr.is_empty() || arr.len() > MAX_MARKS {
        return Err(CadError::invalid_args(format!("marks count must be in 1..={MAX_MARKS}")));
    }
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let obj = item
            .as_object()
            .ok_or_else(|| CadError::invalid_args(format!("marks[{idx}] must be an object")))?;
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.chars().count() <= 24)
            .ok_or_else(|| CadError::invalid_args(format!("marks[{idx}].id must be 1..=24 chars")))?;
        let bbox = parse_bbox_array(obj.get("bbox"), &format!("marks[{idx}]"))?;
        out.push(MarkItem {
            id: id.to_owned(),
            bbox,
            color: parse_rgb(obj.get("color"), idx),
        });
    }
    Ok(out)
}

fn place_non_overlapping_badge(
    box_rect: [i32; 4],
    badge_wh: [i32; 2],
    canvas: [i32; 2],
    placed_badges: &[[i32; 4]],
    other_boxes: &[[i32; 4]],
) -> [i32; 4] {
    let [bw, bh] = badge_wh;
    let [cw, ch] = canvas;
    let clamp_rect = |x: i32, y: i32| -> [i32; 4] {
        let x0 = x.clamp(2, (cw - bw - 2).max(2));
        let y0 = y.clamp(2, (ch - bh - 2).max(2));
        [x0, y0, (x0 + bw).min(cw - 1), (y0 + bh).min(ch - 1)]
    };
    let step_y = bh + 3;
    let step_x = bw + 4;
    let [bx0, by0, bx1, by1] = box_rect;
    let mut candidates = vec![
        clamp_rect(bx0, by0 - bh - 2),
        clamp_rect(bx0, by1 + 2),
        clamp_rect(bx1 - bw, by0 - bh - 2),
        clamp_rect(bx1 - bw, by1 + 2),
        clamp_rect(bx1 + 2, by0),
        clamp_rect(bx0 - bw - 2, by0),
    ];
    for ring in 1..=20 {
        candidates.push(clamp_rect(bx0, by0 - bh - 2 - ring * step_y));
        candidates.push(clamp_rect(bx0, by1 + 2 + ring * step_y));
        candidates.push(clamp_rect(bx0 + ring * step_x, by0 - bh - 2));
        candidates.push(clamp_rect(bx0 + ring * step_x, by1 + 2));
    }
    for cand in &candidates {
        if placed_badges.iter().all(|p| !rects_overlap(*p, *cand))
            && other_boxes.iter().all(|p| !rects_overlap(*p, *cand))
        {
            return *cand;
        }
    }
    for cand in &candidates {
        if placed_badges.iter().all(|p| !rects_overlap(*p, *cand)) {
            return *cand;
        }
    }
    candidates[0]
}

fn project_world_bbox_px(vp: &Viewport, bbox: [f64; 4]) -> [f64; 4] {
    let corners = [
        vp.to_px_f64(bbox[0], bbox[1]),
        vp.to_px_f64(bbox[2], bbox[1]),
        vp.to_px_f64(bbox[2], bbox[3]),
        vp.to_px_f64(bbox[0], bbox[3]),
    ];
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for (px, py) in corners {
        if px.is_finite() && py.is_finite() {
            min_x = min_x.min(px);
            min_y = min_y.min(py);
            max_x = max_x.max(px);
            max_y = max_y.max(py);
        }
    }
    [min_x, min_y, max_x, max_y]
}

fn draw_marks_on_pixmap(
    pixmap: &mut Pixmap,
    vp: &Viewport,
    marks: &[MarkItem],
) -> Vec<Value> {
    let w = pixmap.width() as i32;
    let h = pixmap.height() as i32;
    let scale = 2i32;

    let mut projected: Vec<Option<[i32; 4]>> = Vec::with_capacity(marks.len());
    for m in marks {
        let [px0, py0, px1, py1] = project_world_bbox_px(vp, m.bbox);
        if !px0.is_finite()
            || !py0.is_finite()
            || px1 < 0.0
            || px0 >= f64::from(w)
            || py1 < 0.0
            || py0 >= f64::from(h)
        {
            projected.push(None);
            continue;
        }
        let x0 = (px0.round() as i32).clamp(1, (w - 4).max(1));
        let y0 = (py0.round() as i32).clamp(1, (h - 4).max(1));
        let x1 = (px1.round() as i32).max(x0 + 4).clamp(2, (w - 1).max(2));
        let y1 = (py1.round() as i32).max(y0 + 4).clamp(2, (h - 1).max(2));
        projected.push(Some([x0, y0, x1, y1]));
    }
    let all_boxes: Vec<[i32; 4]> = projected.iter().filter_map(|b| *b).collect();

    let mut placed_badges: Vec<[i32; 4]> = Vec::with_capacity(marks.len());
    let mut drawn = Vec::with_capacity(marks.len());
    for (m, opt_box) in marks.iter().zip(projected.iter()) {
        let Some(box_rect) = *opt_box else {
            drawn.push(json!({
                "id": m.id,
                "world_bbox": m.bbox,
                "clipped_out": true,
            }));
            continue;
        };
        stroke_rect_rgba(pixmap, box_rect, 2, [m.color[0], m.color[1], m.color[2], 255]);
        let tag = format!("[#{}]", m.id);
        let text_w = (tag.chars().count() as i32) * 6 * scale;
        let text_h = 7 * scale;
        let badge = place_non_overlapping_badge(
            box_rect,
            [text_w + 8, text_h + 6],
            [w, h],
            &placed_badges,
            &all_boxes,
        );
        placed_badges.push(badge);
        fill_rect_rgba(pixmap, badge, [m.color[0], m.color[1], m.color[2], 255]);
        stroke_rect_rgba(pixmap, badge, 1, [255, 255, 255, 255]);
        draw_ascii_text(pixmap, [badge[0] + 4, badge[1] + 3], &tag, scale, [255, 255, 255, 255]);
        drawn.push(json!({
            "id": m.id,
            "world_bbox": m.bbox,
            "pixel_box": box_rect,
            "badge_box": badge,
            "color": m.color,
            "clipped_out": false,
        }));
    }
    drawn
}

fn encode_pixmap_bounded(
    pixmap: &Pixmap,
    out_path: &Path,
    max_kb: usize,
) -> Result<(f64, u32, u32), CadError> {
    let is_png = out_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("png"));
    let (mut size_kb, mut out_w, mut out_h) =
        encode_pixmap(pixmap, out_path, max_kb).map_err(CadError::from)?;
    if !is_png || max_kb == 0 || size_kb <= max_kb as f64 {
        return Ok((size_kb, out_w, out_h));
    }
    let mut cur_w = pixmap.width();
    let mut cur_h = pixmap.height();
    let mut cur_data = pixmap.data().to_vec();
    for _ in 0..4 {
        if size_kb <= max_kb as f64 || cur_w < 96 || cur_h < 96 {
            break;
        }
        let ratio = ((max_kb as f64 / size_kb.max(1.0)).sqrt() * 0.90).clamp(0.45, 0.85);
        let nw = ((cur_w as f64 * ratio).round() as u32).max(64);
        let nh = ((cur_h as f64 * ratio).round() as u32).max(64);
        let Some(img) = image::RgbaImage::from_raw(cur_w, cur_h, cur_data.clone()) else {
            break;
        };
        let resized = image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle);
        let raw = resized.into_raw();
        let Some(size) = tiny_skia::IntSize::from_wh(nw, nh) else {
            break;
        };
        let Some(pm) = Pixmap::from_vec(raw.clone(), size) else {
            break;
        };
        let (kb, fw, fh) = encode_pixmap(&pm, out_path, max_kb).map_err(CadError::from)?;
        size_kb = kb;
        out_w = fw;
        out_h = fh;
        cur_w = nw;
        cur_h = nh;
        cur_data = raw;
    }
    Ok((size_kb, out_w, out_h))
}

fn rescale_mark_rects(marks_drawn: &mut [Value], sx: f64, sy: f64) {
    let scale_rect = |v: &mut Value| {
        if let Some(arr) = v.as_array_mut() {
            if arr.len() == 4 {
                let coords: Vec<f64> = arr.iter().map(|n| n.as_f64().unwrap_or(0.0)).collect();
                *v = json!([
                    (coords[0] * sx).round() as i32,
                    (coords[1] * sy).round() as i32,
                    (coords[2] * sx).round() as i32,
                    (coords[3] * sy).round() as i32,
                ]);
            }
        }
    };
    for m in marks_drawn {
        if let Some(obj) = m.as_object_mut() {
            if let Some(pb) = obj.get_mut("pixel_box") {
                scale_rect(pb);
            }
            if let Some(bb) = obj.get_mut("badge_box") {
                scale_rect(bb);
            }
        }
    }
}

/// Render a raster image with crisp Set-of-Mark (`[#id]`) boxes and collision-free badges.
pub(super) fn render_with_marks(
    path: &str,
    out_path: &str,
    opts: Option<&Map<String, Value>>,
    marks_val: &Value,
) -> Result<Value, CadError> {
    if !is_raster_ext(out_path) {
        return Err(CadError::invalid_args("marks overlay requires raster (.jpg/.png) output"));
    }
    let marks = parse_marks(marks_val)?;
    let get = |name: &str| opts.and_then(|o| o.get(name)).filter(|v| !v.is_null());
    let flag = |name: &str| get(name).and_then(Value::as_bool).unwrap_or(false);
    let region = |name: &str| {
        parse_bbox_opt(get(name))
            .map(|r| r.map(|[a, b, c, d]| (a, b, c, d)))
            .map_err(|e| CadError::invalid_args(e.replace("bbox", name)))
    };
    let layout = get("layout").and_then(Value::as_str).unwrap_or("auto");
    let theme = get("theme").and_then(Value::as_str).unwrap_or("color");
    let bbox = region("bbox")?;
    let norm = region("norm")?;
    let resolved_bbox = crate::command_dispatch::resolve_bbox_or_norm_coords(
        path,
        layout,
        !flag("no_rotate"),
        bbox,
        norm,
        false,
    )?;
    let layers = parse_string_list(get("layer").or_else(|| get("layers")));
    let layers = (!layers.is_empty()).then_some(layers.as_slice());
    let max_px = get("max_px").and_then(Value::as_u64).map_or(1000, |n| n as u32);
    let max_kb = get("max_kb").and_then(Value::as_u64).map_or(100, |n| n as usize);

    check_scene_outputs(Path::new(path), out_path, None, false)?;
    let mut rendered = render_scene_pixmap(&RenderMemOpts {
        path,
        layout,
        auto_rotate: !flag("no_rotate"),
        theme,
        bbox_override: resolved_bbox,
        max_px,
        font_path: None,
        ctb_path: None,
        coord_grid: flag("grid"),
        revcloud_boxes: &[],
        shx_dir: None,
        layers,
        renderer: RenderBackend::Auto,
    })?;

    let orig_w = rendered.pixmap.width();
    let orig_h = rendered.pixmap.height();
    let mut marks_drawn = draw_marks_on_pixmap(&mut rendered.pixmap, &rendered.vp, &marks);
    let (size_kb, final_w, final_h) =
        encode_pixmap_bounded(&rendered.pixmap, Path::new(out_path), max_kb)?;
    if final_w != orig_w || final_h != orig_h {
        rescale_mark_rects(
            &mut marks_drawn,
            f64::from(final_w) / f64::from(orig_w.max(1)),
            f64::from(final_h) / f64::from(orig_h.max(1)),
        );
    }
    let outcome = rendered.into_outcome(out_path.to_owned(), final_w, final_h, size_kb);
    let mut val = serde_json::to_value(outcome).map_err(|e| CadError::runtime(e.to_string()))?;
    if let Some(obj) = val.as_object_mut() {
        obj.insert("marks_drawn".to_owned(), Value::Array(marks_drawn));
    }
    Ok(val)
}

fn pad_world_bbox(bbox: [f64; 4], pad_ratio: f64) -> (f64, f64, f64, f64) {
    let w = (bbox[2] - bbox[0]).abs();
    let h = (bbox[3] - bbox[1]).abs();
    let span = w.max(h).max(1e-3);
    let pad = span * pad_ratio;
    (bbox[0] - pad, bbox[1] - pad, bbox[2] + pad, bbox[3] + pad)
}

fn parse_contact_items(items_val: &Value) -> Result<Vec<ContactItem>, CadError> {
    let arr = items_val
        .as_array()
        .ok_or_else(|| CadError::invalid_args("renderContactSheet items must be an array"))?;
    if arr.is_empty() || arr.len() > MAX_CONTACT_ITEMS {
        return Err(CadError::invalid_args(format!(
            "renderContactSheet items count must be in 1..={MAX_CONTACT_ITEMS}"
        )));
    }
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let obj = item
            .as_object()
            .ok_or_else(|| CadError::invalid_args(format!("items[{idx}] must be an object")))?;
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.chars().count() <= 24)
            .ok_or_else(|| CadError::invalid_args(format!("items[{idx}].id must be 1..=24 chars")))?;
        let bbox = parse_bbox_array(obj.get("bbox"), &format!("items[{idx}]"))?;
        let pad_ratio = obj
            .get("pad_ratio")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .unwrap_or(0.25)
            .clamp(0.0, 2.0);
        let label = obj
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .chars()
            .take(24)
            .collect();
        out.push(ContactItem {
            id: id.to_owned(),
            bbox,
            crop_bbox: pad_world_bbox(bbox, pad_ratio),
            label,
            color: parse_rgb(obj.get("color"), idx),
        });
    }
    Ok(out)
}

fn blit_tile_centered(master: &mut Pixmap, tile: &Pixmap, dst_origin: [u32; 2], tile_px: u32) {
    let mw = master.width() as usize;
    let tw = tile.width().min(tile_px);
    let th = tile.height().min(tile_px);
    let ox = dst_origin[0] + (tile_px.saturating_sub(tw)) / 2;
    let oy = dst_origin[1] + (tile_px.saturating_sub(th)) / 2;
    let src = tile.data();
    let dst = master.data_mut();
    for y in 0..th {
        let sy = (y * tile.width() * 4) as usize;
        let dy = ((oy + y) as usize * mw + ox as usize) * 4;
        let len = (tw * 4) as usize;
        if sy + len <= src.len() && dy + len <= dst.len() {
            dst[dy..dy + len].copy_from_slice(&src[sy..sy + len]);
        }
    }
}

/// Render up to 64 world-space ROIs into a single numbered grid contact sheet (`<= max_kb`).
pub(super) fn render_contact_sheet(
    path: &str,
    items_val: &Value,
    out_path: &str,
    opts: Option<&Map<String, Value>>,
) -> Result<Value, CadError> {
    if !is_raster_ext(out_path) {
        return Err(CadError::invalid_args("renderContactSheet requires raster (.jpg/.png) output"));
    }
    let items = parse_contact_items(items_val)?;
    let get = |name: &str| opts.and_then(|o| o.get(name)).filter(|v| !v.is_null());
    let flag = |name: &str| get(name).and_then(Value::as_bool).unwrap_or(false);
    let layout = get("layout").and_then(Value::as_str).unwrap_or("auto");
    let theme = get("theme").and_then(Value::as_str).unwrap_or("light");
    let layers = parse_string_list(get("layer").or_else(|| get("layers")));
    let layers = (!layers.is_empty()).then_some(layers.as_slice());
    let cols = get("cols")
        .and_then(Value::as_u64)
        .map_or(4u32, |n| n as u32)
        .clamp(1, 8)
        .min(items.len() as u32);
    let tile_px = get("tile_px")
        .and_then(Value::as_u64)
        .map_or(240u32, |n| n as u32)
        .clamp(96, 640);
    let max_kb = get("max_kb").and_then(Value::as_u64).map_or(95usize, |n| n as usize);
    let rows = (items.len() as u32).div_ceil(cols);
    let cell_h = tile_px + HEADER_H;
    let master_w = cols * tile_px;
    let master_h = rows * cell_h;

    check_scene_outputs(Path::new(path), out_path, None, false)?;
    let mut master = Pixmap::new(master_w, master_h)
        .ok_or_else(|| CadError::invalid_args("contact sheet dimensions exceed memory limits"))?;
    master.fill(tiny_skia::Color::WHITE);

    let min_world_span = crate::scene_ir::load_scene_snapshot_with_hidden(
        path,
        layout,
        !flag("no_rotate"),
        None,
        false,
    )
    .ok()
    .and_then(|s| super::geometry_audit::scene_bbox(&s))
    .map(|bb| ((bb[2] - bb[0]).hypot(bb[3] - bb[1]) * 0.004).max(1.0))
    .unwrap_or(1.0);

    let mut meta_items = Vec::with_capacity(items.len());
    crate::with_request_layout_snapshot(path, layout, || {
        for (idx, item) in items.iter().enumerate() {
            let row = (idx as u32) / cols;
            let col = (idx as u32) % cols;
            let x0 = col * tile_px;
            let y0 = row * cell_h;
            let (mut cx0, mut cy0, mut cx1, mut cy1) = item.crop_bbox;
            let cw = (cx1 - cx0).abs();
            let ch = (cy1 - cy0).abs();
            if cw.max(ch) < min_world_span {
                let mx = 0.5 * (cx0 + cx1);
                let my = 0.5 * (cy0 + cy1);
                let half = 0.5 * min_world_span;
                cx0 = mx - half;
                cx1 = mx + half;
                cy0 = my - half;
                cy1 = my + half;
            }
            let safe_crop = (cx0, cy0, cx1, cy1);
            let rendered = render_scene_pixmap(&RenderMemOpts {
                path,
                layout,
                auto_rotate: !flag("no_rotate"),
                theme,
                bbox_override: Some(safe_crop),
                max_px: tile_px,
                font_path: None,
                ctb_path: None,
                coord_grid: false,
                revcloud_boxes: &[],
                shx_dir: None,
                layers,
                renderer: RenderBackend::Auto,
            })?;
            blit_tile_centered(&mut master, &rendered.pixmap, [x0, y0 + HEADER_H], tile_px);

            let hdr = [x0 as i32, y0 as i32, (x0 + tile_px) as i32, (y0 + HEADER_H) as i32];
            fill_rect_rgba(&mut master, hdr, [item.color[0], item.color[1], item.color[2], 255]);
            let rest = item
                .label
                .strip_prefix(item.id.as_str())
                .unwrap_or(&item.label)
                .trim();
            let title = if rest.is_empty() {
                format!("[#{}]", item.id)
            } else {
                format!("[#{}] {}", item.id, rest)
            };
            let max_chars = ((tile_px.saturating_sub(10)) / 12) as usize;
            let clipped: String = title.chars().take(max_chars.max(4)).collect();
            draw_ascii_text(
                &mut master,
                [hdr[0] + 5, hdr[1] + 5],
                &clipped,
                2,
                [255, 255, 255, 255],
            );
            stroke_rect_rgba(
                &mut master,
                [x0 as i32, y0 as i32, (x0 + tile_px) as i32, (y0 + cell_h) as i32],
                2,
                [45, 55, 72, 255],
            );
            meta_items.push(json!({
                "id": item.id,
                "label": item.label,
                "world_bbox": item.bbox,
                "crop_bbox": [safe_crop.0, safe_crop.1, safe_crop.2, safe_crop.3],
                "row": row,
                "col": col,
                "tile_pixel_rect": [x0, y0, x0 + tile_px, y0 + cell_h],
            }));
        }
        Ok::<(), CadError>(())
    })?;

    let (size_kb, final_w, final_h) =
        encode_pixmap_bounded(&master, Path::new(out_path), max_kb)?;
    Ok(json!({
        "ok": true,
        "out_path": out_path,
        "width": final_w,
        "height": final_h,
        "size_kb": size_kb,
        "cols": cols,
        "rows": rows,
        "tile_px": tile_px,
        "item_count": meta_items.len(),
        "items": meta_items,
    }))
}
