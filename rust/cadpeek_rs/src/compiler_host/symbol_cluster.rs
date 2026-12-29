//! High-level sub-view discovery (`detectSubViews`) and Smart Blocks clustering
//! (`clusterSymbols`) for multimodal VLM naming and contact-sheet inspection.

use std::collections::BTreeMap;
use std::path::Path;

use acadrust::CadDocument;
use serde_json::{json, Map, Value};

use crate::writeback::{publish_document_checked, PublishMode};
use crate::CadError;

const MAX_CONTACT_ITEMS: usize = 64;

#[derive(serde::Serialize)]
struct ExistingInsertSummary {
    block_name: String,
    insert_count: usize,
    layer: String,
    sample_bbox: [f64; 4],
    crop_bbox: [f64; 4],
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    tag_counts: BTreeMap<String, usize>,
}

fn is_anonymous_system_block(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() >= 2
        && bytes[0] == b'*'
        && matches!(bytes[1].to_ascii_uppercase(), b'D' | b'U' | b'X' | b'A' | b'T')
}

fn padded_insert_crop(sample_bbox: [f64; 4], min_span: f64) -> [f64; 4] {
    let w = (sample_bbox[2] - sample_bbox[0]).abs();
    let h = (sample_bbox[3] - sample_bbox[1]).abs();
    let span = w.max(h);
    if span < min_span {
        let cx = 0.5 * (sample_bbox[0] + sample_bbox[2]);
        let cy = 0.5 * (sample_bbox[1] + sample_bbox[3]);
        let half = 0.5 * min_span;
        return [cx - half, cy - half, cx + half, cy + half];
    }
    let pad = span * 0.25;
    [
        sample_bbox[0] - pad,
        sample_bbox[1] - pad,
        sample_bbox[2] + pad,
        sample_bbox[3] + pad,
    ]
}

fn summarize_existing_inserts(doc: &CadDocument, include_anonymous: bool) -> Vec<ExistingInsertSummary> {
    let ms = doc.header.model_space_block_handle;
    let mut sbb = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    let mut grouped: BTreeMap<String, ExistingInsertSummary> = BTreeMap::new();
    for e in doc.entities() {
        let c = e.common();
        if c.owner_handle != ms || c.invisible {
            continue;
        }
        let ebb_opt = super::guided_edit::entity_2d_bbox(doc, e);
        if let Some(ebb) = ebb_opt {
            sbb[0] = sbb[0].min(ebb[0]);
            sbb[1] = sbb[1].min(ebb[1]);
            sbb[2] = sbb[2].max(ebb[2]);
            sbb[3] = sbb[3].max(ebb[3]);
        }
        let Some(ins) = crate::expander::as_insert(e) else {
            continue;
        };
        if !include_anonymous && is_anonymous_system_block(&ins.block_name) {
            continue;
        }
        let canonical = crate::expander::resolve_insert_block(doc, ins)
            .map(|br| br.name.clone())
            .unwrap_or_else(|| ins.block_name.clone());
        let ebb = ebb_opt.unwrap_or([
            ins.insert_point.x,
            ins.insert_point.y,
            ins.insert_point.x,
            ins.insert_point.y,
        ]);
        let entry = grouped.entry(canonical.clone()).or_insert_with(|| ExistingInsertSummary {
            block_name: canonical,
            insert_count: 0,
            layer: c.layer.clone(),
            sample_bbox: ebb,
            crop_bbox: ebb,
            tag_counts: BTreeMap::new(),
        });
        entry.insert_count += 1;
        for att in &ins.attributes {
            let v = att.value.trim();
            if !v.is_empty() {
                *entry.tag_counts.entry(v.to_owned()).or_insert(0) += 1;
            }
        }
    }
    let sheet_diag = if sbb[0].is_finite() && sbb[2].is_finite() {
        (sbb[2] - sbb[0]).hypot(sbb[3] - sbb[1]).max(10.0)
    } else {
        1000.0
    };
    let min_span = (sheet_diag * 0.006).max(1.0);
    let mut out: Vec<ExistingInsertSummary> = grouped.into_values().collect();
    for entry in &mut out {
        entry.crop_bbox = padded_insert_crop(entry.sample_bbox, min_span);
    }
    out.sort_by(|a, b| {
        b.insert_count
            .cmp(&a.insert_count)
            .then_with(|| a.block_name.cmp(&b.block_name))
    });
    out
}

