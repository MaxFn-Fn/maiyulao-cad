#![cfg(feature = "cli")]

use acadrust::{
    entities::{LwPolyline, LwVertex, Text},
    types::{Vector2, Vector3},
    CadDocument, DxfWriter, EntityType,
};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn run_raw(args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CADPEEK_") || name.starts_with("MAIYULAO_") {
            cmd.env_remove(key);
        }
    }
    cmd.args(args).output().expect("run maiyulao-cad")
}

fn build_two_sheet_fixture(path: &Path) {
    let mut doc = CadDocument::new();
    for (idx, x0) in [(1, 0.0_f64), (2, 1200.0_f64)] {
        let mut frame = LwPolyline::new();
        frame.is_closed = true;
        frame.add_vertex(LwVertex::new(Vector2::new(x0, 0.0)));
        frame.add_vertex(LwVertex::new(Vector2::new(x0 + 841.0, 0.0)));
        frame.add_vertex(LwVertex::new(Vector2::new(x0 + 841.0, 594.0)));
        frame.add_vertex(LwVertex::new(Vector2::new(x0, 594.0)));
        doc.add_entity(EntityType::LwPolyline(frame))
            .expect("add frame");

        for (value, dx, y) in [
            (format!("SHEET-{idx:02}"), 200.0, 300.0),
            ("FLOOR PLAN".to_string(), 200.0, 260.0),
            ("SCALE 1:100".to_string(), 400.0, 60.0),
        ] {
            let mut label = Text::new();
            label.value = value;
            label.insertion_point = Vector3::new(x0 + dx, y, 0.0);
            label.height = 15.0;
            label.common.layer = "0".to_string();
            doc.add_entity(EntityType::Text(label)).expect("add label");
        }
    }
    DxfWriter::new(&doc).write_to_file(path).expect("write dxf");
}

fn files_with_ext(dir: &Path, ext: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read dir {}: {e}", dir.display()))
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case(ext))
        })
        .collect();
    out.sort();
    out
}

fn read_header(path: &Path) -> (Vec<u8>, Vec<u8>) {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let head = bytes.iter().take(8).copied().collect();
    (head, bytes)
}

fn assert_png(path: &Path) {
    let (head, _) = read_header(path);
    assert!(
        head.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
        "{} must be a real PNG: {head:?}",
        path.display()
    );
}

fn assert_dwg(path: &Path) {
    let (head, _) = read_header(path);
    assert!(
        head.starts_with(b"AC10"),
        "{} must be a native DWG (AC10xx header): {head:?}",
        path.display()
    );
}

fn assert_pdf(path: &Path) {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    assert!(
        bytes.starts_with(b"%PDF-"),
        "{} must be a PDF",
        path.display()
    );
}

fn json_items(val: &Value) -> &[Value] {
    val["items"].as_array().expect("items array")
}

fn manifest_items(out_dir: &Path) -> Value {
    serde_json::from_slice(
        &std::fs::read(out_dir.join("frames.json")).expect("read out_dir/frames.json"),
    )
    .expect("parse frames.json")
}

