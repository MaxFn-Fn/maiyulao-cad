//! Opt-in `OPTIMIZE` post-import geometry rectification for flattened vector PDFs:
//! 1. Near-orthogonal snapping (length-weighted coordinate clustering within `angle_tol_deg`).
//! 2. Endpoint micro-snap (`rstar` + `UnionFind`) closing sub-pixel PDF float jitter gaps.
//! 3. Collinear continuous solid `Line` merging (preserving dashed/center lines and distinct styles).

use std::collections::{BTreeMap, HashSet};
use std::f64::consts::PI;

use acadrust::{CadDocument, Color, EntityType, Handle, Vector3};
use cad_kernel::ScaleContext;
use petgraph::unionfind::UnionFind;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{PointDistance, RTree, AABB};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::CadError;

const DEFAULT_ANGLE_TOL_DEG: f64 = 0.20;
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
        });
    }
    let diag = if min_x.is_finite() && max_x.is_finite() {
        (max_x - min_x).hypot(max_y - min_y).max(1.0)
    } else {
        1.0
    };
    (lines, diag)
}

fn cluster_axis_coords(items: &mut [(usize, f64, f64)], snap_tol: f64) -> Vec<(usize, f64)> {
    items.sort_by(|a, b| a.1.total_cmp(&b.1));
    let mut out = Vec::with_capacity(items.len());
    let mut start = 0usize;
    while start < items.len() {
        let mut end = start + 1;
        let mut w_sum = items[start].2;
        let mut c_sum = items[start].1 * items[start].2;
        while end < items.len() && (items[end].1 - items[end - 1].1) <= snap_tol {
            w_sum += items[end].2;
            c_sum += items[end].1 * items[end].2;
            end += 1;
        }
        let target = if w_sum > 0.0 { c_sum / w_sum } else { items[start].1 };
        for &(idx, _, _) in &items[start..end] {
            out.push((idx, target));
        }
        start = end;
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
        if (l.p0[1] - y_tgt).abs() > geom_eps || (l.p1[1] - y_tgt).abs() > geom_eps {
            l.p0[1] = y_tgt;
            l.p1[1] = y_tgt;
            l.dirty = true;
            snapped += 1;
        }
    }
    for (idx, x_tgt) in cluster_axis_coords(&mut vert, snap_tol) {
        let l = &mut lines[idx];
        if (l.p0[0] - x_tgt).abs() > geom_eps || (l.p1[0] - x_tgt).abs() > geom_eps {
            l.p0[0] = x_tgt;
            l.p1[0] = x_tgt;
            l.dirty = true;
            snapped += 1;
        }
    }
    snapped
}

fn snap_endpoints_micro(lines: &mut [OptLine], snap_tol: f64, geom_eps: f64) -> usize {
    let n_pts = lines.len() * 2;
    if n_pts < 2 {
        return 0;
    }
    let pts: Vec<EndPoint> = lines
        .iter()
        .enumerate()
        .flat_map(|(i, l)| {
            [
                EndPoint { idx: i * 2, pt: l.p0 },
                EndPoint { idx: i * 2 + 1, pt: l.p1 },
            ]
        })
        .collect();
    let tree = RTree::bulk_load(pts);
    let mut uf = UnionFind::new(n_pts);
    let r2 = snap_tol * snap_tol;
    for (i, l) in lines.iter().enumerate() {
        for (ep_idx, pt) in [(i * 2, l.p0), (i * 2 + 1, l.p1)] {
            for hit in tree.locate_within_distance(pt, r2) {
                if hit.idx > ep_idx {
                    uf.union(ep_idx, hit.idx);
                }
            }
        }
    }
    let mut clusters: BTreeMap<usize, (f64, f64, usize)> = BTreeMap::new();
    for (i, l) in lines.iter().enumerate() {
        for (ep_idx, pt) in [(i * 2, l.p0), (i * 2 + 1, l.p1)] {
            let root = uf.find(ep_idx);
            let acc = clusters.entry(root).or_insert((0.0, 0.0, 0));
            acc.0 += pt[0];
            acc.1 += pt[1];
            acc.2 += 1;
        }
    }
    let mut snapped = 0usize;
    for (i, l) in lines.iter_mut().enumerate() {
        let mut changed = false;
        for (ep_idx, slot) in [(i * 2, &mut l.p0), (i * 2 + 1, &mut l.p1)] {
            let root = uf.find(ep_idx);
            if let Some(&(sx, sy, cnt)) = clusters.get(&root) {
                if cnt >= 2 {
                    let cx = sx / cnt as f64;
                    let cy = sy / cnt as f64;
                    if (slot[0] - cx).hypot(slot[1] - cy) > geom_eps {
                        *slot = [cx, cy];
                        changed = true;
                        snapped += 1;
                    }
                }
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
        if angle_diff_pi(all_lines[hit.data].theta(), dir_theta) > 15.0_f64.to_radians() {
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
