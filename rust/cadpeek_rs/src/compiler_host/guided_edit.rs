//! Pure-2D, zero-lexicon guided move/copy planner (`tx.moveGuided` / `tx.copyGuided`).
//! Inspired by BricsCAD `MOVEGUIDED`/`COPYGUIDED`: detects coaxial single- or double-line
//! flanking guide rails and perpendicular jamb caps around `targets`, virtually heals the
//! old opening before snapping to `to_pt` (enabling same-wall slides as well as cross-wall
//! moves), rotates the target onto the destination rail tangent, cuts the new gap, and
//! emits atomic `EditTransaction` ops (`delete`/`add`/`rotate`/`move`/`copy`).

use crate::CadError;
use acadrust::entities::Line;
use acadrust::{CadDocument, Color, EntityType, Handle};
use cad_kernel::ScaleContext;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::f64::consts::PI;

#[derive(Clone, Debug)]
struct RailSeg {
    handle: Handle,
    handle_hex: String,
    layer: String,
    aci: Option<u8>,
    p0: [f64; 2],
    p1: [f64; 2],
    len: f64,
    dir: [f64; 2],
    theta: f64,
}

#[derive(Clone, Debug)]
struct VirtualRail {
    id: usize,
    layer: String,
    aci: Option<u8>,
    p0: [f64; 2],
    p1: [f64; 2],
    dir: [f64; 2],
    theta: f64,
    len: f64,
    from_handles: Vec<Handle>,
    source_pair: bool,
}

#[derive(Clone, Debug)]
struct DoubleRail {
    a_idx: usize,
    b_idx: usize,
    thickness: f64,
    u: [f64; 2],
    n: [f64; 2],
    theta: f64,
    origin: [f64; 2],
    s_min: f64,
    s_max: f64,
}

struct TargetInfo {
    handle_hexes: Vec<String>,
    /// Entity type and, for a block reference, block name of each handle in `handle_hexes`.
    /// Every planned op names them: an op addressed through a copy alias (`ref`) is never
    /// completed from the source drawing, so it must carry its own `etype` / `block`.
    kinds: Vec<(String, Option<String>)>,
    bbox: [f64; 4],
    center: [f64; 2],
}

/// Two collinear rail pieces flanking the target's opening, normalized so `lo` is the piece
/// below the gap and `hi` the piece above it along `u`, whatever order the drawing stores them
/// in. `s_lo` / `s_hi` are the gap's bounds in the station frame `s = dot(p - target.center, u)`.
#[derive(Clone, Copy, Debug)]
struct FlankPair {
    lo: usize,
    hi: usize,
    s_lo: f64,
    s_hi: f64,
    u: [f64; 2],
}

impl FlankPair {
    fn gap(&self) -> f64 {
        self.s_hi - self.s_lo
    }

    /// World point of the opening's mid-station on this rail line (the axis midpoint of the gap).
    fn gap_mid(&self, lines: &[RailSeg], center: [f64; 2]) -> [f64; 2] {
        let n = [-self.u[1], self.u[0]];
        let perp = 0.5
            * (dot(sub(lines[self.lo].p0, center), n) + dot(sub(lines[self.hi].p0, center), n));
        add(add(center, mul(self.u, 0.5 * (self.s_lo + self.s_hi))), mul(n, perp))
    }
}

/// Anchor of the source opening that the destination point `proj_pt` maps onto: the axis
/// midpoint of the healed gap (on the wall centerline for a double rail). Only without a
/// detected opening does the target's own bbox center stand in for it.
fn source_anchor(flank_pairs: &[FlankPair], lines: &[RailSeg], target: &TargetInfo) -> [f64; 2] {
    match flank_pairs {
        [] => target.center,
        [p] => p.gap_mid(lines, target.center),
        [a, b, ..] => mul(add(a.gap_mid(lines, target.center), b.gap_mid(lines, target.center)), 0.5),
    }
}

fn dot(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}

fn sub(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] - b[0], a[1] - b[1]]
}

fn add(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] + b[0], a[1] + b[1]]
}

fn mul(a: [f64; 2], s: f64) -> [f64; 2] {
    [a[0] * s, a[1] * s]
}

fn angle_diff_pi(a: f64, b: f64) -> f64 {
    let mut d = (a - b).abs() % PI;
    if d > PI * 0.5 {
        d = PI - d;
    }
    d
}

fn normalize_signed_deg(mut deg: f64, half_turn: bool) -> f64 {
    while deg > 180.0 {
        deg -= 360.0;
    }
    while deg <= -180.0 {
        deg += 360.0;
    }
    if half_turn {
        while deg > 90.0 {
            deg -= 180.0;
        }
        while deg <= -90.0 {
            deg += 180.0;
        }
    }
    deg
}

fn line_aci(line: &Line) -> Option<u8> {
    match line.common.color {
        Color::Index(i) if (1..=255).contains(&i) => Some(i),
        _ => None,
    }
}

fn add_line_op(p0: [f64; 2], p1: [f64; 2], layer: &str, aci: Option<u8>) -> Value {
    let mut op = json!({
        "op": "add",
        "type": "line",
        "layer": layer,
        "from": [p0[0], p0[1]],
        "to": [p1[0], p1[1]],
    });
    if let (Some(c), Some(obj)) = (aci, op.as_object_mut()) {
        obj.insert("color".to_owned(), json!(c));
    }
    op
}

fn delete_handle_op(hex: &str) -> Value {
    json!({ "op": "delete", "handle_hex": hex, "etype": "LINE" })
}

pub(super) fn entity_2d_bbox(doc: &CadDocument, e: &EntityType) -> Option<[f64; 4]> {
    let mut stack = Vec::new();
    entity_2d_bbox_depth(doc, e, 0, &mut stack)
}

