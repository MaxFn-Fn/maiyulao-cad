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
