//! End-to-end integration and falsification suite for the 5 Neuro-Symbolic CAD×AI
//! capabilities on branch `feat/neuro-symbolic-ai-collaboration-suite`.

use std::fs;
use std::path::Path;

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use serde_json::Value;

fn eval_ws(ws: &Path, js: &str) -> Result<Value, Value> {
    let opts = CompilerEvalOpts {
        workspace: Some(ws.to_path_buf()),
        filename: "neuro_suite.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    eval_cad_script(js, &opts)
}

fn eval_ok(ws: &Path, js: &str) -> Value {
    eval_ws(ws, js).unwrap_or_else(|e| panic!("eval_cad_script failed: {e}"))
}

#[test]
fn som_marks_and_contact_sheet() {
    let td = tempfile::tempdir().expect("tempdir");
    let out = eval_ok(
        td.path(),
        r#"
        const d = new cad.Drawing({ units: "mm" });
        d.layer("WALLS");
        for (let i = 0; i < 8; i++) {
            const x = i * 2000;
            d.polyline([[x, 0], [x + 1200, 0], [x + 1200, 900], [x, 900]], { closed: true, layer: "WALLS" });
            d.circle(x + 600, 450, 180, { layer: "WALLS" });
        }
        d.save("grid.dxf");

        // 1) SoM marks overlay including two identical bboxes (must NOT collapse / fail)
        const som = cad.render("grid.dxf", "som.png", {
            max_px: 1000,
            max_kb: 90,
            marks: [
                { id: "A", bbox: [0, 0, 1200, 900] },
                { id: "B", bbox: [0, 0, 1200, 900] },
                { id: "C", bbox: [2000, 0, 3200, 900] },
            ],
        });

        // 2) Negative falsification: marks on SVG output must be rejected
        let svgErr = "";
        try {
            cad.render("grid.dxf", "som.svg", {
                marks: [{ id: "A", bbox: [0, 0, 1200, 900] }],
            });
        } catch (e) {
            svgErr = String(e.message || e);
        }

        // 3) Contact sheet with 8 ROIs, 4 columns, <= 80 KB
        const items = [];
        for (let i = 0; i < 8; i++) {
            const x = i * 2000;
            items.push({ id: "R" + (i + 1), label: "ROI-" + (i + 1), bbox: [x, 0, x + 1200, 900] });
        }
        const sheet = cad.renderContactSheet("grid.dxf", items, "sheet.png", {
            cols: 4,
            tile_px: 200,
            max_kb: 80,
        });
        return { som, svgErr, sheet };
        "#,
    );

    let r = &out["result"];
    assert!(
        td.path().join("som.png").is_file(),
        "expected som.png output: {r}"
    );
    let svg_err = r["svgErr"].as_str().unwrap_or("");
    assert!(
        !svg_err.is_empty(),
        "expected SVG + marks to be rejected, got empty error: {r}"
    );
    let sheet = &r["sheet"];
    assert_eq!(sheet["ok"], true, "sheet={sheet}");
    assert_eq!(sheet["item_count"], 8, "sheet={sheet}");
    assert_eq!(sheet["cols"], 4, "sheet={sheet}");
    assert_eq!(sheet["rows"], 2, "sheet={sheet}");
    let sheet_path = td.path().join("sheet.png");
    assert!(sheet_path.is_file(), "expected sheet.png");
    let bytes = fs::read(&sheet_path).expect("read sheet.png");
    assert!(
        bytes.starts_with(&[0x89, b'P', b'N', b'G']),
        "sheet.png is not a valid PNG"
    );
    let size_kb = sheet["size_kb"].as_f64().unwrap_or(999.0);
    assert!(size_kb <= 80.5, "expected <= 80 KB contact sheet, got {size_kb} KB");
    assert_eq!(
        sheet["items"].as_array().map(Vec::len),
        Some(8),
        "expected 8 tile rects: {sheet}"
    );
}

#[test]
fn verify_deliverable_measure_then_claim_gate() {
    let td = tempfile::tempdir().expect("tempdir");
    let out = eval_ok(
        td.path(),
        r#"
        // Bad drawing: fake dim override + overlapping text + area mismatch
        const bad = new cad.Drawing({ units: "mm" });
        bad.layer("AREA");
        bad.layer("TEXT");
        bad.layer("DIM");
        bad.polyline([[0, 0], [4000, 0], [4000, 3000], [0, 3000]], { closed: true, layer: "AREA" });
        bad.linearDim([0, 0], [4000, 0], { offset: -600, text: "9999", layer: "DIM" });
        bad.text([1000, 1000], "OVERLAP_A", { height: 250, layer: "TEXT" });
        bad.text([1020, 1010], "OVERLAP_B", { height: 250, layer: "TEXT" });
        bad.save("bad.dxf");

        const badRep = cad.verifyDeliverable("bad.dxf", {
            no_dim_overrides: true,
            no_text_overlaps: true,
            closed_loops: { layer: "AREA", min_count: 1, expected_total_area: 25000000, area_tol_ratio: 0.02 },
        });

        // Strict save verify must throw COACH_DELIVERABLE_VERIFICATION_FAILED
        let saveErrCode = "";
        try {
            bad.save("bad_strict.dxf", {
                verify: { no_dim_overrides: true, no_text_overlaps: true },
            });
        } catch (e) {
            saveErrCode = e.code || String(e.message || e);
        }

        // Clean drawing passes save({ verify })
        const good = new cad.Drawing({ units: "mm" });
        good.layer("AREA");
        good.layer("DIM");
        good.layer("TEXT");
        good.polyline([[0, 0], [4000, 0], [4000, 3000], [0, 3000]], { closed: true, layer: "AREA" });
        good.linearDim([0, 0], [4000, 0], { offset: -600, layer: "DIM" });
        good.text([500, 1500], "CLEAN_LABEL", { height: 200, layer: "TEXT" });
        const saved = good.save("good.dxf", {
            verify: {
                no_dim_overrides: true,
                no_text_overlaps: true,
                expected_dims: [{ value: 4000, tol: 1 }],
                closed_loops: { layer: "AREA", min_count: 1, expected_total_area: 12000000, area_tol_ratio: 0.02 },
            },
        });
        return { badRep, saveErrCode, saved };
        "#,
    );

    let r = &out["result"];
    let bad = &r["badRep"];
    assert_eq!(bad["passed"], false, "badRep={bad}");
    let codes: Vec<&str> = bad["failures"]
        .as_array()
        .expect("failures array")
        .iter()
        .filter_map(|f| f["code"].as_str())
        .collect();
    assert!(
        codes.contains(&"FAKE_DIMENSION_OVERRIDE"),
        "missing FAKE_DIMENSION_OVERRIDE in {codes:?}"
    );
    assert!(
        codes.contains(&"TEXT_OVERLAP_DETECTED"),
        "missing TEXT_OVERLAP_DETECTED in {codes:?}"
    );
    assert!(
        codes.contains(&"CLOSED_LOOP_AREA_MISMATCH"),
        "missing CLOSED_LOOP_AREA_MISMATCH in {codes:?}"
    );
    assert_eq!(
        r["saveErrCode"].as_str(),
        Some("COACH_DELIVERABLE_VERIFICATION_FAILED"),
        "r={r}"
    );
    assert_eq!(
        r["saved"]["verification"]["passed"], true,
        "good save verification failed: {}",
        r["saved"]
    );
}

#[test]
fn room_graph_and_guided_door_move_copy_undo() {
    let td = tempfile::tempdir().expect("tempdir");
    let out = eval_ok(
        td.path(),
        r#"
        // 1) Connected 3-room layout via RoomGraph
        const rg = cad.roomGraph({ thickness: 200 });
        rg.addRoom("living", { label: "LIVING", x: 0, y: 0, w: 4000, h: 4000 });
        rg.addRoom("hall", { label: "HALL", x: 4000, y: 0, w: 2000, h: 4000 });
        rg.addRoom("bed", { label: "BED", x: 6000, y: 0, w: 3000, h: 4000 });
        rg.connect("living", "hall", { width: 900, swing: "left" });
        rg.connect("hall", "bed", { width: 900, swing: "right" });
        rg.addWindow("living", "south", { width: 1500 });
        const connOk = rg.validateConnectivity();

        const d = new cad.Drawing({ units: "mm" });
        const emitInfo = rg.emitTo(d, { dimensions: true });
        d.save("plan.dxf");

        // 2) Negative: disconnected room graph rejected
        const badRg = cad.roomGraph({ thickness: 200 });
        badRg.addRoom("a", { x: 0, y: 0, w: 3000, h: 3000 });
        badRg.addRoom("b", { x: 8000, y: 0, w: 3000, h: 3000 });
        const connBad = badRg.validateConnectivity();

        // 3) Negative: WallGraph door-swing obstacle collision detection
        const wg = cad.wallGraph({ thickness: 200 });
        const wid = wg.addWall([0, 0], [4000, 0]);
        wg.placeOpening(wid, { kind: "door", offset: 1000, width: 900, swing: "left" });
        wg.addObstacle([1100, 150, 1700, 750], "COLUMN");
        const coll = wg.checkCollisions();

        // 4) Guided edit: cross-wall 90-deg move + same-wall copy + undo check
        const base = new cad.Drawing({ units: "mm" });
        base.layer("WALL");
        base.layer("DOOR");
        // Bottom wall (double-line) with an opening at x=[1000, 1900]
        base.line([0, 0], [1000, 0], { layer: "WALL" });
        base.line([0, 200], [1000, 200], { layer: "WALL" });
        base.line([1900, 0], [5000, 0], { layer: "WALL" });
        base.line([1900, 200], [5000, 200], { layer: "WALL" });
        base.line([1000, 0], [1000, 200], { layer: "WALL" });
        base.line([1900, 0], [1900, 200], { layer: "WALL" });
        // Right vertical wall (continuous double-line at x=[5000, 5200])
        base.line([5000, 0], [5000, 4000], { layer: "WALL" });
        base.line([5200, 0], [5200, 4000], { layer: "WALL" });
        // Door leaf + swing arc in bottom opening
        const dLeaf = base.line([1000, 200], [1000, 1100], { layer: "DOOR" });
        const dArc = base.arc([1000, 200], 900, 0, 90, { layer: "DOOR" });
        base.save("door_room.dxf");

        const doc = cad.open("door_room.dxf");
        const doorEnts = doc.rawEntities({ layer: "DOOR" });
        const doorHandles = doorEnts.map(function (e) { return e.handle; });
        const tx = doc.beginEdit();
        tx.moveGuided(doorHandles, [5100, 2200], { close_jambs: true });
        const depthAfterMove = tx.historyDepth();
        tx.commit("door_moved.dxf");

        const txCopy = doc.beginEdit();
        txCopy.copyGuided(doorHandles, [3400, 100], { close_jambs: true });
        const depthBeforeUndo = txCopy.historyDepth();
        txCopy.undo();
        const depthAfterUndo = txCopy.historyDepth();
        txCopy.redo();
        txCopy.commit("door_copied.dxf");

        const movedWallLines = cad.query("door_moved.dxf", { type: "LINE", layer: "WALL" }).entities.length;
        return {
            connOk,
            emitInfo,
            connBad,
            coll,
            doorHandleCount: doorHandles.length,
            depthAfterMove,
            depthBeforeUndo,
            depthAfterUndo,
            movedWallLines,
        };
        "#,
    );

    let r = &out["result"];
    assert_eq!(r["connOk"]["ok"], true, "r={r}");
    assert_eq!(r["connBad"]["ok"], false, "disconnected graph passed: {r}");
    assert_eq!(r["coll"]["ok"], false, "door collision missed: {r}");
    assert!(
        r["coll"]["collisions"].as_array().map(Vec::len).unwrap_or(0) >= 1,
        "expected >= 1 door collision: {r}"
    );
    assert_eq!(r["doorHandleCount"], 2, "expected 2 door entities: {r}");
    assert!(
        r["depthAfterMove"]["ops"].as_u64().unwrap_or(0) >= 2,
        "moveGuided produced too few ops: {r}"
    );
    assert!(
        r["depthAfterUndo"]["ops"].as_u64().unwrap_or(99)
            < r["depthBeforeUndo"]["ops"].as_u64().unwrap_or(0),
        "tx.undo() did not revert copyGuided ops: {r}"
    );
    assert!(
        td.path().join("door_moved.dxf").is_file(),
        "expected door_moved.dxf"
    );
}

#[test]
fn frameless_detect_sub_views_and_smart_blocks_cluster_symbols() {
    let td = tempfile::tempdir().expect("tempdir");
    let out = eval_ok(
        td.path(),
        r#"
        // 1) Frameless 3-view drawing (no outer sheet border!)
        const views = new cad.Drawing({ units: "mm" });
        views.layer("GEOM");
        for (let i = 0; i < 3; i++) {
            const x0 = i * 8000;
            views.polyline([[x0, 0], [x0 + 3000, 0], [x0 + 3000, 2200], [x0, 2200]], { closed: true, layer: "GEOM" });
            views.line([x0, 0], [x0 + 3000, 2200], { layer: "GEOM" });
            views.line([x0 + 3000, 0], [x0, 2200], { layer: "GEOM" });
            views.circle(x0 + 1500, 1100, 400, { layer: "GEOM" });
        }
        views.save("frameless_3views.dxf");
        const sv = cad.detectSubViews("frameless_3views.dxf");

        // 2) Smart Blocks: exploded symbols with varying tags (M1, M2) AND uniform tags (GV, GV)
        const sym = new cad.Drawing({ units: "mm" });
        sym.layer("SYM");
        // Varying pair: circular meter with M1 / M2
        const meters = [{ x: 1000, y: 1000, t: "M1" }, { x: 6000, y: 1000, t: "M2" }];
        for (const m of meters) {
            sym.circle(m.x, m.y, 400, { layer: "SYM" });
            sym.line([m.x - 400, m.y], [m.x - 280, m.y], { layer: "SYM" });
            sym.line([m.x + 280, m.y], [m.x + 400, m.y], { layer: "SYM" });
            sym.text([m.x - 140, m.y - 70], m.t, { height: 140, layer: "SYM" });
        }
        // Uniform pair: rectangular valve with internal ticks and identical GV / GV labels
        const valves = [{ x: 1000, y: 5000, t: "GV" }, { x: 6000, y: 5000, t: "GV" }];
        for (const v of valves) {
            sym.polyline([[v.x - 400, v.y - 300], [v.x + 400, v.y - 300], [v.x + 400, v.y + 300], [v.x - 400, v.y + 300]], { closed: true, layer: "SYM" });
            sym.line([v.x - 400, v.y], [v.x - 280, v.y], { layer: "SYM" });
            sym.line([v.x + 280, v.y], [v.x + 400, v.y], { layer: "SYM" });
            sym.text([v.x - 140, v.y - 70], v.t, { height: 140, layer: "SYM" });
        }
        sym.save("symbols.dxf");

        const cl = cad.clusterSymbols("symbols.dxf", { out_path: "symbols_clustered.dxf" });
        const sheet = cad.renderContactSheet("symbols_clustered.dxf", cl.contact_sheet_items, "sym_sheet.png", {
            cols: 2,
            tile_px: 200,
            max_kb: 80,
        });
        return { sv, cl, sheet };
        "#,
    );

    let r = &out["result"];
    let sv = &r["sv"];
    assert_eq!(sv["frame_count"], 0, "expected frameless sheet: {sv}");
    assert_eq!(sv["sub_view_count"], 3, "expected 3 sub-views: {sv}");
    assert_eq!(sv["needs_ai_naming"], true, "expected needs_ai_naming=true: {sv}");
    assert_eq!(
        sv["marks"].as_array().map(Vec::len),
        Some(3),
        "expected 3 marks: {sv}"
    );

    let cl = &r["cl"];
    assert_eq!(cl["blocks_recovered"], 2, "expected 2 symbol blocks: {cl}");
    assert_eq!(cl["inserts_recovered"], 4, "expected 4 inserts: {cl}");
    assert_eq!(cl["attributes_recovered"], 4, "expected 4 TAG attributes (M1,M2,GV,GV): {cl}");
    let clusters = cl["exploded_clusters"].as_array().expect("exploded_clusters");
    let has_m = clusters.iter().any(|c| {
        c["tag_counts"]["M1"] == 1 && c["tag_counts"]["M2"] == 1
    });
    let has_gv = clusters.iter().any(|c| c["tag_counts"]["GV"] == 2);
    assert!(has_m, "missing M1/M2 tag_counts in {clusters:?}");
    assert!(has_gv, "missing uniform GV:2 tag_counts in {clusters:?}");
    assert!(td.path().join("symbols_clustered.dxf").is_file());
    assert!(td.path().join("sym_sheet.png").is_file());
}

#[test]
fn pdf_optimize_rectifies_micro_skew_merges_collinear_and_preserves_30deg_walls() {
    let td = tempfile::tempdir().expect("tempdir");
    let out = eval_ok(
        td.path(),
        r#"
        const src = new cad.Drawing({ units: "mm" });
        src.layer("WALL");
        src.layer("SYM");
        // 1) 0.08 deg micro-skewed horizontal wall: dy = 8000 * tan(0.08 deg) ~= 11.17 mm
        const skewDy = 8000 * Math.tan((0.08 * Math.PI) / 180);
        src.line([0, 0], [8000, skewDy], { layer: "WALL" });

        // 2) 3-piece collinear horizontal wall
        src.line([0, 2500], [2500, 2500], { layer: "WALL" });
        src.line([2500, 2500], [5200, 2500], { layer: "WALL" });
        src.line([5200, 2500], [8000, 2500], { layer: "WALL" });

        // 3) Intentional 30 deg angled wall (must NOT be snapped ortho!)
        const angDy = 3000 * Math.tan((30 * Math.PI) / 180);
        src.line([0, 4500], [3000, 4500 + angDy], { layer: "WALL" });

        // 4) Repeated symbol pair so recover mode emits ai_handoff.contact_sheets.blocks
        for (const cx of [5500, 7200]) {
            src.circle(cx, 5000, 350, { layer: "SYM" });
            src.line([cx - 350, 5000], [cx - 210, 5000], { layer: "SYM" });
            src.line([cx + 210, 5000], [cx + 350, 5000], { layer: "SYM" });
        }
        src.save("opt_src.dxf");
        cad.render("opt_src.dxf", "opt_src.pdf", { max_px: 1200 });

        const imp = cad.importPdf("opt_src.pdf", "opt_out.dwg", {
            mode: "recover",
            optimize: true,
        });
        const wallLines = cad.query("opt_out.dwg", { type: "LINE", layer: "WALL" });
        return { imp, wallLines: wallLines.entities };
        "#,
    );

    let r = &out["result"];
    let imp = &r["imp"];
    let opt = &imp["optimize_report"];
    assert_eq!(opt["enabled"], true, "imp={imp}");
    assert!(
        opt["ortho_snapped"].as_u64().unwrap_or(0) >= 1,
        "expected >= 1 near-ortho snapped line: opt={opt}"
    );
    assert!(
        opt["collinear_merged"].as_u64().unwrap_or(0) >= 1,
        "expected >= 1 collinear merge: opt={opt}"
    );

    let wall_lines = r["wallLines"].as_array().expect("wallLines");
    assert_eq!(
        wall_lines.len(),
        3,
        "expected 3 wall lines (1 snapped + 1 merged + 1 30deg): {wall_lines:?}"
    );

    let mut found_flat_zero = false;
    let mut found_merged_2500 = false;
    let mut found_30deg = false;
    for l in wall_lines {
        let bb = l["bbox"].as_array().expect("bbox array");
        let y0 = bb[1].as_f64().unwrap_or(0.0);
        let y1 = bb[3].as_f64().unwrap_or(0.0);
        let dy = (y1 - y0).abs();
        let len = l["length"].as_f64().unwrap_or(0.0);
        let deg = l["rotation_deg"].as_f64().unwrap_or(0.0).abs();
        if len > 7000.0 && deg < 0.001 && y0 < 1000.0 {
            found_flat_zero = dy < 1e-6;
        }
        if len > 7000.0 && deg < 0.001 && y0 > 1000.0 {
            found_merged_2500 = dy < 1e-6;
        }
        if (deg - 30.0).abs() < 0.25 {
            found_30deg = true;
        }
    }
    assert!(found_flat_zero, "0.08 deg wall not rectified to dy=0: {wall_lines:?}");
    assert!(found_merged_2500, "3-piece collinear wall not merged: {wall_lines:?}");
    assert!(found_30deg, "30 deg wall was distorted or missing: {wall_lines:?}");
    assert!(
        imp["ai_handoff"]["contact_sheets"]["blocks"]["item_count"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "missing ai_handoff.contact_sheets.blocks: {}",
        imp["ai_handoff"]
    );
}

/// Double-line wall with a door opening at x=[1000, 1900]; `reversed` stores the right rail
/// pieces before the left ones so the flank pair is found in reverse station order.
fn door_wall_js(reversed: bool) -> String {
    let left = r#"
        base.line([0, 0], [1000, 0], { layer: "WALL" });
        base.line([0, 200], [1000, 200], { layer: "WALL" });"#;
    let right = r#"
        base.line([1900, 0], [5000, 0], { layer: "WALL" });
        base.line([1900, 200], [5000, 200], { layer: "WALL" });"#;
    let (first, second) = if reversed { (right, left) } else { (left, right) };
    format!(
        r#"
        const base = new cad.Drawing({{ units: "mm" }});
        base.layer("WALL");
        base.layer("DOOR");
        {first}
        {second}
        base.line([1000, 0], [1000, 200], {{ layer: "WALL" }});
        base.line([1900, 0], [1900, 200], {{ layer: "WALL" }});
        base.line([5000, 0], [5000, 4000], {{ layer: "WALL" }});
        base.line([5200, 0], [5200, 4000], {{ layer: "WALL" }});
        // Hinge on the inner face at the opening's left jamb, quarter swing into the room.
        base.line([1000, 200], [1000, 1100], {{ layer: "DOOR" }});
        base.arc([1000, 200], 900, 0, 90, {{ layer: "DOOR" }});
        base.save("door_room.dxf");
        const doc = cad.open("door_room.dxf");
        const doorHandles = doc.rawEntities({{ layer: "DOOR" }}).map(function (e) {{ return e.handle; }});
        function bboxes(path, layer) {{
            return cad.query(path, {{ layer: layer }}).entities
                .map(function (e) {{ return e.bbox.map(function (v) {{ return Math.round(v); }}); }})
                .sort(function (a, b) {{ return a[0] - b[0] || a[1] - b[1] || a[2] - b[2] || a[3] - b[3]; }});
        }}
        "#
    )
}

fn bbox_rows(v: &Value) -> Vec<[i64; 4]> {
    v.as_array()
        .unwrap_or_else(|| panic!("expected bbox array: {v}"))
        .iter()
        .map(|b| {
            let a = b.as_array().expect("bbox row");
            [0, 1, 2, 3].map(|i| a[i].as_i64().expect("integer bbox"))
        })
        .collect()
}

#[test]
fn guided_move_lands_door_on_opening_axis_and_heals_jambs_in_either_rail_order() {
    for reversed in [false, true] {
        let td = tempfile::tempdir().expect("tempdir");
        let js = format!(
            "{}{}",
            door_wall_js(reversed),
            r#"
            const tx = doc.beginEdit();
            tx.moveGuided(doorHandles, [3400, 100], { close_jambs: true });
            const plan = tx._ops;
            tx.commit("moved.dxf");
            const txc = doc.beginEdit();
            txc.copyGuided(doorHandles, [3400, 100], { close_jambs: true });
            txc.commit("copied.dxf");
            return { door: bboxes("moved.dxf", "DOOR"), wall: bboxes("moved.dxf", "WALL"), copied: bboxes("copied.dxf", "DOOR"), plan: plan };
            "#
        );
        let out = eval_ok(td.path(), &js);
        let r = &out["result"];
        // The swing arc's bbox is its swept quadrant, so the opening's axis midpoint (1450, 100)
        // maps onto (3400, 100): the hinge lands on the new left jamb's inner face (2950, 200).
        assert_eq!(
            bbox_rows(&r["door"]),
            vec![[2950, 200, 2950, 1100], [2950, 200, 3850, 1100]],
            "reversed={reversed}: door not seated in the new opening: {r}"
        );
        assert_eq!(
            bbox_rows(&r["copied"]),
            vec![
                [1000, 200, 1000, 1100],
                [1000, 200, 1900, 1100],
                [2950, 200, 2950, 1100],
                [2950, 200, 3850, 1100],
            ],
            "reversed={reversed}: copied door not seated in the new opening: {r}"
        );
        let wall = bbox_rows(&r["wall"]);
        for x in [1000, 1900] {
            assert!(
                !wall.iter().any(|b| b[0] == x && b[2] == x),
                "reversed={reversed}: old jamb cap at x={x} survived the heal: {wall:?}"
            );
        }
        for x in [2950, 3850] {
            assert!(
                wall.contains(&[x, 0, x, 200]),
                "reversed={reversed}: new jamb at x={x} missing: {wall:?}"
            );
        }
        assert!(wall.contains(&[0, 0, 2950, 0]) && wall.contains(&[3850, 200, 5000, 200]), "{wall:?}");
    }
}

#[test]
fn guided_plan_reads_the_transactions_staged_ops() {
    let td = tempfile::tempdir().expect("tempdir");
    let js = format!(
        "{}{}",
        door_wall_js(false),
        r#"
        // Negative: the only vertical host rail is deleted earlier in this transaction.
        const right = cad.query("door_room.dxf", { layer: "WALL" }).entities.filter(function (e) {
            const b = e.bbox;
            return b[0] >= 4999 && b[2] <= 5201 && b[3] - b[1] > 3000;
        }).map(function (e) { return e.handle_hex; });
        const txDel = doc.beginEdit();
        txDel.delete(right);
        let staleCode = "";
        try {
            txDel.moveGuided(doorHandles, [5100, 2200], { close_jambs: true });
        } catch (e) {
            staleCode = e.code || String(e.message || e);
        }
        // Positive: a host rail staged earlier in this transaction is found and cut.
        const txAdd = doc.beginEdit();
        txAdd.line(7000, 0, 7000, 4000, { layer: "WALL" });
        txAdd.line(7200, 0, 7200, 4000, { layer: "WALL" });
        txAdd.moveGuided(doorHandles, [7100, 2200], { close_jambs: true });
        txAdd.commit("staged_rail.dxf");
        const staged = cad.query("staged_rail.dxf", { layer: "WALL" }).entities
            .filter(function (e) { return e.bbox[0] >= 6999 && e.bbox[2] <= 7201; })
            .map(function (e) { return e.bbox.map(function (v) { return Math.round(v); }); });
        return { right: right.length, staleCode: staleCode, staged: staged, door: bboxes("staged_rail.dxf", "DOOR") };
        "#
    );
    let out = eval_ok(td.path(), &js);
    let r = &out["result"];
    assert_eq!(r["right"], 2, "fixture must find the two vertical rail lines: {r}");
    let code = r["staleCode"].as_str().unwrap_or("");
    assert!(
        code.contains("COACH_GUIDED_NO_HOST_RAIL"),
        "planner used the on-disk rail that this transaction already deleted: {r}"
    );
    let staged = bbox_rows(&r["staged"]);
    // Both staged rails are cut around the new opening (y = 2200 +- 450) and capped.
    for x in [7000, 7200] {
        assert!(staged.contains(&[x, 0, x, 1750]), "staged rail x={x} not cut: {staged:?}");
        assert!(staged.contains(&[x, 2650, x, 4000]), "staged rail x={x} not cut: {staged:?}");
    }
    assert!(staged.contains(&[7000, 1750, 7200, 1750]) && staged.contains(&[7000, 2650, 7200, 2650]), "{staged:?}");
    // Rotated 90 deg onto the staged vertical rail, the hinge lands on the opening's jamb.
    assert_eq!(
        bbox_rows(&r["door"]),
        vec![[6100, 1750, 7000, 1750], [6100, 1750, 7000, 2650]],
        "door not moved into the staged rail's opening: {r}"
    );
}

#[test]
fn verify_deliverable_zero_open_gaps_measures_contour_endpoints() {
    let td = tempfile::tempdir().expect("tempdir");
    let out = eval_ok(
        td.path(),
        r#"
        function rectLines(d, gap) {
            d.line([0, 0], [4000, 0], { layer: "AREA" });
            d.line([4000, 0], [4000, 3000], { layer: "AREA" });
            d.line([4000, 3000], [0, 3000], { layer: "AREA" });
            d.line([0, 3000], [0, gap], { layer: "AREA" });
        }
        const spec = { closed_loops: { layer: "AREA", zero_open_gaps: true } };

        const closed = new cad.Drawing({ units: "mm" });
        closed.layer("AREA");
        rectLines(closed, 0);
        // T-junction partition: both ends lie on the outer edges, so nothing is open.
        closed.line([2000, 0], [2000, 3000], { layer: "AREA" });
        // Open curves on another layer are out of scope for this layer's check.
        closed.layer("NOTE");
        closed.line([9000, 0], [9500, 0], { layer: "NOTE" });
        closed.save("closed.dxf");

        const gapped = new cad.Drawing({ units: "mm" });
        gapped.layer("AREA");
        rectLines(gapped, 300);
        gapped.save("gapped.dxf");

        const stub = new cad.Drawing({ units: "mm" });
        stub.layer("AREA");
        stub.polyline([[0, 0], [4000, 0], [4000, 3000], [0, 3000]], { closed: true, layer: "AREA" });
        stub.line([2000, 0], [2000, 1200], { layer: "AREA" });
        stub.save("stub.dxf");

        // A partition whose left end lands on the closed polyline's closing edge (x = 0).
        const closingT = new cad.Drawing({ units: "mm" });
        closingT.layer("AREA");
        closingT.polyline([[0, 0], [4000, 0], [4000, 3000], [0, 3000]], { closed: true, layer: "AREA" });
        closingT.line([0, 1500], [4000, 1500], { layer: "AREA" });
        closingT.save("closing_t.dxf");

        const badTolRep = cad.verifyDeliverable("closed.dxf", { closed_loops: { layer: "AREA", zero_open_gaps: true, gap_tol: -1 } });
        return {
            closed: cad.verifyDeliverable("closed.dxf", spec),
            gapped: cad.verifyDeliverable("gapped.dxf", spec),
            bridged: cad.verifyDeliverable("gapped.dxf", { closed_loops: { layer: "AREA", zero_open_gaps: true, gap_tol: 400 } }),
            stub: cad.verifyDeliverable("stub.dxf", spec),
            closingT: cad.verifyDeliverable("closing_t.dxf", spec),
            badTolRep: badTolRep,
        };
        "#,
    );
    let r = &out["result"];
    let codes = |v: &Value| -> Vec<String> {
        v["failures"]
            .as_array()
            .map(|a| a.iter().filter_map(|f| f["code"].as_str().map(str::to_owned)).collect())
            .unwrap_or_default()
    };
    let open_count = |v: &Value| -> Option<u64> {
        v["failures"].as_array()?.iter().find(|f| f["code"] == "OPEN_GAPS_DETECTED")?["open_endpoint_count"].as_u64()
    };
    assert_eq!(r["closed"]["passed"], true, "closed contour with T-junction reported open: {r}");
    assert_eq!(r["gapped"]["passed"], false, "300 mm gap passed the zero_open_gaps gate: {r}");
    assert_eq!(open_count(&r["gapped"]), Some(2), "a single gap leaves two open endpoints: {r}");
    assert_eq!(r["bridged"]["passed"], true, "gap_tol above the gap must close it for both checks: {r}");
    assert_eq!(open_count(&r["stub"]), Some(1), "a dangling stub has exactly one open end: {r}");
    assert_eq!(open_count(&r["closingT"]), None, "T-junction on a closed polyline's closing edge reported open: {r}");
    assert!(codes(&r["badTolRep"]).iter().any(|c| c == "INVALID_CHECK_SPEC"), "negative gap_tol accepted: {r}");
}

#[test]
fn room_graph_unequal_rooms_share_one_wall_and_door_cuts_it() {
    let td = tempfile::tempdir().expect("tempdir");
    let out = eval_ok(
        td.path(),
        r#"
        function overlaps(ws) {
            let n = 0;
            for (let i = 0; i < ws.length; i++) for (let j = i + 1; j < ws.length; j++) {
                const a = ws[i], b = ws[j];
                const ah = Math.abs(a.from[1] - a.to[1]) < 1e-9, bh = Math.abs(b.from[1] - b.to[1]) < 1e-9;
                if (ah !== bh) continue;
                if (Math.abs((ah ? a.from[1] : a.from[0]) - (bh ? b.from[1] : b.from[0])) > 1e-6) continue;
                const a0 = ah ? a.from[0] : a.from[1], a1 = ah ? a.to[0] : a.to[1];
                const b0 = bh ? b.from[0] : b.from[1], b1 = bh ? b.to[0] : b.to[1];
                if (Math.min(a1, b1) - Math.max(a0, b0) > 1e-6) n++;
            }
            return n;
        }
        function pip(pt, ring) {
            let c = false;
            for (let i = 0, j = ring.length - 1; i < ring.length; j = i++) {
                const a = ring[i], b = ring[j];
                if ((a[1] > pt[1]) !== (b[1] > pt[1]) && pt[0] < (b[0] - a[0]) * (pt[1] - a[1]) / (b[1] - a[1]) + a[0]) c = !c;
            }
            return c;
        }
        function solidAt(polys, pt) {
            return polys.some(function (p) { return pip(pt, p.exterior) && !(p.holes || []).some(function (h) { return pip(pt, h); }); });
        }
        const cases = {
            equal: [[0, 0, 4000, 3000], [4000, 0, 3000, 3000]],
            taller: [[0, 0, 4000, 3000], [4000, 0, 3000, 5000]],
            offset: [[0, 0, 4000, 3000], [4000, 1000, 3000, 5000]],
            reversed: [[4000, -1000, 3000, 5000], [0, 0, 4000, 3000]],
        };
        const out = {};
        const names = Object.keys(cases);
        for (let k = 0; k < names.length; k++) {
            const c = cases[names[k]];
            const rg = cad.roomGraph({ thickness: 200 });
            rg.addRoom("A", { x: c[0][0], y: c[0][1], w: c[0][2], h: c[0][3] });
            rg.addRoom("B", { x: c[1][0], y: c[1][1], w: c[1][2], h: c[1][3] });
            rg.connect("A", "B", { width: 900 });
            // An exterior window centered on B's own south side (never on the shared wall).
            rg.addWindow("B", "south", { width: 600 });
            const wg = rg.toWallGraph();
            const doors = wg._openings.filter(function (o) { return o.kind === "door"; });
            const w = wg._wallById[doors[0].wall_id];
            const mid = [w.from[0] + w.ux * (doors[0].offset + doors[0].width * 0.5), w.from[1] + w.uy * (doors[0].offset + doors[0].width * 0.5)];
            const coversDoor = wg._walls.filter(function (x) {
                if (Math.abs(x.from[0] - mid[0]) > 1e-6 || Math.abs(x.to[0] - mid[0]) > 1e-6) return false;
                return Math.min(x.from[1], x.to[1]) <= mid[1] && Math.max(x.from[1], x.to[1]) >= mid[1];
            }).length;
            const win = wg._openings.filter(function (o) { return o.kind === "window"; })[0];
            const ww = wg._wallById[win.wall_id];
            const wmid = [ww.from[0] + ww.ux * (win.offset + win.width * 0.5), ww.from[1] + ww.uy * (win.offset + win.width * 0.5)];
            const built = wg.build();
            out[names[k]] = {
                walls: wg._walls.length, overlaps: overlaps(wg._walls), mid: mid, coversDoor: coversDoor,
                blocked: solidAt(built.walls.polygons, mid),
                windowOff: Math.hypot(wmid[0] - (c[1][0] + c[1][2] * 0.5), wmid[1] - c[1][1]),
            };
            const d = new cad.Drawing({ units: "mm" });
            rg.emitTo(d);
            d.save(names[k] + ".dxf");
        }
        return out;
        "#,
    );
    let r = &out["result"];
    for (name, mid_y) in [("equal", 1500.0), ("taller", 1500.0), ("offset", 2000.0), ("reversed", 1500.0)] {
        let c = &r[name];
        assert_eq!(c["overlaps"], 0, "{name}: overlapping walls: {r}");
        assert_eq!(c["walls"], 7, "{name}: two rectangles sharing one wall run need 7 walls: {r}");
        assert_eq!(c["coversDoor"], 1, "{name}: door stretch must be covered by exactly its own wall: {r}");
        assert_eq!(c["blocked"], false, "{name}: door opening is filled by wall: {r}");
        assert_eq!(c["mid"][0].as_f64(), Some(4000.0), "{name}: {r}");
        assert_eq!(c["mid"][1].as_f64(), Some(mid_y), "{name}: door not centered on the shared stretch: {r}");
        assert!(c["windowOff"].as_f64().is_some_and(|d| d < 1e-9), "{name}: window not centered on B's south side: {r}");
        assert!(td.path().join(format!("{name}.dxf")).is_file());
    }
}