pub(super) fn detect_sub_views_in_process(
    path_str: &str,
    opts: Option<&Map<String, Value>>,
) -> Result<Value, CadError> {
    let layout = opts
        .and_then(|o| o.get("layout"))
        .and_then(Value::as_str)
        .unwrap_or("Model");
    let no_rotate = opts
        .and_then(|o| o.get("no_rotate"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let frames_out = crate::batch_frames::detect_frames_rs(path_str, layout, !no_rotate)
        .map_err(CadError::from)?;

    let used_fallback_frame = frames_out
        .frames
        .iter()
        .any(|f| f.source == "smart_bbox_fallback");
    let real_frames: Vec<&crate::batch_frames::FrameInfo> = frames_out
        .frames
        .iter()
        .filter(|f| f.source != "smart_bbox_fallback")
        .collect();

    let mut marks = Vec::new();
    for (idx, f) in real_frames.iter().enumerate() {
        marks.push(json!({
            "id": format!("F{}", idx + 1),
            "kind": "frame",
            "bbox": f.bbox,
        }));
    }

    let mut sub_views_json = Vec::with_capacity(frames_out.sub_views.len());
    let mut contact_sheet_items = Vec::new();
    for (idx, sv) in frames_out.sub_views.iter().enumerate() {
        let id = format!("V{}", idx + 1);
        let fid = if used_fallback_frame { 0 } else { sv.frame_id };
        sub_views_json.push(json!({
            "id": id,
            "sub_view_id": sv.sub_view_id,
            "frame_id": fid,
            "title": sv.title,
            "bbox": sv.bbox,
            "width": sv.width,
            "height": sv.height,
            "inferred_scale": sv.inferred_scale,
            "entity_count": sv.entity_count,
            "text_count": sv.text_count,
            "dims_count": sv.dims_count,
        }));
        marks.push(json!({
            "id": id,
            "kind": "sub_view",
            "bbox": sv.bbox,
        }));
        if contact_sheet_items.len() < MAX_CONTACT_ITEMS {
            let label = sv.title.as_deref().unwrap_or(&id);
            contact_sheet_items.push(json!({
                "id": id,
                "label": label,
                "bbox": sv.bbox,
            }));
        }
    }
    if contact_sheet_items.is_empty() {
        for (idx, f) in real_frames.iter().enumerate().take(MAX_CONTACT_ITEMS) {
            let id = format!("F{}", idx + 1);
            let label = f.drawing_title.as_deref().unwrap_or(&id);
            contact_sheet_items.push(json!({
                "id": id,
                "label": label,
                "bbox": f.bbox,
            }));
        }
    }

    let needs_ai_naming =
        real_frames.is_empty() || frames_out.sub_views.iter().any(|sv| sv.title.is_none());

    Ok(json!({
        "ok": true,
        "file": path_str,
        "active_layout": frames_out.active_layout,
        "frame_count": real_frames.len(),
        "used_fallback_frame": used_fallback_frame,
        "sub_view_count": frames_out.sub_views.len(),
        "needs_ai_naming": needs_ai_naming,
        "frames": real_frames,
        "sub_views": sub_views_json,
        "marks": marks,
        "contact_sheet_items": contact_sheet_items,
    }))
}

fn push_cluster_contact_items(
    rep: &crate::cad_recover::blockify::BlockifyReport,
    existing_inserts: &[ExistingInsertSummary],
) -> (Vec<Value>, Vec<Value>, Vec<Value>) {
    let exploded_items: Vec<Value> = rep
        .recovered_blocks
        .iter()
        .take(MAX_CONTACT_ITEMS)
        .map(|blk| {
            json!({
                "id": blk.name,
                "label": format!("{} x{}", blk.name, blk.insert_count),
                "bbox": blk.crop_bbox,
            })
        })
        .collect();
    let existing_items: Vec<Value> = existing_inserts
        .iter()
        .take(MAX_CONTACT_ITEMS)
        .map(|ex| {
            json!({
                "id": ex.block_name,
                "label": format!("{} x{}", ex.block_name, ex.insert_count),
                "bbox": ex.crop_bbox,
            })
        })
        .collect();

    let half = MAX_CONTACT_ITEMS / 2;
    let take_exp = if existing_items.is_empty() {
        exploded_items.len().min(MAX_CONTACT_ITEMS)
    } else if exploded_items.len() < half {
        exploded_items.len()
    } else {
        half.max(MAX_CONTACT_ITEMS.saturating_sub(existing_items.len()))
            .min(exploded_items.len())
    };
    let take_ex = existing_items
        .len()
        .min(MAX_CONTACT_ITEMS.saturating_sub(take_exp));

    let mut items = Vec::with_capacity(MAX_CONTACT_ITEMS);
    items.extend(exploded_items.iter().take(take_exp).cloned());
    items.extend(existing_items.iter().take(take_ex).cloned());
    for (idx, sym) in rep.singleton_symbols.iter().enumerate() {
        if items.len() >= MAX_CONTACT_ITEMS {
            break;
        }
        let id = format!("S{}", idx + 1);
        items.push(json!({
            "id": id,
            "label": id,
            "bbox": sym.crop_bbox,
        }));
    }
    (items, exploded_items, existing_items)
}

pub(super) fn cluster_symbols_in_process(
    path_str: &str,
    out_path: Option<&str>,
    opts: Option<&Map<String, Value>>,
) -> Result<Value, CadError> {
    let (doc, _probe, _hit) =
        crate::load_cached_doc(Path::new(path_str)).map_err(CadError::from)?;
    let include_anonymous = opts
        .and_then(|o| o.get("include_anonymous"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let existing_inserts = summarize_existing_inserts(&doc, include_anonymous);

    let mut work_doc: CadDocument = (*doc).clone();
    let mut recovery = crate::drawing::lineage::pdf::Recovery::default();
    let rep = crate::cad_recover::blockify::recover_repeated_blocks(&mut work_doc, &mut recovery);

    let written_path = if let Some(out_str) = out_path {
        let (target, format) = crate::drawing::new_target(out_str).map_err(CadError::from)?;
        publish_document_checked(
            target,
            format == "dwg",
            PublishMode::CreateNew,
            None,
            &work_doc,
            |read| crate::drawing::validation::verify(&work_doc, read),
        )
        .map_err(CadError::from)?;
        Some(out_str)
    } else {
        None
    };

    let (contact_sheet_items, exploded_cluster_items, existing_insert_items) =
        push_cluster_contact_items(&rep, &existing_inserts);

    Ok(json!({
        "ok": true,
        "file": path_str,
        "out_path": written_path,
        "blocks_recovered": rep.blocks_recovered,
        "inserts_recovered": rep.inserts_recovered,
        "attributes_recovered": rep.attributes_recovered,
        "primitives_replaced": rep.primitives_replaced,
        "exploded_clusters": rep.recovered_blocks,
        "existing_inserts": existing_inserts,
        "singleton_symbols": rep.singleton_symbols,
        "contact_sheet_items": contact_sheet_items,
        "exploded_cluster_items": exploded_cluster_items,
        "existing_insert_items": existing_insert_items,
    }))
}
