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
        // 1) 0.06 deg micro-skewed horizontal wall (within default 0.08 deg tolerance -> snaps!)
        const skewDy = 8000 * Math.tan((0.06 * Math.PI) / 180);
        src.line([0, 0], [8000, skewDy], { layer: "WALL" });

        // 2) Intentional 0.18 deg gentle drainage slope (> 0.08 deg -> MUST be preserved!)
        const slopeDy = 8000 * Math.tan((0.18 * Math.PI) / 180);
        src.line([0, 1200], [8000, 1200 + slopeDy], { layer: "WALL" });

        // 3) 3-piece collinear horizontal wall with a 0.5mm micro-gap near an angled 30deg wall AABB
        src.line([0, 2500], [2500, 2500], { layer: "WALL" });
        src.line([2500.5, 2500], [5200, 2500], { layer: "WALL" });
        src.line([5200, 2500], [8000, 2500], { layer: "WALL" });

        // 4) Intentional 30 deg angled wall whose AABB spans near y=2500 (must NOT block gap merge!)
        const angDy = 3000 * Math.tan((30 * Math.PI) / 180);
        src.line([1000, 2500.2], [4000, 2500.2 + angDy], { layer: "WALL" });

        // 5) Repeated symbol pair so recover mode emits ai_handoff.contact_sheets.blocks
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
        const doc = cad.open("opt_out.dwg");
        const emptyRaw = doc.rawEntities({ bbox: [99999, 99999, 100000, 100000] });
        doc.close();
        return { imp, wallLines: wallLines.entities, emptyRawCount: emptyRaw.length };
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
    assert_eq!(
        r["emptyRawCount"], 0,
        "doc.rawEntities({{ bbox }}) failed to filter out empty region: {r}"
    );

    let wall_lines = r["wallLines"].as_array().expect("wallLines");
    assert_eq!(
        wall_lines.len(),
        4,
        "expected 4 wall lines (1 snapped + 1 preserved 0.18deg slope + 1 merged + 1 30deg): {wall_lines:?}"
    );

    let mut found_flat_zero = false;
    let mut found_slope_018 = false;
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
        if len > 7000.0 && (deg - 0.18).abs() < 0.04 {
            found_slope_018 = true;
        }
        if len > 7000.0 && deg < 0.001 && y0 > 1000.0 {
            found_merged_2500 = dy < 1e-6;
        }
        if (deg - 30.0).abs() < 0.25 {
            found_30deg = true;
        }
    }
    assert!(found_flat_zero, "0.06 deg wall not rectified to dy=0: {wall_lines:?}");
    assert!(found_slope_018, "0.18 deg drainage slope was flattened by default OPTIMIZE: {wall_lines:?}");
    assert!(found_merged_2500, "3-piece collinear wall with 0.5mm gap not merged near 30deg AABB: {wall_lines:?}");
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

