//! Deterministic `Measure-Then-Claim` deliverable verification gate (`cad.verifyDeliverable`).
//! Separates VLM proposals from hard kernel geometric assertions so scripts verify
//! dimensions, text collisions, closed-loop areas, block counts, and axis spans before claiming done.

use super::geometry_audit::{extract_dimensions, extract_inserts, scene_bbox};
use crate::scene_ir::{load_scene_snapshot_with_hidden, NormalizedScene};
use crate::CadError;
use cad_kernel::ScaleContext;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

struct VerifyCtx<'a> {
    path: &'a str,
    layout: &'a str,
    auto_rotate: bool,
    scene: &'a NormalizedScene,
    sctx: ScaleContext,
    dims: &'a [Value],
    inserts: &'a [Value],
}

fn median_text_height(scene: &NormalizedScene) -> f64 {
    let mut hs: Vec<f64> = scene
        .entities
        .iter()
        .filter(|e| matches!(e.etype.as_str(), "TEXT" | "MTEXT") && !scene.is_layer_hidden(&e.layer))
        .map(|e| e.height.abs())
        .filter(|&h| h.is_finite() && h > 1e-9)
        .collect();
    if hs.is_empty() {
        return 0.0;
    }
    hs.sort_by(f64::total_cmp);
    hs[hs.len() / 2]
}

fn layer_matches(entity_layer: &str, filter: Option<&str>) -> bool {
    let Some(f) = filter else {
        return true;
    };
    entity_layer.eq_ignore_ascii_case(f)
}

/// Exact 2D Liang–Barsky segment vs closed AABB intersection test.
pub(super) fn segment_intersects_aabb(p0: [f64; 2], p1: [f64; 2], rect: [f64; 4]) -> bool {
    let [xmin, ymin, xmax, ymax] = rect;
    let dx = p1[0] - p0[0];
    let dy = p1[1] - p0[1];
    let mut t0 = 0.0_f64;
    let mut t1 = 1.0_f64;
    for (p, q) in [
        (-dx, p0[0] - xmin),
        (dx, xmax - p0[0]),
        (-dy, p0[1] - ymin),
        (dy, ymax - p0[1]),
    ] {
        if p.abs() <= 1e-12 {
            if q < 0.0 {
                return false;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return false;
                }
                t0 = t0.max(r);
            } else {
                if r < t0 {
                    return false;
                }
                t1 = t1.min(r);
            }
        }
    }
    t0 <= t1
}

/// Value shape a check field must have.
#[derive(Clone, Copy)]
enum Field {
    Bool,
    /// Non-negative integer count.
    Count,
    Finite,
    NonNegFinite,
    PosFinite,
    NonEmptyStr,
    /// Any JSON value (free-form labels).
    Any,
    StrList,
    Axis,
}

impl Field {
    fn accepts(self, v: &Value) -> bool {
        let finite = || v.as_f64().is_some_and(f64::is_finite);
        match self {
            Field::Bool => v.is_boolean(),
            Field::Count => v.as_u64().is_some(),
            Field::Finite => finite(),
            Field::NonNegFinite => finite() && v.as_f64().is_some_and(|x| x >= 0.0),
            Field::PosFinite => finite() && v.as_f64().is_some_and(|x| x > 0.0),
            Field::NonEmptyStr => v.as_str().is_some_and(|s| !s.trim().is_empty()),
            Field::Any => true,
            Field::StrList => v
                .as_array()
                .is_some_and(|a| a.iter().all(|x| x.as_str().is_some_and(|s| !s.trim().is_empty()))),
            Field::Axis => v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("x") || s.eq_ignore_ascii_case("y")),
        }
    }

    fn describe(self) -> &'static str {
        match self {
            Field::Bool => "a boolean",
            Field::Count => "a non-negative integer",
            Field::Finite => "a finite number",
            Field::NonNegFinite => "a non-negative finite number",
            Field::PosFinite => "a positive finite number",
            Field::NonEmptyStr => "a non-empty string",
            Field::Any => "any value",
            Field::StrList => "an array of non-empty strings",
            Field::Axis => "\"x\" or \"y\"",
        }
    }
}

const EXPECTED_DIM_FIELDS: &[(&str, Field)] =
    &[("value", Field::Finite), ("tol", Field::NonNegFinite), ("layer", Field::NonEmptyStr), ("label", Field::Any)];
const TEXT_OVERLAP_FIELDS: &[(&str, Field)] =
    &[("layer", Field::NonEmptyStr), ("max_overlaps", Field::Count), ("check_lines", Field::Bool)];
const CLOSED_LOOP_FIELDS: &[(&str, Field)] = &[
    ("min_count", Field::Count),
    ("max_count", Field::Count),
    ("expected_total_area", Field::Finite),
    ("area_tol_ratio", Field::NonNegFinite),
    ("layer", Field::NonEmptyStr),
    ("zero_open_gaps", Field::Bool),
    ("gap_tol", Field::PosFinite),
];
const EXPECTED_BLOCK_FIELDS: &[(&str, Field)] =
    &[("name", Field::NonEmptyStr), ("count", Field::Count), ("min_count", Field::Count)];
const EXPECTED_ENTITY_FIELDS: &[(&str, Field)] =
    &[("min_total", Field::Count), ("required_layers", Field::StrList)];
const AXIS_SPAN_FIELDS: &[(&str, Field)] =
    &[("axis", Field::Axis), ("expected", Field::NonNegFinite), ("tol_ratio", Field::NonNegFinite)];

