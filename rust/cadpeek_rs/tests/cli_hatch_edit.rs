//! `set` on an existing HATCH: pattern, scale, angle, gradient and boundary (#818).
#![cfg(feature = "cli")]

use acadrust::entities::{BoundaryEdge, Hatch, HatchPatternType};
use acadrust::xdata::{ExtendedDataRecord, XDataValue};
use acadrust::{CadDocument, DwgReader, DwgWriter, DxfReader, DxfWriter, EntityType, Handle};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const FORMATS: [&str; 2] = ["dwg", "dxf"];

fn cli(args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CADPEEK_") || name.starts_with("MAIYULAO_") {
            cmd.env_remove(key);
        }
    }
    cmd.args(args).output().expect("run CLI")
}

fn ok(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("JSON output")
}

fn read(path: &Path) -> CadDocument {
    if path.extension().unwrap() == "dwg" {
        DwgReader::from_file(path).unwrap().read().unwrap()
    } else {
        DxfReader::from_file(path).unwrap().read().unwrap()
    }
}

fn write(doc: &CadDocument, path: &Path) {
    if path.extension().unwrap() == "dwg" {
        DwgWriter::write_to_file(path, doc).unwrap();
    } else {
        DxfWriter::new(doc).write_to_file(path).unwrap();
    }
}

fn hex(h: Handle) -> String {
    format!("{:X}", h.value())
}

fn create(dir: &Path, name: &str, ext: &str, entities: Value) -> PathBuf {
    let spec = dir.join("create.json");
    std::fs::write(
        &spec,
        json!({"units": "mm", "entities": entities}).to_string(),
    )
    .unwrap();
    let out = dir.join(format!("{name}.{ext}"));
    let args = [
        "annotate",
        "--create",
        spec.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ];
    ok(cli(&[&args[..], &["--json"]].concat()));
    out
}

fn square(min: f64, max: f64) -> Value {
    json!([[min, min], [max, min], [max, max], [min, max]])
}

fn hatch(fields: Value) -> Value {
    let mut item = json!({"op": "add", "type": "hatch", "layer": "0", "points": square(0., 1000.)});
    item.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    item.as_object_mut().unwrap().remove("op");
    item
}

fn run(src: &Path, name: &str, operations: Value) -> (PathBuf, Output) {
    let src_str = src.to_str().unwrap();
    let query = ok(cli(&["query", src_str, "--limit", "1", "--json"]));
    let request = json!({"snapshot_version": query["snapshot_version"], "operations": operations});
    let spec = src.with_file_name("edit.json");
    std::fs::write(&spec, request.to_string()).unwrap();
    let out = src
        .with_file_name(name)
        .with_extension(src.extension().unwrap());
    let args = ["annotate", src_str, "--edit", spec.to_str().unwrap(), "-o"];
    let result = cli(&[&args[..], &[out.to_str().unwrap(), "--json"]].concat());
    (out, result)
}

#[track_caller]
fn edit(src: &Path, name: &str, operations: Value) -> PathBuf {
    let (out, result) = run(src, name, operations);
    ok(result);
    out
}

#[track_caller]
fn refused(src: &Path, operations: Value, why: &str) {
    let (out, result) = run(src, "refused", operations);
    let said = String::from_utf8_lossy(&result.stdout).into_owned()
        + &String::from_utf8_lossy(&result.stderr);
    assert!(
        !result.status.success() && said.contains(why),
        "expected '{why}', got {said}"
    );
    assert!(!out.exists(), "a refused edit must not publish");
}

fn only_hatch(doc: &CadDocument) -> Hatch {
    let mut found = doc.entities().filter_map(|e| match e {
        EntityType::Hatch(h) => Some(h.as_ref().clone()),
        _ => None,
    });
    let hatch = found.next().expect("a hatch");
    assert!(found.next().is_none());
    hatch
}

fn set(h: &Hatch, fields: Value) -> Value {
    let mut op = json!({"op": "set", "handle_hex": hex(h.common.handle)});
    op.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    op
}

fn numbers(h: &Hatch) -> Vec<f64> {
    let mut out = vec![h.pattern_scale, h.pattern_angle];
    for l in &h.pattern.lines {
        out.extend([
            l.angle,
            l.base_point.x,
            l.base_point.y,
            l.offset.x,
            l.offset.y,
        ]);
        out.extend(&l.dash_lengths);
    }
    out
}

/// Same fill as `add` gives with these values.
#[track_caller]
fn assert_fill(edited: &Hatch, added: &Hatch, case: &str) {
    assert_eq!(edited.is_solid, added.is_solid, "{case}");
    assert_eq!(edited.pattern.name, added.pattern.name, "{case}");
    assert_eq!(edited.pattern_type, added.pattern_type, "{case}");
    assert_eq!(edited.is_double, added.is_double, "{case}");
    assert_eq!(
        edited.gradient_color.enabled, added.gradient_color.enabled,
        "{case}"
    );
    assert_eq!(
        edited.gradient_color.name, added.gradient_color.name,
        "{case}"
    );
    if !added.is_solid {
        let (a, b) = (numbers(edited), numbers(added));
        assert_eq!(a.len(), b.len(), "{case}");
        for (x, y) in a.iter().zip(&b) {
            assert!((x - y).abs() < 1e-6, "{case}: {a:?} != {b:?}");
        }
    }
}

