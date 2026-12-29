#![cfg(feature = "cli")]
//! Check the persisted ATTRIB points, not a preview that places text from group 11 alone.
use acadrust::entities::{AttributeDefinition, HorizontalAlignment};
use acadrust::tables::BlockRecord;
use acadrust::{CadDocument, DwgReader, DwgWriter, DxfVersion, EntityType, Vector3};
use serde_json::{json, Value};
use std::path::Path;

#[path = "support/bounded_cli.rs"]
mod bounded_cli;
use bounded_cli::{hermetic_tempdir, path_str, run_json};

fn template(path: &Path) {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let mut block = BlockRecord::new("LABEL");
    block.handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).unwrap();
    // Two identical glyphs with a known total advance of 16 drawing units.
    // Repeating one glyph gives exact width ratios independent of installed fonts.
    for tag in ["CENTER", "LEFT", "RIGHT"] {
        let mut def = AttributeDefinition::simple(tag).with_height(10.);
        def.common.owner_handle = owner;
        def.default_value = "AA".into();
        def.insertion_point = Vector3::new(-8., -5., 0.);
        if tag == "CENTER" {
            def.center();
        }
        if tag == "RIGHT" {
            // Group 11 at the block origin ends the 16-unit default advance.
            def.horizontal_alignment = HorizontalAlignment::Right;
            def.insertion_point.x = -16.;
        }
        doc.add_entity(EntityType::AttributeDefinition(def)).unwrap();
    }
    DwgWriter::write_to_file(path, &doc).unwrap();
}

fn edit(src: &Path, dst: &Path, ops: Value) -> CadDocument {
    let tmp = src.parent().unwrap();
    let args = ["query", path_str(src), "--type", "INSERT", "--json"];
    let snapshot = run_json(&args, tmp, "snapshot")["snapshot_version"].clone();
    let spec = tmp.join("edit.json");
    let req = json!({"snapshot_version":snapshot,"operations":ops});
    std::fs::write(&spec, req.to_string()).unwrap();
    let args = [
        "annotate",
        path_str(src),
        "--edit",
        path_str(&spec),
        "-o",
        path_str(dst),
        "--json",
    ];
    let result = run_json(&args, tmp, "edit");
    assert_eq!(result["ok"], true, "{result}");
    DwgReader::from_file(dst).unwrap().read().unwrap()
}