#[test]
fn p0_audit_falsification_regressions() {
    let td = tempfile::tempdir().expect("tempdir");

    // 1) SoM Viewport projection accuracy + out-of-viewport culling + default max_px <= 1000
    let som_out = eval_ok(
        td.path(),
        r#"
        const d = new cad.Drawing({ units: "mm" });
        d.layer("WALL");
        d.rect(0, 0, 1000, 1000, { layer: "WALL" });
        d.rect(100, 100, 100, 100, { layer: "WALL" });
        d.save("som_vp.dxf");
        const r = cad.render("som_vp.dxf", "som_vp.png", {
            marks: [
                { id: "IN", bbox: [100, 100, 200, 200] },
                { id: "OUT", bbox: [5000, 5000, 5100, 5100] },
            ],
        });
        return r;
        "#,
    );
    let som = &som_out["result"];
    assert!(som["width"].as_u64().unwrap_or(9999) <= 1000, "default max_px > 1000: {som}");
    let pm = som;
    let sa = [pm["scene_anchor"][0].as_f64().unwrap(), pm["scene_anchor"][1].as_f64().unwrap()];
    let pa = [pm["pixel_anchor"][0].as_f64().unwrap(), pm["pixel_anchor"][1].as_f64().unwrap()];
    let bx = pm["pixel_basis"][0][0].as_f64().unwrap();
    let by = pm["pixel_basis"][1][1].as_f64().unwrap();
    let exp_x0 = pa[0] + bx * (100.0 - sa[0]);
    let exp_y0 = pa[1] + by * (200.0 - sa[1]);
    let marks = som["marks_drawn"].as_array().expect("marks_drawn");
    let m_in = marks.iter().find(|m| m["id"] == "IN").expect("IN mark");
    let m_out = marks.iter().find(|m| m["id"] == "OUT").expect("OUT mark");
    let px0 = m_in["pixel_box"][0].as_f64().unwrap();
    let py0 = m_in["pixel_box"][1].as_f64().unwrap();
    assert!(
        (px0 - exp_x0).abs() <= 2.0 && (py0 - exp_y0).abs() <= 2.0,
        "SoM pixel box drifted from Viewport: got ({px0},{py0}), expected ({exp_x0},{exp_y0}), som={som}"
    );
    assert_eq!(m_out["clipped_out"], true, "out-of-viewport mark was not culled: {m_out}");
    assert!(m_out.get("badge_box").is_none(), "ghost badge drawn for out-of-viewport mark: {m_out}");

    // 2) verifyDeliverable: 2mm open gap + text-on-line + non-numeric TBD override + atomic save/commit
    let ver_out = eval_ok(
        td.path(),
        r#"
        const gap = new cad.Drawing({ units: "mm" });
        gap.layer("WALL");
        gap.line([0, 0], [1000, 0], { layer: "WALL" });
        gap.line([1000, 0], [1000, 1000], { layer: "WALL" });
        gap.line([1000, 1000], [0, 1000], { layer: "WALL" });
        gap.line([0, 1000], [0, 2], { layer: "WALL" }); // 2mm corner leak
        gap.text([200, -30], "WALL-TAG", { height: 120, layer: "WALL" }); // crosses line at y=0
        gap.linearDim([0, 0], [1000, 0], { offset: -300, text: "TBD", layer: "WALL" });
        gap.linearDim([0, 1000], [1000, 1000], { offset: 300, text: "<>mm", layer: "WALL" });
        gap.save("ver_bad.dxf");

        const rep = cad.verifyDeliverable("ver_bad.dxf", {
            no_dim_overrides: true,
            no_text_overlaps: true,
            closed_loops: { layer: "WALL", zero_open_gaps: true },
        });

        let saveErr = "";
        try {
            gap.save("never_written.dxf", {
                verify: { no_dim_overrides: true, no_text_overlaps: true },
            });
        } catch (e) {
            saveErr = e.code || String(e);
        }

        const doc = cad.open("ver_bad.dxf");
        const tx = doc.beginEdit();
        tx.text([500, 500], "EXTRA", { height: 100, layer: "WALL" });
        let commitErr = "";
        try {
            tx.commit("never_committed.dxf", { verify: { no_dim_overrides: true } });
        } catch (e) {
            commitErr = e.code || String(e);
        }
        doc.close();
        return { rep, saveErr, commitErr };
        "#,
    );
    let vr = &ver_out["result"];
    let rep = &vr["rep"];
    assert_eq!(rep["passed"], false, "rep={rep}");
    let codes: Vec<&str> = rep["failures"]
        .as_array()
        .expect("failures")
        .iter()
        .filter_map(|f| f["code"].as_str())
        .collect();
    assert!(codes.contains(&"OPEN_GAPS_DETECTED"), "2mm gap missed: {rep}");
    assert!(codes.contains(&"TEXT_OVERLAP_DETECTED"), "text-on-line missed: {rep}");
    assert!(codes.contains(&"FAKE_DIMENSION_OVERRIDE"), "TBD override missed: {rep}");
    let fake_dim_count = rep["failures"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["code"] == "FAKE_DIMENSION_OVERRIDE")
        .count();
    assert_eq!(fake_dim_count, 1, "legitimate <>mm template should pass: {rep}");
    assert_eq!(vr["saveErr"], "COACH_DELIVERABLE_VERIFICATION_FAILED");
    assert_eq!(vr["commitErr"], "COACH_DELIVERABLE_VERIFICATION_FAILED");
    assert!(!td.path().join("never_written.dxf").exists(), "failed save wrote file to disk");
    assert!(!td.path().join("never_committed.dxf").exists(), "failed commit wrote file to disk");
    for ent in fs::read_dir(td.path()).expect("read_dir").flatten() {
        let name = ent.file_name().to_string_lossy().into_owned();
        assert!(!name.contains("__verify_stage__"), "stale staging file left behind: {name}");
    }

    // 3) moveGuided: DOOR_900 INSERT moves onto vertical & 45-deg slanted walls centered on opening
    let gm_out = eval_ok(
        td.path(),
        r#"
        const d = new cad.Drawing({ units: "mm" });
        d.layer("WALL");
        d.layer("DOOR");
        d.block("DOOR_900", function (b) {
            b.line([-450, 100], [-450, 1000], { layer: "DOOR" });
            b.arc([-450, 100], 900, 0, 90, { layer: "DOOR" });
        });
        // Horizontal double wall with opening x=[1500, 2400], center=(1950, 0)
        d.line([0, -100], [1500, -100], { layer: "WALL" });
        d.line([0, 100], [1500, 100], { layer: "WALL" });
        d.line([2400, -100], [4000, -100], { layer: "WALL" });
        d.line([2400, 100], [4000, 100], { layer: "WALL" });
        d.line([1500, -100], [1500, 100], { layer: "WALL" });
        d.line([2400, -100], [2400, 100], { layer: "WALL" });
        // Vertical double wall at x=[5000, 5200]
        d.line([5000, 0], [5000, 4000], { layer: "WALL" });
        d.line([5200, 0], [5200, 4000], { layer: "WALL" });
        // 45-deg slanted double wall around centerline (8000, 1000) -> (11000, 4000), half-thick 100
        const n = 100 / Math.SQRT2;
        d.line([8000 - n, 1000 + n], [11000 - n, 4000 + n], { layer: "WALL" });
        d.line([8000 + n, 1000 - n], [11000 + n, 4000 - n], { layer: "WALL" });
        d.insert("DOOR_900", [1950, 0], { layer: "DOOR" });
        d.save("gm_ins.dxf");

        const doc = cad.open("gm_ins.dxf");
        const doorH = doc.rawEntities({ layer: "DOOR" })[0].handle;
        const tx = doc.beginEdit();
        tx.moveGuided([doorH], [5100, 2000], { close_jambs: true });
        tx.commit("gm_ins_moved.dxf");
        const tx45 = doc.beginEdit();
        tx45.moveGuided([doorH], [9500, 2500], { close_jambs: true });
        tx45.commit("gm_ins_moved45.dxf");
        doc.close();

        const movedDoc = cad.open("gm_ins_moved.dxf");
        const ins = movedDoc.inserts({ block: "DOOR_900" })[0];
        movedDoc.close();
        const moved45Doc = cad.open("gm_ins_moved45.dxf");
        const ins45 = moved45Doc.inserts({ block: "DOOR_900" })[0];
        moved45Doc.close();
        return { ins, ins45 };
        "#,
    );
    let ins = &gm_out["result"]["ins"];
    let ix = ins["x"].as_f64().unwrap_or(-1.0);
    let iy = ins["y"].as_f64().unwrap_or(-1.0);
    assert!(
        (ix - 5100.0).abs() < 2.0 && (iy - 2000.0).abs() < 2.0,
        "DOOR_900 INSERT drifted off vertical opening center (5100,2000): {ins}"
    );
    let ins45 = &gm_out["result"]["ins45"];
    let i45x = ins45["x"].as_f64().unwrap_or(-1.0);
    let i45y = ins45["y"].as_f64().unwrap_or(-1.0);
    let rot45 = ins45["rotation_deg"]
        .as_f64()
        .or_else(|| ins45["rotation"].as_f64())
        .unwrap_or(0.0);
    assert!(
        (i45x - 9500.0).abs() < 2.0 && (i45y - 2500.0).abs() < 2.0,
        "DOOR_900 INSERT drifted off 45-deg opening center (9500,2500): {ins45}"
    );
    assert!(
        (rot45.rem_euclid(180.0) - 45.0).abs() < 0.5,
        "DOOR_900 INSERT rotation off 45 deg: {ins45}"
    );

    // 4) Real canteen.dwg: frameless sub-views survive schedule table + Contact Sheet <= 80KB & fast
    let canteen_src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs/canteen.dwg");
    if canteen_src.is_file() {
        fs::copy(&canteen_src, td.path().join("canteen.dwg")).expect("copy canteen.dwg");
        let t0 = std::time::Instant::now();
        let c_out = eval_ok(
            td.path(),
            r#"
            const sv = cad.detectSubViews("canteen.dwg");
            const cl = cad.clusterSymbols("canteen.dwg");
            const hasExisting = cl.contact_sheet_items.some(function (it) {
                return !String(it.id).startsWith("PDF_BLK_");
            });
            const hasExploded = cl.contact_sheet_items.some(function (it) {
                return String(it.id).startsWith("PDF_BLK_");
            });
            const sheet = cad.renderContactSheet("canteen.dwg", cl.contact_sheet_items.slice(0, 16), "canteen_sheet.png", {
                cols: 4,
                tile_px: 200,
                max_kb: 80,
            });
            // Also verify degenerate zero-area block 4424 renders quickly without timing out
            const b4424 = cl.existing_insert_items.filter(function (it) { return it.id === "4424"; });
            let s4424 = null;
            if (b4424.length > 0) {
                s4424 = cad.renderContactSheet("canteen.dwg", b4424, "b4424.png", { cols: 1, tile_px: 200, max_kb: 80 });
            }
            return { sv, hasExisting, hasExploded, sheet, s4424 };
            "#,
        );
        let elapsed = t0.elapsed();
        let cr = &c_out["result"];
        assert_eq!(cr["sv"]["frame_count"], 0, "expected frameless canteen.dwg");
        assert!(
            cr["sv"]["sub_view_count"].as_u64().unwrap_or(0) >= 4,
            "canteen.dwg sub-views were killed by table reject: {}",
            cr["sv"]
        );
        assert_eq!(cr["hasExisting"], true, "existing_inserts starved in contact_sheet_items");
        assert_eq!(cr["hasExploded"], true, "PDF_BLK_* missing in contact_sheet_items");
        let skb = cr["sheet"]["size_kb"].as_f64().unwrap_or(999.0);
        assert!(skb <= 80.5, "canteen_sheet.png exceeded max_kb 80: {skb} KB");
        if let Some(s4424) = cr.get("s4424").filter(|v| !v.is_null()) {
            assert_eq!(s4424["ok"], true, "zero-area block 4424 failed: {s4424}");
        }
        assert!(
            elapsed.as_secs() < 240,
            "canteen detectSubViews+clusterSymbols+17-tile renderContactSheet hung in debug profile: {elapsed:?}"
        );
        eprintln!(
            "[canteen.dwg debug profile] sub_views={}, sheet_kb={skb}, total_elapsed={elapsed:?}",
            cr["sv"]["sub_view_count"]
        );
    }
}