fn added(dir: &Path, ext: &str, fields: Value) -> Hatch {
    let path = create(dir, "added", ext, json!([hatch(fields)]));
    let found = only_hatch(&read(&path));
    std::fs::remove_file(path).unwrap();
    found
}

#[test]
fn pattern_scale_and_angle_are_absolute_and_equal_a_new_hatch() {
    for ext in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let start =
            json!({"pattern": "ANSI31", "pattern_scale": 2, "pattern_angle": 30, "origin": [3, 5]});
        let src = create(dir.path(), "src", ext, json!([hatch(start)]));
        let h = only_hatch(&read(&src));
        let change = json!({"pattern_scale": 5, "pattern_angle": 75});
        let once = edit(&src, "once", json!([set(&h, change.clone())]));
        let twice = edit(&once, "twice", json!([set(&h, change.clone())]));
        let same_batch = edit(
            &src,
            "batch",
            json!([set(&h, change.clone()), set(&h, change)]),
        );
        let want = added(
            dir.path(),
            ext,
            json!({"pattern": "ANSI31", "pattern_scale": 5, "pattern_angle": 75, "origin": [3, 5]}),
        );
        for (name, path) in [("once", once), ("twice", twice), ("batch", same_batch)] {
            let got = only_hatch(&read(&path));
            assert_fill(&got, &want, &format!("{ext} {name}"));
            assert_eq!(
                got.stored_pattern_origin(),
                h.stored_pattern_origin(),
                "{ext} {name}"
            );
            assert_eq!(got.paths, h.paths, "{ext} {name}");
        }
        // A new name keeps the scale, angle and origin that are not given.
        let renamed = edit(
            &src,
            "renamed",
            json!([set(&h, json!({"pattern": "ANSI33"}))]),
        );
        let want = added(
            dir.path(),
            ext,
            json!({"pattern": "ANSI33", "pattern_scale": 2, "pattern_angle": 30, "origin": [3, 5]}),
        );
        assert_fill(&only_hatch(&read(&renamed)), &want, ext);
    }
}

#[test]
fn solid_gradient_and_file_only_patterns_change_both_ways() {
    let gradient = json!({"name": "LINEAR", "angle_deg": 30,
        "colors": [{"pos": 0, "rgb": [255, 0, 0]}, {"pos": 1, "rgb": [0, 0, 255]}]});
    let line = json!({"angle_deg": 0, "base": [1, 2], "offset": [0, 10], "dashes": [4, -2]});
    let mine = |scale: f64, angle: f64| json!({"pattern": "MINE", "pattern_lines": [line], "pattern_scale": scale, "pattern_angle": angle});
    let steps = [
        (
            json!({"pattern": "SOLID"}),
            json!({"pattern": "ANSI31", "pattern_scale": 3}),
        ),
        (
            json!({"pattern": "ANSI31", "pattern_scale": 3}),
            json!({"pattern": "SOLID"}),
        ),
        (json!({"pattern": "ANSI31"}), json!({"gradient": gradient})),
        (json!({"gradient": gradient}), json!({"pattern": "SOLID"})),
        (json!({"gradient": gradient}), json!({"pattern": "ANSI32"})),
        (json!({"pattern": "SOLID"}), mine(2., 90.)),
    ];
    for ext in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        for (from, to) in &steps {
            let case = format!("{ext} {from} -> {to}");
            let src = create(dir.path(), "src", ext, json!([hatch(from.clone())]));
            let h = only_hatch(&read(&src));
            let out = edit(&src, "out", json!([set(&h, to.clone())]));
            assert_fill(
                &only_hatch(&read(&out)),
                &added(dir.path(), ext, to.clone()),
                &case,
            );
            std::fs::remove_file(out).unwrap();
            std::fs::remove_file(src).unwrap();
        }
        // The library does not know MINE: only the stored lines can be scaled and turned.
        let src = create(dir.path(), "mine", ext, json!([hatch(mine(2., 90.))]));
        let h = only_hatch(&read(&src));
        assert_eq!(h.pattern_type, HatchPatternType::Predefined);
        let out = edit(
            &src,
            "scaled",
            json!([set(&h, json!({"pattern_scale": 4, "pattern_angle": 0}))]),
        );
        assert_fill(
            &only_hatch(&read(&out)),
            &added(dir.path(), ext, mine(4., 0.)),
            ext,
        );
    }
}