/// Checks `obj` against `fields`: every key must be known and every non-null value must have
/// its field's shape. `required` keys must be present and non-null; at least one of `any_of`
/// must be present and non-null (and `true` when it is a boolean switch), so a spec can never
/// assert nothing. Returns one message per problem, prefixed with `at`.
fn validate_fields(
    at: &str,
    obj: &Map<String, Value>,
    fields: &[(&str, Field)],
    required: &[&str],
    any_of: &[&str],
) -> Vec<String> {
    let mut errs = Vec::new();
    for (k, v) in obj {
        match fields.iter().find(|(name, _)| name == k) {
            None => errs.push(format!(
                "{at}.{k} is not a known field (expected one of: {})",
                fields.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", ")
            )),
            Some((_, f)) if !v.is_null() && !f.accepts(v) => {
                errs.push(format!("{at}.{k} must be {}", f.describe()));
            }
            Some(_) => {}
        }
    }
    let present = |k: &str| obj.get(k).is_some_and(|v| !v.is_null() && v.as_bool() != Some(false));
    for k in required {
        if !present(k) {
            errs.push(format!("{at}.{k} is required"));
        }
    }
    if !any_of.is_empty() && !any_of.iter().any(|k| present(k)) {
        errs.push(format!("{at} asserts nothing: set at least one of {}", any_of.join(", ")));
    }
    errs
}

fn validate_object_list(
    key: &str,
    v: &Value,
    fields: &[(&str, Field)],
    required: &[&str],
    any_of: &[&str],
) -> Vec<String> {
    let Some(items) = v.as_array() else {
        return vec![format!("{key} must be an array of objects")];
    };
    if items.is_empty() {
        return vec![format!("{key} is empty and asserts nothing")];
    }
    let mut errs = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let at = format!("{key}[{i}]");
        match item.as_object() {
            Some(o) => errs.extend(validate_fields(&at, o, fields, required, any_of)),
            None => errs.push(format!("{at} must be an object")),
        }
    }
    errs
}

/// Validate the whole `checks` spec before anything runs. A gate whose spec is misspelled,
/// mistyped or asserts nothing must fail loudly instead of silently skipping the check and
/// reporting `passed`. Returns one `INVALID_CHECK_SPEC` failure per problem and the checks
/// that remain runnable (invalid ones are left out, so they never run half-parsed).
fn validate_checks(checks: &Map<String, Value>) -> (Vec<Value>, Map<String, Value>) {
    let mut errs: Vec<String> = Vec::new();
    let mut runnable = Map::new();
    for (key, v) in checks {
        let key_errs = match key.as_str() {
            "no_dim_overrides" => {
                if v.is_boolean() { Vec::new() } else { vec![format!("{key} must be a boolean")] }
            }
            "expected_dims" => validate_object_list(key, v, EXPECTED_DIM_FIELDS, &["value"], &[]),
            "no_text_overlaps" => match v {
                Value::Bool(_) => Vec::new(),
                Value::Object(o) => validate_fields(key, o, TEXT_OVERLAP_FIELDS, &[], &[]),
                _ => vec![format!("{key} must be a boolean or an object")],
            },
            "closed_loops" => match v.as_object() {
                Some(o) => {
                    let mut e = validate_fields(
                        key,
                        o,
                        CLOSED_LOOP_FIELDS,
                        &[],
                        &["min_count", "max_count", "expected_total_area", "zero_open_gaps"],
                    );
                    if let (Some(lo), Some(hi)) =
                        (o.get("min_count").and_then(Value::as_u64), o.get("max_count").and_then(Value::as_u64))
                    {
                        if lo > hi {
                            e.push(format!("{key}.min_count {lo} exceeds max_count {hi}"));
                        }
                    }
                    e
                }
                None => vec![format!("{key} must be an object")],
            },
            "expected_blocks" => {
                validate_object_list(key, v, EXPECTED_BLOCK_FIELDS, &["name"], &["count", "min_count"])
            }
            "expected_entities" => match v.as_object() {
                Some(o) => validate_fields(key, o, EXPECTED_ENTITY_FIELDS, &[], &["min_total", "required_layers"]),
                None => vec![format!("{key} must be an object")],
            },
            "axis_span" => match v.as_object() {
                Some(o) => validate_fields(key, o, AXIS_SPAN_FIELDS, &["expected"], &[]),
                None => vec![format!("{key} must be an object")],
            },
            _ => vec![format!(
                "unknown check '{key}' (expected one of: no_dim_overrides, expected_dims, no_text_overlaps, \
                 closed_loops, expected_blocks, expected_entities, axis_span)"
            )],
        };
        if key_errs.is_empty() {
            runnable.insert(key.clone(), v.clone());
        }
        errs.extend(key_errs);
    }
    let failures = errs
        .into_iter()
        .map(|message| json!({ "code": "INVALID_CHECK_SPEC", "message": message }))
        .collect();
    (failures, runnable)
}

