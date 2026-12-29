//! Attribute definitions live in block coordinates. Their values and positions
//! belong to individual INSERTs, with independent persistent child handles.
use super::{properties::check_text, transforms::validate_placement};
use crate::expander::{as_insert_mut, resolve_insert_block};
use acadrust::{
    entities::{AttributeDefinition, AttributeEntity, Insert},
    objects::ObjectType,
    CadDocument, EntityType, Handle, Vector3,
};
use crate::geometry_core::{attrib_justification, AttribJustification};
use std::collections::{BTreeMap, HashSet};

pub(super) type Values = BTreeMap<String, String>;

fn checked(values: Values) -> Result<Values, String> {
    let mut normalized = Values::new();
    for (tag, value) in values {
        if !value.is_empty() {
            check_text(&value)?;
        }
        if normalized.insert(tag.to_uppercase(), value).is_some() {
            return Err(format!("duplicate attribute tag {tag}"));
        }
    }
    Ok(normalized)
}
fn complete(values: Values) -> Result<(), String> {
    if let Some(tag) = values.keys().next() {
        return Err(format!("unknown attribute tag {tag}"));
    }
    Ok(())
}

pub(super) fn fresh_identity(doc: &mut CadDocument, ins: &mut Insert) {
    ins.common.handle = doc.allocate_handle();
    for a in &mut ins.attributes {
        a.common.handle = doc.allocate_handle();
        a.common.owner_handle = ins.common.handle;
        a.common.raw_record = None;
    }
    ins.seqend_handle = ins.has_attributes().then(|| doc.allocate_handle());
}

/// The justification of an attribute whose start depends on its value: the
/// preview's own rule (`attrib_justification`), limited to group 11 anchors
/// with part of the advance before them. Center (72 = 1) and Middle (4) put
/// group 11 halfway along the text, Right (2) at its end. Left keeps its start
/// at any height, and Aligned (3) and Fit (5) change height or width factor
/// instead, so none of those has a start to shift when only the value changes.
fn anchor_fraction(attr: &AttributeEntity) -> Option<AttribJustification> {
    let justification = attrib_justification(attr.horizontal_alignment, attr.vertical_alignment);
    (justification.anchor_is_alignment_point && justification.align_x > 0.)
        .then_some(justification)
}

/// The width factor and height a CAD reader regenerates this ATTRIB with. Group
/// 41 and group 40 belong to the entity: AutoCAD copies the STYLE's width factor
/// and fixed height into them when the text is created and draws with them from
/// then on, and accepts any positive width factor (`AcDbText::setWidthFactor`;
/// DXF ATTRIB group 41, default 1). The point written here is persisted, so unlike
/// the preview's `resolve_wf_h` it neither clamps the factor to a display range
/// nor lets the STYLE override an explicit 1. The STYLE, then the DXF default,
/// stand in only for a value no CAD writer accepts: non-positive or non-finite.
fn regenerated_scale(
    style: Option<&acadrust::tables::TextStyle>,
    attr: &AttributeEntity,
) -> (f64, f64) {
    let positive = |v: f64| (v.is_finite() && v > 0.).then_some(v);
    let width_factor = positive(attr.width_factor)
        .or_else(|| style.and_then(|s| positive(s.width_factor)))
        .unwrap_or(1.);
    let height = positive(attr.height.abs())
        .or_else(|| style.and_then(|s| positive(s.height)))
        .unwrap_or(0.);
    (width_factor, height)
}