#[test]
fn only_the_fill_changes() {
    for ext in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let line = json!({"type": "line", "layer": "0", "from": [0, 0], "to": [1, 1]});
        let fill = hatch(json!({"pattern": "ANSI31", "color": 3, "lineweight": 50,
            "holes": [square(200., 300.)]}));
        let made = create(dir.path(), "made", ext, json!([fill, line]));
        let mut doc = read(&made);
        let mut app = acadrust::tables::AppId::new("OWNER");
        app.handle = doc.allocate_handle();
        doc.app_ids.add(app).unwrap();
        let id = only_hatch(&doc).common.handle;
        let mut record = ExtendedDataRecord::new("OWNER");
        record.add_value(XDataValue::Integer16(7));
        let common = doc.get_entity_mut(id).unwrap().common_mut();
        common.extended_data.add_record(record);
        common.raw_record = None;
        let src = dir.path().join(format!("src.{ext}"));
        write(&doc, &src);
        let (before, order) = (only_hatch(&read(&src)), model_order(&read(&src)));
        let out = edit(
            &src,
            "out",
            json!([set(&before, json!({"pattern": "ANSI37"}))]),
        );
        let after = only_hatch(&read(&out));
        assert_eq!(after.pattern.name, "ANSI37", "{ext}");
        let (a, b) = (&after.common, &before.common);
        assert_eq!(
            (a.handle, &a.layer, a.color, a.line_weight, &a.extended_data),
            (b.handle, &b.layer, b.color, b.line_weight, &b.extended_data),
            "{ext}"
        );
        assert_eq!(after.paths, before.paths, "{ext}");
        assert_eq!(after.style, before.style, "{ext}");
        assert_eq!(model_order(&read(&out)), order, "{ext}");
    }
}

fn model_order(doc: &CadDocument) -> Vec<Handle> {
    let block = doc.block_records.get("*Model_Space").unwrap();
    cad_kernel::sort_order::SortOrderIndex::build(doc)
        .ordered_handles(block.handle, &block.entity_handles)
}

#[test]
fn a_free_boundary_is_replaced() {
    for ext in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let src = create(
            dir.path(),
            "src",
            ext,
            json!([hatch(json!({"pattern": "ANSI31", "pattern_scale": 2}))]),
        );
        let h = only_hatch(&read(&src));
        let loops = json!({"points": square(0., 400.), "holes": [square(100., 200.)]});
        let out = edit(&src, "out", json!([set(&h, loops.clone())]));
        let got = only_hatch(&read(&out));
        let mut fields = loops;
        fields["pattern"] = json!("ANSI31");
        fields["pattern_scale"] = json!(2);
        let want = added(dir.path(), ext, fields);
        assert_eq!(got.paths, want.paths, "{ext}");
        assert_eq!(got.common.handle, h.common.handle);
        assert!(!got.is_associative);
        assert_fill(&got, &want, ext);
        let holes_alone = json!([set(&h, json!({"holes": [square(1., 2.)]}))]);
        refused(&src, holes_alone, "requires either points or edges");
    }
}

/// The message of a strict edit, which never detaches.
fn strict(src: &Path, operations: Value) -> String {
    let src_str = src.to_str().unwrap();
    let query = ok(cli(&["query", src_str, "--limit", "1", "--json"]));
    let request = json!({"snapshot_version": query["snapshot_version"], "operations": operations, "strict": true});
    let out = src
        .with_file_name("strict")
        .with_extension(src.extension().unwrap());
    let spec = src.with_file_name("strict.json");
    std::fs::write(&spec, request.to_string()).unwrap();
    let args = [
        "annotate",
        src_str,
        "--edit",
        spec.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ];
    let result = cli(&[&args[..], &["--json"]].concat());
    assert!(!result.status.success() && !out.exists());
    String::from_utf8_lossy(&result.stdout).into_owned() + &String::from_utf8_lossy(&result.stderr)
}

/// An outline with a linked hatch.
fn linked(dir: &Path, ext: &str) -> (PathBuf, Hatch, Handle) {
    let outline =
        json!({"type": "polyline", "layer": "0", "closed": true, "points": square(0., 100.)});
    let src = create(dir, "outline", ext, json!([outline]));
    let doc = read(&src);
    let ring = doc
        .entities()
        .find_map(|e| matches!(e, EntityType::LwPolyline(_)).then_some(e.common().handle))
        .unwrap();
    let fill = json!({"op": "add", "type": "hatch", "layer": "0", "associative": true,
        "pattern": "ANSI31", "refs": [hex(ring)]});
    let src = edit(&src, "linked", json!([fill]));
    let h = only_hatch(&read(&src));
    (src, h, ring)
}

fn move_op(ring: Handle, fields: Value) -> Value {
    let mut op = json!({"handle_hex": hex(ring), "etype": "LWPOLYLINE"});
    op.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    op
}