fn check_dim_overrides(ctx: &VerifyCtx<'_>, checks: &Map<String, Value>, failures: &mut Vec<Value>) -> usize {
    let enabled = checks
        .get("no_dim_overrides")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if !enabled {
        return 0;
    }
    let tol = ctx.sctx.snap_tol().max(1e-3);
    for d in ctx.dims {
        let is_over = d.get("is_overridden").and_then(Value::as_bool).unwrap_or(false);
        let delta = d.get("mismatch_delta").and_then(Value::as_f64).unwrap_or(0.0);
        let non_numeric = is_over && d.get("numeric_text").is_none_or(Value::is_null);
        if is_over && (delta > tol || non_numeric) {
            failures.push(json!({
                "code": "FAKE_DIMENSION_OVERRIDE",
                "handle": d.get("handle").cloned().unwrap_or(Value::Null),
                "layer": d.get("layer").cloned().unwrap_or(Value::Null),
                "display_text": d.get("display_text").cloned().unwrap_or(Value::Null),
                "actual_measurement": d.get("actual_measurement").cloned().unwrap_or(Value::Null),
                "mismatch_delta": delta,
                "non_numeric_override": non_numeric,
                "bbox": d.get("bbox").cloned().unwrap_or(Value::Null),
            }));
        }
    }
    1
}

fn check_expected_dims(ctx: &VerifyCtx<'_>, checks: &Map<String, Value>, failures: &mut Vec<Value>) -> usize {
    let Some(list) = checks.get("expected_dims").and_then(Value::as_array) else {
        return 0;
    };
    let default_tol = ctx.sctx.snap_tol().max(1e-2);
    for (idx, spec) in list.iter().enumerate() {
        let Some(obj) = spec.as_object() else {
            failures.push(json!({
                "code": "INVALID_CHECK_SPEC",
                "message": format!("expected_dims[{idx}] must be an object"),
            }));
            continue;
        };
        let Some(target) = obj.get("value").and_then(Value::as_f64).filter(|v| v.is_finite()) else {
            failures.push(json!({
                "code": "INVALID_CHECK_SPEC",
                "message": format!("expected_dims[{idx}].value must be a finite number"),
            }));
            continue;
        };
        let tol = obj
            .get("tol")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(default_tol);
        let layer = obj.get("layer").and_then(Value::as_str);
        let matched = ctx.dims.iter().any(|d| {
            let d_layer = d.get("layer").and_then(Value::as_str).unwrap_or("");
            if !layer_matches(d_layer, layer) {
                return false;
            }
            let actual = d.get("actual_measurement").and_then(Value::as_f64).unwrap_or(f64::NAN);
            let is_over = d.get("is_overridden").and_then(Value::as_bool).unwrap_or(false);
            let mismatch = d.get("mismatch_delta").and_then(Value::as_f64).unwrap_or(0.0);
            let non_numeric = is_over && d.get("numeric_text").is_none_or(Value::is_null);
            actual.is_finite() && (actual - target).abs() <= tol && !(is_over && (mismatch > tol || non_numeric))
        });
        if !matched {
            failures.push(json!({
                "code": "MISSING_OR_MISMATCHED_DIMENSION",
                "label": obj.get("label").cloned().unwrap_or(Value::Null),
                "expected": target,
                "tol": tol,
                "layer": layer,
            }));
        }
    }
    list.len()
}

struct TextBox<'a> {
    handle: &'a str,
    text: &'a str,
    bbox: [f64; 4],
    height: f64,
}

fn count_text_line_overlaps(
    ctx: &VerifyCtx<'_>,
    items: &[TextBox<'_>],
    layer_filter: Option<&str>,
    samples: &mut Vec<Value>,
) -> usize {
    struct GeomSeg<'a> {
        handle: &'a str,
        etype: &'a str,
        p0: [f64; 2],
        p1: [f64; 2],
    }
    let mut segs: Vec<GeomSeg<'_>> = Vec::new();
    for e in &ctx.scene.entities {
        if ctx.scene.is_layer_hidden(&e.layer)
            || e.occluded_by_wipeout
            || !layer_matches(&e.layer, layer_filter)
            || !matches!(
                e.etype.as_str(),
                "LINE" | "LWPOLYLINE" | "POLYLINE" | "ARC" | "CIRCLE" | "ELLIPSE" | "SPLINE"
            )
            || e.points.len() < 2
        {
            continue;
        }
        for pair in e.points.windows(2) {
            segs.push(GeomSeg {
                handle: &e.handle_hex,
                etype: &e.etype,
                p0: pair[0],
                p1: pair[1],
            });
        }
        if e.closed && e.points.len() >= 3 {
            if let (Some(&first), Some(&last)) = (e.points.first(), e.points.last()) {
                if (first[0] - last[0]).hypot(first[1] - last[1]) > ctx.sctx.geom_eps() {
                    segs.push(GeomSeg {
                        handle: &e.handle_hex,
                        etype: &e.etype,
                        p0: last,
                        p1: first,
                    });
                }
            }
        }
    }
    if segs.is_empty() {
        return 0;
    }
    let nodes: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = segs
        .iter()
        .enumerate()
        .map(|(i, s)| {
            GeomWithData::new(
                Rectangle::from_corners(
                    [s.p0[0].min(s.p1[0]), s.p0[1].min(s.p1[1])],
                    [s.p0[0].max(s.p1[0]), s.p0[1].max(s.p1[1])],
                ),
                i,
            )
        })
        .collect();
    let tree = RTree::bulk_load(nodes);
    let mut seen_pairs: HashSet<(&str, &str)> = HashSet::new();
    let mut count = 0usize;
    for t in items {
        let inset = (0.04 * t.height).min(0.25 * (t.bbox[3] - t.bbox[1]));
        let box_rect = [
            t.bbox[0] + inset,
            t.bbox[1] + inset,
            t.bbox[2] - inset,
            t.bbox[3] - inset,
        ];
        if box_rect[2] <= box_rect[0] || box_rect[3] <= box_rect[1] {
            continue;
        }
        let env = AABB::from_corners([box_rect[0], box_rect[1]], [box_rect[2], box_rect[3]]);
        for hit in tree.locate_in_envelope_intersecting(env) {
            let s = &segs[hit.data];
            if segment_intersects_aabb(s.p0, s.p1, box_rect)
                && seen_pairs.insert((t.handle, s.handle))
            {
                count += 1;
                if samples.len() < 16 {
                    samples.push(json!({
                        "kind": "text_vs_geometry",
                        "text_handle": t.handle,
                        "text": t.text,
                        "geom_handle": s.handle,
                        "geom_type": s.etype,
                        "text_bbox": t.bbox,
                    }));
                }
            }
        }
    }
    count
}