/// #918: `--split-frames` + `--export-cad-dir` must follow the same output plan as plain
/// `--split-frames` (PNG stays PNG, PDF is per-frame + frames_all.pdf regardless of whether
/// the output directory pre-exists) with physical CAD files as extra artifacts.
#[test]
fn split_frames_with_export_cad_dir_uses_unified_output_plan() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    let dxf = dir.path().join("two-sheets.dxf");
    build_two_sheet_fixture(&dxf);
    let dxf_s = dxf.to_str().expect("utf8 path");

    // 1. --format png + --export-cad-dir into fresh directories: real PNGs (never JPEG) + DWGs.
    let png_out = dir.path().join("png-out");
    let cad_a = dir.path().join("cad-a");
    let out_png = run_raw(&[
        "render",
        dxf_s,
        "-o",
        png_out.to_str().unwrap(),
        "--split-frames",
        "--format",
        "png",
        "--export-cad-dir",
        cad_a.to_str().unwrap(),
        "--json",
    ]);
    assert!(
        out_png.status.success(),
        "png split-frames+cad failed: {}",
        String::from_utf8_lossy(&out_png.stderr)
    );
    let val_png: Value = serde_json::from_slice(&out_png.stdout).expect("json");
    assert_eq!(val_png["out_dir"], png_out.to_str().unwrap(), "{val_png}");
    let items = json_items(&val_png);
    assert_eq!(items.len(), 2, "{val_png}");
    assert!(
        items
            .iter()
            .all(|it| it["png_path"].as_str().is_some() && it["jpg_path"].is_null()),
        "every frame must be PNG, not JPEG: {items:?}"
    );
    assert!(
        items.iter().all(|it| it["cad_path"].as_str().is_some()),
        "every frame must carry cad_path: {items:?}"
    );
    let pngs = files_with_ext(&png_out, "png");
    assert_eq!(pngs.len(), 2, "expected 2 per-frame PNGs: {pngs:?}");
    for p in &pngs {
        assert_png(p);
    }
    let jpgs = files_with_ext(&png_out, "jpg");
    assert!(jpgs.is_empty(), "PNG mode must not write JPEG files: {jpgs:?}");
    let dwgs = files_with_ext(&cad_a, "dwg");
    assert_eq!(dwgs.len(), 2, "expected 2 per-frame DWGs: {dwgs:?}");
    for p in &dwgs {
        assert_dwg(p);
    }
    // The canonical manifest reflects both artifacts.
    let manifest = manifest_items(&png_out);
    assert!(
        manifest["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|it| it["png_path"].is_string() && it["cad_path"].is_string()),
        "out_dir/frames.json must include cad_path: {manifest}"
    );

    // 2. --format pdf + --export-cad-dir into a non-existent output directory:
    //    out is a directory with per-frame PDFs + frames_all.pdf (not an extension-less file).
    let pdf_out = dir.path().join("pdf-out");
    let cad_b = dir.path().join("cad-b");
    let out_pdf = run_raw(&[
        "render",
        dxf_s,
        "-o",
        pdf_out.to_str().unwrap(),
        "--split-frames",
        "--format",
        "pdf",
        "--export-cad-dir",
        cad_b.to_str().unwrap(),
        "--json",
    ]);
    assert!(
        out_pdf.status.success(),
        "pdf split-frames+cad failed: {}",
        String::from_utf8_lossy(&out_pdf.stderr)
    );
    let val_pdf: Value = serde_json::from_slice(&out_pdf.stdout).expect("json");
    assert!(pdf_out.is_dir(), "out must be a directory: {pdf_out:?}");
    assert_eq!(
        val_pdf["combined_pdf_path"].as_str(),
        Some(pdf_out.join("frames_all.pdf").to_str().unwrap()),
        "{val_pdf}"
    );
    assert_pdf(&pdf_out.join("frames_all.pdf"));
    let items = json_items(&val_pdf);
    assert_eq!(items.len(), 2, "{val_pdf}");
    assert!(
        items.iter().all(|it| it["pdf_path"].as_str().is_some()),
        "every frame must have a per-frame pdf_path: {items:?}"
    );
    assert_eq!(
        files_with_ext(&pdf_out, "pdf").len(),
        3,
        "expected 2 per-frame PDFs + frames_all.pdf"
    );
    assert_eq!(files_with_ext(&cad_b, "dwg").len(), 2);
    for p in files_with_ext(&cad_b, "dwg") {
        assert_dwg(&p);
    }

    // 3. Same PDF plan when the output directory already exists.
    let exists = dir.path().join("exists");
    std::fs::create_dir_all(&exists).expect("pre-create output dir");
    let cad_c = dir.path().join("cad-c");
    let out_pdf2 = run_raw(&[
        "render",
        dxf_s,
        "-o",
        exists.to_str().unwrap(),
        "--split-frames",
        "--format",
        "pdf",
        "--export-cad-dir",
        cad_c.to_str().unwrap(),
        "--json",
    ]);
    assert!(
        out_pdf2.status.success(),
        "existing-dir split-frames+cad failed: {}",
        String::from_utf8_lossy(&out_pdf2.stderr)
    );
    let val_pdf2: Value = serde_json::from_slice(&out_pdf2.stdout).expect("json");
    assert_eq!(
        val_pdf2["combined_pdf_path"].as_str(),
        Some(exists.join("frames_all.pdf").to_str().unwrap()),
        "{val_pdf2}"
    );
    assert_pdf(&exists.join("frames_all.pdf"));
    assert_eq!(
        files_with_ext(&exists, "pdf").len(),
        3,
        "existing dir must get the same 2 per-frame PDFs + frames_all.pdf"
    );
    assert_eq!(files_with_ext(&cad_c, "dwg").len(), 2);
}