#[test]
fn a_linked_hatch_keeps_its_links_and_refuses_a_new_boundary() {
    for ext in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let (src, h, ring) = linked(dir.path(), ext);
        // A new boundary: strict refuses; the default detaches both ways and says so.
        let points = json!([set(&h, json!({"points": square(0., 50.)}))]);
        assert!(
            strict(&src, points.clone()).contains("boundary of an associative HATCH"),
            "{ext}"
        );
        let (out, result) = run(&src, "detached", points);
        assert!(ok(result)["degraded_reasons"]
            .to_string()
            .contains("association_detached_fallback(1)"));
        let doc = read(&out);
        let loose = only_hatch(&doc);
        assert!(!loose.is_associative && loose.paths.iter().all(|p| p.boundary_handles.is_empty()));
        assert!(
            doc.get_entity(ring).unwrap().common().reactors.is_empty(),
            "{ext}: false link"
        );
        let change = set(&h, json!({"pattern": "ANSI37", "pattern_scale": 3}));
        let shift = move_op(ring, json!({"op": "move", "delta": [50, 0]}));
        // The outline moves before or after the pattern edit: the same result.
        let a = edit(&src, "a", json!([change, shift]));
        let b = edit(&src, "b", json!([shift, change]));
        let alone = edit(&src, "alone", json!([shift]));
        let (a, b, alone) = (
            only_hatch(&read(&a)),
            only_hatch(&read(&b)),
            only_hatch(&read(&alone)),
        );
        for got in [&a, &b] {
            assert!(got.is_associative, "{ext}");
            assert_eq!(got.paths, alone.paths, "{ext}");
            assert_eq!(got.paths[0].boundary_handles, [ring], "{ext}");
            assert_eq!(
                (got.pattern.name.as_str(), got.pattern_scale),
                ("ANSI37", 3.),
                "{ext}"
            );
        }
        assert_eq!(numbers(&a).len(), numbers(&b).len());
        let out = edit(&src, "restyled", json!([change]));
        let doc = read(&out);
        assert_eq!(
            doc.get_entity(ring).unwrap().common().reactors,
            [h.common.handle],
            "{ext}"
        );
        assert_eq!(only_hatch(&doc).paths, h.paths, "{ext}");

        let turn = move_op(
            ring,
            json!({"op": "rotate", "center": [0, 0], "angle_deg": 30}),
        );
        let angle = set(&h, json!({"pattern_angle": 45}));
        // As in AutoCAD: set then turn turns the new angle, turn then set ends at the value.
        for (name, ops, degrees) in [
            ("set_turn", json!([angle, turn]), 75.),
            ("turn_set", json!([turn, angle]), 45.),
        ] {
            let got = only_hatch(&read(&edit(&src, name, ops)));
            assert!(got.is_associative, "{ext} {name}");
            assert!(
                (got.pattern_angle.to_degrees() - degrees).abs() < 1e-6,
                "{ext} {name}: {}",
                got.pattern_angle.to_degrees()
            );
        }
        let grow = move_op(ring, json!({"op": "scale", "center": [0, 0], "factor": 2}));
        let got = only_hatch(&read(&edit(
            &src,
            "grow_set",
            json!([grow, set(&h, json!({"pattern_scale": 3}))]),
        )));
        assert!(
            (got.pattern_scale - 3.).abs() < 1e-9 && got.is_associative,
            "{ext}"
        );
    }
}

#[test]
fn a_hatch_added_and_edited_in_one_batch_follows_its_outline() {
    for ext in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let outline =
            json!({"type": "polyline", "layer": "0", "closed": true, "points": square(0., 100.)});
        let src = create(dir.path(), "src", ext, json!([outline]));
        let ring = read(&src).entities().next().unwrap().common().handle;
        let ops = json!([
            {"op": "add", "id": "fill", "type": "hatch", "layer": "0", "associative": true,
             "pattern": "ANSI31", "refs": [hex(ring)]},
            {"op": "set", "ref": "fill", "pattern": "ANSI37"},
            move_op(ring, json!({"op": "move", "delta": [50, 0]})),
        ]);
        let got = only_hatch(&read(&edit(&src, "out", ops)));
        assert_eq!(got.pattern.name, "ANSI37", "{ext}");
        assert!(got.is_associative);
    }
}

#[test]
fn bad_requests_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let line = json!({"type": "line", "layer": "0", "from": [0, 0], "to": [1, 1]});
    let fill = hatch(json!({"pattern": "ANSI31"}));
    let src = create(dir.path(), "src", "dwg", json!([fill, line]));
    let doc = read(&src);
    let h = only_hatch(&doc);
    let other = doc
        .entities()
        .find_map(|e| matches!(e, EntityType::Line(_)).then_some(e.common().handle))
        .unwrap();
    for (fields, why) in [
        (json!({"pattern": "NOPE"}), "unknown hatch pattern"),
        (json!({"pattern_scale": 0}), "pattern_scale"),
        (json!({"pattern_scale": -2}), "pattern_scale"),
        (json!({"pattern_scale": null}), "must not be null"),
        (json!({"pattern_angle": null}), "must not be null"),
        (
            json!({"pattern": "SOLID", "pattern_scale": 2}),
            "no pattern_scale",
        ),
        (json!({"pattern": "ANSI31", "scale": 2}), "unknown field"),
        (json!({"pattern": "ANSI31", "value": "x"}), "unknown field"),
        (json!({"pattern_lines": []}), "1..1024 lines"),
    ] {
        refused(&src, json!([set(&h, fields)]), why);
    }
    refused(
        &src,
        json!([{"op": "set", "handle_hex": hex(other), "pattern": "SOLID"}]),
        "require a HATCH",
    );

    let mut locked = read(&src);
    locked.layers.get_mut("0").unwrap().lock();
    let locked_path = dir.path().join("locked.dwg");
    write(&locked, &locked_path);
    refused(
        &locked_path,
        json!([set(&h, json!({"pattern": "ANSI37"}))]),
        "locked or missing layer",
    );

    let solid = create(
        dir.path(),
        "solid",
        "dwg",
        json!([hatch(json!({"pattern": "SOLID"}))]),
    );
    let s = only_hatch(&read(&solid));
    refused(
        &solid,
        json!([set(&s, json!({"pattern_angle": 45}))]),
        "pass pattern too",
    );
}