fn check_text_overlaps(
    ctx: &VerifyCtx<'_>,
    checks: &Map<String, Value>,
    failures: &mut Vec<Value>,
) -> (usize, usize) {
    let (enabled, layer_filter, max_overlaps, check_lines) = match checks.get("no_text_overlaps") {
        Some(Value::Bool(true)) => (true, None, 0usize, true),
        Some(Value::Object(o)) => (
            true,
            o.get("layer").and_then(Value::as_str),
            o.get("max_overlaps").and_then(Value::as_u64).unwrap_or(0) as usize,
            o.get("check_lines").and_then(Value::as_bool).unwrap_or(true),
        ),
        _ => return (0, 0),
    };
    if !enabled {
        return (0, 0);
    }
    let items: Vec<TextBox<'_>> = ctx
        .scene
        .entities
        .iter()
        .filter(|e| {
            matches!(e.etype.as_str(), "TEXT" | "MTEXT")
                && !ctx.scene.is_layer_hidden(&e.layer)
                && !e.occluded_by_wipeout
                && layer_matches(&e.layer, layer_filter)
                && e.text.as_deref().is_some_and(|t| !t.trim().is_empty())
                && e.bbox[2] > e.bbox[0]
                && e.bbox[3] > e.bbox[1]
        })
        .map(|e| TextBox {
            handle: &e.handle_hex,
            text: e.text.as_deref().unwrap_or(""),
            bbox: e.bbox,
            height: e.height.abs().max((e.bbox[3] - e.bbox[1]).abs()),
        })
        .collect();
    let tree_nodes: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = items
        .iter()
        .enumerate()
        .map(|(i, t)| {
            GeomWithData::new(
                Rectangle::from_corners([t.bbox[0], t.bbox[1]], [t.bbox[2], t.bbox[3]]),
                i,
            )
        })
        .collect();
    let tree = RTree::bulk_load(tree_nodes);
    let mut text_text_overlaps = 0usize;
    let mut samples = Vec::new();
    for (i, a) in items.iter().enumerate() {
        let env = AABB::from_corners([a.bbox[0], a.bbox[1]], [a.bbox[2], a.bbox[3]]);
        for hit in tree.locate_in_envelope_intersecting(env) {
            let j = hit.data;
            if j <= i {
                continue;
            }
            let b = &items[j];
            let inset = 0.08 * a.height.min(b.height);
            let ox0 = a.bbox[0].max(b.bbox[0]) + inset;
            let oy0 = a.bbox[1].max(b.bbox[1]) + inset;
            let ox1 = a.bbox[2].min(b.bbox[2]) - inset;
            let oy1 = a.bbox[3].min(b.bbox[3]) - inset;
            if ox1 > ox0 && oy1 > oy0 {
                text_text_overlaps += 1;
                if samples.len() < 16 {
                    samples.push(json!({
                        "kind": "text_vs_text",
                        "handle_a": a.handle,
                        "text_a": a.text,
                        "handle_b": b.handle,
                        "text_b": b.text,
                        "overlap_bbox": [ox0 - inset, oy0 - inset, ox1 + inset, oy1 + inset],
                    }));
                }
            }
        }
    }
    let text_line_overlaps = if check_lines {
        count_text_line_overlaps(ctx, &items, layer_filter, &mut samples)
    } else {
        0
    };
    let total = text_text_overlaps + text_line_overlaps;
    if total > max_overlaps {
        failures.push(json!({
            "code": "TEXT_OVERLAP_DETECTED",
            "overlap_count": total,
            "text_overlap_count": text_text_overlaps,
            "text_line_overlap_count": text_line_overlaps,
            "max_overlaps": max_overlaps,
            "samples": samples,
        }));
    }
    (1, total)
}