fn entity_2d_bbox_depth(
    doc: &CadDocument,
    e: &EntityType,
    depth: usize,
    stack: &mut Vec<String>,
) -> Option<[f64; 4]> {
    let mut bb = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    let mut expand = |x: f64, y: f64| {
        if x.is_finite() && y.is_finite() {
            bb[0] = bb[0].min(x);
            bb[1] = bb[1].min(y);
            bb[2] = bb[2].max(x);
            bb[3] = bb[3].max(y);
        }
    };
    // Curved leaves use the kernel's exact analytic OCS extents: an ARC spans only its swept
    // quadrant extrema (a door swing is not its full circle) and an LWPOLYLINE includes its
    // bulge arcs, so the bbox and its center describe the drawn geometry.
    let world = cad_kernel::transform::Mat4::IDENTITY;
    let curved: Option<(f64, f64, f64, f64)> = match e {
        EntityType::Circle(c) => world.transform_circle_bbox_xy(c.center, c.radius, c.normal),
        EntityType::Arc(a) => world.transform_arc_bbox_xy(
            a.center,
            a.radius,
            a.start_angle,
            a.end_angle,
            a.normal,
        ),
        EntityType::LwPolyline(lp) => cad_kernel::entity_geom::polyline::lwpolyline_bbox_xy(lp, &world)
            .map(|[x0, y0, x1, y1]| (x0, y0, x1, y1)),
        _ => None,
    };
    match e {
        EntityType::Line(l) => {
            expand(l.start.x, l.start.y);
            expand(l.end.x, l.end.y);
        }
        EntityType::Circle(_) | EntityType::Arc(_) | EntityType::LwPolyline(_) => {
            if let Some((x0, y0, x1, y1)) = curved {
                expand(x0, y0);
                expand(x1, y1);
            }
        }
        other => {
            let ins = crate::expander::as_insert(other)?;
            if crate::expander::check_block_expand(depth, &ins.block_name, stack)
                != cad_kernel::BlockExpandGuard::Allow
            {
                expand(ins.insert_point.x, ins.insert_point.y);
                return (bb[0].is_finite() && bb[2].is_finite()).then_some(bb);
            }
            let sx = ins.x_scale();
            let sy = ins.y_scale();
            let (sr, cr) = ins.rotation.sin_cos();
            let mut had_child = false;
            if let Some(br) = crate::expander::resolve_insert_block(doc, ins) {
                stack.push(ins.block_name.clone());
                for child in doc.entities() {
                    if child.common().owner_handle != br.handle {
                        continue;
                    }
                    if let Some(cbb) = entity_2d_bbox_depth(doc, child, depth + 1, stack) {
                        had_child = true;
                        for (cx, cy) in [
                            (cbb[0], cbb[1]),
                            (cbb[2], cbb[1]),
                            (cbb[2], cbb[3]),
                            (cbb[0], cbb[3]),
                        ] {
                            let wx = ins.insert_point.x + cx * sx * cr - cy * sy * sr;
                            let wy = ins.insert_point.y + cx * sx * sr + cy * sy * cr;
                            expand(wx, wy);
                        }
                    }
                }
                stack.pop();
            }
            if !had_child {
                expand(ins.insert_point.x, ins.insert_point.y);
            }
        }
    }
    (bb[0].is_finite() && bb[2].is_finite()).then_some(bb)
}

fn collect_target_and_lines(
    doc: &CadDocument,
    req: &Value,
) -> Result<(TargetInfo, Vec<RailSeg>, ScaleContext), CadError> {
    let ms = doc.header.model_space_block_handle;
    let raw_handles = req
        .get("handles")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| CadError::invalid_args("planGuidedEdit requires non-empty handles array"))?;
    let mut target_set = HashSet::new();
    let mut target_hexes = Vec::new();
    let mut target_order = Vec::new();
    for v in raw_handles {
        let hex = v
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| CadError::invalid_args("handles must be hex strings"))?;
        let parsed = u64::from_str_radix(hex.trim_start_matches("0x").trim_start_matches("0X"), 16)
            .map_err(|_| CadError::invalid_args(format!("invalid hex handle '{hex}'")))?;
        let h = Handle::new(parsed);
        if target_set.insert(h) {
            target_hexes.push(format!("{:X}", h.value()));
            target_order.push(h);
        }
    }

    let mut tbb = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    let mut sbb = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    let mut found_targets = Vec::new();
    let mut kinds = std::collections::HashMap::new();
    let mut lines = Vec::new();
    for e in doc.entities() {
        let c = e.common();
        if c.owner_handle != ms {
            continue;
        }
        let is_target = target_set.contains(&c.handle);
        if is_target {
            let block = crate::expander::as_insert(e).map(|ins| ins.block_name.clone());
            kinds.insert(c.handle, (e.as_entity().entity_type().to_owned(), block));
        }
        if c.invisible {
            continue;
        }
        if let Some(ebb) = entity_2d_bbox(doc, e) {
            sbb[0] = sbb[0].min(ebb[0]);
            sbb[1] = sbb[1].min(ebb[1]);
            sbb[2] = sbb[2].max(ebb[2]);
            sbb[3] = sbb[3].max(ebb[3]);
            if is_target {
                tbb[0] = tbb[0].min(ebb[0]);
                tbb[1] = tbb[1].min(ebb[1]);
                tbb[2] = tbb[2].max(ebb[2]);
                tbb[3] = tbb[3].max(ebb[3]);
                found_targets.push(c.handle);
                continue;
            }
        }
        if is_target {
            // A target without planar extents still moves with the others; it is never a rail.
            continue;
        }
        if let EntityType::Line(l) = e {
            let p0 = [l.start.x, l.start.y];
            let p1 = [l.end.x, l.end.y];
            let d = sub(p1, p0);
            let len = d[0].hypot(d[1]);
            if len <= 1e-6 || !len.is_finite() {
                continue;
            }
            let dir = [d[0] / len, d[1] / len];
            lines.push(RailSeg {
                handle: c.handle,
                handle_hex: format!("{:X}", c.handle.value()),
                layer: c.layer.clone(),
                aci: line_aci(l),
                p0,
                p1,
                len,
                dir,
                theta: dir[1].atan2(dir[0]),
            });
        }
    }
    if found_targets.is_empty() || !tbb[0].is_finite() {
        return Err(CadError::invalid_args("guided edit target handles not found in model space"));
    }
    let missing: Vec<&str> = target_hexes
        .iter()
        .zip(&target_order)
        .filter(|(_, h)| !kinds.contains_key(*h))
        .map(|(hex, _)| hex.as_str())
        .collect();
    if !missing.is_empty() {
        return Err(CadError::invalid_args(format!(
            "guided edit target handles not found in model space: {}",
            missing.join(", ")
        )));
    }
    let kinds = target_order.iter().filter_map(|h| kinds.remove(h)).collect();
    let sctx = ScaleContext::from_span_and_text_h(
        (sbb[2] - sbb[0]).abs().max(1.0),
        (sbb[3] - sbb[1]).abs().max(1.0),
        0.0,
    );
    let target = TargetInfo {
        handle_hexes: target_hexes,
        kinds,
        bbox: tbb,
        center: [0.5 * (tbb[0] + tbb[2]), 0.5 * (tbb[1] + tbb[3])],
    };
    Ok((target, lines, sctx))
}