#[test]
fn the_script_engine_offers_the_same_edit() {
    let dir = tempfile::tempdir().unwrap();
    let src = create(
        dir.path(),
        "src",
        "dwg",
        json!([hatch(json!({"pattern": "SOLID"}))]),
    );
    let h = only_hatch(&read(&src));
    let code = format!(
        "const tx = cad.open('src.dwg').beginEdit(); tx.set('{}', {{ pattern: 'ANSI31', pattern_scale: 4 }}); tx.commit('out.dwg');",
        hex(h.common.handle)
    );
    let root = dir.path().to_str().unwrap();
    let result = cli(&["eval", "--workspace", root, "--code", &code]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
    let got = only_hatch(&read(&dir.path().join("out.dwg")));
    assert_eq!(
        (got.pattern.name.as_str(), got.pattern_scale),
        ("ANSI31", 4.)
    );
}

#[test]
fn an_empty_edit_and_an_annotative_hatch_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let src = create(
        dir.path(),
        "src",
        "dwg",
        json!([hatch(json!({"pattern": "ANSI31"}))]),
    );
    let mut doc = read(&src);
    let h = only_hatch(&doc);
    refused(&src, json!([set(&h, json!({}))]), "set requires a change");
    let mut record = ExtendedDataRecord::new("AcadAnnotative");
    record.add_value(XDataValue::Integer16(1));
    let common = doc.get_entity_mut(h.common.handle).unwrap().common_mut();
    common.extended_data.add_record(record);
    common.raw_record = None;
    let marked = dir.path().join("annotative.dwg");
    write(&doc, &marked);
    refused(
        &marked,
        json!([set(&h, json!({"pattern_scale": 2}))]),
        "annotative HATCH",
    );
}

#[test]
fn leaving_a_gradient_drops_its_down_save_colours() {
    let gradient = json!({"name": "LINEAR",
        "colors": [{"pos": 0, "aci": 1}, {"pos": 1, "aci": 5}]});
    for ext in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let src = create(
            dir.path(),
            "made",
            ext,
            json!([hatch(json!({"gradient": gradient}))]),
        );
        let mut doc = read(&src);
        let h = only_hatch(&doc);
        for name in ["GradientColor1ACI", "GradientColor2ACI"] {
            let mut app = acadrust::tables::AppId::new(name);
            app.handle = doc.allocate_handle();
            doc.app_ids.add(app).unwrap();
            let mut record = ExtendedDataRecord::new(name);
            record.add_value(XDataValue::Integer16(1));
            let common = doc.get_entity_mut(h.common.handle).unwrap().common_mut();
            common.extended_data.add_record(record);
            common.raw_record = None;
        }
        let src = dir.path().join(format!("src.{ext}"));
        write(&doc, &src);
        let got = only_hatch(&read(&edit(
            &src,
            "out",
            json!([set(&h, json!({"pattern": "SOLID"}))]),
        )));
        assert!(
            got.is_solid && !got.gradient_color.enabled,
            "{ext}: still a gradient"
        );
        let left = &got.common.extended_data;
        assert!(
            left.get_record("GradientColor1ACI").is_none(),
            "{ext}: {left:?}"
        );
    }
}

#[test]
fn a_new_pattern_stays_when_a_hole_of_the_hatch_moves_in_the_same_batch() {
    for ext in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let ring = |min: f64, max: f64| json!({"type": "polyline", "layer": "0", "closed": true, "points": square(min, max)});
        let src = create(
            dir.path(),
            "rings",
            ext,
            json!([ring(0., 100.), ring(20., 40.)]),
        );
        let mut rings: Vec<Handle> = read(&src).entities().map(|e| e.common().handle).collect();
        rings.sort();
        let fill = json!({"op": "add", "type": "hatch", "layer": "0", "associative": true,
            "pattern": "ANSI31", "refs": [hex(rings[0])], "hole_refs": [hex(rings[1])]});
        let src = edit(&src, "linked", json!([fill]));
        let h = only_hatch(&read(&src));
        let change = set(&h, json!({"pattern": "ANSI37", "pattern_scale": 2}));
        let shift = move_op(rings[1], json!({"op": "move", "delta": [10, 0]}));
        for (name, ops) in [("a", json!([change, shift])), ("b", json!([shift, change]))] {
            let got = only_hatch(&read(&edit(&src, name, ops)));
            assert!(got.is_associative, "{ext} {name}");
            assert_eq!(
                (got.pattern.name.as_str(), got.pattern_scale),
                ("ANSI37", 2.),
                "{ext} {name}"
            );
            assert_ne!(got.paths, h.paths, "{ext} {name}: the hole moved");
        }
    }
}

