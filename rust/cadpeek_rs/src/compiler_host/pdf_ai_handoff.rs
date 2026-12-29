//! Structured AI handoff task generator for the four physical limits of deterministic
//! `PDF -> DWG` geometry recovery:
//! - L1: Semantic block names for `PDF_BLK_{n}` and 1-off (`k = 1`) singleton symbol islands.
//! - L2: Viewport-clipped open boundary geometry and uncalibrated multi-scale sheets.
//! - L3: Outlined / stroked SHX & CJK glyph clusters lacking `/ToUnicode` or `3 Tr` text.
//! - L4: Pure scanned raster (`RASTER_ONLY`) and hybrid scanned underlay (`HYBRID_RASTER`) sheets.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::cad_recover::{PdfRecoverReport, StrokedTextRoi};

pub(super) struct PdfHandoffCtx<'a> {
    pub out_path: &'a str,
    pub scale_source: &'a str,
    pub is_raster_only: bool,
    pub has_raster_underlay: bool,
    pub raster_images: usize,
    pub raster_coverage_ratio: f64,
    pub image_sidecar_dir: Option<&'a str>,
    pub recover_report: Option<&'a PdfRecoverReport>,
    pub stroked_text_rois: &'a [StrokedTextRoi],
}

fn push_block_tasks(
    report: &PdfRecoverReport,
    out_path: &str,
    tasks: &mut Vec<Value>,
) {
    for blk in &report.recovered_blocks {
        tasks.push(json!({
            "id": format!("rename_block:{}", blk.name),
            "limit": "L1_semantic_block_name",
            "kind": "rename_block",
            "block_name": blk.name,
            "insert_count": blk.insert_count,
            "entity_count": blk.entity_count,
            "layer": blk.layer,
            "sample_insert_handle": blk.sample_insert_handle,
            "bbox": blk.sample_bbox,
            "crop_bbox": blk.crop_bbox,
            "render_call": {
                "path": out_path,
                "opts": { "bbox": blk.crop_bbox, "max_px": 800 }
            },
            "writeback_call": format!("tx.renameBlock({:?}, \"<SemanticBlockName>\")", blk.name),
        }));
    }
    for (idx, sym) in report.singleton_symbols.iter().enumerate() {
        tasks.push(json!({
            "id": format!("blockify_singleton:{}", idx + 1),
            "limit": "L1_singleton_symbol",
            "kind": "blockify_singleton",
            "entity_count": sym.entity_count,
            "layer": sym.layer,
            "handles": sym.handles,
            "centroid": sym.centroid,
            "bbox": sym.bbox,
            "crop_bbox": sym.crop_bbox,
            "render_call": {
                "path": out_path,
                "opts": { "bbox": sym.crop_bbox, "max_px": 800 }
            },
            "writeback_call": format!(
                "tx.blockify(\"<SymbolName>\", task.handles, {{ base_point: [{:.3}, {:.3}] }})",
                sym.centroid[0], sym.centroid[1]
            ),
        }));
    }
}

fn push_clipped_and_scale_tasks(
    ctx: &PdfHandoffCtx<'_>,
    tasks: &mut Vec<Value>,
) {
    if let Some(report) = ctx.recover_report {
        for roi in &report.clipped_border_rois {
            tasks.push(json!({
                "id": format!("complete_clipped:{}", roi.edge),
                "limit": "L2_clipped_or_parametric",
                "kind": "complete_clipped_geometry",
                "edge": roi.edge,
                "total_handles": roi.total_handles,
                "handles": roi.handles,
                "handles_truncated": roi.handles_truncated,
                "bbox": roi.bbox,
                "crop_bbox": roi.crop_bbox,
                "render_call": {
                    "path": ctx.out_path,
                    "opts": { "bbox": roi.crop_bbox, "max_px": 800 }
                },
                "writeback_call": "tx.extend(handle, boundary) / tx.line(x1, y1, x2, y2) / tx.alignedDim(p1, p2, { of: target })",
            }));
        }
    }
    if ctx.scale_source == "multi_scale_pdf_uncalibrated" {
        tasks.push(json!({
            "id": "resolve_multi_scale",
            "limit": "L2_clipped_or_parametric",
            "kind": "resolve_multi_scale",
            "scale_source": ctx.scale_source,
            "writeback_call": "Inspect each viewport/detail scale and call cad.importPdf(pdf, out, { scale: <ratio> }) or rebuild parametric views via new cad.Sketch() / tx.alignedDim(...)",
        }));
    }
}