/// Endpoints of open boundary curves that close against nothing within `tol`.
///
/// Uses the same curve set as the loop stitcher (open `LINE`/`ARC`/`LWPOLYLINE`/`POLYLINE`/
/// `ELLIPSE`/`SPLINE` on visible, plotting, unmasked layers): an endpoint is closed when it meets
/// another curve's endpoint (or the other end of the same multi-vertex curve) or lies on any
/// in-scope curve segment other than its own incident one (a T-junction). Every remaining
/// endpoint is a gap in the contour network. Returns `(curves in scope, open endpoints, samples)`.
fn open_curve_endpoints(scene: &NormalizedScene, layer: Option<&str>, tol: f64) -> (usize, usize, Vec<Value>) {
    struct Curve<'a> {
        handle: &'a str,
        space: &'a str,
        pts: &'a [[f64; 2]],
        open: bool,
    }
    let curves: Vec<Curve<'_>> = scene
        .entities
        .iter()
        .filter(|e| {
            matches!(
                e.etype.as_str(),
                "LINE" | "ARC" | "LWPOLYLINE" | "POLYLINE" | "ELLIPSE" | "SPLINE"
            ) && e.points.len() >= 2
                && e.points.iter().all(|p| p[0].is_finite() && p[1].is_finite())
                && !scene.is_layer_hidden(&e.layer)
                && !e.occluded_by_wipeout
                && !e.nonplot_in_source
                && layer_matches(&e.layer, layer)
        })
        .map(|e| Curve {
            handle: &e.handle_hex,
            space: &e.space,
            pts: &e.points,
            open: !e.closed,
        })
        .collect();
    // Segment `si` of a curve runs from vertex `si` to vertex `si + 1`; a closed curve also has
    // its closing segment (last vertex back to the first) as segment `pts.len() - 1`.
    let seg_end = |c: &Curve<'_>, si: usize| c.pts[(si + 1) % c.pts.len()];
    let seg_tree = RTree::bulk_load(
        curves
            .iter()
            .enumerate()
            .flat_map(|(ci, c)| {
                let n_segs = if c.open { c.pts.len() - 1 } else { c.pts.len() };
                (0..n_segs).map(move |si| (ci, si))
            })
            .map(|(ci, si)| {
                let c = &curves[ci];
                GeomWithData::new(Rectangle::from_corners(c.pts[si], seg_end(c, si)), (ci, si))
            })
            .collect::<Vec<_>>(),
    );
    let end_tree = RTree::bulk_load(
        curves
            .iter()
            .enumerate()
            .filter(|(_, c)| c.open)
            .flat_map(|(ci, c)| [(ci, 0usize, c.pts[0]), (ci, 1usize, c.pts[c.pts.len() - 1])])
            .map(|(ci, end, p)| GeomWithData::new(p, (ci, end)))
            .collect::<Vec<_>>(),
    );
    let tol2 = tol * tol;
    let mut count = 0usize;
    let mut samples = Vec::new();
    for (ci, c) in curves.iter().enumerate().filter(|(_, c)| c.open) {
        let last_seg = c.pts.len() - 2;
        for (end, p) in [(0usize, c.pts[0]), (1usize, c.pts[c.pts.len() - 1])] {
            let meets_end = end_tree.locate_within_distance(p, tol2).any(|hit| {
                let (cj, other_end) = hit.data;
                if cj == ci {
                    // A curve closes on itself only through another vertex: a two-point LINE
                    // shorter than `tol` is a stub, not a closed contour.
                    other_end != end && c.pts.len() >= 3
                } else {
                    curves[cj].space == c.space
                }
            });
            let on_segment = meets_end
                || seg_tree
                    .locate_in_envelope_intersecting(AABB::from_corners(
                        [p[0] - tol, p[1] - tol],
                        [p[0] + tol, p[1] + tol],
                    ))
                    .any(|hit| {
                        let (cj, sj) = hit.data;
                        let incident = cj == ci && sj == if end == 0 { 0 } else { last_seg };
                        let other = &curves[cj];
                        !incident
                            && other.space == c.space
                            && crate::geometry_core::dist_pt_seg(p, other.pts[sj], seg_end(other, sj)) <= tol
                    });
            if !on_segment {
                count += 1;
                if samples.len() < 16 {
                    samples.push(json!({ "handle": c.handle, "point": p }));
                }
            }
        }
    }
    (curves.len(), count, samples)
}