/// Drawing with `count` separate linked hatches, each with a square outline and a square hole.
/// Returns the path and, per hatch, its handle, outline and hole.
fn ringed(dir: &Path, ext: &str, count: usize) -> (PathBuf, Vec<[Handle; 3]>) {
    let ring = |x: f64, min: f64, max: f64| {
        json!({"type": "polyline", "layer": "0", "closed": true,
            "points": [[x + min, min], [x + max, min], [x + max, max], [x + min, max]]})
    };
    let rings: Vec<Value> = (0..count)
        .flat_map(|i| {
            [
                ring(i as f64 * 200., 0., 100.),
                ring(i as f64 * 200., 30., 60.),
            ]
        })
        .collect();
    let src = create(dir, "rings", ext, json!(rings));
    let mut handles: Vec<Handle> = read(&src).entities().map(|e| e.common().handle).collect();
    handles.sort();
    let fills: Vec<Value> = handles
        .chunks(2)
        .map(|r| {
            json!({"op": "add", "type": "hatch", "layer": "0", "associative": true,
                "pattern": "ANSI31", "refs": [hex(r[0])], "hole_refs": [hex(r[1])]})
        })
        .collect();
    let src = edit(&src, "linked", json!(fills));
    let doc = read(&src);
    let found = handles
        .chunks(2)
        .map(|r| {
            let fill = doc.entities().find(
                |e| matches!(e, EntityType::Hatch(h) if h.paths[0].boundary_handles == [r[0]]),
            );
            [fill.unwrap().common().handle, r[0], r[1]]
        })
        .collect();
    (src, found)
}

fn hatch_at(doc: &CadDocument, id: Handle) -> Hatch {
    let Some(EntityType::Hatch(h)) = doc.get_entity(id) else {
        panic!("hatch {id} lost")
    };
    h.as_ref().clone()
}

#[test]
fn values_are_corrected_only_when_the_hatch_follows() {
    for ext in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let (src, found) = ringed(dir.path(), ext, 1);
        let [id, outer, hole] = found[0];
        let values =
            json!({"op": "set", "handle_hex": hex(id), "pattern_angle": 45, "pattern_scale": 3});
        let turn = |h| {
            move_op(
                h,
                json!({"op": "rotate", "center": [45, 45], "angle_deg": 10}),
            )
        };
        let grow = |h| move_op(h, json!({"op": "scale", "center": [45, 45], "factor": 0.5}));
        for (name, ops, angle, scale) in [
            ("hole_turned", json!([turn(hole), values]), 45., 3.),
            ("hole_scaled", json!([grow(hole), values]), 45., 3.),
            (
                "both_turned",
                json!([turn(outer), turn(hole), values]),
                45.,
                3.,
            ),
            (
                "set_between",
                json!([turn(outer), values, turn(hole)]),
                45.,
                3.,
            ),
            ("hole_after", json!([values, turn(hole)]), 45., 3.),
            (
                "both_scaled",
                json!([grow(outer), grow(hole), values]),
                45.,
                3.,
            ),
        ] {
            let got = hatch_at(&read(&edit(&src, name, ops)), id);
            let seen = (got.pattern_angle.to_degrees(), got.pattern_scale);
            assert!(
                (seen.0 - angle).abs() < 1e-6 && (seen.1 - scale).abs() < 1e-9,
                "{ext} {name}: {seen:?}"
            );
            assert!(got.is_associative, "{ext} {name}");
        }
    }
}

#[test]
fn an_operation_that_needs_a_detach_does_not_detach_a_restyled_hatch() {
    for ext in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let (src, found) = ringed(dir.path(), ext, 2);
        let [[a, ..], [b, ..]] = found[..] else {
            panic!("two hatches")
        };
        let points = json!({"op": "set", "handle_hex": hex(b), "points": square(0., 50.)});
        let alone = json!({"op": "move", "handle_hex": hex(b), "etype": "HATCH", "delta": [5, 0]});
        for (name, ops) in [
            (
                "color",
                json!([{"op": "set", "handle_hex": hex(a), "color": 1}, alone]),
            ),
            (
                "fill",
                json!([{"op": "set", "handle_hex": hex(a), "pattern": "ANSI37"}, points]),
            ),
        ] {
            let (out, result) = run(&src, name, ops);
            let report = ok(result)["degraded_reasons"].to_string();
            assert!(
                report.contains("association_detached_fallback(1)"),
                "{ext} {name}: {report}"
            );
            let doc = read(&out);
            assert!(
                hatch_at(&doc, a).is_associative,
                "{ext} {name}: detached too"
            );
            assert!(!hatch_at(&doc, b).is_associative, "{ext} {name}");
        }
    }
}

#[test]
fn a_linked_hatch_added_in_the_batch_takes_no_new_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let outline =
        json!({"type": "polyline", "layer": "0", "closed": true, "points": square(0., 100.)});
    let src = create(dir.path(), "src", "dwg", json!([outline]));
    let ring = read(&src).entities().next().unwrap().common().handle;
    let ops = json!([
        {"op": "add", "id": "fill", "type": "hatch", "layer": "0", "associative": true,
         "refs": [hex(ring)]},
        {"op": "set", "ref": "fill", "points": square(0., 50.)},
    ]);
    refused(&src, ops, "added in this edit cannot take a new boundary");
}

/// A hatch of the drawing, changed by hand, saved as `name`.
fn altered(src: &Path, name: &str, change: impl Fn(&mut Hatch)) -> PathBuf {
    let mut doc = read(src);
    let id = only_hatch(&doc).common.handle;
    let Some(EntityType::Hatch(h)) = doc.get_entity_mut(id) else {
        panic!("hatch lost")
    };
    change(h);
    h.common.raw_record = None;
    let out = src
        .with_file_name(name)
        .with_extension(src.extension().unwrap());
    write(&doc, &out);
    out
}