#[test]
fn verify_deliverable_fails_specs_that_could_never_fail() {
    let td = tempfile::tempdir().expect("tempdir");
    let out = eval_ok(
        td.path(),
        r#"
        const d = new cad.Drawing({ units: "mm" });
        d.layer("AREA");
        d.polyline([[0, 0], [4000, 0], [4000, 3000], [0, 3000]], { closed: true, layer: "AREA" });
        d.save("room.dxf");
        function codes(rep) { return rep.failures.map(function (f) { return f.code; }); }
        const reps = {
            // Misspelled check / field: previously skipped silently and reported passed.
            typoCheck: cad.verifyDeliverable("room.dxf", { closed_loop: { min_count: 1 } }),
            typoField: cad.verifyDeliverable("room.dxf", { closed_loops: { layer: "AREA", min_cnt: 1 } }),
            emptyLoops: cad.verifyDeliverable("room.dxf", { closed_loops: {} }),
            boolLoops: cad.verifyDeliverable("room.dxf", { closed_loops: true }),
            // A zero-gap claim on a layer with no curves proves nothing.
            wrongLayer: cad.verifyDeliverable("room.dxf", { closed_loops: { layer: "ARAE", zero_open_gaps: true } }),
            blockNoCount: cad.verifyDeliverable("room.dxf", { expected_blocks: [{ name: "DOOR" }] }),
            badAxis: cad.verifyDeliverable("room.dxf", { axis_span: { axis: "z", expected: 4000 } }),
            // Positive: every check well-formed and true.
            good: cad.verifyDeliverable("room.dxf", {
                closed_loops: { layer: "AREA", min_count: 1, max_count: 1, zero_open_gaps: true },
                axis_span: { axis: "x", expected: 4000 },
                expected_entities: { min_total: 1, required_layers: ["AREA"] },
            }),
        };
        const out = {};
        Object.keys(reps).forEach(function (k) { out[k] = { passed: reps[k].passed, codes: codes(reps[k]), checks_run: reps[k].checks_run }; });
        let saveCode = "";
        try {
            d.save("typo_out.dxf", { verify: { closed_loop: { min_count: 1 } } });
        } catch (e) {
            saveCode = e.code || String(e.message || e);
        }
        out.saveCode = saveCode;
        return out;
        "#,
    );
    let r = &out["result"];
    for k in ["typoCheck", "typoField", "emptyLoops", "boolLoops", "blockNoCount", "badAxis"] {
        assert_eq!(r[k]["passed"], false, "{k}: malformed spec passed: {r}");
        assert!(
            r[k]["codes"].as_array().is_some_and(|c| c.iter().any(|x| x == "INVALID_CHECK_SPEC")),
            "{k}: no INVALID_CHECK_SPEC: {r}"
        );
    }
    assert_eq!(r["wrongLayer"]["passed"], false, "empty contour scope passed zero_open_gaps: {r}");
    assert!(
        r["wrongLayer"]["codes"].as_array().is_some_and(|c| c.iter().any(|x| x == "CLOSED_LOOP_SCOPE_EMPTY")),
        "{r}"
    );
    assert_eq!(r["good"]["passed"], true, "well-formed passing spec failed: {r}");
    assert!(r["good"]["checks_run"].as_u64().is_some_and(|n| n >= 4), "{r}");
    assert_eq!(r["saveCode"], "COACH_DELIVERABLE_VERIFICATION_FAILED", "{r}");
    assert!(!td.path().join("typo_out.dxf").exists(), "a save with a malformed verify spec published its file");
}