/// Group 11 is the anchor, but a DWG reader may draw from the cached group 10
/// until the first edit. Replace the component along the text baseline, and
/// keep the one across it: the original offset carries the drawing's own font
/// scale and handedness. A start that coincides with group 11 carries neither,
/// so both come from the text box, with the same shares the preview uses.
fn anchored_start(doc: &CadDocument, attr: &AttributeEntity, old: &str, new: &str) -> Vector3 {
    let start = attr.insertion_point;
    let justification = match anchor_fraction(attr) {
        Some(j) if old != new && !attr.is_multiline && attr.embedded_mtext.is_none() => j,
        _ => return start,
    };
    let fraction = justification.align_x;
    let style = doc.text_styles.get(&attr.text_style);
    if style.is_some_and(|s| s.is_vertical) {
        return start;
    }
    let (sin, cos) = attr.rotation.sin_cos();
    let delta = attr.alignment_point - start;
    let offset = delta.x * cos + delta.y * sin;
    // Group 11 above group 10, across the baseline.
    let rise = delta.y * cos - delta.x * sin;
    let decode = crate::decode_ctx::DocDecodeCtx::from_code_page(&doc.header.code_page);
    let font = style.map_or("", |s| s.font_file.as_str());
    let advance = |value: &str| {
        let text = decode.decode_text(value, font);
        cad_kernel::estimate_cad_text_width(&text, 1., 1.)
    };
    // Use the same deterministic relative advances as scene geometry. A STYLE
    // may name a font that is unavailable or substituted on the writing host.
    let before = advance(old);
    let after = advance(new);
    // A purely vertical displacement may project to round-off at a rotated baseline.
    let vertical_only = crate::writeback::close(delta.x * cos, -delta.y * sin);
    // Writers such as ezdxf store the anchor in both groups. That start has
    // neither the advance nor the height of the box before group 11.
    let coincident = crate::writeback::close(start.x, attr.alignment_point.x)
        && crate::writeback::close(start.y, attr.alignment_point.y);
    let (anchor_offset, anchor_rise) = if before > 0. && !vertical_only {
        (offset * (after / before), rise)
    } else {
        // Empty defaults and coincident points have no usable width to scale.
        let (wf, height) = regenerated_scale(style, attr);
        // Text generation flags: 2 mirrors the advance, 4 the height.
        let direction = if attr.text_generation_flags & 2 != 0 {
            -1.
        } else {
            1.
        };
        let upward = if attr.text_generation_flags & 4 != 0 {
            -1.
        } else {
            1.
        };
        let anchor_rise = if coincident {
            upward * justification.align_y * height
        } else {
            // A drawing's own vertical offset carries its font's real metrics.
            rise
        };
        (direction * fraction * height * wf * after, anchor_rise)
    };
    let shift = offset - anchor_offset;
    let lift = rise - anchor_rise;
    let x = start.x + shift * cos - lift * sin;
    let y = start.y + shift * sin + lift * cos;
    if x.is_finite() && y.is_finite() {
        Vector3::new(x, y, start.z)
    } else {
        start
    }
}

fn placed(
    doc: &CadDocument,
    ins: &Insert,
    def: &AttributeDefinition,
    value: Option<String>,
) -> AttributeEntity {
    let mut attr = AttributeEntity::from_definition(def, value);
    // Adjust in definition coordinates, before the signed INSERT transform.
    let base = cad_kernel::block_base_point(doc, &ins.block_name);
    attr.insertion_point = anchored_start(doc, &attr, &def.default_value, &attr.value) - base;
    attr.alignment_point = attr.alignment_point - base;
    let scale = Vector3::new(ins.x_scale(), ins.y_scale(), ins.z_scale());
    attr.apply_insert_transform(ins.insert_point, scale, ins.rotation);
    if attr.horizontal_alignment.to_value() == 0 && attr.vertical_alignment.to_value() == 0 {
        attr.alignment_point = Vector3::ZERO;
    }
    attr.rotation = attr.rotation.rem_euclid(std::f64::consts::TAU);
    attr
}