fn check_closed_loops(
    ctx: &VerifyCtx<'_>,
    checks: &Map<String, Value>,
    failures: &mut Vec<Value>,
) -> (usize, usize, f64) {
    let Some(spec) = checks.get("closed_loops").and_then(Value::as_object) else {
        return (0, 0, 0.0);
    };
    let mut mopts = Map::new();
    mopts.insert("loops".to_owned(), Value::Bool(true));
    mopts.insert("layout".to_owned(), Value::String(ctx.layout.to_owned()));
    if !ctx.auto_rotate {
        mopts.insert("no_rotate".to_owned(), Value::Bool(true));
    }
    let layer = spec.get("layer").and_then(Value::as_str);
    if let Some(layer) = layer {
        mopts.insert("layer".to_owned(), Value::String(layer.to_owned()));
    }
    // An explicit `gap_tol` is the closing tolerance of both the loop stitcher and the
    // open-endpoint check; without one the endpoint check uses the scale's junction snap radius.
    // `gap_tol` was validated by `validate_checks` (positive and finite when present).
    let gap_tol = spec.get("gap_tol").and_then(Value::as_f64);
    if let Some(t) = gap_tol {
        mopts.insert("gap_tol".to_owned(), json!(t));
    }
    let zero_open_gaps = spec.get("zero_open_gaps").and_then(Value::as_bool) == Some(true);
    if zero_open_gaps {
        let tol = gap_tol.unwrap_or_else(|| ctx.sctx.coincident_tol());
        let (in_scope, open_count, samples) = open_curve_endpoints(ctx.scene, layer, tol);
        if in_scope == 0 {
            // A zero-gap claim over an empty contour set proves nothing (e.g. a misspelled
            // layer): it fails instead of passing vacuously.
            failures.push(json!({
                "code": "CLOSED_LOOP_SCOPE_EMPTY",
                "message": "zero_open_gaps found no boundary curves in scope",
                "layer": layer,
            }));
        } else if open_count > 0 {
            failures.push(json!({
                "code": "OPEN_GAPS_DETECTED",
                "open_endpoint_count": open_count,
                "gap_tol": tol,
                "layer": layer,
                "samples": samples,
            }));
        }
    }
    let mres = match super::call_measure_in_process(ctx.path, Some(&mopts)) {
        Ok(v) => v,
        Err(e) => {
            failures.push(json!({ "code": "LOOP_MEASURE_FAILED", "message": e }));
            return (1, 0, 0.0);
        }
    };
    let asserts_loops = ["min_count", "max_count", "expected_total_area"]
        .iter()
        .any(|k| spec.get(*k).is_some_and(|v| !v.is_null()));
    if asserts_loops && mres.get("loops_incomplete").and_then(Value::as_bool) == Some(true) {
        // A partial loop pass under-counts loops and area; it can prove nothing.
        failures.push(json!({
            "code": "LOOP_MEASURE_INCOMPLETE",
            "degraded_reasons": mres.get("degraded_reasons").cloned().unwrap_or(Value::Null),
        }));
    }
    // `measure --loops` reports `total` (and `total_net_area` when areas are computable); a
    // result without the count is a schema break that fails the gate, never zero loops.
    let Some(loop_count) = mres.get("total").and_then(Value::as_u64).map(|n| n as usize) else {
        failures.push(json!({
            "code": "LOOP_MEASURE_FAILED",
            "message": "measure --loops result lacks the loop count `total`",
        }));
        return (1, 0, 0.0);
    };
    let net_area = mres.get("total_net_area").and_then(Value::as_f64);
    let total_net_area = net_area.unwrap_or(0.0);
    if let Some(min_c) = spec.get("min_count").and_then(Value::as_u64) {
        if (loop_count as u64) < min_c {
            failures.push(json!({
                "code": "CLOSED_LOOP_COUNT_BELOW_MIN",
                "actual": loop_count,
                "min_count": min_c,
            }));
        }
    }
    if let Some(max_c) = spec.get("max_count").and_then(Value::as_u64) {
        if (loop_count as u64) > max_c {
            failures.push(json!({
                "code": "CLOSED_LOOP_COUNT_ABOVE_MAX",
                "actual": loop_count,
                "max_count": max_c,
            }));
        }
    }
    if let Some(exp_area) = spec.get("expected_total_area").and_then(Value::as_f64) {
        let Some(total_net_area) = net_area else {
            failures.push(json!({
                "code": "CLOSED_LOOP_AREA_UNAVAILABLE",
                "expected": exp_area,
            }));
            return (1, loop_count, 0.0);
        };
        let ratio = spec
            .get("area_tol_ratio")
            .and_then(Value::as_f64)
            .filter(|r| r.is_finite() && *r >= 0.0)
            .unwrap_or(1e-3);
        let tol = exp_area.abs().max(1.0) * ratio;
        if (total_net_area - exp_area).abs() > tol {
            failures.push(json!({
                "code": "CLOSED_LOOP_AREA_MISMATCH",
                "expected": exp_area,
                "actual": total_net_area,
                "tol": tol,
            }));
        }
    }
    (1, loop_count, total_net_area)
}

fn check_blocks_entities_and_span(
    ctx: &VerifyCtx<'_>,
    checks: &Map<String, Value>,
    failures: &mut Vec<Value>,
) -> usize {
    let mut count = 0usize;
    if let Some(blocks) = checks.get("expected_blocks").and_then(Value::as_array) {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for ins in ctx.inserts {
            if let Some(name) = ins.get("block").and_then(Value::as_str) {
                *counts.entry(name.to_ascii_uppercase()).or_insert(0) += 1;
            }
        }
        for spec in blocks {
            let Some(obj) = spec.as_object() else { continue };
            let Some(name) = obj.get("name").and_then(Value::as_str) else { continue };
            count += 1;
            let actual = counts.get(&name.to_ascii_uppercase()).copied().unwrap_or(0);
            if let Some(exact) = obj.get("count").and_then(Value::as_u64) {
                if actual as u64 != exact {
                    failures.push(json!({
                        "code": "BLOCK_COUNT_MISMATCH",
                        "block": name,
                        "expected": exact,
                        "actual": actual,
                    }));
                }
            }
            if let Some(min_c) = obj.get("min_count").and_then(Value::as_u64) {
                if (actual as u64) < min_c {
                    failures.push(json!({
                        "code": "BLOCK_COUNT_BELOW_MIN",
                        "block": name,
                        "min_count": min_c,
                        "actual": actual,
                    }));
                }
            }
        }
    }
    if let Some(ent_spec) = checks.get("expected_entities").and_then(Value::as_object) {
        count += 1;
        let vis_total = ctx
            .scene
            .entities
            .iter()
            .filter(|e| !ctx.scene.is_layer_hidden(&e.layer))
            .count();
        if let Some(min_total) = ent_spec.get("min_total").and_then(Value::as_u64) {
            if (vis_total as u64) < min_total {
                failures.push(json!({
                    "code": "ENTITY_COUNT_BELOW_MIN",
                    "min_total": min_total,
                    "actual": vis_total,
                }));
            }
        }
        if let Some(req_layers) = ent_spec.get("required_layers").and_then(Value::as_array) {
            let present: HashSet<String> = ctx
                .scene
                .entities
                .iter()
                .filter(|e| !ctx.scene.is_layer_hidden(&e.layer))
                .map(|e| e.layer.to_ascii_uppercase())
                .collect();
            for lv in req_layers {
                if let Some(lname) = lv.as_str() {
                    if !present.contains(&lname.to_ascii_uppercase()) {
                        failures.push(json!({
                            "code": "MISSING_REQUIRED_LAYER",
                            "layer": lname,
                        }));
                    }
                }
            }
        }
    }
    if let Some(span_spec) = checks.get("axis_span").and_then(Value::as_object) {
        count += 1;
        let bb = scene_bbox(ctx.scene).unwrap_or([0.0, 0.0, 0.0, 0.0]);
        let axis = span_spec.get("axis").and_then(Value::as_str).unwrap_or("x");
        let actual = if axis.eq_ignore_ascii_case("y") {
            (bb[3] - bb[1]).abs()
        } else {
            (bb[2] - bb[0]).abs()
        };
        if let Some(expected) = span_spec.get("expected").and_then(Value::as_f64) {
            let ratio = span_spec
                .get("tol_ratio")
                .and_then(Value::as_f64)
                .filter(|r| r.is_finite() && *r >= 0.0)
                .unwrap_or(1e-3);
            let tol = expected.abs().max(1.0) * ratio;
            if (actual - expected).abs() > tol {
                failures.push(json!({
                    "code": "AXIS_SPAN_MISMATCH",
                    "axis": axis,
                    "expected": expected,
                    "actual": actual,
                    "tol": tol,
                }));
            }
        }
    }
    count
}