#[test]
fn guided_copies_in_one_transaction_get_unique_aliases() {
    let td = tempfile::tempdir().expect("tempdir");
    let js = format!(
        "{}{}",
        door_wall_js(false),
        r#"
        const tx = doc.beginEdit();
        tx.copyGuided(doorHandles, [3400, 100], { close_jambs: true });
        // Planned on the staged state: the first copy's cut rail piece x=[3850, 5000] hosts it.
        tx.copyGuided(doorHandles, [4425, 100], { close_jambs: true });
        const ids = tx._ops.filter(function (o) { return o.id; }).map(function (o) { return o.id; });
        tx.commit("two_copies.dxf");
        return { ids: ids, door: bboxes("two_copies.dxf", "DOOR"), wall: bboxes("two_copies.dxf", "WALL") };
        "#
    );
    let out = eval_ok(td.path(), &js);
    let r = &out["result"];
    let ids: Vec<&str> = r["ids"].as_array().expect("ids").iter().filter_map(Value::as_str).collect();
    let unique: std::collections::HashSet<&str> = ids.iter().copied().collect();
    assert_eq!(ids.len(), 4, "{r}");
    assert_eq!(unique.len(), ids.len(), "duplicate copy aliases in one transaction: {ids:?}");
    assert_eq!(
        bbox_rows(&r["door"]),
        vec![
            [1000, 200, 1000, 1100],
            [1000, 200, 1900, 1100],
            [2950, 200, 2950, 1100],
            [2950, 200, 3850, 1100],
            [3975, 200, 3975, 1100],
            [3975, 200, 4875, 1100],
        ],
        "second guided copy not seated in its own opening: {r}"
    );
    // Both copies copy the same source handles in one batch; the second one cuts the rail piece
    // the first one staged, so the committed walls are exactly the two cuts.
    assert_eq!(
        bbox_rows(&r["wall"]),
        vec![
            [0, 0, 1000, 0],
            [0, 200, 1000, 200],
            [1000, 0, 1000, 200],
            [1900, 0, 1900, 200],
            [1900, 0, 2950, 0],
            [1900, 200, 2950, 200],
            [2950, 0, 2950, 200],
            [3850, 0, 3850, 200],
            [3850, 0, 3975, 0],
            [3850, 200, 3975, 200],
            [3975, 0, 3975, 200],
            [4875, 0, 4875, 200],
            [4875, 0, 5000, 0],
            [4875, 200, 5000, 200],
            [5000, 0, 5000, 4000],
            [5200, 0, 5200, 4000],
        ],
        "walls after two guided copies in one transaction: {r}"
    );
}