/// #918: invalid `--format` / `--cad-format` must be rejected before any output is written,
/// even when `--export-cad-dir` is present.
#[test]
fn split_frames_with_export_cad_dir_rejects_invalid_formats_before_writing() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    let dxf = dir.path().join("two-sheets.dxf");
    build_two_sheet_fixture(&dxf);
    let dxf_s = dxf.to_str().expect("utf8 path");

    let invalid_out = dir.path().join("invalid");
    let cad_d = dir.path().join("cad-d");
    let out_bad_fmt = run_raw(&[
        "render",
        dxf_s,
        "-o",
        invalid_out.to_str().unwrap(),
        "--split-frames",
        "--format",
        "bogus",
        "--export-cad-dir",
        cad_d.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(
        out_bad_fmt.status.code(),
        Some(2),
        "invalid --format must exit 2: {}",
        String::from_utf8_lossy(&out_bad_fmt.stderr)
    );
    let err_json: Value = serde_json::from_slice(&out_bad_fmt.stdout).expect("json error");
    assert_eq!(err_json["ok"], false, "{err_json}");
    assert_eq!(err_json["error_code"], "INVALID_ARGS", "{err_json}");
    assert!(!invalid_out.exists(), "no raster output may be written");
    assert!(!cad_d.exists(), "no CAD output may be written");

    let invalid_cad_out = dir.path().join("invalid-cad");
    let cad_e = dir.path().join("cad-e");
    let out_bad_cad = run_raw(&[
        "render",
        dxf_s,
        "-o",
        invalid_cad_out.to_str().unwrap(),
        "--split-frames",
        "--format",
        "png",
        "--export-cad-dir",
        cad_e.to_str().unwrap(),
        "--cad-format",
        "bogus",
        "--json",
    ]);
    assert_eq!(
        out_bad_cad.status.code(),
        Some(2),
        "invalid --cad-format must exit 2: {}",
        String::from_utf8_lossy(&out_bad_cad.stderr)
    );
    let err_json: Value = serde_json::from_slice(&out_bad_cad.stdout).expect("json error");
    assert_eq!(err_json["ok"], false, "{err_json}");
    assert_eq!(err_json["error_code"], "INVALID_ARGS", "{err_json}");
    assert!(!invalid_cad_out.exists(), "no raster output may be written");
    assert!(!cad_e.exists(), "no CAD output may be written");
}

/// #918: `--cad-format` resolves through one rule on every `--export-cad-dir` route:
/// blank means the default `dwg`, case/whitespace are ignored, and the standalone CAD route
/// no longer refuses a value the split-frames route (and the writer itself) accepts.
#[test]
fn export_cad_dir_cad_format_resolves_identically_on_both_routes() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    let dxf = dir.path().join("two-sheets.dxf");
    build_two_sheet_fixture(&dxf);
    let dxf_s = dxf.to_str().expect("utf8 path");

    for (label, fmt, ext) in [("blank", "", "dwg"), ("upper", "DXF", "dxf")] {
        // Split-frames route.
        let out = dir.path().join(format!("split-{label}"));
        let cad = dir.path().join(format!("split-cad-{label}"));
        let o = run_raw(&[
            "render",
            dxf_s,
            "-o",
            out.to_str().unwrap(),
            "--split-frames",
            "--format",
            "png",
            "--export-cad-dir",
            cad.to_str().unwrap(),
            "--cad-format",
            fmt,
            "--json",
        ]);
        assert!(
            o.status.success(),
            "split route cad_format {fmt:?} failed: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        assert_eq!(files_with_ext(&cad, ext).len(), 2, "split route {fmt:?} -> .{ext}");

        // Standalone ExportCad route.
        let cad2 = dir.path().join(format!("cad-only-{label}"));
        let o2 = run_raw(&[
            "render",
            dxf_s,
            "-o",
            dir.path().join(format!("unused-{label}.png")).to_str().unwrap(),
            "--export-cad-dir",
            cad2.to_str().unwrap(),
            "--cad-format",
            fmt,
            "--json",
        ]);
        assert!(
            o2.status.success(),
            "ExportCad route cad_format {fmt:?} failed: {}",
            String::from_utf8_lossy(&o2.stderr)
        );
        let n = files_with_ext(&cad2, ext).len();
        assert_eq!(n, 2, "ExportCad route {fmt:?} -> .{ext}");
        for p in files_with_ext(&cad2, ext) {
            if ext == "dwg" {
                assert_dwg(&p);
            }
        }
    }

    // Negative: an unknown value is refused on the standalone route too, before writing.
    let cad_bad = dir.path().join("cad-only-bad");
    let bad = run_raw(&[
        "render",
        dxf_s,
        "-o",
        dir.path().join("unused-bad.png").to_str().unwrap(),
        "--export-cad-dir",
        cad_bad.to_str().unwrap(),
        "--cad-format",
        "dwgx",
        "--json",
    ]);
    assert_eq!(bad.status.code(), Some(2), "{}", String::from_utf8_lossy(&bad.stderr));
    let err_json: Value = serde_json::from_slice(&bad.stdout).expect("json error");
    assert_eq!(err_json["error_code"], "INVALID_ARGS", "{err_json}");
    assert!(!cad_bad.exists(), "no CAD output may be written");
}