fn push_stroked_text_tasks(
    rois: &[StrokedTextRoi],
    out_path: &str,
    tasks: &mut Vec<Value>,
) {
    for (idx, roi) in rois.iter().enumerate() {
        let insert_at = [roi.bbox[0], roi.bbox[1]];
        let writeback_call = if roi.handles_truncated {
            "Region exceeds 512 strokes; inspect crop_bbox with VLM and batch-query handles via doc.rawEntities({ bbox: task.bbox })".to_owned()
        } else {
            format!(
                "tx.replaceStrokesWithText(task.handles, {:.3}, {:.3}, \"<OCR_TEXT>\", {{ height: {:.3}, layer: {:?} }})",
                insert_at[0], insert_at[1], roi.estimated_height, roi.layer
            )
        };
        tasks.push(json!({
            "id": format!("ocr_stroked_text:{}", idx + 1),
            "limit": "L3_stroked_text_ocr",
            "kind": "ocr_stroked_text",
            "stroke_count": roi.stroke_count,
            "handles": roi.handles,
            "handles_truncated": roi.handles_truncated,
            "layer": roi.layer,
            "estimated_height": roi.estimated_height,
            "insert_at": insert_at,
            "bbox": roi.bbox,
            "crop_bbox": roi.crop_bbox,
            "render_call": {
                "path": out_path,
                "opts": { "bbox": roi.crop_bbox, "max_px": 800 }
            },
            "writeback_call": writeback_call,
        }));
    }
}

/// Partially recognised SHX words were kept whole as strokes (all-or-nothing write-back). Hand
/// each one over with its `?`-masked hint so a reviewer or VLM confirms the full identifier
/// instead of a wrong matched prefix becoming searchable text.
fn push_partial_shx_tasks(report: &PdfRecoverReport, out_path: &str, tasks: &mut Vec<Value>) {
    for (idx, cand) in report.shx_partial_candidates.iter().enumerate() {
        let pad = 0.5 * cand.height;
        let crop_bbox = [
            cand.bbox[0] - pad,
            cand.bbox[1] - pad,
            cand.bbox[2] + pad,
            cand.bbox[3] + pad,
        ];
        let writeback_call = if cand.handles_truncated {
            "Word exceeds the inline handle limit; inspect crop_bbox and batch-query handles via doc.rawEntities({ bbox: task.bbox })".to_owned()
        } else {
            format!(
                "tx.replaceStrokesWithText(task.handles, {:.3}, {:.3}, \"<CONFIRMED_TEXT>\", {{ height: {:.3}, rotation_deg: {:.6}, layer: {:?} }})",
                cand.insert_at[0], cand.insert_at[1], cand.height, cand.rotation.to_degrees(), cand.layer
            )
        };
        tasks.push(json!({
            "id": format!("confirm_partial_shx_text:{}", idx + 1),
            "limit": "L3_stroked_text_ocr",
            "kind": "confirm_partial_shx_text",
            "partial": cand.partial,
            "candidate": cand.candidate,
            "matched_chars": cand.matched_chars,
            "total_chars": cand.total_chars,
            "coverage": cand.coverage,
            "stroke_count": cand.stroke_count,
            "handles": cand.handles,
            "handles_truncated": cand.handles_truncated,
            "layer": cand.layer,
            "height": cand.height,
            "rotation": cand.rotation,
            "insert_at": cand.insert_at,
            "bbox": cand.bbox,
            "crop_bbox": crop_bbox,
            "render_call": {
                "path": out_path,
                "opts": { "bbox": crop_bbox, "max_px": 800 }
            },
            "writeback_call": writeback_call,
        }));
    }
}

fn push_raster_task(
    is_raster_only: bool,
    raster_images: usize,
    raster_coverage_ratio: f64,
    image_sidecar_dir: Option<&str>,
    tasks: &mut Vec<Value>,
) {
    tasks.push(json!({
        "id": "trace_raster_underlay",
        "limit": "L4_raster_underlay",
        "kind": "trace_raster_underlay",
        "is_raster_only": is_raster_only,
        "raster_images": raster_images,
        "raster_coverage_ratio": raster_coverage_ratio,
        "image_sidecar_dir": image_sidecar_dir,
        "writeback_call": "Inspect the raster PDF / sidecar image with a VLM, then draw clean vectors via new cad.Drawing({ units: \"mm\" }) or doc.beginEdit()",
    }));
}