#[test]
fn guided_copies_rotated_onto_a_perpendicular_wall_commit_in_one_transaction() {
    let td = tempfile::tempdir().expect("tempdir");
    let js = format!(
        "{}{}",
        door_wall_js(false),
        r#"
        const tx = doc.beginEdit();
        // Each copy turns 90 deg onto the vertical wall: the rotate addresses the copy by its
        // alias, so it must carry its own etype for the batch to accept it.
        tx.copyGuided(doorHandles, [5100, 1500], { close_jambs: true });
        tx.copyGuided(doorHandles, [5100, 3000], { close_jambs: true });
        const rotates = tx._ops.filter(function (o) { return o.op === "rotate"; })
            .map(function (o) { return [o.ref || "", o.etype || ""]; });
        tx.commit("rotated_copies.dxf");
        return { rotates: rotates, door: bboxes("rotated_copies.dxf", "DOOR"), wall: bboxes("rotated_copies.dxf", "WALL") };
        "#
    );
    let out = eval_ok(td.path(), &js);
    let r = &out["result"];
    let rotates: Vec<(String, String)> = r["rotates"]
        .as_array()
        .expect("rotates")
        .iter()
        .map(|v| (v[0].as_str().unwrap_or("").to_owned(), v[1].as_str().unwrap_or("").to_owned()))
        .collect();
    assert_eq!(rotates.len(), 4, "{r}");
    assert!(rotates.iter().all(|(alias, etype)| alias.starts_with("guided_copy_") && !etype.is_empty()), "{r}");
    // Opening axis midpoint (1450, 100) lands on (5100, y) and the door turns +90 deg: the hinge
    // sits on the inner face x = 5000 at the opening's lower jamb, the leaf points to -x.
    assert_eq!(
        bbox_rows(&r["door"]),
        vec![
            [1000, 200, 1000, 1100],
            [1000, 200, 1900, 1100],
            [4100, 1050, 5000, 1050],
            [4100, 1050, 5000, 1950],
            [4100, 2550, 5000, 2550],
            [4100, 2550, 5000, 3450],
        ],
        "rotated guided copies not seated in their openings: {r}"
    );
    assert_eq!(
        bbox_rows(&r["wall"]),
        vec![
            [0, 0, 1000, 0],
            [0, 200, 1000, 200],
            [1000, 0, 1000, 200],
            [1900, 0, 1900, 200],
            [1900, 0, 5000, 0],
            [1900, 200, 5000, 200],
            [5000, 0, 5000, 1050],
            [5000, 1050, 5200, 1050],
            [5000, 1950, 5000, 2550],
            [5000, 1950, 5200, 1950],
            [5000, 2550, 5200, 2550],
            [5000, 3450, 5000, 4000],
            [5000, 3450, 5200, 3450],
            [5200, 0, 5200, 1050],
            [5200, 1950, 5200, 2550],
            [5200, 3450, 5200, 4000],
        ],
        "vertical wall not cut once per rotated copy: {r}"
    );
}