#[test]
fn double_stays_with_a_new_line_pattern() {
    for ext in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let start = json!({"pattern": "ANSI31", "double": true});
        let src = create(dir.path(), "src", ext, json!([hatch(start)]));
        let h = only_hatch(&read(&src));
        let got = only_hatch(&read(&edit(
            &src,
            "out",
            json!([set(&h, json!({"pattern": "ANSI37"}))]),
        )));
        let want = added(
            dir.path(),
            ext,
            json!({"pattern": "ANSI37", "double": true}),
        );
        assert_fill(&got, &want, ext);
    }
}

#[test]
fn the_report_shows_a_gradient_or_line_change() {
    let gradient = |angle: f64| {
        json!({"name": "LINEAR", "angle_deg": angle,
            "colors": [{"pos": 0, "aci": 1}, {"pos": 1, "aci": 5}]})
    };
    let lines = |gap: f64| json!([{"angle_deg": 0, "offset": [0, gap]}]);
    for (from, to) in [
        (
            json!({"gradient": gradient(0.)}),
            json!({"gradient": gradient(90.)}),
        ),
        (
            json!({"pattern_lines": lines(5.)}),
            json!({"pattern_lines": lines(7.)}),
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let src = create(dir.path(), "src", "dwg", json!([hatch(from)]));
        let h = only_hatch(&read(&src));
        let (_, result) = run(&src, "out", json!([set(&h, to.clone())]));
        let report = ok(result);
        let query = ok(cli(&[
            "query",
            src.to_str().unwrap(),
            "--limit",
            "1",
            "--json",
        ]));
        let request = json!({"snapshot_version": query["snapshot_version"],
            "operations": [set(&h, to.clone())], "strict": true});
        let spec = src.with_file_name("facts.json");
        std::fs::write(&spec, request.to_string()).unwrap();
        let out = src.with_file_name("facts.dwg");
        let args = [
            "annotate",
            src.to_str().unwrap(),
            "--edit",
            spec.to_str().unwrap(),
            "-o",
        ];
        let strict = ok(cli(
            &[&args[..], &[out.to_str().unwrap(), "--json"]].concat()
        ));
        let row = &strict["impact"]["details"][0];
        assert_ne!(row["before"], row["after"], "{to}: {report}");
    }
}

#[test]
fn an_unusable_stored_scale_is_not_taken_over() {
    for ext in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let src = create(
            dir.path(),
            "made",
            ext,
            json!([hatch(json!({"pattern": "ANSI31"}))]),
        );
        let src = altered(&src, "src", |h| h.pattern_scale = 0.);
        let h = only_hatch(&read(&src));
        assert_eq!(h.pattern_scale, 0., "{ext}: fixture");
        let got = only_hatch(&read(&edit(
            &src,
            "out",
            json!([set(&h, json!({"pattern": "ANSI37"}))]),
        )));
        assert_fill(
            &got,
            &added(dir.path(), ext, json!({"pattern": "ANSI37"})),
            ext,
        );
    }
}

#[test]
fn expected_old_is_refused_with_a_reason() {
    let dir = tempfile::tempdir().unwrap();
    let src = create(
        dir.path(),
        "src",
        "dwg",
        json!([hatch(json!({"pattern": "ANSI31"}))]),
    );
    let h = only_hatch(&read(&src));
    let op = set(
        &h,
        json!({"pattern": "ANSI37", "expected_old": {"value": "x"}}),
    );
    refused(&src, json!([op]), "no expected_old");
}

#[test]
fn a_mirrored_hatch_is_edited_as_seen_or_refused() {
    for ext in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let src = create(
            dir.path(),
            "made",
            ext,
            json!([hatch(json!({"pattern": "ANSI31"}))]),
        );
        // Mirrored across the X axis: the lines turn, the authored angle stays.
        let src = altered(&src, "src", |h| {
            for l in &mut h.pattern.lines {
                l.angle = -l.angle;
                l.base_point.y = -l.base_point.y;
                l.offset.y = -l.offset.y;
            }
        });
        let h = only_hatch(&read(&src));
        for fields in [json!({"pattern_angle": 30}), json!({"pattern": "ANSI37"})] {
            refused(
                &src,
                json!([set(&h, fields)]),
                "pass pattern and pattern_angle",
            );
        }
        let both = json!({"pattern": "ANSI31", "pattern_angle": 30});
        let got = only_hatch(&read(&edit(&src, "both", json!([set(&h, both.clone())]))));
        assert_fill(&got, &added(dir.path(), ext, both), ext);
        let got = only_hatch(&read(&edit(
            &src,
            "scaled",
            json!([set(&h, json!({"pattern_scale": 2}))]),
        )));
        assert!(
            (got.pattern.lines[0].angle - h.pattern.lines[0].angle).abs() < 1e-9,
            "{ext}"
        );
        assert_eq!(got.pattern_scale, 2., "{ext}");
        let solid = edit(&src, "solid", json!([set(&h, json!({"pattern": "SOLID"}))]));
        assert!(only_hatch(&read(&solid)).is_solid, "{ext}");
    }
}