fn wrap_envelope(tasks: Vec<Value>) -> Value {
    let mut summary: BTreeMap<String, usize> = BTreeMap::new();
    for t in &tasks {
        if let Some(kind) = t.get("kind").and_then(Value::as_str) {
            *summary.entry(kind.to_owned()).or_insert(0) += 1;
        }
    }
    json!({
        "needs_ai": !tasks.is_empty(),
        "task_count": tasks.len(),
        "summary": summary,
        "tasks": tasks,
    })
}

pub(super) fn build_pdf_ai_handoff(ctx: &PdfHandoffCtx<'_>) -> Value {
    let mut tasks = Vec::new();
    if let Some(report) = ctx.recover_report {
        push_block_tasks(report, ctx.out_path, &mut tasks);
        push_partial_shx_tasks(report, ctx.out_path, &mut tasks);
    }
    push_clipped_and_scale_tasks(ctx, &mut tasks);
    push_stroked_text_tasks(ctx.stroked_text_rois, ctx.out_path, &mut tasks);
    if ctx.is_raster_only || ctx.has_raster_underlay {
        push_raster_task(
            ctx.is_raster_only,
            ctx.raster_images,
            ctx.raster_coverage_ratio,
            ctx.image_sidecar_dir,
            &mut tasks,
        );
    }
    wrap_envelope(tasks)
}

pub(super) fn build_raster_only_ai_handoff(
    is_raster_only: bool,
    raster_images: usize,
    raster_coverage_ratio: f64,
) -> Value {
    let mut tasks = Vec::new();
    push_raster_task(
        is_raster_only,
        raster_images,
        raster_coverage_ratio,
        None,
        &mut tasks,
    );
    wrap_envelope(tasks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cad_recover::shx_match::ShxPartialCandidate;

    fn cand(handles_truncated: bool) -> ShxPartialCandidate {
        ShxPartialCandidate {
            candidate: "ZON?-A".to_owned(),
            matched_chars: 5,
            total_chars: 6,
            coverage: 5.0 / 6.0,
            partial: true,
            layer: "NOTE".to_owned(),
            insert_at: [500.0, 4500.0],
            height: 350.0,
            rotation: std::f64::consts::FRAC_PI_2,
            bbox: [500.0, 4500.0, 2600.0, 4850.0],
            stroke_count: 3,
            handles: if handles_truncated { Vec::new() } else { vec!["1A".into(), "1B".into(), "1C".into()] },
            handles_truncated,
        }
    }

    /// Issue #921: every partially recognised word becomes one confirmation task carrying its
    /// masked hint, coverage, raw stroke handles and a write-back call that keeps the rotation.
    #[test]
    fn partial_shx_candidates_become_confirmation_tasks() {
        let report = PdfRecoverReport {
            shx_partial_runs_kept: 2,
            shx_partial_candidates: vec![cand(false), cand(true)],
            ..Default::default()
        };
        let mut tasks = Vec::new();
        push_partial_shx_tasks(&report, "back.dwg", &mut tasks);
        assert_eq!(tasks.len(), 2);
        let t = &tasks[0];
        assert_eq!(t["kind"], "confirm_partial_shx_text");
        assert_eq!(t["candidate"], "ZON?-A");
        assert_eq!(t["partial"], true);
        assert_eq!(t["matched_chars"], 5);
        assert_eq!(t["total_chars"], 6);
        assert_eq!(t["handles"].as_array().map(Vec::len), Some(3));
        assert_eq!(t["crop_bbox"][0].as_f64(), Some(500.0 - 175.0));
        let wb = t["writeback_call"].as_str().unwrap();
        assert!(wb.starts_with("tx.replaceStrokesWithText(task.handles, 500.000, 4500.000"), "{wb}");
        assert!(wb.contains("rotation_deg: 90.000000") && wb.contains("\"NOTE\""), "{wb}");
        let wb_trunc = tasks[1]["writeback_call"].as_str().unwrap();
        assert!(!wb_trunc.contains("replaceStrokesWithText"), "{wb_trunc}");
    }

    /// Negative control: a fully recovered drawing produces no confirmation task.
    #[test]
    fn no_partial_candidates_means_no_confirmation_task() {
        let mut tasks = Vec::new();
        push_partial_shx_tasks(&PdfRecoverReport::default(), "back.dwg", &mut tasks);
        assert!(tasks.is_empty());
    }
}