/// Collinear rail pieces flanking the target's opening.
///
/// A pair qualifies only when its gap is the target's own footprint along the rail: each gap
/// bound lies within `touch_tol` of the target bbox's extent along `u`. A perpendicular line
/// that happens to be collinear with a jamb cap (a wall elsewhere on the jamb's line) leaves a
/// gap far longer than the target and is never mistaken for a flanking rail. Each seed keeps
/// its best-matching partner, and only pairs parallel to the best pair overall survive: an
/// opening lies in one wall direction.
fn find_flanking_pairs(
    lines: &[RailSeg],
    target: &TargetInfo,
    diag: f64,
    sctx: ScaleContext,
) -> Vec<FlankPair> {
    let ang_tol = 1.5_f64.to_radians();
    let perp_tol = (diag * 1e-3).max(sctx.collinear_tol()).max(1e-2);
    let t_w = (target.bbox[2] - target.bbox[0]).hypot(target.bbox[3] - target.bbox[1]);
    let touch_tol = (t_w * 0.75).max(diag * 0.02);
    let [bx0, by0, bx1, by1] = target.bbox;
    let corners = [[bx0, by0], [bx1, by0], [bx1, by1], [bx0, by1]];
    let mut scored: Vec<(f64, FlankPair)> = Vec::new();
    let mut used = HashSet::new();

    for i in 0..lines.len() {
        if used.contains(&i) {
            continue;
        }
        let a = &lines[i];
        let u = a.dir;
        let n = [-u[1], u[0]];
        let da_min = dot(sub(a.p0, target.center), u).min(dot(sub(a.p1, target.center), u));
        let da_max = dot(sub(a.p0, target.center), u).max(dot(sub(a.p1, target.center), u));
        let perp_a = dot(sub(a.p0, target.center), n).abs();
        if perp_a > touch_tol * 1.5 {
            continue;
        }
        // Check target sits near the inner end of `a`.
        let near_end_a = da_max <= touch_tol && da_max >= -touch_tol;
        let near_start_a = da_min >= -touch_tol && da_min <= touch_tol;
        if !near_end_a && !near_start_a {
            continue;
        }
        // The target's footprint along this rail direction.
        let (t_min, t_max) = corners.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &c| {
            let s = dot(sub(c, target.center), u);
            (lo.min(s), hi.max(s))
        });
        let mut best: Option<(f64, usize, FlankPair)> = None;
        for j in (i + 1)..lines.len() {
            if used.contains(&j) {
                continue;
            }
            let b = &lines[j];
            if angle_diff_pi(a.theta, b.theta) > ang_tol {
                continue;
            }
            let perp_ab = dot(sub(b.p0, a.p0), n).abs();
            if perp_ab > perp_tol {
                continue;
            }
            let db_min = dot(sub(b.p0, target.center), u).min(dot(sub(b.p1, target.center), u));
            let db_max = dot(sub(b.p0, target.center), u).max(dot(sub(b.p1, target.center), u));
            // Normalize the pair by station so `lo` is the piece below the gap, whichever of
            // the two the drawing happens to store first.
            let (lo, hi, left_max, right_min, s_outer_min, s_outer_max) = if da_max <= db_min + perp_tol {
                (i, j, da_max, db_min, da_min, db_max)
            } else if db_max <= da_min + perp_tol {
                (j, i, db_max, da_min, db_min, da_max)
            } else {
                continue;
            };
            let gap = right_min - left_max;
            if !(gap > 1e-4
                && gap <= t_w * 2.2 + touch_tol
                && left_max <= 0.1 * touch_tol
                && right_min >= -0.1 * touch_tol
                && s_outer_max - s_outer_min > gap * 1.05)
            {
                continue;
            }
            let (lo_off, hi_off) = ((left_max - t_min).abs(), (right_min - t_max).abs());
            if lo_off > touch_tol || hi_off > touch_tol {
                continue;
            }
            let score = lo_off + hi_off;
            if best.as_ref().is_none_or(|b| score < b.0) {
                best = Some((score, j, FlankPair { lo, hi, s_lo: left_max, s_hi: right_min, u }));
            }
        }
        if let Some((score, j, pair)) = best {
            used.insert(i);
            used.insert(j);
            scored.push((score, pair));
        }
    }
    let Some(best_u) = scored.iter().min_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, p)| p.u) else {
        return Vec::new();
    };
    let best_theta = best_u[1].atan2(best_u[0]);
    scored
        .into_iter()
        .map(|(_, p)| p)
        .filter(|p| angle_diff_pi(p.u[1].atan2(p.u[0]), best_theta) <= ang_tol)
        .collect()
}

/// Perpendicular jamb caps closing the opening between the two flanking rails.
///
/// The jambs sit at the gap bounds of *either* rail (a rebated or splayed opening has
/// different bounds on each face), expressed in the first pair's station frame whatever
/// direction each rail is stored in. A cap must also span the wall across, from one rail
/// line to the other: a perpendicular segment of the same length at the same station but
/// elsewhere in the drawing is not this opening's jamb and is never consumed.
fn find_jamb_caps(
    lines: &[RailSeg],
    pair_indices: &[FlankPair],
    target: &TargetInfo,
    perp_tol: f64,
) -> Vec<usize> {
    let mut caps = Vec::new();
    let used: HashSet<usize> = pair_indices.iter().flat_map(|p| [p.lo, p.hi]).collect();
    if pair_indices.len() < 2 {
        return caps;
    }
    let u = pair_indices[0].u;
    let n = [-u[1], u[0]];
    let rail_v = |p: &FlankPair| dot(sub(lines[p.lo].p0, target.center), n);
    let v_a = rail_v(&pair_indices[0]);
    let v_b = rail_v(&pair_indices[1]);
    let thickness = (v_b - v_a).abs();
    let len_tol = thickness * 0.2 + perp_tol;
    let (v_min, v_max) = (v_a.min(v_b), v_a.max(v_b));
    let s_bounds: Vec<f64> = pair_indices[..2]
        .iter()
        .flat_map(|p| {
            // Station of the same world point in pair 0's frame: s0 = sign * s_k.
            let sign = if dot(p.u, u) < 0.0 { -1.0 } else { 1.0 };
            [sign * p.s_lo, sign * p.s_hi]
        })
        .collect();
    for (idx, seg) in lines.iter().enumerate() {
        if used.contains(&idx) {
            continue;
        }
        if angle_diff_pi(seg.theta, n[1].atan2(n[0])) > 2.0_f64.to_radians() {
            continue;
        }
        if (seg.len - thickness).abs() > len_tol {
            continue;
        }
        let v0 = dot(sub(seg.p0, target.center), n);
        let v1 = dot(sub(seg.p1, target.center), n);
        if v0.min(v1) > v_min + len_tol || v0.max(v1) < v_max - len_tol {
            continue;
        }
        let s_mid = dot(sub(mul(add(seg.p0, seg.p1), 0.5), target.center), u);
        if s_bounds.iter().any(|&sb| (s_mid - sb).abs() <= perp_tol * 2.0) {
            caps.push(idx);
        }
    }
    caps
}