#[test]
fn a_flipped_normal_allows_only_a_scale_change() {
    for ext in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let src = create(
            dir.path(),
            "made",
            ext,
            json!([hatch(json!({"pattern": "ANSI31"}))]),
        );
        let src = altered(&src, "src", |h| {
            h.normal = acadrust::Vector3::new(0., 0., -1.)
        });
        let h = only_hatch(&read(&src));
        assert_eq!(h.normal.z, -1., "{ext}: fixture");
        for fields in [json!({"pattern_angle": 30}), json!({"pattern": "ANSI37"})] {
            refused(&src, json!([set(&h, fields)]), "mirrored");
        }
        let got = only_hatch(&read(&edit(
            &src,
            "scaled",
            json!([set(&h, json!({"pattern_scale": 2}))]),
        )));
        assert_eq!((got.pattern_scale, got.normal.z), (2., -1.), "{ext}");
        let solid = edit(&src, "solid", json!([set(&h, json!({"pattern": "SOLID"}))]));
        assert!(only_hatch(&read(&solid)).is_solid, "{ext}");
    }
}

#[test]
fn an_angle_stored_another_way_round_is_already_the_angle_asked_for() {
    use std::f64::consts::{FRAC_PI_2, TAU};
    for ext in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let start = json!({"pattern": "ANSI31", "pattern_scale": 2, "pattern_angle": 270});
        let made = create(dir.path(), "made", ext, json!([hatch(start)]));
        // Another writer stores the same direction as -90 degrees.
        let src = altered(&made, "src", |h| h.pattern_angle = -FRAC_PI_2);
        let h = only_hatch(&read(&src));
        assert!((h.pattern_angle + FRAC_PI_2).abs() < 1e-12, "{ext}: fixture");
        for (i, degrees) in [270., -90., 630., 270. - 1e-9].into_iter().enumerate() {
            let out = edit(
                &src,
                &format!("same{i}"),
                json!([set(&h, json!({"pattern_angle": degrees}))]),
            );
            // Before, the lines turned a full circle and came back with other last digits.
            assert_eq!(numbers(&only_hatch(&read(&out))), numbers(&h), "{ext} {degrees}");
        }
        // A real turn still turns: from the stored -90 to 0 is a quarter turn.
        let got = only_hatch(&read(&edit(
            &src,
            "turned",
            json!([set(&h, json!({"pattern_angle": 0}))]),
        )));
        let want = added(
            dir.path(),
            ext,
            json!({"pattern": "ANSI31", "pattern_scale": 2, "pattern_angle": 0}),
        );
        assert!(got.pattern_angle.abs() < 1e-9, "{ext}: {}", got.pattern_angle);
        assert_eq!(got.pattern.lines.len(), want.pattern.lines.len(), "{ext}");
        for (a, b) in got.pattern.lines.iter().zip(&want.pattern.lines) {
            let gap = (a.angle - b.angle).rem_euclid(TAU);
            assert!(gap.min(TAU - gap) < 1e-9, "{ext}: {} != {}", a.angle, b.angle);
            let close = |u: acadrust::Vector2, v: acadrust::Vector2| (u.x - v.x).hypot(u.y - v.y) < 1e-6;
            assert!(close(a.offset, b.offset), "{ext}");
            assert!(close(a.base_point, b.base_point), "{ext}");
        }
    }
}

#[test]
fn a_boundary_or_fill_beyond_safe_coordinates_is_refused() {
    let max = cad_kernel::MAX_SAFE_COORD;
    let far = max * 2.;
    for ext in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let start = json!({"pattern": "ANSI31", "pattern_scale": 2});
        let src = create(dir.path(), "src", ext, json!([hatch(start)]));
        let h = only_hatch(&read(&src));
        let arc = |radius: f64| {
            json!({"edges": [{"type": "arc", "center": [0, 0], "radius": radius,
                "start_deg": 0, "end_deg": 360}]})
        };
        for fields in [json!({"points": square(-far, far)}), arc(far)] {
            refused(&src, json!([set(&h, fields)]), "boundary coordinates exceed safe bounds");
        }
        let far_line = json!({"angle_deg": 0, "offset": [0, far], "dashes": []});
        for fields in [
            json!({"pattern_scale": 1e300}),
            json!({"pattern": "U1", "pattern_lines": [far_line]}),
            json!({"pattern": "ANSI31", "pattern_scale": far}),
        ] {
            refused(&src, json!([set(&h, fields)]), "pattern lines exceed safe bounds");
        }
        // At the bound itself, and with a large but safe scale, the edit still saves.
        let got = only_hatch(&read(&edit(
            &src,
            "bound",
            json!([set(&h, json!({"points": square(-max, max)}))]),
        )));
        let BoundaryEdge::Polyline(outer) = &got.paths[0].edges[0] else {
            panic!("{ext}: polyline loop expected")
        };
        assert!(outer.vertices.iter().any(|v| v.x == max && v.y == max), "{ext}");
        let got = only_hatch(&read(&edit(&src, "arc", json!([set(&h, arc(500.))]))));
        assert!(matches!(got.paths[0].edges[0], BoundaryEdge::CircularArc(_)), "{ext}");
        let got = only_hatch(&read(&edit(
            &src,
            "scaled",
            json!([set(&h, json!({"pattern_scale": 1e6}))]),
        )));
        assert_eq!(got.pattern_scale, 1e6, "{ext}");
    }
}