#[test]
fn centered_attribute_start_follows_value_on_insert_and_set_932() {
    let dir = hermetic_tempdir();
    let src = dir.path().join("template.dwg");
    let out = dir.path().join("added.dwg");
    template(&src);
    let values = ["AA", "AAAA", "A", ""];
    let ops = values
        .iter()
        .enumerate()
        .map(|(i, value)| {
            json!({
                "op":"add", "type":"insert", "block":"LABEL", "at":[100, 20*i],
                "attributes":{"CENTER":value,"LEFT":value,"RIGHT":value}
            })
        })
        .collect::<Vec<_>>();
    let added = edit(&src, &out, json!(ops));
    let mut inserts = added
        .entities()
        .filter_map(cad_kernel::as_insert)
        .collect::<Vec<_>>();
    inserts.sort_by(|a, b| a.insert_point.y.total_cmp(&b.insert_point.y));
    assert_eq!(inserts.len(), values.len());
    for (ins, value) in inserts.iter().zip(values) {
        let y = ins.insert_point.y;
        let center = ins.attributes.iter().find(|a| a.tag == "CENTER").unwrap();
        assert_eq!(center.value, value);
        assert_eq!(center.horizontal_alignment, HorizontalAlignment::Center);
        assert_eq!(center.alignment_point, Vector3::new(100., y, 0.));
        let start = Vector3::new(100. - 4. * value.len() as f64, y - 5., 0.);
        assert_eq!(center.insertion_point, start, "{value:?}");
        let left = ins.attributes.iter().find(|a| a.tag == "LEFT").unwrap();
        assert_eq!(left.value, value);
        assert_eq!(left.insertion_point, Vector3::new(92., y - 5., 0.));
        assert_eq!(left.alignment_point, Vector3::ZERO);
        let right = ins.attributes.iter().find(|a| a.tag == "RIGHT").unwrap();
        assert_eq!(right.value, value);
        assert_eq!(right.horizontal_alignment, HorizontalAlignment::Right);
        assert_eq!(right.alignment_point, Vector3::new(100., y, 0.));
        let end = Vector3::new(100. - 8. * value.len() as f64, y - 5., 0.);
        assert_eq!(right.insertion_point, end, "{value:?}");
    }

    // Recreate a file written before the fix. Its third instance still has the
    // definition's start for "AA", even though it contains just "A".
    let handles = inserts.iter().map(|i| i.common.handle).collect::<Vec<_>>();
    let mut legacy = added;
    // The first instance was moved and laid out independently of the block.
    let first = legacy
        .get_entity_mut(handles[0])
        .and_then(cad_kernel::expander::as_insert_mut)
        .unwrap();
    let moved = first.attributes.iter_mut().find(|a| a.tag == "CENTER").unwrap();
    moved.insertion_point.x = 130.;
    moved.alignment_point.x = 140.;
    moved.common.raw_record = None;
    first.common.raw_record = None;
    let third = legacy
        .get_entity_mut(handles[2])
        .and_then(cad_kernel::expander::as_insert_mut)
        .unwrap();
    let center = third.attributes.iter_mut().find(|a| a.tag == "CENTER").unwrap();
    center.insertion_point.x = 92.;
    center.common.raw_record = None;
    third.common.raw_record = None;
    let src = dir.path().join("legacy.dwg");
    DwgWriter::write_to_file(&src, &legacy).unwrap();

    let set = handles
        .iter()
        .map(|h| {
            json!({
                "op":"set", "handle_hex":format!("{:X}",h.value()),
                "attributes":{"CENTER":"AAA","RIGHT":"AAA"}
            })
        })
        .collect::<Vec<_>>();
    let changed = edit(&src, &dir.path().join("changed.dwg"), json!(set));
    let moved = changed
        .get_entity(handles[0])
        .and_then(cad_kernel::as_insert)
        .unwrap();
    let center = moved.attributes.iter().find(|a| a.tag == "CENTER").unwrap();
    assert_eq!(center.alignment_point, Vector3::new(140., 0., 0.));
    assert_eq!(center.insertion_point, Vector3::new(125., -5., 0.));
    for h in &handles[1..] {
        let ins = changed.get_entity(*h).and_then(cad_kernel::as_insert).unwrap();
        let center = ins.attributes.iter().find(|a| a.tag == "CENTER").unwrap();
        assert_eq!(center.value, "AAA");
        assert_eq!(center.alignment_point, ins.insert_point);
        assert_eq!(
            center.insertion_point,
            Vector3::new(88., ins.insert_point.y - 5., 0.)
        );
    }
    // Every RIGHT start still matches the template for its own value, including
    // the cleared one, so each takes the template start for the new value.
    for h in &handles {
        let ins = changed.get_entity(*h).and_then(cad_kernel::as_insert).unwrap();
        let right = ins.attributes.iter().find(|a| a.tag == "RIGHT").unwrap();
        assert_eq!(right.value, "AAA");
        assert_eq!(right.alignment_point, ins.insert_point);
        assert_eq!(
            right.insertion_point,
            Vector3::new(76., ins.insert_point.y - 5., 0.)
        );
    }
}

#[test]
fn mirrored_rotated_insert_scales_the_local_start_once() {
    let dir = hermetic_tempdir();
    let src = dir.path().join("template.dwg");
    template(&src);
    let ops = json!([{
        "op":"add", "type":"insert", "block":"LABEL", "at":[10000000,10000000],
        "scale_x":-2, "scale_y":3, "rotation_deg":90, "attributes":{"CENTER":"A"}
    }]);
    let added = edit(&src, &dir.path().join("placed.dwg"), ops);
    let ins = added.entities().find_map(cad_kernel::as_insert).unwrap();
    let center = ins.attributes.iter().find(|a| a.tag == "CENTER").unwrap();
    assert_eq!(center.alignment_point, ins.insert_point);
    assert_eq!(center.insertion_point, Vector3::new(10_000_015., 10_000_008., 0.));
}

