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
        if is_over && delta > tol {
            failures.push(json!({
                "code": "FAKE_DIMENSION_OVERRIDE",
                "handle": d.get("handle").cloned().unwrap_or(Value::Null),
                "layer": d.get("layer").cloned().unwrap_or(Value::Null),
                "display_text": d.get("display_text").cloned().unwrap_or(Value::Null),
                "actual_measurement": d.get("actual_measurement").cloned().unwrap_or(Value::Null),
                "mismatch_delta": delta,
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
            actual.is_finite() && (actual - target).abs() <= tol && !(is_over && mismatch > tol)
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

fn check_text_overlaps(
    ctx: &VerifyCtx<'_>,
    checks: &Map<String, Value>,
    failures: &mut Vec<Value>,
) -> (usize, usize) {
    let (enabled, layer_filter, max_overlaps) = match checks.get("no_text_overlaps") {
        Some(Value::Bool(true)) => (true, None, 0usize),
        Some(Value::Object(o)) => (
            true,
            o.get("layer").and_then(Value::as_str),
            o.get("max_overlaps").and_then(Value::as_u64).unwrap_or(0) as usize,
        ),
        _ => return (0, 0),
    };
    if !enabled {
        return (0, 0);
    }
    struct TextBox<'a> {
        handle: &'a str,
        text: &'a str,
        bbox: [f64; 4],
        height: f64,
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
    let mut overlap_count = 0usize;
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
                overlap_count += 1;
                if samples.len() < 16 {
                    samples.push(json!({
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
    if overlap_count > max_overlaps {
        failures.push(json!({
            "code": "TEXT_OVERLAP_DETECTED",
            "overlap_count": overlap_count,
            "max_overlaps": max_overlaps,
            "samples": samples,
        }));
    }
    (1, overlap_count)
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
    if let Some(layer) = spec.get("layer").and_then(Value::as_str) {
        mopts.insert("layer".to_owned(), Value::String(layer.to_owned()));
    }
    let mres = match super::call_measure_in_process(ctx.path, Some(&mopts)) {
        Ok(v) => v,
        Err(e) => {
            failures.push(json!({ "code": "LOOP_MEASURE_FAILED", "message": e }));
            return (1, 0, 0.0);
        }
    };
    let loop_count = mres
        .get("total_closed_loops")
        .or_else(|| mres.get("total"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let total_net_area = mres
        .get("total_net_area")
        .or_else(|| mres.get("total_net_area_cad"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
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
    if spec.get("zero_open_gaps").and_then(Value::as_bool) == Some(true) {
        let mut aopts = Map::new();
        aopts.insert("layout".to_owned(), Value::String(ctx.layout.to_owned()));
        if let Ok(ares) = super::call_audit_in_process(ctx.path, Some(&aopts)) {
            let gaps = ares
                .get("gap_count")
                .and_then(Value::as_u64)
                .unwrap_or_else(|| {
                    ares.get("open_gaps")
                        .and_then(Value::as_array)
                        .map_or(0, |a| a.len() as u64)
                });
            if gaps > 0 {
                failures.push(json!({
                    "code": "OPEN_GAPS_DETECTED",
                    "gap_count": gaps,
                }));
            }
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

/// Evaluate deterministic deliverable assertions for `path` (`cad.verifyDeliverable`).
pub(super) fn verify_deliverable_in_process(
    path: &str,
    checks_val: &Value,
    opts: Option<&Map<String, Value>>,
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

    let mut failures = Vec::new();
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