#[test]
fn guided_copy_after_guided_move_reads_the_moved_door_and_a_second_move_is_refused() {
    let td = tempfile::tempdir().expect("tempdir");
    let js = format!(
        "{}{}",
        door_wall_js(false),
        r#"
        // Positive: slide the door along its wall, then copy the moved door onto the vertical
        // wall in the same transaction. The copy reads the source as the move left it.
        const tx = doc.beginEdit();
        tx.moveGuided(doorHandles, [3400, 100], { close_jambs: true });
        tx.copyGuided(doorHandles, [5100, 2000], { close_jambs: true });
        tx.commit("move_then_copy.dxf");
        // Negative: a second guided move would edit the same handles twice in one batch.
        const tx2 = doc.beginEdit();
        tx2.moveGuided(doorHandles, [3400, 100], { close_jambs: true });
        let twice = "";
        try {
            tx2.moveGuided(doorHandles, [5100, 2000], { close_jambs: true });
        } catch (e) {
            twice = e.code || String(e.message || e);
        }
        const staged = tx2._ops.length;
        return { door: bboxes("move_then_copy.dxf", "DOOR"), wall: bboxes("move_then_copy.dxf", "WALL"), twice: twice, staged: staged };
        "#
    );
    let out = eval_ok(td.path(), &js);
    let r = &out["result"];
    assert_eq!(
        bbox_rows(&r["door"]),
        vec![
            [2950, 200, 2950, 1100],
            [2950, 200, 3850, 1100],
            [4100, 1550, 5000, 1550],
            [4100, 1550, 5000, 2450],
        ],
        "copy of the moved door not planned from its moved position: {r}"
    );
    assert_eq!(
        bbox_rows(&r["wall"]),
        vec![
            [0, 0, 2950, 0],
            [0, 200, 2950, 200],
            [2950, 0, 2950, 200],
            [3850, 0, 3850, 200],
            [3850, 0, 5000, 0],
            [3850, 200, 5000, 200],
            [5000, 0, 5000, 1550],
            [5000, 1550, 5200, 1550],
            [5000, 2450, 5000, 4000],
            [5000, 2450, 5200, 2450],
            [5200, 0, 5200, 1550],
            [5200, 2450, 5200, 4000],
        ],
        "walls after a guided move and a guided copy in one transaction: {r}"
    );
    assert!(
        r["twice"].as_str().unwrap_or("").contains("COACH_GUIDED_TARGET_ALREADY_EDITED"),
        "a second guided move of the same handles must fail at planning time: {r}"
    );
    // The refused plan staged nothing: only the first move's ops remain.
    let staged = r["staged"].as_u64().expect("staged count");
    assert!(staged > 0, "{r}");
}

