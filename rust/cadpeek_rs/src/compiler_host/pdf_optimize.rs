//! Opt-in `OPTIMIZE` post-import geometry rectification for flattened vector PDFs:
//! 1. Near-orthogonal snapping (length-weighted coordinate clustering within `angle_tol_deg`).
//! 2. Endpoint micro-snap (`rstar` + complete-linkage clustering) closing sub-pixel PDF float jitter gaps.
//! 3. Collinear continuous solid `Line` merging (preserving dashed/center lines and distinct styles).

use std::collections::{BTreeMap, HashSet};
use std::f64::consts::PI;

use acadrust::{CadDocument, Color, EntityType, Handle, Vector3};
use cad_kernel::ScaleContext;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{PointDistance, RTree, AABB};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::CadError;

const DEFAULT_ANGLE_TOL_DEG: f64 = 0.08;
const MAX_ANGLE_TOL_DEG: f64 = 0.45;
const MIN_ANGLE_TOL_DEG: f64 = 0.01;

#[derive(Debug, Clone)]
pub(super) struct PdfOptimizeOpts {
    pub enabled: bool,
    pub angle_tol_deg: f64,
    pub merge_collinear: bool,
    pub snap_endpoints: bool,
}

impl Default for PdfOptimizeOpts {
    fn default() -> Self {
        Self {
            enabled: false,
            angle_tol_deg: DEFAULT_ANGLE_TOL_DEG,
            merge_collinear: true,
            snap_endpoints: true,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub(super) struct PdfOptimizeReport {
    pub enabled: bool,
    pub lines_inspected: usize,
    pub ortho_snapped: usize,
    pub endpoints_snapped: usize,
    pub collinear_merged: usize,
    pub lines_removed: usize,
}

struct OptLine {
    handle: Handle,
    p0: [f64; 2],
    p1: [f64; 2],
    layer: String,
    color_key: (u8, i16, u32),
    line_weight: i16,
    mergeable: bool,
    dirty: bool,
    /// Axis whose coordinate near-orthogonal snapping locked: `Some(1)` for a horizontal line
    /// (its `y`), `Some(0)` for a vertical one (its `x`). Later passes never move it.
    ortho_lock: Option<usize>,
}

impl OptLine {
    fn len(&self) -> f64 {
        (self.p1[0] - self.p0[0]).hypot(self.p1[1] - self.p0[1])
    }

    fn theta(&self) -> f64 {
        let mut t = (self.p1[1] - self.p0[1])
            .atan2(self.p1[0] - self.p0[0])
            .rem_euclid(PI);
        if (PI - t) < 1e-6 {
            t = 0.0;
        }
        t
    }
}

struct EndPoint {
    idx: usize,
    pt: [f64; 2],
}

impl rstar::RTreeObject for EndPoint {
    type Envelope = AABB<[f64; 2]>;
    fn envelope(&self) -> Self::Envelope {
        AABB::from_point(self.pt)
    }
}

impl PointDistance for EndPoint {
    fn distance_2(&self, point: &[f64; 2]) -> f64 {
        let dx = self.pt[0] - point[0];
        let dy = self.pt[1] - point[1];
        dx * dx + dy * dy
    }
}

pub(super) fn parse_optimize_opts(
    opts: Option<&Map<String, Value>>,
) -> Result<PdfOptimizeOpts, CadError> {
    let Some(raw) = opts.and_then(|o| o.get("optimize")) else {
        return Ok(PdfOptimizeOpts::default());
    };
    match raw {
        Value::Null => Ok(PdfOptimizeOpts::default()),
        Value::Bool(enabled) => Ok(PdfOptimizeOpts {
            enabled: *enabled,
            ..PdfOptimizeOpts::default()
        }),
        Value::Object(obj) => {
            let enabled = obj.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            let angle_tol_deg = match obj.get("angle_tol_deg") {
                None | Some(Value::Null) => DEFAULT_ANGLE_TOL_DEG,
                Some(v) => {
                    let n = v.as_f64().ok_or_else(|| {
                        CadError::invalid_args("optimize.angle_tol_deg must be a finite number")
                    })?;
                    if !n.is_finite() || n <= 0.0 {
                        return Err(CadError::invalid_args(
                            "optimize.angle_tol_deg must be a positive finite number",
                        ));
                    }
                    n.clamp(MIN_ANGLE_TOL_DEG, MAX_ANGLE_TOL_DEG)
                }
            };
            let merge_collinear = obj
                .get("merge_collinear")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let snap_endpoints = obj
                .get("snap_endpoints")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            Ok(PdfOptimizeOpts {
                enabled,
                angle_tol_deg,
                merge_collinear,
                snap_endpoints,
            })
        }
        _ => Err(CadError::invalid_args(
            "importPdf optimize must be a boolean or options object",
        )),
    }
}

fn color_key(c: Color) -> (u8, i16, u32) {
    match c {
        Color::ByLayer => (0, 0, 0),
        Color::ByBlock => (1, 0, 0),
        Color::Index(i) => (2, i16::from(i), 0),
        Color::Rgb { r, g, b } => (3, 0, u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)),
        Color::None => (4, 0, 0),
    }
}

fn is_continuous_linetype(lt: &str) -> bool {
    let t = lt.trim();
    t.is_empty()
        || t.eq_ignore_ascii_case("bylayer")
        || t.eq_ignore_ascii_case("byblock")
        || t.eq_ignore_ascii_case("continuous")
}

fn angle_diff_pi(a: f64, b: f64) -> f64 {
    let d = (a - b).rem_euclid(PI);
    d.min(PI - d)
}

fn collect_lines(doc: &CadDocument) -> (Vec<OptLine>, f64) {
    let mut lines = Vec::new();
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for e in doc.model_space_entities() {
        let EntityType::Line(l) = e else {
            continue;
        };
        if l.common.invisible || l.start.z.abs() > 1e-6 || l.end.z.abs() > 1e-6 {
            continue;
        }
        let len = (l.end.x - l.start.x).hypot(l.end.y - l.start.y);
        if !len.is_finite() || len <= 1e-9 {
            continue;
        }
        min_x = min_x.min(l.start.x.min(l.end.x));
        min_y = min_y.min(l.start.y.min(l.end.y));
        max_x = max_x.max(l.start.x.max(l.end.x));
        max_y = max_y.max(l.start.y.max(l.end.y));
        lines.push(OptLine {
            handle: l.common.handle,
            p0: [l.start.x, l.start.y],
            p1: [l.end.x, l.end.y],
            layer: l.common.layer.clone(),
            color_key: color_key(l.common.color),
            line_weight: l.common.line_weight.value(),
            mergeable: is_continuous_linetype(&l.common.linetype),
            dirty: false,
            ortho_lock: None,
        });
    }
    let diag = if min_x.is_finite() && max_x.is_finite() {
        (max_x - min_x).hypot(max_y - min_y).max(1.0)
    } else {
        1.0
    };
    (lines, diag)
}

/// Complete-linkage 1D clustering: each `(idx, coord, weight)` maps to its cluster's
/// length-weighted mean coordinate. Clusters merge closest-gap first and only while the merged
/// cluster's whole span stays within `snap_tol`, so a run of densely packed parallel lines whose
/// neighbor gaps are each below `snap_tol` is never chained onto one coordinate.
fn cluster_axis_coords(items: &mut [(usize, f64, f64)], snap_tol: f64) -> Vec<(usize, f64)> {
    items.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
    let n = items.len();
    // Clusters are contiguous runs of the sorted items: `start[k]` / `end[k]` bound the run
    // that position `k` heads or closes.
    let mut run_start: Vec<usize> = (0..n).collect();
    let mut run_end: Vec<usize> = (0..n).collect();
    let mut gaps: Vec<(f64, usize)> = (0..n.saturating_sub(1))
        .map(|k| (items[k + 1].1 - items[k].1, k))
        .filter(|(g, _)| *g <= snap_tol)
        .collect();
    gaps.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    for (_, k) in gaps {
        // `k` closes the left run and `k + 1` heads the right one (runs stay contiguous).
        let lo = run_start[k];
        let hi = run_end[k + 1];
        if items[hi].1 - items[lo].1 <= snap_tol {
            run_end[lo] = hi;
            run_start[hi] = lo;
        }
    }
    let mut out = Vec::with_capacity(n);
    let mut k = 0usize;
    while k < n {
        let hi = run_end[k];
        let (w_sum, c_sum) = items[k..=hi]
            .iter()
            .fold((0.0, 0.0), |(w, c), it| (w + it.2, c + it.1 * it.2));
        let target = if w_sum > 0.0 { c_sum / w_sum } else { items[k].1 };
        for &(idx, _, _) in &items[k..=hi] {
            out.push((idx, target));
        }
        k = hi + 1;
    }
    out
}

fn snap_near_ortho(
    lines: &mut [OptLine],
    sin_tol: f64,
    snap_tol: f64,
    geom_eps: f64,
) -> usize {
    let mut horiz = Vec::new();
    let mut vert = Vec::new();
    for (idx, l) in lines.iter().enumerate() {
        let len = l.len();
        if len <= geom_eps {
            continue;
        }
        let dx = (l.p1[0] - l.p0[0]).abs();
        let dy = (l.p1[1] - l.p0[1]).abs();
        if dy <= len * sin_tol {
            horiz.push((idx, 0.5 * (l.p0[1] + l.p1[1]), len));
        } else if dx <= len * sin_tol {
            vert.push((idx, 0.5 * (l.p0[0] + l.p1[0]), len));
        }
    }
    let mut snapped = 0usize;
    for (idx, y_tgt) in cluster_axis_coords(&mut horiz, snap_tol) {
        let l = &mut lines[idx];
        l.ortho_lock = Some(1);
        if (l.p0[1] - y_tgt).abs() > geom_eps || (l.p1[1] - y_tgt).abs() > geom_eps {
            l.p0[1] = y_tgt;
            l.p1[1] = y_tgt;
            l.dirty = true;
            snapped += 1;
        }
    }
    for (idx, x_tgt) in cluster_axis_coords(&mut vert, snap_tol) {
        let l = &mut lines[idx];
        l.ortho_lock = Some(0);
        if (l.p0[0] - x_tgt).abs() > geom_eps || (l.p1[0] - x_tgt).abs() > geom_eps {
            l.p0[0] = x_tgt;
            l.p1[0] = x_tgt;
            l.dirty = true;
            snapped += 1;
        }
    }
    snapped
}

/// Endpoint micro-snap by complete linkage: endpoints within `snap_tol` merge closest pair
/// first, a cluster only ever holds endpoints that are all pairwise within `snap_tol` (no
/// transitive chaining), and never both endpoints of one line, so snapping can close jitter
/// gaps but can never collapse a line onto a point.
fn snap_endpoints_micro(lines: &mut [OptLine], snap_tol: f64, geom_eps: f64) -> usize {
    let n_pts = lines.len() * 2;
    if n_pts < 2 {
        return 0;
    }
    let view: &[OptLine] = &*lines;
    let endpoint = |ep: usize| if ep % 2 == 0 { view[ep / 2].p0 } else { view[ep / 2].p1 };
    let pts: Vec<EndPoint> = (0..n_pts)
        .map(|ep| EndPoint { idx: ep, pt: endpoint(ep) })
        .collect();
    let tree = RTree::bulk_load(pts);
    let r2 = snap_tol * snap_tol;
    let d2 = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2);
    let mut edges: Vec<(f64, usize, usize)> = Vec::new();
    for ep in 0..n_pts {
        let pt = endpoint(ep);
        for hit in tree.locate_within_distance(pt, r2) {
            if hit.idx > ep && hit.idx / 2 != ep / 2 {
                edges.push((d2(pt, hit.pt), ep, hit.idx));
            }
        }
    }
    edges.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let mut owner: Vec<usize> = (0..n_pts).collect();
    let mut members: Vec<Vec<usize>> = (0..n_pts).map(|ep| vec![ep]).collect();
    for (_, a, b) in edges {
        let (ca, cb) = (owner[a], owner[b]);
        if ca == cb {
            continue;
        }
        let compatible = members[ca].iter().all(|&x| {
            let px = endpoint(x);
            members[cb]
                .iter()
                .all(|&y| x / 2 != y / 2 && d2(px, endpoint(y)) <= r2)
        });
        if !compatible {
            continue;
        }
        let (keep, gone) = if members[ca].len() >= members[cb].len() { (ca, cb) } else { (cb, ca) };
        let moved = std::mem::take(&mut members[gone]);
        for &ep in &moved {
            owner[ep] = keep;
        }
        members[keep].extend(moved);
    }
    // Snap target of every endpoint. Per axis, an endpoint whose line near-orthogonal snapping
    // locked on that axis keeps its coordinate (a horizontal stays horizontal, a vertical stays
    // vertical); the cluster's free endpoints take the mean of the locked coordinates, or the
    // plain mean when nothing in the cluster is locked on that axis. A jittered L-corner thus
    // closes exactly on the two locked coordinates instead of tilting both lines.
    let lock = |ep: usize| view[ep / 2].ortho_lock;
    let mut target: Vec<[f64; 2]> = (0..n_pts).map(endpoint).collect();
    for m in members.iter().filter(|m| m.len() >= 2) {
        for axis in 0..2 {
            let (mut l_sum, mut l_n, mut a_sum) = (0.0, 0usize, 0.0);
            for &ep in m {
                let c = endpoint(ep)[axis];
                a_sum += c;
                if lock(ep) == Some(axis) {
                    l_sum += c;
                    l_n += 1;
                }
            }
            let free_target = if l_n > 0 { l_sum / l_n as f64 } else { a_sum / m.len() as f64 };
            for &ep in m {
                if lock(ep) != Some(axis) {
                    target[ep][axis] = free_target;
                }
            }
        }
    }
    let mut snapped = 0usize;
    for (i, l) in lines.iter_mut().enumerate() {
        let (new0, new1) = (target[i * 2], target[i * 2 + 1]);
        // Two different clusters still keep the line's ends apart; a line whose two snapped
        // ends would still meet keeps its source endpoints rather than degenerate.
        if (new1[0] - new0[0]).hypot(new1[1] - new0[1]) <= geom_eps {
            continue;
        }
        let mut changed = false;
        for (slot, target) in [(&mut l.p0, new0), (&mut l.p1, new1)] {
            if (slot[0] - target[0]).hypot(slot[1] - target[1]) > geom_eps {
                *slot = target;
                changed = true;
                snapped += 1;
            }
        }
        if changed {
            l.dirty = true;
        }
    }
    snapped
}

struct CollinearParams<'a> {
    line_tree: &'a RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    perp_tol: f64,
    gap_tol: f64,
    angle_tol_rad: f64,
}