/// A file written before #932 can still have the default start with a different
/// value. A cleared value also loses its width. Recover the original calibration
/// only for instances that still match the template placement.
fn template_starts(doc: &CadDocument, ins: &Insert, values: &Values) -> BTreeMap<String, Vector3> {
    use crate::writeback::{close, near};
    let mut starts = BTreeMap::new();
    let targets: BTreeMap<_, _> = ins
        .attributes
        .iter()
        .filter(|a| anchor_fraction(a).is_some())
        .filter_map(|a| {
            let tag = a.tag.to_uppercase();
            let new = values.get(&tag)?;
            (a.value != *new).then_some((tag, (a, new)))
        })
        .collect();
    if targets.is_empty() {
        return starts;
    }
    let Some(block) = resolve_insert_block(doc, ins) else {
        return starts;
    };
    let mut seen = HashSet::new();
    for &handle in &block.entity_handles {
        let Some(EntityType::AttributeDefinition(d)) = doc.get_entity(handle) else {
            continue;
        };
        let tag = d.tag.to_uppercase();
        let Some(&(a, new)) = targets.get(&tag) else {
            continue;
        };
        if !seen.insert(tag.clone()) {
            starts.remove(&tag);
            continue;
        }
        if d.is_constant()
            || d.is_multiline
            || d.embedded_mtext.is_some()
            || d.normal != Vector3::UNIT_Z
            || a.normal != d.normal
            || a.horizontal_alignment != d.horizontal_alignment
            || a.vertical_alignment != d.vertical_alignment
            || a.text_style != d.text_style
            || a.text_generation_flags != d.text_generation_flags
            || a.width_factor != d.width_factor
            || a.oblique_angle != d.oblique_angle
        {
            continue;
        }
        let original = placed(doc, ins, d, None);
        if !near(original.alignment_point, a.alignment_point)
            || !close(original.height, a.height)
            || !close(original.rotation, a.rotation)
        {
            continue;
        }
        if near(original.insertion_point, a.insertion_point)
            || near(
                placed(doc, ins, d, Some(a.value.clone())).insertion_point,
                a.insertion_point,
            )
        {
            starts.insert(tag, placed(doc, ins, d, Some(new.clone())).insertion_point);
        }
    }
    starts
}

fn replace_value(
    doc: &CadDocument,
    attr: &mut AttributeEntity,
    value: String,
    start: Option<Vector3>,
) {
    attr.insertion_point = start.unwrap_or_else(|| anchored_start(doc, attr, &attr.value, &value));
    attr.set_value(value);
    attr.common.raw_record = None;
}

pub(super) fn attach(
    doc: &mut CadDocument,
    ins: &mut Insert,
    values: Values,
) -> Result<(), String> {
    let mut values = checked(values)?;
    let block = resolve_insert_block(doc, ins).ok_or("missing block")?;
    if block.is_anonymous()
        || block.is_model_space()
        || crate::fidelity_ext::is_xref_block(block)
        || doc.is_dynamic_block(block.handle)
    {
        return Err("expected static local definition".into());
    }
    let mut seen = HashSet::new();
    for &handle in &block.entity_handles {
        let Some(EntityType::AttributeDefinition(d)) = doc.get_entity(handle) else {
            continue;
        };
        if d.is_constant() {
            continue;
        }
        let key = d.tag.to_uppercase();
        if !seen.insert(key.clone())
            || d.is_multiline
            || d.normal != Vector3::UNIT_Z
            || d.insertion_point.z != 0.
        {
            return Err("expected unique single-line XY attribute definitions".into());
        }
        let attr = placed(doc, ins, d, values.remove(&key));
        ins.attributes.push(attr);
    }
    complete(values)?;
    if ins.has_attributes() {
        fresh_identity(doc, ins);
    }
    Ok(())
}

pub(super) fn placement(doc: &CadDocument, h: Handle) -> Result<&EntityType, String> {
    let entity = doc.get_entity(h).ok_or("unknown placement source")?;
    let ins = cad_kernel::as_insert(entity);
    validate_placement(
        doc,
        entity,
        entity.as_entity().entity_type(),
        ins.map(|i| i.block_name.as_str()),
    )?;
    if let Some(ins) = ins {
        for a in &ins.attributes {
            let c = &a.common;
            if a.is_multiline
                || a.embedded_mtext.is_some()
                || (c.owner_handle != h && c.owner_handle != ins.common.owner_handle)
                || c.handle.is_null()
                || c.xdictionary_handle.is_some()
                || !c.reactors.is_empty()
                || !c.extended_data.is_empty()
                || doc.layers.get(&c.layer).is_none_or(|l| l.is_locked())
            {
                return Err("expected independent unlocked single-line attributes".into());
            }
        }
    }
    Ok(entity)
}