fn build_virtual_rails(
    lines: &[RailSeg],
    flank_pairs: &[FlankPair],
    jamb_caps: &[usize],
    is_move: bool,
) -> Vec<VirtualRail> {
    let mut consumed = HashSet::new();
    let mut rails = Vec::new();
    if is_move {
        for &FlankPair { lo: i, hi: j, u, .. } in flank_pairs {
            consumed.insert(i);
            consumed.insert(j);
            let a = &lines[i];
            let b = &lines[j];
            let pts = [a.p0, a.p1, b.p0, b.p1];
            let mut min_p = pts[0];
            let mut max_p = pts[0];
            let mut min_s = 0.0_f64;
            let mut max_s = 0.0_f64;
            for &p in &pts[1..] {
                let s = dot(sub(p, pts[0]), u);
                if s < min_s {
                    min_s = s;
                    min_p = p;
                }
                if s > max_s {
                    max_s = s;
                    max_p = p;
                }
            }
            rails.push(VirtualRail {
                id: rails.len(),
                layer: a.layer.clone(),
                aci: a.aci,
                p0: min_p,
                p1: max_p,
                dir: u,
                theta: u[1].atan2(u[0]),
                len: max_s - min_s,
                from_handles: vec![a.handle, b.handle],
                source_pair: true,
            });
        }
        for &ci in jamb_caps {
            consumed.insert(ci);
        }
    }
    for (idx, seg) in lines.iter().enumerate() {
        if consumed.contains(&idx) {
            continue;
        }
        rails.push(VirtualRail {
            id: rails.len(),
            layer: seg.layer.clone(),
            aci: seg.aci,
            p0: seg.p0,
            p1: seg.p1,
            dir: seg.dir,
            theta: seg.theta,
            len: seg.len,
            from_handles: vec![seg.handle],
            source_pair: false,
        });
    }
    rails
}

fn find_dest_double_rail(
    rails: &[VirtualRail],
    to_pt: [f64; 2],
    expected_t: f64,
    opening_w: f64,
    tol: f64,
) -> Option<(DoubleRail, [f64; 2], f64)> {
    let mut best: Option<(f64, DoubleRail, [f64; 2], f64)> = None;
    for i in 0..rails.len() {
        let ra = &rails[i];
        let u = ra.dir;
        let n = [-u[1], u[0]];
        for j in (i + 1)..rails.len() {
            let rb = &rails[j];
            if angle_diff_pi(ra.theta, rb.theta) > 1.5_f64.to_radians() {
                continue;
            }
            let sep = dot(sub(rb.p0, ra.p0), n);
            let t = sep.abs();
            if t < expected_t * 0.4 || t > expected_t * 2.2 {
                continue;
            }
            let mid_origin = add(ra.p0, mul(n, sep * 0.5));
            let s_a0 = dot(sub(ra.p0, mid_origin), u);
            let s_a1 = dot(sub(ra.p1, mid_origin), u);
            let s_b0 = dot(sub(rb.p0, mid_origin), u);
            let s_b1 = dot(sub(rb.p1, mid_origin), u);
            let s_min = s_a0.min(s_a1).max(s_b0.min(s_b1));
            let s_max = s_a0.max(s_a1).min(s_b0.max(s_b1));
            if s_max - s_min < opening_w + tol {
                continue;
            }
            let s_proj = dot(sub(to_pt, mid_origin), u);
            if s_proj < s_min - tol || s_proj > s_max + tol {
                continue;
            }
            let dist = dot(sub(to_pt, mid_origin), n).abs();
            let proj_pt = add(mid_origin, mul(u, s_proj));
            if best.as_ref().is_none_or(|b| dist < b.0) {
                best = Some((
                    dist,
                    DoubleRail {
                        a_idx: i,
                        b_idx: j,
                        thickness: t,
                        u,
                        n,
                        theta: ra.theta,
                        origin: mid_origin,
                        s_min,
                        s_max,
                    },
                    proj_pt,
                    s_proj,
                ));
            }
        }
    }
    best.map(|(_, dr, pt, sp)| (dr, pt, sp))
}

fn find_dest_single_rail(
    rails: &[VirtualRail],
    to_pt: [f64; 2],
    opening_w: f64,
    tol: f64,
) -> Option<(usize, [f64; 2], f64)> {
    let mut best: Option<(f64, usize, [f64; 2], f64)> = None;
    for r in rails {
        if r.len < opening_w + tol {
            continue;
        }
        let s = dot(sub(to_pt, r.p0), r.dir);
        if s < -tol || s > r.len + tol {
            continue;
        }
        let n = [-r.dir[1], r.dir[0]];
        let dist = dot(sub(to_pt, r.p0), n).abs();
        let proj = add(r.p0, mul(r.dir, s));
        if best.as_ref().is_none_or(|b| dist < b.0) {
            best = Some((dist, r.id, proj, s));
        }
    }
    best.map(|(_, id, pt, s)| (id, pt, s))
}

fn coach_err(code: &str, msg: &str) -> CadError {
    CadError::runtime(
        json!({ "code": code, "name": "CoachError", "message": msg }).to_string(),
    )
}

fn emit_cut_rail_ops(rail: &VirtualRail, s_left: f64, s_right: f64, origin: [f64; 2], u: [f64; 2]) -> Vec<Value> {
    let mut ops = Vec::new();
    let s0 = dot(sub(rail.p0, origin), u);
    let s1 = dot(sub(rail.p1, origin), u);
    let (lo_pt, hi_pt) = if s0 <= s1 { (rail.p0, rail.p1) } else { (rail.p1, rail.p0) };
    let lo_s = s0.min(s1);
    let hi_s = s0.max(s1);
    let perp = dot(sub(rail.p0, origin), [-u[1], u[0]]);
    let n = [-u[1], u[0]];
    let cut_l = add(add(origin, mul(u, s_left)), mul(n, perp));
    let cut_r = add(add(origin, mul(u, s_right)), mul(n, perp));
    for h in &rail.from_handles {
        ops.push(delete_handle_op(&format!("{:X}", h.value())));
    }
    if s_left - lo_s > 1e-4 {
        ops.push(add_line_op(lo_pt, cut_l, &rail.layer, rail.aci));
    }
    if hi_s - s_right > 1e-4 {
        ops.push(add_line_op(cut_r, hi_pt, &rail.layer, rail.aci));
    }
    ops
}

/// A target op naming its entity type (and block for a block reference) explicitly.
fn target_op(mut op: Value, kind: &(String, Option<String>)) -> Value {
    if let Some(obj) = op.as_object_mut() {
        obj.insert("etype".to_owned(), json!(kind.0));
        if let Some(block) = &kind.1 {
            obj.insert("block".to_owned(), json!(block));
        }
    }
    op
}