fn has_transverse_crossing(
    gap_box: [f64; 4],
    dir_theta: f64,
    group_set: &HashSet<usize>,
    all_lines: &[OptLine],
    line_tree: &RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
) -> bool {
    let env = AABB::from_corners([gap_box[0], gap_box[1]], [gap_box[2], gap_box[3]]);
    for hit in line_tree.locate_in_envelope_intersecting(env) {
        if group_set.contains(&hit.data) {
            continue;
        }
        let seg = &all_lines[hit.data];
        if angle_diff_pi(seg.theta(), dir_theta) > 15.0_f64.to_radians()
            && super::verify_deliverable::segment_intersects_aabb(seg.p0, seg.p1, gap_box)
        {
            return true;
        }
    }
    false
}

fn merge_collinear_group(
    indices: &[usize],
    lines: &mut [OptLine],
    params: &CollinearParams<'_>,
) -> (usize, Vec<Handle>) {
    let mut used = vec![false; indices.len()];
    let mut groups_merged = 0usize;
    let mut removed = Vec::new();
    for pos in 0..indices.len() {
        if used[pos] {
            continue;
        }
        let seed_idx = indices[pos];
        let th = lines[seed_idx].theta();
        let (st, ct) = th.sin_cos();
        let origin = lines[seed_idx].p0;
        let project = |p: [f64; 2]| -> (f64, f64) {
            let rx = p[0] - origin[0];
            let ry = p[1] - origin[1];
            (rx * ct + ry * st, -rx * st + ry * ct)
        };
        let mut members: Vec<(usize, f64, f64)> = Vec::new();
        for (j, &idx) in indices.iter().enumerate() {
            if used[j] || angle_diff_pi(lines[idx].theta(), th) > params.angle_tol_rad {
                continue;
            }
            let (u0, v0) = project(lines[idx].p0);
            let (u1, v1) = project(lines[idx].p1);
            if v0.abs() <= params.perp_tol && v1.abs() <= params.perp_tol {
                members.push((j, u0.min(u1), u0.max(u1)));
            }
        }
        if members.len() < 2 {
            used[pos] = true;
            continue;
        }
        members.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.2.total_cmp(&b.2)));
        let group_set: HashSet<usize> = members.iter().map(|m| indices[m.0]).collect();
        let mut run_start = 0usize;
        while run_start < members.len() {
            let mut run_end = run_start + 1;
            let mut cur_max = members[run_start].2;
            while run_end < members.len() {
                let next_min = members[run_end].1;
                let gap = next_min - cur_max;
                if gap > params.gap_tol {
                    break;
                }
                if gap > params.perp_tol {
                    let ga = [origin[0] + cur_max * ct, origin[1] + cur_max * st];
                    let gb = [origin[0] + next_min * ct, origin[1] + next_min * st];
                    let gbox = [
                        ga[0].min(gb[0]) - params.perp_tol,
                        ga[1].min(gb[1]) - params.perp_tol,
                        ga[0].max(gb[0]) + params.perp_tol,
                        ga[1].max(gb[1]) + params.perp_tol,
                    ];
                    if has_transverse_crossing(gbox, th, &group_set, lines, params.line_tree) {
                        break;
                    }
                }
                cur_max = cur_max.max(members[run_end].2);
                run_end += 1;
            }
            let run_slice = &members[run_start..run_end];
            if run_slice.len() >= 2 {
                let u_min = run_slice[0].1;
                let keep_idx = indices[run_slice[0].0];
                lines[keep_idx].p0 = [origin[0] + u_min * ct, origin[1] + u_min * st];
                lines[keep_idx].p1 = [origin[0] + cur_max * ct, origin[1] + cur_max * st];
                lines[keep_idx].dirty = true;
                for m in &run_slice[1..] {
                    removed.push(lines[indices[m.0]].handle);
                }
                groups_merged += 1;
            }
            for m in run_slice {
                used[m.0] = true;
            }
            run_start = run_end;
        }
    }
    (groups_merged, removed)
}