pub(super) fn updated(doc: &CadDocument, h: Handle, values: Values) -> Result<EntityType, String> {
    let mut values = checked(values)?;
    let mut next = placement(doc, h)?.clone();
    let ins = as_insert_mut(&mut next).ok_or("attributes require INSERT")?;
    let mut seen = HashSet::new();
    let mut changed = false;
    let starts = template_starts(doc, ins, &values);
    for a in &mut ins.attributes {
        let tag = a.tag.to_uppercase();
        if !seen.insert(tag.clone()) {
            return Err("ambiguous attribute tag".into());
        }
        if let Some(value) = values.remove(&tag) {
            if a.is_constant() {
                return Err("constant attribute".into());
            }
            if a.value != value {
                replace_value(doc, a, value, starts.get(&tag).copied());
                changed = true;
            }
        }
    }
    complete(values)?;
    if !changed {
        return Err("set requires a changed attribute".into());
    }
    Ok(next)
}

fn is_attrib_referenced_by_field(
    doc: &CadDocument,
    ins_handle: Handle,
    attr_handle: Handle,
    tag_upper: &str,
) -> bool {
    doc.objects.values().any(|obj| {
        let ObjectType::Field(f) = obj else {
            return false;
        };
        if f.referenced_objects.contains(&attr_handle) {
            return true;
        }
        f.referenced_objects.contains(&ins_handle)
            && !tag_upper.is_empty()
            && f.code.to_ascii_uppercase().contains(tag_upper)
    })
}

fn validate_in_place_insert(doc: &CadDocument, h: Handle) -> Result<&EntityType, crate::CadError> {
    let entity = doc
        .get_entity(h)
        .ok_or_else(|| crate::CadError::invalid_args("unknown edit target"))?;
    super::transforms::unlocked_on_layout(doc, entity)
        .map_err(crate::CadError::invalid_args)?;
    let ins = cad_kernel::as_insert(entity)
        .ok_or_else(|| crate::CadError::invalid_args("attributes require INSERT"))?;
    if ins.is_minsert() {
        return Err(crate::CadError::invalid_args(
            "expected single INSERT, not MINSERT grid",
        ));
    }
    let block = resolve_insert_block(doc, ins)
        .ok_or_else(|| crate::CadError::invalid_args("missing block definition"))?;
    if block.is_model_space()
        || block.flags.is_external
        || crate::fidelity_ext::is_xref_block(block)
    {
        return Err(crate::CadError::invalid_args(
            "external reference INSERT attributes cannot be edited",
        ));
    }
    if ins
        .common
        .layer_handle
        .is_some_and(|lh| doc.recomposed_layer_handles().contains(&lh))
    {
        return Err(crate::CadError::invalid_args(
            "annotative scale-layer INSERT attributes are protected",
        ));
    }
    if let Some(xid) = ins.common.xdictionary_handle {
        let ObjectType::Dictionary(dict) = doc.objects.get(&xid).ok_or_else(|| {
            crate::CadError::invalid_args(format!("missing extension dictionary {xid}"))
        })?
        else {
            return Err(crate::CadError::invalid_args(format!(
                "invalid extension dictionary {xid}"
            )));
        };
        if dict.handle != xid
            || dict.owner != h
            || dict.entries.iter().any(|(k, _)| k == "AcDbContextDataManager")
        {
            return Err(crate::CadError::invalid_args(format!(
                "protected extension dictionary {xid}"
            )));
        }
    }
    Ok(entity)
}