/// `anchor` is the source opening's axis midpoint: the point that lands on `proj_pt`.
/// `reserved_ids` are the op ids the transaction already staged; copy aliases never reuse one,
/// so several guided copies in one transaction never collide on a duplicate id.
fn build_target_ops(
    target: &TargetInfo,
    anchor: [f64; 2],
    proj_pt: [f64; 2],
    delta_deg: f64,
    is_move: bool,
    reserved_ids: &HashSet<String>,
) -> Vec<Value> {
    let mut ops = Vec::new();
    let dx = proj_pt[0] - anchor[0];
    let dy = proj_pt[1] - anchor[1];
    let dist = dx.hypot(dy);
    if is_move {
        if delta_deg.abs() > 1e-5 && dist > 1e-5 {
            // Chasles' theorem in 2D: compose R(center, delta_deg) followed by T(dx, dy)
            // into a single pure rotation around the unique fixed point P* so each handle
            // appears exactly once in the atomic `drawing::batch` transaction.
            let half = (delta_deg * 0.5).to_radians();
            let tan_half = half.tan();
            if tan_half.is_finite() && tan_half.abs() > 1e-7 {
                let mid = [0.5 * (anchor[0] + proj_pt[0]), 0.5 * (anchor[1] + proj_pt[1])];
                let scale = 0.5 / tan_half;
                let pivot = [mid[0] - scale * dy, mid[1] + scale * dx];
                for (hex, kind) in target.handle_hexes.iter().zip(&target.kinds) {
                    ops.push(target_op(
                        json!({ "op": "rotate", "handle_hex": hex, "center": pivot, "angle_deg": delta_deg }),
                        kind,
                    ));
                }
                return ops;
            }
        }
        if delta_deg.abs() > 1e-5 {
            for (hex, kind) in target.handle_hexes.iter().zip(&target.kinds) {
                ops.push(target_op(
                    json!({ "op": "rotate", "handle_hex": hex, "center": anchor, "angle_deg": delta_deg }),
                    kind,
                ));
            }
        } else if dist > 1e-5 {
            for (hex, kind) in target.handle_hexes.iter().zip(&target.kinds) {
                ops.push(target_op(json!({ "op": "move", "handle_hex": hex, "delta": [dx, dy] }), kind));
            }
        }
    } else {
        let mut next = 0usize;
        for (hex, kind) in target.handle_hexes.iter().zip(&target.kinds) {
            let alias = loop {
                let candidate = format!("guided_copy_{next}");
                next += 1;
                if !reserved_ids.contains(&candidate) {
                    break candidate;
                }
            };
            ops.push(target_op(
                json!({ "op": "copy", "id": alias, "handle_hex": hex, "delta": [dx, dy] }),
                kind,
            ));
            if delta_deg.abs() > 1e-5 {
                // Addressed through the copy's alias: the batch cannot complete it from the
                // source drawing, so it names the copy's entity type itself.
                ops.push(target_op(
                    json!({ "op": "rotate", "ref": alias, "center": proj_pt, "angle_deg": delta_deg }),
                    kind,
                ));
            }
        }
    }
    ops
}

/// Handle an edit op claims for its whole batch: `move`, `rotate`, `scale`, `delete` and
/// `move_insert` each change or remove their target, and a batch edits one target at most once.
/// A `copy` only reads its source, and `add` names no existing target.
fn claimed_handle(op: &Value) -> Option<u64> {
    let kind = op.get("op").and_then(Value::as_str)?;
    if !matches!(kind, "move" | "rotate" | "scale" | "delete" | "move_insert") {
        return None;
    }
    let hex = op.get("handle_hex").and_then(Value::as_str)?.trim();
    u64::from_str_radix(hex.trim_start_matches("0x").trim_start_matches("0X"), 16).ok()
}

/// A plan made on the staged state must not edit again what the transaction already edited:
/// the batch would refuse the repeated target only at commit. Fail at planning time instead and
/// name the handles, so the caller commits the earlier step first.
fn check_staged_claims(pending: Option<&Value>, ops: &[Value]) -> Result<(), CadError> {
    let Some(staged) = pending.and_then(|p| p.get("operations")).and_then(Value::as_array) else {
        return Ok(());
    };
    let claimed: HashSet<u64> = staged.iter().filter_map(claimed_handle).collect();
    let mut repeated: Vec<String> = ops
        .iter()
        .filter_map(claimed_handle)
        .filter(|h| claimed.contains(h))
        .map(|h| format!("{h:X}"))
        .collect();
    repeated.sort();
    repeated.dedup();
    if repeated.is_empty() {
        return Ok(());
    }
    Err(CadError::runtime(
        json!({
            "code": "COACH_GUIDED_TARGET_ALREADY_EDITED",
            "name": "CoachError",
            "message": format!(
                "guided edit would edit handles {} again, but this transaction already moved, rotated, \
                 scaled or deleted them; commit that step first and plan on the committed drawing",
                repeated.join(", ")
            ),
            "handles": repeated,
        })
        .to_string(),
    ))
}