fn apply_line_updates(doc: &mut CadDocument, lines: &[OptLine], removed: Vec<Handle>) -> usize {
    let removed_set: HashSet<Handle> = removed.iter().copied().collect();
    for l in lines {
        if !l.dirty || removed_set.contains(&l.handle) {
            continue;
        }
        if let Some(EntityType::Line(ent)) = doc.get_entity_mut(l.handle) {
            ent.start = Vector3::new(l.p0[0], l.p0[1], ent.start.z);
            ent.end = Vector3::new(l.p1[0], l.p1[1], ent.end.z);
        }
    }
    if removed.is_empty() {
        0
    } else {
        doc.remove_entities(removed).len()
    }
}

pub(super) fn optimize_imported_pdf_geometry(
    doc: &mut CadDocument,
    cfg: &PdfOptimizeOpts,
) -> PdfOptimizeReport {
    let (mut lines, diag) = collect_lines(doc);
    let mut report = PdfOptimizeReport {
        enabled: cfg.enabled,
        lines_inspected: lines.len(),
        ..PdfOptimizeReport::default()
    };
    if !cfg.enabled || lines.is_empty() {
        return report;
    }
    let sctx = ScaleContext::from_span_and_text_h(diag, diag, 0.0);
    let geom_eps = sctx.geom_eps();
    let angle_tol_rad = cfg.angle_tol_deg.to_radians();
    let snap_tol = (geom_eps * 32.0).max(diag * 2e-5).min(diag * 5e-4);
    let perp_tol = snap_tol;
    let gap_tol = (geom_eps * 64.0).max(diag * 8e-5).min(diag * 1e-3);

    report.ortho_snapped = snap_near_ortho(&mut lines, angle_tol_rad.sin(), snap_tol, geom_eps);
    if cfg.snap_endpoints {
        report.endpoints_snapped = snap_endpoints_micro(&mut lines, snap_tol, geom_eps);
    }

    let mut removed = Vec::new();
    if cfg.merge_collinear && lines.len() >= 2 {
        let rt_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = lines
            .iter()
            .enumerate()
            .map(|(i, l)| {
                GeomWithData::new(
                    Rectangle::from_corners(
                        [l.p0[0].min(l.p1[0]), l.p0[1].min(l.p1[1])],
                        [l.p0[0].max(l.p1[0]), l.p0[1].max(l.p1[1])],
                    ),
                    i,
                )
            })
            .collect();
        let line_tree = RTree::bulk_load(rt_items);
        let mut buckets: BTreeMap<(String, (u8, i16, u32), i16), Vec<usize>> = BTreeMap::new();
        for (i, l) in lines.iter().enumerate() {
            if l.mergeable {
                buckets
                    .entry((l.layer.clone(), l.color_key, l.line_weight))
                    .or_default()
                    .push(i);
            }
        }
        let params = CollinearParams {
            line_tree: &line_tree,
            perp_tol,
            gap_tol,
            angle_tol_rad,
        };
        for indices in buckets.into_values() {
            if indices.len() >= 2 {
                let (merged, rem) = merge_collinear_group(&indices, &mut lines, &params);
                report.collinear_merged += merged;
                removed.extend(rem);
            }
        }
    }
    report.lines_removed = apply_line_updates(doc, &lines, removed);
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(h: u64, p0: [f64; 2], p1: [f64; 2]) -> OptLine {
        OptLine {
            handle: Handle::new(h),
            p0,
            p1,
            layer: "0".to_owned(),
            color_key: (0, 0, 0),
            line_weight: 0,
            mergeable: true,
            dirty: false,
            ortho_lock: None,
        }
    }

    fn targets(items: &[(usize, f64, f64)], tol: f64) -> Vec<f64> {
        let mut v = items.to_vec();
        let mut out = cluster_axis_coords(&mut v, tol);
        out.sort_by_key(|(idx, _)| *idx);
        out.into_iter().map(|(_, t)| t).collect()
    }

    #[test]
    fn axis_clusters_never_chain_dense_parallels_beyond_snap_tol() {
        let tol = 1.0;
        // Twenty equal-length parallels 0.6 * tol apart: every neighbor gap is below tol.
        let items: Vec<(usize, f64, f64)> = (0..20).map(|i| (i, i as f64 * 0.6, 1.0)).collect();
        let t = targets(&items, tol);
        let mut members: BTreeMap<u64, Vec<f64>> = BTreeMap::new();
        for (i, &tgt) in t.iter().enumerate() {
            members.entry(tgt.to_bits()).or_default().push(items[i].1);
        }
        for coords in members.values() {
            let span = coords.iter().copied().fold(f64::NEG_INFINITY, f64::max)
                - coords.iter().copied().fold(f64::INFINITY, f64::min);
            assert!(span <= tol + 1e-12, "cluster span {span} exceeds snap_tol: {coords:?}");
        }
        // Each pairwise cluster moves a line by at most half the cluster span.
        for (i, &tgt) in t.iter().enumerate() {
            assert!((tgt - items[i].1).abs() <= 0.5 * tol + 1e-12);
        }
        assert!(members.len() >= 10, "dense parallels collapsed into {} coordinates", members.len());
    }

    #[test]
    fn axis_clusters_fuse_jitter_and_keep_separated_lines() {
        let tol = 1.0;
        let items = [(0, 100.0, 2.0), (1, 100.2, 1.0), (2, 99.9, 1.0), (3, 105.0, 1.0)];
        let t = targets(&items, tol);
        let jitter = (100.0 * 2.0 + 100.2 + 99.9) / 4.0;
        for v in &t[..3] {
            assert!((v - jitter).abs() < 1e-12, "jitter not fused: {t:?}");
        }
        assert_eq!(t[3], 105.0);
        // Boundary: a gap exactly at snap_tol still fuses, one just above it does not.
        assert_eq!(targets(&[(0, 0.0, 1.0), (1, 1.0, 1.0)], tol), vec![0.5, 0.5]);
        assert_eq!(targets(&[(0, 0.0, 1.0), (1, 1.0 + 1e-9, 1.0)], tol), vec![0.0, 1.0 + 1e-9]);
        assert!(targets(&[], tol).is_empty());
    }

    #[test]
    fn endpoint_snap_never_collapses_a_line_shorter_than_snap_tol() {
        let tol = 1.0;
        let eps = 1e-9;
        // A lone 0.4-unit stub: both ends are within tol of each other but belong to one line.
        let mut lines = vec![line(1, [0.0, 0.0], [0.4, 0.0])];
        assert_eq!(snap_endpoints_micro(&mut lines, tol, eps), 0);
        assert_eq!((lines[0].p0, lines[0].p1), ([0.0, 0.0], [0.4, 0.0]));
        // The stub between two jittered neighbors: each end snaps to its own neighbor only.
        let mut lines = vec![
            line(1, [0.0, 0.0], [0.4, 0.0]),
            line(2, [-10.0, 0.0], [-0.05, 0.02]),
            line(3, [0.45, -0.02], [10.0, 0.0]),
        ];
        snap_endpoints_micro(&mut lines, tol, eps);
        let len = (lines[0].p1[0] - lines[0].p0[0]).hypot(lines[0].p1[1] - lines[0].p0[1]);
        assert!(len > 0.3, "short line degenerated to length {len}: {:?}", (lines[0].p0, lines[0].p1));
        assert_eq!(lines[0].p0, lines[1].p1, "left jitter gap not closed");
        assert_eq!(lines[0].p1, lines[2].p0, "right jitter gap not closed");
    }

    #[test]
    fn endpoint_snap_clusters_are_bounded_not_transitive() {
        let tol = 1.0;
        let eps = 1e-9;
        // Endpoints of separate lines chained 0.7 * tol apart along x: single linkage would
        // fuse all five onto one point 2.8 * tol wide.
        let mut lines: Vec<OptLine> = (0..5)
            .map(|i| {
                let x = i as f64 * 0.7;
                line(i as u64 + 1, [x, 0.0], [x, 50.0 + i as f64 * 10.0])
            })
            .collect();
        snap_endpoints_micro(&mut lines, tol, eps);
        let mut clusters: Vec<[f64; 2]> = lines.iter().map(|l| l.p0).collect();
        clusters.sort_by(|a, b| a[0].total_cmp(&b[0]));
        clusters.dedup();
        assert!(clusters.len() >= 3, "chained endpoints fused into {clusters:?}");
        for (i, l) in lines.iter().enumerate() {
            let x = i as f64 * 0.7;
            assert!((l.p0[0] - x).abs() <= 0.5 * tol + 1e-12, "endpoint {i} moved beyond its cluster: {:?}", l.p0);
            assert_eq!(l.p1, [x, 50.0 + i as f64 * 10.0], "far endpoint {i} must not move");
        }
    }

    fn locked(h: u64, p0: [f64; 2], p1: [f64; 2], axis: usize) -> OptLine {
        OptLine { ortho_lock: Some(axis), ..line(h, p0, p1) }
    }

    #[test]
    fn endpoint_snap_closes_a_jittered_corner_without_tilting_locked_lines() {
        let tol = 1.0;
        let eps = 1e-9;
        // A horizontal (y locked at 0) and a vertical (x locked at 10.3) whose corner ends are
        // 0.3 / 0.2 apart: a plain centroid would tilt both lines.
        let mut lines = vec![locked(1, [0.0, 0.0], [10.0, 0.0], 1), locked(2, [10.3, 0.2], [10.3, 10.0], 0)];
        snap_endpoints_micro(&mut lines, tol, eps);
        assert_eq!(lines[0].p0, [0.0, 0.0], "far end of the horizontal moved");
        assert_eq!(lines[0].p1, [10.3, 0.0], "horizontal end must take the vertical's locked x only");
        assert_eq!(lines[1].p0, [10.3, 0.0], "vertical end must take the horizontal's locked y only");
        assert_eq!(lines[1].p1, [10.3, 10.0], "far end of the vertical moved");
        assert_eq!(lines[0].p1, lines[1].p0, "corner not closed");
    }

    #[test]
    fn endpoint_snap_keeps_each_locked_coordinate_when_locks_disagree() {
        let tol = 1.0;
        let eps = 1e-9;
        // Two horizontals locked 0.4 apart (different axis clusters) meet a free diagonal end.
        let mut lines = vec![
            locked(1, [-10.0, 0.0], [0.0, 0.0], 1),
            locked(2, [0.1, 0.4], [10.0, 0.4], 1),
            line(3, [0.05, 0.3], [-5.0, 8.0]),
        ];
        snap_endpoints_micro(&mut lines, tol, eps);
        assert!(lines[0].p0[1] == 0.0 && lines[0].p1[1] == 0.0, "locked y=0 line tilted: {:?}", (lines[0].p0, lines[0].p1));
        assert!(lines[1].p0[1] == 0.4 && lines[1].p1[1] == 0.4, "locked y=0.4 line tilted: {:?}", (lines[1].p0, lines[1].p1));
        // The free end lands on the mean of the locked coordinates it can reach.
        let free = lines[2].p0;
        assert!((free[1] - 0.2).abs() < 1e-12, "free end ignores the locked y values: {free:?}");
        // Unlocked lines keep the plain centroid behavior.
        let mut plain = vec![line(1, [0.0, 0.0], [10.0, 0.0]), line(2, [10.5, 0.5], [10.5, 10.0])];
        snap_endpoints_micro(&mut plain, tol, eps);
        assert_eq!(plain[0].p1, [10.25, 0.25]);
        assert_eq!(plain[0].p1, plain[1].p0);
    }

    #[test]
    fn near_ortho_snap_locks_the_axis_it_aligned() {
        let mut lines = vec![
            line(1, [0.0, 0.0], [100.0, 0.05]),
            line(2, [0.0, 0.0], [0.04, 100.0]),
            line(3, [0.0, 0.0], [100.0, 100.0]),
        ];
        let sin_tol = 0.08_f64.to_radians().sin();
        snap_near_ortho(&mut lines, sin_tol, 1.0, 1e-9);
        assert_eq!(lines.iter().map(|l| l.ortho_lock).collect::<Vec<_>>(), vec![Some(1), Some(0), None]);
        assert_eq!(lines[0].p0[1], lines[0].p1[1]);
        assert_eq!(lines[1].p0[0], lines[1].p1[0]);
    }

}