#[test]
fn start_stored_at_the_anchor_takes_the_box_before_it_932() {
    let dir = hermetic_tempdir();
    let src = dir.path().join("coincident.dwg");
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let mut block = BlockRecord::new("MID");
    block.handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).unwrap();
    // Writers such as ezdxf store a justified ATTDEF with group 10 = group 11.
    let mut def = AttributeDefinition::simple("TAG").with_height(10.);
    def.common.owner_handle = owner;
    def.default_value = "AA".into();
    def.horizontal_alignment = HorizontalAlignment::Middle;
    def.insertion_point = Vector3::ZERO;
    def.alignment_point = Vector3::ZERO;
    doc.add_entity(EntityType::AttributeDefinition(def)).unwrap();
    DwgWriter::write_to_file(&src, &doc).unwrap();
    // Four CJK glyphs advance four text heights. Middle (72 = 4) centres the
    // box on group 11 both ways, so the start sits 20 units back and 5 down.
    let ops = json!([{
        "op":"add", "type":"insert", "block":"MID", "at":[100, 0],
        "attributes":{"TAG":"标签标签"}
    }]);
    let added = edit(&src, &dir.path().join("placed.dwg"), ops);
    let ins = added.entities().find_map(cad_kernel::as_insert).unwrap();
    let attr = ins.attributes.iter().find(|a| a.tag == "TAG").unwrap();
    assert_eq!(attr.horizontal_alignment, HorizontalAlignment::Middle);
    assert_eq!(attr.alignment_point, Vector3::new(100., 0., 0.));
    assert_eq!(attr.insertion_point, Vector3::new(80., -5., 0.));
}

#[test]
fn coincident_start_keeps_a_width_factor_outside_the_preview_range_932() {
    let dir = hermetic_tempdir();
    let src = dir.path().join("scaled.dwg");
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let mut block = BlockRecord::new("SCALED");
    block.handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).unwrap();
    // AutoCAD regenerates with any positive group 41, while the preview clamps
    // its display width to [0.30, 2.0]. The persisted start follows group 41.
    let factors = [("NARROW", 0.0625), ("WIDE", 3.), ("HUGE", 100.)];
    for (tag, wf) in factors {
        let mut def = AttributeDefinition::simple(tag).with_height(10.);
        def.common.owner_handle = owner;
        def.default_value = "AA".into();
        def.horizontal_alignment = HorizontalAlignment::Middle;
        def.width_factor = wf;
        def.insertion_point = Vector3::ZERO;
        def.alignment_point = Vector3::ZERO;
        doc.add_entity(EntityType::AttributeDefinition(def)).unwrap();
    }
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let ops = json!([{
        "op":"add", "type":"insert", "block":"SCALED", "at":[100, 0],
        "attributes":{"NARROW":"标签标签","WIDE":"标签标签","HUGE":"标签标签"}
    }]);
    let added = edit(&src, &dir.path().join("placed.dwg"), ops);
    let ins = added.entities().find_map(cad_kernel::as_insert).unwrap();
    for (tag, wf) in factors {
        let attr = ins.attributes.iter().find(|a| a.tag == tag).unwrap();
        assert_eq!(attr.width_factor, wf, "{tag}");
        assert_eq!(attr.alignment_point, Vector3::new(100., 0., 0.), "{tag}");
        // Four CJK glyphs at height 10: half of 40 * wf before the Middle anchor.
        let start = Vector3::new(100. - 20. * wf, -5., 0.);
        assert_eq!(attr.insertion_point, start, "{tag}");
    }
}

#[test]
fn changing_glyphs_can_change_the_start_without_changing_the_length() {
    let dir = hermetic_tempdir();
    let src = dir.path().join("template.dwg");
    template(&src);
    let ops = json!([
        {"op":"add","type":"insert","block":"LABEL","at":[0,0],"attributes":{"CENTER":"ii"}},
        {"op":"add","type":"insert","block":"LABEL","at":[0,25],"attributes":{"CENTER":"WW"}}
    ]);
    let added = edit(&src, &dir.path().join("widths.dwg"), ops);
    let centered = |value: &str| {
        added
            .entities()
            .filter_map(cad_kernel::as_insert)
            .flat_map(|i| &i.attributes)
            .find(|a| a.value == value)
            .unwrap()
    };
    assert_eq!(centered("ii").alignment_point, Vector3::ZERO);
    assert!(centered("WW").insertion_point.x < -8.);
    assert!(centered("ii").insertion_point.x > -8.);
}