#[test]
fn room_graph_openings_must_fit_their_stretch_and_not_overlap() {
    let td = tempfile::tempdir().expect("tempdir");
    let out = eval_ok(
        td.path(),
        r#"
        function attempt(build) {
            try { return { ok: true, openings: build().toWallGraph()._openings.length }; }
            catch (e) { return { ok: false, code: e.code || String(e.message || e) }; }
        }
        function two(doorW, extra) {
            const rg = cad.roomGraph({ thickness: 200 });
            // Shared stretch on x = 4000 is y = [2000, 3000]: 1000 long, 800 clear between walls.
            rg.addRoom("A", { x: 0, y: 0, w: 4000, h: 3000 });
            rg.addRoom("B", { x: 4000, y: 2000, w: 3000, h: 3000 });
            rg.connect("A", "B", { width: doorW });
            if (extra) extra(rg);
            return rg;
        }
        return {
            fits: attempt(function () { return two(800); }),
            tooWide: attempt(function () { return two(801); }),
            duplicate: attempt(function () { return two(600, function (rg) { rg.connect("A", "B", { width: 600 }); }); }),
            windowOnDoor: attempt(function () { return two(600, function (rg) { rg.addWindow("A", "east", { width: 2600 }); }); }),
            windowTooWide: attempt(function () { return two(600, function (rg) { rg.addWindow("B", "north", { width: 2801 }); }); }),
            windowFits: attempt(function () { return two(600, function (rg) { rg.addWindow("B", "north", { width: 2800 }); }); }),
        };
        "#,
    );
    let r = &out["result"];
    assert_eq!(r["fits"]["ok"], true, "{r}");
    assert_eq!(r["tooWide"]["code"], "COACH_OPENING_OUT_OF_BOUNDS", "{r}");
    assert_eq!(r["duplicate"]["code"], "COACH_OPENING_OVERLAP", "{r}");
    assert_eq!(r["windowOnDoor"]["code"], "COACH_OPENING_OVERLAP", "{r}");
    assert_eq!(r["windowTooWide"]["code"], "COACH_OPENING_OUT_OF_BOUNDS", "{r}");
    assert_eq!(r["windowFits"]["openings"], 2, "{r}");
}