fn publish_staged_file(stage_path: &str, final_path: &str, passed: bool) -> Result<(), CadError> {
    if !passed {
        let _ = std::fs::remove_file(stage_path);
        return Ok(());
    }
    if std::fs::rename(stage_path, final_path).is_err() {
        std::fs::copy(stage_path, final_path).map_err(|e| {
            let _ = std::fs::remove_file(stage_path);
            CadError::runtime(format!("failed to publish verified deliverable '{final_path}': {e}"))
        })?;
        let _ = std::fs::remove_file(stage_path);
    }
    Ok(())
}

/// Evaluate deterministic deliverable assertions for `path` (`cad.verifyDeliverable`).
pub(super) fn verify_deliverable_in_process(
    path: &str,
    checks_val: &Value,
    opts: Option<&Map<String, Value>>,
    publish_to: Option<&str>,
) -> Result<Value, CadError> {
    let checks = checks_val
        .as_object()
        .ok_or_else(|| CadError::invalid_args("verifyDeliverable checks must be an object"))?;
    let layout = opts
        .and_then(|o| o.get("layout"))
        .and_then(Value::as_str)
        .unwrap_or("auto");
    let auto_rotate = !opts
        .and_then(|o| o.get("no_rotate"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let (cached, _, version) = crate::doc_loader::load_versioned_doc(path, None).map_err(CadError::from)?;
    let scene = load_scene_snapshot_with_hidden(
        path,
        layout,
        auto_rotate,
        Some((&cached, version)),
        false,
    )
    .map_err(CadError::from)?;
    let bb = scene_bbox(&scene).unwrap_or([0.0, 0.0, 0.0, 0.0]);
    let med_h = median_text_height(&scene);
    let sctx = ScaleContext::from_span_and_text_h((bb[2] - bb[0]).abs(), (bb[3] - bb[1]).abs(), med_h);
    let empty_layers = HashSet::new();
    let dims = extract_dimensions(&cached.doc, &scene, &empty_layers, false);
    let inserts = extract_inserts(&cached.doc, Path::new(path), &scene, None, &empty_layers, false);
    let ctx = VerifyCtx {
        path,
        layout,
        auto_rotate,
        scene: &scene,
        sctx,
        dims: &dims,
        inserts: &inserts,
    };

    let (mut failures, runnable) = validate_checks(checks);
    let checks = &runnable;
    let mut checks_run = 0usize;
    checks_run += check_dim_overrides(&ctx, checks, &mut failures);
    checks_run += check_expected_dims(&ctx, checks, &mut failures);
    let (ov_ran, text_overlap_count) = check_text_overlaps(&ctx, checks, &mut failures);
    checks_run += ov_ran;
    let (lp_ran, loop_count, total_net_area) = check_closed_loops(&ctx, checks, &mut failures);
    checks_run += lp_ran;
    checks_run += check_blocks_entities_and_span(&ctx, checks, &mut failures);

    let overridden_dim_count = dims
        .iter()
        .filter(|d| d.get("is_overridden").and_then(Value::as_bool).unwrap_or(false))
        .count();
    let visible_entities = scene
        .entities
        .iter()
        .filter(|e| !scene.is_layer_hidden(&e.layer))
        .count();
    let passed = failures.is_empty();
    if let Some(final_path) = publish_to {
        publish_staged_file(path, final_path, passed)?;
    }
    let hint = if passed {
        "All deterministic checks passed; render a <=95KB preview via cad.render(...) before presenting to the user."
    } else {
        "Fix every entry in `failures`, save/commit again, and re-run cad.verifyDeliverable until passed === true."
    };
    Ok(json!({
        "ok": true,
        "passed": passed,
        "checks_run": checks_run,
        "failed_count": failures.len(),
        "failures": failures,
        "metrics": {
            "visible_entities": visible_entities,
            "dim_count": dims.len(),
            "overridden_dim_count": overridden_dim_count,
            "text_overlap_count": text_overlap_count,
            "loop_count": loop_count,
            "total_net_area": total_net_area,
        },
        "next_action_hint": hint,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn invalid(spec: Value) -> (Vec<String>, Vec<String>) {
        let (failures, runnable) = validate_checks(spec.as_object().expect("object spec"));
        for f in &failures {
            assert_eq!(f["code"], "INVALID_CHECK_SPEC", "{f}");
        }
        (
            failures.iter().map(|f| f["message"].as_str().unwrap_or("").to_owned()).collect(),
            runnable.keys().cloned().collect(),
        )
    }

    #[test]
    fn a_valid_spec_runs_every_check() {
        let (errs, runnable) = invalid(json!({
            "no_dim_overrides": true,
            "expected_dims": [{ "value": 4000, "tol": 1, "label": { "any": "thing" } }],
            "no_text_overlaps": { "layer": "TEXT", "max_overlaps": 0, "check_lines": false },
            "closed_loops": { "layer": "AREA", "min_count": 0, "max_count": 3, "zero_open_gaps": false,
                              "gap_tol": null, "expected_total_area": 12.5 },
            "expected_blocks": [{ "name": "DOOR", "min_count": 1 }],
            "expected_entities": { "required_layers": ["AREA"] },
            "axis_span": { "axis": "Y", "expected": 0 },
        }));
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(runnable.len(), 7);
        let (errs, runnable) = invalid(json!({ "no_text_overlaps": true, "closed_loops": { "zero_open_gaps": true } }));
        assert!(errs.is_empty() && runnable.len() == 2, "{errs:?}");
    }

    #[test]
    fn misspelled_or_mistyped_checks_fail_instead_of_being_skipped() {
        let cases = [
            (json!({ "closed_loop": { "min_count": 1 } }), "unknown check 'closed_loop'"),
            (json!({ "closed_loops": { "min_cnt": 1 } }), "closed_loops.min_cnt is not a known field"),
            (json!({ "closed_loops": true }), "closed_loops must be an object"),
            (json!({ "closed_loops": { "min_count": 1.5 } }), "closed_loops.min_count must be a non-negative integer"),
            (json!({ "closed_loops": { "min_count": -1 } }), "closed_loops.min_count must be a non-negative integer"),
            (json!({ "closed_loops": { "zero_open_gaps": true, "gap_tol": 0 } }), "closed_loops.gap_tol must be a positive"),
            (json!({ "closed_loops": { "min_count": 3, "max_count": 2 } }), "min_count 3 exceeds max_count 2"),
            (json!({ "no_dim_overrides": "yes" }), "no_dim_overrides must be a boolean"),
            (json!({ "no_text_overlaps": 1 }), "no_text_overlaps must be a boolean or an object"),
            (json!({ "no_text_overlaps": { "max_overlap": 2 } }), "no_text_overlaps.max_overlap is not a known field"),
            (json!({ "expected_dims": [{ "tol": 1 }] }), "expected_dims[0].value is required"),
            (json!({ "expected_dims": [4000] }), "expected_dims[0] must be an object"),
            (json!({ "expected_dims": {} }), "expected_dims must be an array"),
            (json!({ "expected_blocks": [{ "name": "DOOR", "count": "2" }] }), "expected_blocks[0].count must be"),
            (json!({ "expected_entities": { "required_layers": ["A", 3] } }), "required_layers must be an array of non-empty strings"),
            (json!({ "axis_span": { "axis": "z", "expected": 10 } }), "axis_span.axis must be"),
            (json!({ "axis_span": { "expected": -1 } }), "axis_span.expected must be a non-negative"),
        ];
        for (spec, needle) in cases {
            let (errs, runnable) = invalid(spec.clone());
            assert!(errs.iter().any(|e| e.contains(needle)), "{spec}: {errs:?} lacks '{needle}'");
            assert!(runnable.is_empty(), "{spec}: invalid check still runnable: {runnable:?}");
        }
    }

    #[test]
    fn specs_that_assert_nothing_are_rejected() {
        let cases = [
            (json!({ "closed_loops": {} }), "closed_loops asserts nothing"),
            (json!({ "closed_loops": { "layer": "AREA", "zero_open_gaps": false } }), "closed_loops asserts nothing"),
            (json!({ "closed_loops": { "layer": "AREA", "gap_tol": 5 } }), "closed_loops asserts nothing"),
            (json!({ "expected_blocks": [] }), "expected_blocks is empty"),
            (json!({ "expected_blocks": [{ "name": "DOOR" }] }), "expected_blocks[0] asserts nothing"),
            (json!({ "expected_blocks": [{ "count": 1 }] }), "expected_blocks[0].name is required"),
            (json!({ "expected_entities": {} }), "expected_entities asserts nothing"),
            (json!({ "axis_span": { "axis": "x" } }), "axis_span.expected is required"),
            (json!({ "expected_dims": [] }), "expected_dims is empty"),
        ];
        for (spec, needle) in cases {
            let (errs, runnable) = invalid(spec.clone());
            assert!(errs.iter().any(|e| e.contains(needle)), "{spec}: {errs:?} lacks '{needle}'");
            assert!(runnable.is_empty(), "{spec}: {runnable:?}");
        }
        // Only the invalid check is held back; valid neighbors still run.
        let (errs, runnable) = invalid(json!({ "closed_loops": {}, "no_text_overlaps": true }));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert_eq!(runnable, vec!["no_text_overlaps".to_owned()]);
    }
}