fn check_editable_attrib(
    doc: &CadDocument,
    ins_handle: Handle,
    ins_owner: Handle,
    attr: &AttributeEntity,
    new_value: &str,
) -> Result<(), crate::CadError> {
    if attr.is_constant() {
        return Err(crate::CadError::invalid_args("constant attribute"));
    }
    let c = &attr.common;
    if attr.is_multiline
        || attr.embedded_mtext.is_some()
        || (c.owner_handle != ins_handle && c.owner_handle != ins_owner)
        || c.handle.is_null()
        || !c.reactors.is_empty()
        || doc.layers.get(&c.layer).is_none_or(|l| l.is_locked())
    {
        return Err(crate::CadError::invalid_args(
            "expected independent unlocked single-line attributes",
        ));
    }
    if let Some(xid) = c.xdictionary_handle {
        return Err(crate::CadError::invalid_args(format!(
            "protected extension dictionary {xid} on attribute {}",
            attr.tag
        )));
    }
    let tag_upper = attr.tag.to_ascii_uppercase();
    if new_value.contains("%<")
        || is_attrib_referenced_by_field(doc, ins_handle, c.handle, &tag_upper)
    {
        return Err(crate::CadError::invalid_args(format!(
            "attribute {} is bound to or contains a dynamic field",
            attr.tag
        )));
    }
    Ok(())
}

