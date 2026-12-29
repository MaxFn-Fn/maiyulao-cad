//! A printed 1:N describes the original sheet, before fitting a crop to PDF.
use super::{PdfViewport, PreparedLayout, RichPrimitive, RichSceneIR};
use crate::frame_viewports::FrameView;
use crate::scale_consensus::{resolve_pdf_paper_scale, PdfScaleText};
use acadrust::CadDocument;

#[derive(Clone, Copy, Default)]
pub(super) enum FrameScale {
    #[default]
    NoViewport,
    Calibrated(f64),
    Ambiguous,
}

pub(super) fn resolve(
    doc: &CadDocument,
    layout: &PreparedLayout<'_>,
    page: PdfViewport,
    frame: [f64; 4],
    ir: &RichSceneIR,
) -> FrameScale {
    let rotation = if page.do_rot {
        (page.cos_a, page.sin_a)
    } else {
        (1., 0.)
    };
    let mut scale = None;
    for &vp in &layout.ps_viewports {
        let view = FrameView::new(doc, vp, rotation);
        if !view.intersects(frame) {
            continue;
        }
        if !view.planar() {
            return FrameScale::Ambiguous;
        }
        let ratio = vp.view_height / vp.height;
        if scale.is_some_and(|s| cad_kernel::round_sig12(s) != cad_kernel::round_sig12(ratio)) {
            return FrameScale::Ambiguous;
        }
        scale = Some(ratio);
    }
    let Some(ratio) = scale else {
        return FrameScale::NoViewport;
    };
    let mm_per_unit = crate::scene_ir::resolve_drawing_units(doc)
        .to_mm
        .or_else(|| unitless_witness(doc, layout, page, ir, ratio));
    let Some(mm) = mm_per_unit else {
        return FrameScale::Ambiguous;
    };
    let mm_per_pt = mm * ratio / page.scale;
    if crate::pdf_ingest::valid_import_scale(mm_per_pt / crate::pdf_ingest::PT_TO_MM) {
        FrameScale::Calibrated(mm_per_pt)
    } else {
        FrameScale::Ambiguous
    }
}

/// For unitless files require independent, agreeing paper text and viewport scale.
/// Neither a viewport ratio nor a metric drawing convention establishes millimetres.
fn unitless_witness(
    doc: &CadDocument,
    layout: &PreparedLayout<'_>,
    page: PdfViewport,
    ir: &RichSceneIR,
    ratio: f64,
) -> Option<f64> {
    if doc.header.insertion_units != 0 {
        return None;
    }
    let mm = crate::scene_ir::resolve_space_units(doc, &layout.raw_layout).to_mm?;
    let texts: Vec<_> = ir
        .primitives
        .iter()
        .filter_map(|p| {
            let RichPrimitive::PositionedText(t) = p else {
                return None;
            };
            if !t.is_label || t.clip_id.is_some() {
                return None;
            }
            let [x, y] = t.anchor_world;
            let (px, py) = page.world_to_pt_f64(x, y);
            if !(0.0..=f64::from(page.width_pt)).contains(&px)
                || !(0.0..=f64::from(page.height_pt)).contains(&py)
            {
                return None;
            }
            Some(PdfScaleText {
                text: &t.text,
                cx_mm: x * mm,
                cy_mm: y * mm,
                height_mm: t.height_world * mm,
            })
        })
        .collect();
    let witness = resolve_pdf_paper_scale(&texts);
    crate::cad_trace!("pdf.frame_scale", "paper_mm" => mm, "viewport_ratio" => ratio,
        "witness" => witness.source, "printed_ratio" => witness.ratio);
    (witness.source == "printed_scale"
        && crate::pdf_ingest::viewport_scales_agree(witness.ratio?, ratio))
    .then_some(mm)
}