/// Plan atomic `EditTransaction` operations for `tx.moveGuided` / `tx.copyGuided`.
///
/// The plan reads the transaction's own state, never the file on disk alone: `preloaded` is
/// the snapshot the transaction was opened on, and `req.pending` (the transaction's staged
/// operations and tables, shaped like a commit request) is replayed on a copy of it first, so
/// rails and targets already moved, cut or deleted by earlier steps are planned as staged.
pub(super) fn plan_guided_edit_in_process(
    path: &str,
    req: &Value,
    preloaded: Option<(std::sync::Arc<crate::doc_loader::CachedCadDoc>, crate::cache_version::FileVersion)>,
) -> Result<Value, CadError> {
    let to_arr = req
        .get("to")
        .and_then(Value::as_array)
        .filter(|a| a.len() == 2)
        .ok_or_else(|| CadError::invalid_args("planGuidedEdit requires to: [x, y]"))?;
    let to_pt = [
        to_arr[0].as_f64().filter(|v| v.is_finite()).ok_or_else(|| CadError::invalid_args("to[0] must be finite"))?,
        to_arr[1].as_f64().filter(|v| v.is_finite()).ok_or_else(|| CadError::invalid_args("to[1] must be finite"))?,
    ];
    let is_move = req.get("mode").and_then(Value::as_str).unwrap_or("move") != "copy";
    let close_jambs = req.get("close_jambs").and_then(Value::as_bool).unwrap_or(true);
    let preserve_hand = req.get("preserve_hand").and_then(Value::as_bool).unwrap_or(false);

    let pending = req.get("pending").filter(|p| !p.is_null());
    let staged_doc;
    let cached;
    let doc: &CadDocument = match (pending, preloaded) {
        (Some(spec), preloaded) => {
            staged_doc = crate::drawing::edit_lossy::preview_staged_document(path, spec, preloaded)?;
            &staged_doc
        }
        (None, Some((snapshot, _))) => {
            cached = snapshot;
            &*cached.doc
        }
        (None, None) => {
            cached = crate::doc_loader::load_versioned_doc(path, None).map_err(CadError::from)?.0;
            &*cached.doc
        }
    };
    let (target, lines, sctx) = collect_target_and_lines(doc, req)?;
    let diag = sctx.characteristic_scale().max(10.0);
    let perp_tol = (diag * 1e-3).max(sctx.collinear_tol()).max(1e-2);

    let flank_pairs = find_flanking_pairs(&lines, &target, diag, sctx);
    let jamb_caps = find_jamb_caps(&lines, &flank_pairs, &target, perp_tol);
    let src_anchor = source_anchor(&flank_pairs, &lines, &target);
    let (src_theta, opening_w, src_thickness) = if flank_pairs.len() >= 2 {
        let u = flank_pairs[0].u;
        let n = [-u[1], u[0]];
        let sep = dot(sub(lines[flank_pairs[1].lo].p0, lines[flank_pairs[0].lo].p0), n).abs();
        (u[1].atan2(u[0]), 0.5 * (flank_pairs[0].gap() + flank_pairs[1].gap()), Some(sep))
    } else if flank_pairs.len() == 1 {
        let u = flank_pairs[0].u;
        (u[1].atan2(u[0]), flank_pairs[0].gap(), None)
    } else {
        let w = (target.bbox[2] - target.bbox[0]).max(target.bbox[3] - target.bbox[1]).max(1.0);
        let theta = if (target.bbox[2] - target.bbox[0]) >= (target.bbox[3] - target.bbox[1]) { 0.0 } else { PI * 0.5 };
        (theta, w, None)
    };
    let virtual_rails = build_virtual_rails(&lines, &flank_pairs, &jamb_caps, is_move);
    let mut ops: Vec<Value> = Vec::new();
    let mut dst_indices = HashSet::new();

    let (proj_pt, dst_theta, rail_kind, thickness_out) = if let Some(exp_t) = src_thickness {
        let Some((dr, proj, s_proj)) = find_dest_double_rail(&virtual_rails, to_pt, exp_t, opening_w, perp_tol * 2.0) else {
            return Err(coach_err("COACH_GUIDED_NO_HOST_RAIL", "No matching double-line host rail found near destination point"));
        };
        let s_left = s_proj - opening_w * 0.5;
        let s_right = s_proj + opening_w * 0.5;
        if s_left < dr.s_min - perp_tol || s_right > dr.s_max + perp_tol {
            return Err(coach_err("COACH_GUIDED_OPENING_EXCEEDS_RAIL", "Opening width exceeds available destination host rail span"));
        }
        let ra = &virtual_rails[dr.a_idx];
        let rb = &virtual_rails[dr.b_idx];
        dst_indices.insert(dr.a_idx);
        dst_indices.insert(dr.b_idx);
        ops.extend(emit_cut_rail_ops(ra, s_left, s_right, dr.origin, dr.u));
        ops.extend(emit_cut_rail_ops(rb, s_left, s_right, dr.origin, dr.u));
        if close_jambs {
            let perp_a = dot(sub(ra.p0, dr.origin), dr.n);
            let perp_b = dot(sub(rb.p0, dr.origin), dr.n);
            ops.push(add_line_op(
                add(add(dr.origin, mul(dr.u, s_left)), mul(dr.n, perp_a)),
                add(add(dr.origin, mul(dr.u, s_left)), mul(dr.n, perp_b)),
                &ra.layer,
                ra.aci,
            ));
            ops.push(add_line_op(
                add(add(dr.origin, mul(dr.u, s_right)), mul(dr.n, perp_a)),
                add(add(dr.origin, mul(dr.u, s_right)), mul(dr.n, perp_b)),
                &ra.layer,
                ra.aci,
            ));
        }
        (proj, dr.theta, "double", Some(dr.thickness))
    } else {
        let Some((rid, proj, s_proj)) = find_dest_single_rail(&virtual_rails, to_pt, opening_w, perp_tol * 2.0) else {
            return Err(coach_err("COACH_GUIDED_NO_HOST_RAIL", "No matching host line rail found near destination point"));
        };
        let r = &virtual_rails[rid];
        let s_left = s_proj - opening_w * 0.5;
        let s_right = s_proj + opening_w * 0.5;
        if s_left < -perp_tol || s_right > r.len + perp_tol {
            return Err(coach_err("COACH_GUIDED_OPENING_EXCEEDS_RAIL", "Opening width exceeds available destination host rail span"));
        }
        dst_indices.insert(rid);
        ops.extend(emit_cut_rail_ops(r, s_left, s_right, r.p0, r.dir));
        (proj, r.theta, "single", None)
    };

    if is_move {
        for r in &virtual_rails {
            if r.source_pair && !dst_indices.contains(&r.id) {
                for h in &r.from_handles {
                    ops.push(delete_handle_op(&format!("{:X}", h.value())));
                }
                ops.push(add_line_op(r.p0, r.p1, &r.layer, r.aci));
            }
        }
        for &ci in &jamb_caps {
            ops.push(delete_handle_op(&lines[ci].handle_hex));
        }
    }

    let delta_deg = normalize_signed_deg((dst_theta - src_theta).to_degrees(), !preserve_hand);
    let reserved_ids: HashSet<String> = match req.get("reserved_ids") {
        None | Some(Value::Null) => HashSet::new(),
        Some(Value::Array(ids)) => ids
            .iter()
            .map(|v| v.as_str().map(str::to_owned).ok_or_else(|| CadError::invalid_args("reserved_ids must be strings")))
            .collect::<Result<_, _>>()?,
        Some(_) => return Err(CadError::invalid_args("reserved_ids must be an array of strings")),
    };
    ops.extend(build_target_ops(&target, src_anchor, proj_pt, delta_deg, is_move, &reserved_ids));
    check_staged_claims(pending, &ops)?;
    Ok(json!({
        "ok": true,
        "mode": if is_move { "move" } else { "copy" },
        "rail_kind": rail_kind,
        "opening_width": opening_w,
        "thickness": thickness_out,
        "source_center": target.center,
        "source_anchor": src_anchor,
        "dest_point": proj_pt,
        "rotation_delta_deg": delta_deg,
        "healed_pairs": if is_move { flank_pairs.len() } else { 0 },
        "removed_jamb_caps": if is_move { jamb_caps.len() } else { 0 },
        "operations": ops,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::Arc as CadArc;
    use acadrust::Vector3;
    use std::f64::consts::FRAC_PI_2;

    fn arc_bbox(center: [f64; 2], r: f64, a0: f64, a1: f64, normal: Vector3) -> [f64; 4] {
        let mut arc = CadArc::from_center_radius_angles(Vector3::new(center[0], center[1], 0.0), r, a0, a1);
        arc.normal = normal;
        entity_2d_bbox(&CadDocument::new(), &EntityType::Arc(arc)).expect("finite arc bbox")
    }

    fn assert_bbox(actual: [f64; 4], expected: [f64; 4]) {
        for (a, e) in actual.iter().zip(expected) {
            assert!((a - e).abs() <= 1e-9, "bbox {actual:?} != {expected:?}");
        }
    }

    #[test]
    fn arc_bbox_is_the_swept_extent_not_the_full_circle() {
        // A 90-degree door swing hinged at (1000, 200): its bbox center is not the hinge.
        assert_bbox(arc_bbox([1000.0, 200.0], 900.0, 0.0, FRAC_PI_2, Vector3::UNIT_Z), [1000.0, 200.0, 1900.0, 1100.0]);
        // Sweep crossing 0 deg (270 -> 90 CCW) reaches +x but neither endpoint's x reaches -x.
        assert_bbox(
            arc_bbox([0.0, 0.0], 10.0, 3.0 * FRAC_PI_2, FRAC_PI_2, Vector3::UNIT_Z),
            [0.0, -10.0, 10.0, 10.0],
        );
        // Mirrored OCS (extrusion -Z) flips the arc to -x.
        assert_bbox(
            arc_bbox([1000.0, 200.0], 900.0, 0.0, FRAC_PI_2, Vector3::new(0.0, 0.0, -1.0)),
            [-1900.0, 200.0, -1000.0, 1100.0],
        );
    }

    fn rail(h: u64, p0: [f64; 2], p1: [f64; 2]) -> RailSeg {
        let d = sub(p1, p0);
        let len = d[0].hypot(d[1]);
        let dir = [d[0] / len, d[1] / len];
        RailSeg {
            handle: Handle::new(h),
            handle_hex: format!("{h:X}"),
            layer: "WALL".to_owned(),
            aci: None,
            p0,
            p1,
            len,
            dir,
            theta: dir[1].atan2(dir[0]),
        }
    }

    /// Opening x=[1000, 1900] in a 200-thick wall, door bbox from its exact swing extent.
    fn opening(reversed: bool) -> (Vec<RailSeg>, TargetInfo, f64, f64, ScaleContext) {
        let left = [rail(1, [0.0, 0.0], [1000.0, 0.0]), rail(2, [0.0, 200.0], [1000.0, 200.0])];
        let right = [rail(3, [1900.0, 0.0], [5000.0, 0.0]), rail(4, [1900.0, 200.0], [5000.0, 200.0])];
        let mut lines: Vec<RailSeg> = if reversed {
            right.iter().chain(left.iter()).cloned().collect()
        } else {
            left.iter().chain(right.iter()).cloned().collect()
        };
        lines.push(rail(5, [1000.0, 0.0], [1000.0, 200.0]));
        lines.push(rail(6, [1900.0, 0.0], [1900.0, 200.0]));
        let bbox = [1000.0, 200.0, 1900.0, 1100.0];
        let target = TargetInfo {
            handle_hexes: vec!["A".to_owned(), "B".to_owned()],
            kinds: lines_of(2),
            bbox,
            center: [1450.0, 650.0],
        };
        let sctx = ScaleContext::from_span_and_text_h(5000.0, 1100.0, 0.0);
        let diag = sctx.characteristic_scale().max(10.0);
        let perp_tol = (diag * 1e-3).max(sctx.collinear_tol()).max(1e-2);
        (lines, target, diag, perp_tol, sctx)
    }

    #[test]
    fn flank_pairs_and_jamb_caps_do_not_depend_on_rail_storage_order() {
        for reversed in [false, true] {
            let (lines, target, diag, perp_tol, sctx) = opening(reversed);
            let pairs = find_flanking_pairs(&lines, &target, diag, sctx);
            assert_eq!(pairs.len(), 2, "reversed={reversed}");
            for p in &pairs {
                // `lo` is always the piece below the gap along `u`.
                let lo_max = dot(sub(lines[p.lo].p0, target.center), p.u).max(dot(sub(lines[p.lo].p1, target.center), p.u));
                let hi_min = dot(sub(lines[p.hi].p0, target.center), p.u).min(dot(sub(lines[p.hi].p1, target.center), p.u));
                assert!((p.s_lo - lo_max).abs() < 1e-9 && (p.s_hi - hi_min).abs() < 1e-9, "reversed={reversed}: {p:?}");
                assert!((p.gap() - 900.0).abs() < 1e-9, "reversed={reversed}: {p:?}");
            }
            let mut caps: Vec<String> = find_jamb_caps(&lines, &pairs, &target, perp_tol)
                .into_iter()
                .map(|i| lines[i].handle_hex.clone())
                .collect();
            caps.sort();
            assert_eq!(caps, vec!["5".to_owned(), "6".to_owned()], "reversed={reversed}: jamb caps missed");
            let anchor = source_anchor(&pairs, &lines, &target);
            assert!(
                (anchor[0] - 1450.0).abs() < 1e-9 && (anchor[1] - 100.0).abs() < 1e-9,
                "reversed={reversed}: anchor {anchor:?} is not the opening's axis midpoint"
            );
        }
    }

    fn lines_of(n: usize) -> Vec<(String, Option<String>)> {
        vec![("LINE".to_owned(), None); n]
    }

    #[test]
    fn source_anchor_falls_back_to_target_center_without_an_opening() {
        let (lines, target, ..) = opening(false);
        assert_eq!(source_anchor(&[], &lines, &target), target.center);
    }

    #[test]
    fn target_ops_map_the_anchor_onto_the_destination() {
        let target = TargetInfo {
            handle_hexes: vec!["A".to_owned()],
            kinds: lines_of(1),
            bbox: [0.0; 4],
            center: [1450.0, 650.0],
        };
        let ops = build_target_ops(&target, [1450.0, 100.0], [3400.0, 100.0], 0.0, true, &HashSet::new());
        assert_eq!(ops, vec![json!({ "op": "move", "handle_hex": "A", "etype": "LINE", "delta": [1950.0, 0.0] })]);
        // Rotation plus translation is one rotation whose pivot maps the anchor onto the target.
        let ops = build_target_ops(&target, [1450.0, 100.0], [7100.0, 2200.0], 90.0, true, &HashSet::new());
        let c = ops[0]["center"].as_array().expect("pivot");
        let (px, py) = (c[0].as_f64().unwrap(), c[1].as_f64().unwrap());
        let (rx, ry) = (1450.0 - px, 100.0 - py);
        let mapped = [px - ry, py + rx];
        assert!((mapped[0] - 7100.0).abs() < 1e-6 && (mapped[1] - 2200.0).abs() < 1e-6, "{ops:?}");
    }

    #[test]
    fn jamb_caps_must_span_the_wall_between_the_rails() {
        let (mut lines, target, diag, perp_tol, sctx) = opening(false);
        // Same length, same stations as the jambs, but 3 m away from this wall.
        lines.push(rail(7, [1000.0, 3000.0], [1000.0, 3200.0]));
        lines.push(rail(8, [1900.0, -3200.0], [1900.0, -3000.0]));
        // Spans only half the wall thickness: a stub, not a jamb.
        lines.push(rail(9, [1000.0, 150.0], [1000.0, 350.0]));
        let pairs = find_flanking_pairs(&lines, &target, diag, sctx);
        let mut caps: Vec<String> = find_jamb_caps(&lines, &pairs, &target, perp_tol)
            .into_iter()
            .map(|i| lines[i].handle_hex.clone())
            .collect();
        caps.sort();
        assert_eq!(caps, vec!["5".to_owned(), "6".to_owned()], "foreign perpendiculars consumed as jamb caps");
    }

    #[test]
    fn jamb_caps_follow_each_rails_own_gap_bounds() {
        // Rebated opening: outer face gap x=[1000, 1900], inner face gap x=[1100, 1800], the
        // inner rail stored right-to-left. Each cap sits at its own rail's gap bound.
        for reversed in [false, true] {
            let mut lines = vec![
                rail(1, [0.0, 0.0], [1000.0, 0.0]),
                rail(2, [1100.0, 200.0], [0.0, 200.0]),
                rail(3, [1900.0, 0.0], [5000.0, 0.0]),
                rail(4, [5000.0, 200.0], [1800.0, 200.0]),
            ];
            if reversed {
                lines.reverse();
            }
            lines.push(rail(5, [1000.0, 0.0], [1000.0, 200.0]));
            lines.push(rail(6, [1800.0, 200.0], [1800.0, 0.0]));
            let target = TargetInfo {
                handle_hexes: vec!["A".to_owned()],
                kinds: lines_of(1),
                bbox: [1000.0, 200.0, 1900.0, 1100.0],
                center: [1450.0, 650.0],
            };
            let sctx = ScaleContext::from_span_and_text_h(5000.0, 1100.0, 0.0);
            let diag = sctx.characteristic_scale().max(10.0);
            let perp_tol = (diag * 1e-3).max(sctx.collinear_tol()).max(1e-2);
            let pairs = find_flanking_pairs(&lines, &target, diag, sctx);
            assert_eq!(pairs.len(), 2, "reversed={reversed}");
            let mut caps: Vec<String> = find_jamb_caps(&lines, &pairs, &target, perp_tol)
                .into_iter()
                .map(|i| lines[i].handle_hex.clone())
                .collect();
            caps.sort();
            assert_eq!(caps, vec!["5".to_owned(), "6".to_owned()], "reversed={reversed}: rebated jamb missed");
        }
    }

    #[test]
    fn copy_aliases_skip_ids_the_transaction_already_uses() {
        let target = TargetInfo {
            handle_hexes: vec!["A".to_owned(), "B".to_owned()],
            kinds: vec![("LINE".to_owned(), None), ("INSERT".to_owned(), Some("DOOR_900".to_owned()))],
            bbox: [0.0; 4],
            center: [0.0, 0.0],
        };
        let reserved: HashSet<String> = ["guided_copy_0", "guided_copy_2", "door_1"].iter().map(|s| (*s).to_owned()).collect();
        let ops = build_target_ops(&target, [0.0, 0.0], [100.0, 0.0], 90.0, false, &reserved);
        let ids: Vec<&str> = ops.iter().filter_map(|o| o["id"].as_str()).collect();
        assert_eq!(ids, vec!["guided_copy_1", "guided_copy_3"]);
        let refs: Vec<&str> = ops.iter().filter_map(|o| o["ref"].as_str()).collect();
        assert_eq!(refs, ids, "each rotate must follow its own copy alias");
        // An op addressed through an alias is never completed from the source drawing: every
        // copy and every rotate of a copy names its own entity type (and block).
        let kinds: Vec<(&str, Option<&str>)> =
            ops.iter().map(|o| (o["etype"].as_str().unwrap_or(""), o["block"].as_str())).collect();
        assert_eq!(
            kinds,
            vec![("LINE", None), ("LINE", None), ("INSERT", Some("DOOR_900")), ("INSERT", Some("DOOR_900"))],
            "{ops:?}"
        );
        // No reserved ids: numbering starts at zero.
        let ops = build_target_ops(&target, [0.0, 0.0], [100.0, 0.0], 0.0, false, &HashSet::new());
        let ids: Vec<&str> = ops.iter().filter_map(|o| o["id"].as_str()).collect();
        assert_eq!(ids, vec!["guided_copy_0", "guided_copy_1"]);
    }


    #[test]
    fn staged_claims_refuse_a_second_edit_but_not_a_copy() {
        let pending = json!({ "operations": [
            { "op": "move", "handle_hex": "3c", "delta": [10, 0] },
            { "op": "copy", "id": "c0", "handle_hex": "3D", "delta": [0, 10] },
            { "op": "add", "type": "line", "from": [0, 0], "to": [1, 0] },
        ]});
        // Copies of an edited or copied source and edits of a copied source are fine.
        let ok = [
            json!({ "op": "copy", "id": "c1", "handle_hex": "3C", "delta": [5, 0] }),
            json!({ "op": "rotate", "handle_hex": "0x3D", "center": [0, 0], "angle_deg": 90 }),
            json!({ "op": "rotate", "ref": "c1", "center": [0, 0], "angle_deg": 90 }),
            json!({ "op": "delete", "handle_hex": "41" }),
        ];
        assert!(check_staged_claims(Some(&pending), &ok).is_ok());
        assert!(check_staged_claims(None, &[json!({ "op": "move", "handle_hex": "3C", "delta": [1, 0] })]).is_ok());
        // A second edit of a staged target, however its hex is spelled, is refused up front.
        for op in [
            json!({ "op": "move", "handle_hex": "3C", "delta": [1, 0] }),
            json!({ "op": "delete", "handle_hex": "0x003c" }),
            json!({ "op": "rotate", "handle_hex": "3C", "center": [0, 0], "angle_deg": 90 }),
        ] {
            let err = check_staged_claims(Some(&pending), &[op]).expect_err("repeated edit");
            let msg = err.to_string();
            assert!(msg.contains("COACH_GUIDED_TARGET_ALREADY_EDITED") && msg.contains("3C"), "{msg}");
        }
    }

    #[test]
    fn a_wall_collinear_with_a_jamb_cap_is_not_a_flanking_rail() {
        for reversed in [false, true] {
            let (mut lines, target, diag, perp_tol, sctx) = opening(reversed);
            // A room wall on the left jamb's line (x = 1000) far above the opening, and one on
            // the right jamb's line far below it.
            lines.push(rail(7, [1000.0, 3000.0], [1000.0, 6000.0]));
            lines.push(rail(8, [1900.0, -4000.0], [1900.0, -1000.0]));
            let pairs = find_flanking_pairs(&lines, &target, diag, sctx);
            assert_eq!(pairs.len(), 2, "reversed={reversed}: {pairs:?}");
            for p in &pairs {
                assert!(p.u[1].abs() < 1e-12, "reversed={reversed}: perpendicular pair {p:?}");
            }
            let mut caps: Vec<String> = find_jamb_caps(&lines, &pairs, &target, perp_tol)
                .into_iter()
                .map(|i| lines[i].handle_hex.clone())
                .collect();
            caps.sort();
            assert_eq!(caps, vec!["5".to_owned(), "6".to_owned()], "reversed={reversed}");
        }
    }

}