/// Update existing single-line `ATTRIB` text values in place without moving the `INSERT`
/// or altering dynamic block `AcDbBlockRepresentation` / `AcDbBlockRepETag` records.
pub(super) fn updated_in_place(
    doc: &CadDocument,
    h: Handle,
    values: Values,
) -> Result<EntityType, crate::CadError> {
    let mut values = checked(values).map_err(crate::CadError::invalid_args)?;
    let mut next = validate_in_place_insert(doc, h)?.clone();
    let ins = as_insert_mut(&mut next)
        .ok_or_else(|| crate::CadError::invalid_args("attributes require INSERT"))?;
    let ins_owner = ins.common.owner_handle;
    let mut seen = HashSet::new();
    let mut changed = false;
    let starts = template_starts(doc, ins, &values);
    for a in &mut ins.attributes {
        let tag = a.tag.to_uppercase();
        if !seen.insert(tag.clone()) {
            return Err(crate::CadError::invalid_args("ambiguous attribute tag"));
        }
        if let Some(value) = values.remove(&tag) {
            check_editable_attrib(doc, h, ins_owner, a, &value)?;
            if a.value != value {
                replace_value(doc, a, value, starts.get(&tag).copied());
                changed = true;
            }
        }
    }
    complete(values).map_err(crate::CadError::invalid_args)?;
    if !changed {
        return Err(crate::CadError::invalid_args(
            "set requires a changed attribute",
        ));
    }
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::writeback::near;
    use acadrust::entities::{HorizontalAlignment, VerticalAlignment};

    #[test]
    fn left_attribute_keeps_its_start_for_every_vertical_justification() {
        let doc = CadDocument::new();
        let mut a = AttributeEntity::simple("TAG", "AA");
        a.insertion_point = Vector3::new(0., -3., 0.);
        a.alignment_point = Vector3::ZERO;
        // Left anchors at the start of the text, so group 11 at the block origin
        // only carries the vertical offset and a new value cannot move group 10.
        for vertical in [
            VerticalAlignment::Baseline,
            VerticalAlignment::Bottom,
            VerticalAlignment::Middle,
            VerticalAlignment::Top,
        ] {
            a.set_alignment(HorizontalAlignment::Left, vertical);
            assert_eq!(anchor_fraction(&a), None, "{vertical:?}");
            assert_eq!(anchored_start(&doc, &a, "AA", "AAAAAAAA"), a.insertion_point);
        }
    }

    #[test]
    fn middle_attribute_shifts_by_half_the_advance_whatever_group_73_says() {
        let doc = CadDocument::new();
        for vertical in [VerticalAlignment::Baseline, VerticalAlignment::Top] {
            let mut a = AttributeEntity::simple("TAG", "AA");
            a.set_alignment(HorizontalAlignment::Middle, vertical);
            a.insertion_point = Vector3::new(-8., -2., 0.);
            a.alignment_point = Vector3::ZERO;
            assert_eq!(
                anchor_fraction(&a).map(|j| j.align_x),
                Some(0.5),
                "{vertical:?}"
            );
            replace_value(&doc, &mut a, "AAAA".into(), None);
            assert!(near(a.insertion_point, Vector3::new(-16., -2., 0.)), "{vertical:?}");
            assert_eq!(a.alignment_point, Vector3::ZERO);
        }
    }

    #[test]
    fn right_attribute_far_from_the_origin_keeps_full_precision() {
        let doc = CadDocument::new();
        let mut a = AttributeEntity::simple("TAG", "AA");
        a.horizontal_alignment = HorizontalAlignment::Right;
        a.insertion_point = Vector3::new(1e9 - 16., 1e9, 0.);
        a.alignment_point = Vector3::new(1e9, 1e9, 0.);
        replace_value(&doc, &mut a, "A".into(), None);
        assert!(near(a.insertion_point, Vector3::new(1e9 - 8., 1e9, 0.)));
        assert_eq!(a.alignment_point, Vector3::new(1e9, 1e9, 0.));
    }

    #[test]
    fn centered_attribute_rotates_along_the_text_baseline_only() {
        let doc = CadDocument::new();
        let mut a = AttributeEntity::simple("TAG", "AA");
        a.horizontal_alignment = HorizontalAlignment::Middle;
        a.rotation = std::f64::consts::FRAC_PI_2;
        a.insertion_point = Vector3::new(3., -8., 2.);
        a.alignment_point = Vector3::new(0., 0., 2.);
        replace_value(&doc, &mut a, "A".into(), None);
        assert!(near(a.insertion_point, Vector3::new(3., -4., 2.)));
        assert_eq!(a.alignment_point, Vector3::new(0., 0., 2.));
    }

    #[test]
    fn centered_attribute_without_a_measurable_default_uses_text_scale() {
        let doc = CadDocument::new();
        let mut a = AttributeEntity::simple("TAG", "");
        a.horizontal_alignment = HorizontalAlignment::Center;
        a.height = 4.;
        a.width_factor = 1.5;
        a.text_generation_flags = 2; // Backwards
        a.insertion_point = Vector3::new(0., -2., 0.);
        replace_value(&doc, &mut a, "标签".into(), None);
        assert_eq!(a.insertion_point, Vector3::new(6., -2., 0.));
        // Left anchors at group 10; Aligned and Fit rescale instead of moving it.
        for alignment in [
            HorizontalAlignment::Left,
            HorizontalAlignment::Aligned,
            HorizontalAlignment::Fit,
        ] {
            a.horizontal_alignment = alignment;
            assert_eq!(anchored_start(&doc, &a, &a.value, "X"), a.insertion_point);
        }
    }

    #[test]
    fn right_attribute_moves_its_start_by_the_whole_advance() {
        let doc = CadDocument::new();
        let mut a = AttributeEntity::simple("TAG", "AA");
        a.horizontal_alignment = HorizontalAlignment::Right;
        a.rotation = std::f64::consts::FRAC_PI_2;
        a.insertion_point = Vector3::new(3., -16., 2.);
        a.alignment_point = Vector3::new(0., 0., 2.);
        replace_value(&doc, &mut a, "A".into(), None);
        // The baseline runs along +Y; the perpendicular X offset of 3 stays.
        assert!(near(a.insertion_point, Vector3::new(3., -8., 2.)));
        assert_eq!(a.alignment_point, Vector3::new(0., 0., 2.));
        replace_value(&doc, &mut a, "AAAA".into(), None);
        assert!(near(a.insertion_point, Vector3::new(3., -32., 2.)));
    }

    #[test]
    fn right_attribute_without_a_measurable_default_uses_the_whole_text_scale() {
        let doc = CadDocument::new();
        let mut a = AttributeEntity::simple("TAG", "");
        a.horizontal_alignment = HorizontalAlignment::Right;
        a.height = 4.;
        a.width_factor = 1.5;
        a.text_generation_flags = 2; // Backwards
        a.insertion_point = Vector3::new(0., -2., 0.);
        replace_value(&doc, &mut a, "标签".into(), None);
        assert_eq!(a.insertion_point, Vector3::new(12., -2., 0.));
    }

    #[test]
    fn coincident_points_take_the_box_height_before_group_11_932() {
        let doc = CadDocument::new();
        let anchor = Vector3::new(10., 20., 0.);
        // Middle (72 = 4) centres the box both ways, whatever group 73 says.
        // Two CJK glyphs advance two text heights: 4 units before group 11.
        let cases = [
            (HorizontalAlignment::Middle, VerticalAlignment::Baseline, 0, [6., 18.]),
            (HorizontalAlignment::Center, VerticalAlignment::Baseline, 0, [6., 20.]),
            (HorizontalAlignment::Center, VerticalAlignment::Top, 0, [6., 16.]),
            (HorizontalAlignment::Right, VerticalAlignment::Middle, 0, [2., 18.]),
            // Upside down (flag 4) hangs the box below group 11.
            (HorizontalAlignment::Center, VerticalAlignment::Top, 4, [6., 24.]),
            // Backwards (flag 2) puts the advance after group 11.
            (HorizontalAlignment::Right, VerticalAlignment::Baseline, 2, [18., 20.]),
        ];
        for (h, v, flags, [x, y]) in cases {
            for old in ["AA", ""] {
                let mut a = AttributeEntity::simple("TAG", old);
                a.set_alignment(h, v);
                a.height = 4.;
                a.text_generation_flags = flags;
                a.insertion_point = anchor;
                a.alignment_point = anchor;
                replace_value(&doc, &mut a, "标签".into(), None);
                assert_eq!(a.insertion_point, Vector3::new(x, y, 0.), "{h:?} {v:?} {old:?}");
                assert_eq!(a.alignment_point, anchor);
            }
        }
        // Left keeps its start at every height, even with both groups stored.
        for v in [VerticalAlignment::Middle, VerticalAlignment::Top] {
            let mut a = AttributeEntity::simple("TAG", "AA");
            a.set_alignment(HorizontalAlignment::Left, v);
            a.insertion_point = anchor;
            a.alignment_point = anchor;
            assert_eq!(anchored_start(&doc, &a, "AA", "标签"), anchor, "{v:?}");
        }
    }

    #[test]
    fn rotated_coincident_points_rise_across_the_baseline_932() {
        let doc = CadDocument::new();
        let mut a = AttributeEntity::simple("TAG", "");
        a.set_alignment(HorizontalAlignment::Middle, VerticalAlignment::Baseline);
        a.height = 4.;
        a.rotation = std::f64::consts::FRAC_PI_2;
        a.insertion_point = Vector3::new(10., 20., 0.);
        a.alignment_point = a.insertion_point;
        replace_value(&doc, &mut a, "标签".into(), None);
        // The baseline runs along +Y and the text's up along -X.
        assert!(near(a.insertion_point, Vector3::new(12., 16., 0.)), "{:?}", a.insertion_point);
    }

    #[test]
    fn anchored_start_keeps_group_10_for_unchanged_multiline_or_overflowing_values() {
        let doc = CadDocument::new();
        let mut a = AttributeEntity::simple("TAG", "AA");
        a.horizontal_alignment = HorizontalAlignment::Right;
        a.insertion_point = Vector3::new(-16., 0., 0.);
        assert_eq!(anchored_start(&doc, &a, "AA", "AA"), a.insertion_point);
        a.insertion_point = Vector3::new(-f64::MAX, 0., 0.);
        a.alignment_point = Vector3::new(f64::MAX, 0., 0.);
        assert_eq!(anchored_start(&doc, &a, "AA", "A"), a.insertion_point);
        a.insertion_point = Vector3::new(-16., 0., 0.);
        a.alignment_point = Vector3::ZERO;
        a.is_multiline = true;
        assert_eq!(anchored_start(&doc, &a, "AA", "A"), a.insertion_point);
    }

    #[test]
    fn start_fallback_uses_group_41_outside_the_preview_range_932() {
        // Coincident points and empty defaults scale the box by group 41 itself.
        // AutoCAD regenerates with any positive width factor, so the preview's
        // [0.30, 2.0] display clamp and its 0.1 floor must not move a stored start.
        let doc = CadDocument::new();
        let anchor = Vector3::new(10., 20., 0.);
        // 0.5 sits inside the preview range as a control; the others fall outside it.
        for wf in [0.0625, 0.125, 0.25, 0.5, 3., 100.] {
            // Two CJK glyphs advance two text heights: 8 units at width factor 1.
            let advance = 8. * wf;
            for (h, v, x, y) in [
                (HorizontalAlignment::Right, VerticalAlignment::Baseline, 10. - advance, 20.),
                (HorizontalAlignment::Middle, VerticalAlignment::Baseline, 10. - advance / 2., 18.),
            ] {
                for old in ["AA", ""] {
                    let mut a = AttributeEntity::simple("TAG", old);
                    a.set_alignment(h, v);
                    a.height = 4.;
                    a.width_factor = wf;
                    a.insertion_point = anchor;
                    a.alignment_point = anchor;
                    replace_value(&doc, &mut a, "标签".into(), None);
                    let expected = Vector3::new(x, y, 0.);
                    assert_eq!(a.insertion_point, expected, "{wf} {h:?} {old:?}");
                    assert_eq!(a.alignment_point, anchor);
                }
            }
            // An empty default with its start cached below group 11 keeps that rise.
            let mut a = AttributeEntity::simple("TAG", "");
            a.horizontal_alignment = HorizontalAlignment::Center;
            a.height = 4.;
            a.width_factor = wf;
            a.insertion_point = Vector3::new(0., -2., 0.);
            replace_value(&doc, &mut a, "标签".into(), None);
            assert_eq!(a.insertion_point, Vector3::new(-advance / 2., -2., 0.), "{wf}");
        }
    }

    #[test]
    fn start_fallback_reads_the_style_only_for_an_unusable_group_41_932() {
        let mut doc = CadDocument::new();
        let style = doc.text_styles.get_mut("Standard").expect("default text style");
        style.width_factor = 0.125;
        style.height = 5.;
        let anchor = Vector3::new(10., 20., 0.);
        let start = |wf: f64, height: f64| {
            let mut a = AttributeEntity::simple("TAG", "");
            a.text_style = "Standard".into();
            a.horizontal_alignment = HorizontalAlignment::Right;
            a.height = height;
            a.width_factor = wf;
            a.insertion_point = anchor;
            a.alignment_point = anchor;
            replace_value(&doc, &mut a, "标签".into(), None);
            a.insertion_point
        };
        // An explicit group 41 wins, 1 included: AutoCAD copied the STYLE's factor
        // into it when the text was created and does not apply the STYLE again.
        assert_eq!(start(1., 4.), Vector3::new(2., 20., 0.));
        assert_eq!(start(3., 4.), Vector3::new(-14., 20., 0.));
        // A value no CAD writer accepts falls back to the STYLE's factor, and a
        // missing height to the STYLE's fixed height.
        for bad in [0., -2., f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(start(bad, 4.), Vector3::new(9., 20., 0.), "{bad}");
            assert_eq!(start(bad, 0.), Vector3::new(8.75, 20., 0.), "{bad}");
        }
    }
}
