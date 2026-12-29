use crate::pdf_curves::PdfCurveMode;
use crate::pdf_ingest::{load_single_pdf_page_for_export, PdfScaleMode};
use acadrust::entities::{Circle, Line, LwPolyline, Text, Viewport};
use acadrust::{CadDocument, DxfWriter, EntityType, Vector2, Vector3};

fn sheets() -> CadDocument {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    doc.add_entity(EntityType::Line(Line::from_coords(
        10000., 20000., 0., 30000., 20000., 0.,
    )))
    .unwrap();
    doc.add_entity(EntityType::Circle(Circle::from_coords(
        13000., 22000., 0., 1000.,
    )))
    .unwrap();
    doc.add_entity(EntityType::Text(
        Text::with_value("MODEL-ONLY".to_string(), Vector3::new(12000., 16500., 0.))
            .with_height(500.),
    ))
    .unwrap();
    for (id, x, label) in [(2, 0., "SHEET-A"), (3, 1000., "SHEET-B")] {
        let mut frame = LwPolyline::new();
        frame.close();
        for (dx, y) in [(0., 0.), (841., 0.), (841., 594.), (0., 594.)] {
            frame.add_point(Vector2::new(x + dx, y));
        }
        doc.add_entity_to_layout(EntityType::LwPolyline(frame), "Layout1")
            .unwrap();
        let mut vp = Viewport::with_size(Vector3::new(x + 420., 300., 0.), 600., 400.);
        vp.id = id;
        vp.view_center = Vector3::new(20000., 20000., 0.);
        vp.view_height = if id == 2 { 40000. } else { 80000. };
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Layout1")
            .unwrap();
        for (y, value) in [(20., "1:100"), (45., label), (70., "PLAN")] {
            let text =
                Text::with_value(value.to_string(), Vector3::new(x + 620., y, 0.)).with_height(10.);
            doc.add_entity_to_layout(EntityType::Text(text), "Layout1")
                .unwrap();
        }
    }
    doc
}

#[test]
fn sheet_scale_tracks_cropped_details_without_imposing_a_page_scale() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("sheets.dxf");
    let pdf = tmp.path().join("sheets.pdf");
    DxfWriter::new(&sheets()).write_to_file(&src).unwrap();
    // The unscaled control exactly fills the landscape drawing width
    // between the two 22 pt margins at one paper unit per millimetre.
    let unscaled_width = (1190.55 - 44.) * 25.4 / 72.;
    let frames = [
        ("first".to_string(), (0., 0., 841., 594.)),
        ("second".to_string(), (1000., 0., 1841., 594.)),
        ("portrait".to_string(), (90., -160., 750., 760.)),
        ("both".to_string(), (240., 0., 1800., 594.)),
        (
            "control".to_string(),
            (220., 160., 220. + unscaled_width, 440.),
        ),
        ("edge".to_string(), (0., 0., 1120., 594.)),
    ];
    super::super::export_pdf_frames(
        src.to_str().unwrap(),
        pdf.to_str().unwrap(),
        "Layout1",
        false,
        "color",
        &frames,
        None,
        None,
    )
    .unwrap();
    for page in [1, 2, 3, 5, 6] {
        let imported =
            load_single_pdf_page_for_export(&pdf, page, PdfScaleMode::Auto, PdfCurveMode::Native)
                .unwrap();
        let lengths: Vec<_> = imported
            .doc
            .entities()
            .filter_map(|e| match e {
                EntityType::Line(l) => Some((l.end.x - l.start.x).hypot(l.end.y - l.start.y)),
                _ => None,
            })
            .collect();
        let diameters: Vec<_> = imported
            .doc
            .entities()
            .filter_map(|e| match e {
                EntityType::Circle(c) => Some(2. * c.radius),
                _ => None,
            })
            .collect();
        assert!(
            lengths.iter().any(|l| (l - 20000.).abs() < 1.),
            "page {page}: {lengths:?}, {diameters:?}, {}",
            imported.scale_source
        );
        assert!(
            diameters.iter().any(|d| (d - 2000.).abs() < 1.),
            "page {page}: {diameters:?}"
        );
        assert_eq!(imported.scale_source, "pdf_vp_measure");
        assert_eq!(imported.doc.header.insertion_units, 4);
        if page == 5 {
            assert!((imported.scale_ratio.unwrap() - 100.).abs() < 0.01);
        }
    }
    let mixed =
        load_single_pdf_page_for_export(&pdf, 4, PdfScaleMode::Auto, PdfCurveMode::Native).unwrap();
    assert_eq!(mixed.scale_ratio, None);
    assert_eq!(mixed.scale_source, "frame_viewport_uncalibrated");
    assert_eq!(mixed.doc.header.insertion_units, 0);
    assert_detail_extents(&pdf);
}

fn assert_detail_extents(pdf: &std::path::Path) {
    // The left viewport is clipped by 120 paper units, the right one is intact.
    let parsed = lopdf::Document::load(pdf).unwrap();
    let page = parsed.get_dictionary(parsed.get_pages()[&4]).unwrap();
    let entries = page
        .get(b"VP")
        .expect("missing per-view measurements")
        .as_array()
        .unwrap();
    assert_eq!(entries.len(), 2);
    let mut spans = Vec::new();
    for entry in entries {
        let dict = entry.as_dict().unwrap();
        let bbox = dict.get(b"BBox").unwrap().as_array().unwrap();
        let width = bbox[2].as_float_f64().unwrap() - bbox[0].as_float_f64().unwrap();
        let height = bbox[3].as_float_f64().unwrap() - bbox[1].as_float_f64().unwrap();
        let measure = parsed
            .get_dictionary(dict.get(b"Measure").unwrap().as_reference().unwrap())
            .unwrap();
        let unit = measure.get(b"X").unwrap().as_array().unwrap()[0]
            .as_dict()
            .unwrap();
        let k = unit.get(b"C").unwrap().as_float_f64().unwrap();
        spans.push((width * k, height * k));
    }
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    for ((width, height), (w, h)) in spans.into_iter().zip([(48000., 40000.), (120000., 80000.)]) {
        assert!((width - w).abs() < 1., "{width}");
        assert!((height - h).abs() < 1., "{height}");
    }
}

#[test]
fn sheet_scale_split_pdf_survives_page_fit_and_honours_explicit_import() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("two.dxf");
    DxfWriter::new(&sheets()).write_to_file(&src).unwrap();
    let split = crate::batch_frames::split_frames_export_rs(
        src.to_str().unwrap(),
        tmp.path().to_str().unwrap(),
        "Layout1",
        false,
        "color",
        800,
        100,
        true,
        None,
        None,
        false,
    )
    .unwrap();
    assert_eq!(split.items.len(), 2);
    let path = std::path::Path::new(split.items[0].pdf_path.as_deref().unwrap());
    let read = |mode| load_single_pdf_page_for_export(path, 1, mode, PdfCurveMode::Native).unwrap();
    let auto = read(PdfScaleMode::Auto);
    let paper = read(PdfScaleMode::Paper);
    let fixed = read(PdfScaleMode::Fixed(100.));
    let length = |doc: &CadDocument| {
        doc.entities()
            .find_map(|e| match e {
                EntityType::Line(l) => Some((l.end.x - l.start.x).hypot(l.end.y - l.start.y)),
                _ => None,
            })
            .unwrap()
    };
    assert!((length(&auto.doc) - 20000.).abs() < 1.);
    assert_eq!(paper.scale_ratio, None);
    assert_eq!(fixed.scale_source, "explicit");
    assert!((length(&fixed.doc) - 100. * length(&paper.doc)).abs() < 0.01);
    assert!((length(&fixed.doc) - 9201.36).abs() < 1.);
}

#[test]
fn sheet_scale_fitted_label_alone_cannot_calibrate_unitless_geometry() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("unitless.dxf");
    let pdf = tmp.path().join("unitless.pdf");
    let mut doc = sheets();
    doc.header.insertion_units = 0;
    DxfWriter::new(&doc).write_to_file(&src).unwrap();
    super::super::export_pdf_impl(
        src.to_str().unwrap(),
        pdf.to_str().unwrap(),
        "Layout1",
        false,
        "color",
        Some((1000., 0., 1841., 594.)),
        None,
        None,
        false,
    )
    .unwrap();
    let back =
        load_single_pdf_page_for_export(&pdf, 1, PdfScaleMode::Auto, PdfCurveMode::Native).unwrap();
    assert_eq!(back.scale_ratio, None);
    assert_eq!(back.doc.header.insertion_units, 0);
    assert_eq!(back.scale_source, "frame_viewport_uncalibrated");
}

fn view(bounds: [f64; 4], mm_per_pt: f64) -> super::ViewMeasure {
    super::ViewMeasure { bounds, mm_per_pt }
}

#[test]
fn sheet_scale_overlap_rejects_only_disagreeing_views_sharing_area() {
    use super::conflicting_overlap as clash;
    let main = view([100., 100., 700., 500.], 35.28);
    assert!(!clash(&[]));
    assert!(!clash(&[main]));
    // A nested detail at another scale cannot be resolved by /VP order.
    assert!(clash(&[view([300., 200., 400., 300.], 17.64), main]));
    assert!(clash(&[main, view([300., 200., 400., 300.], 17.64)]));
    // The smallest positive overlap is still a shared region.
    let sliver = 700. - f64::EPSILON * 512.;
    assert!(sliver < 700.);
    assert!(clash(&[main, view([sliver, 100., 900., 500.], 17.64)]));
    assert!(clash(&[main, view([sliver, 499., 900., 900.], 17.64)]));
    // Shared edges and corners enclose no area; disjoint views never clash.
    assert!(!clash(&[main, view([700., 100., 900., 500.], 17.64)]));
    assert!(!clash(&[main, view([700., 500., 900., 800.], 17.64)]));
    assert!(!clash(&[main, view([800., 100., 900., 500.], 17.64)]));
    // Views with one scale agree wherever they overlap.
    assert!(!clash(&[main, view([300., 200., 400., 300.], 35.28)]));
    // Any disagreeing pair spoils the set, not just neighbours in order.
    assert!(clash(&[
        view([300., 200., 400., 300.], 17.64),
        view([800., 100., 900., 500.], 17.64),
        main,
    ]));
}

#[test]
fn sheet_scale_nested_detail_at_another_scale_publishes_no_viewport() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("nested.dxf");
    let pdf = tmp.path().join("nested.pdf");
    let mut doc = sheets();
    // A 1:50 detail inside SHEET-A's 1:100 viewport.
    let mut detail = Viewport::with_size(Vector3::new(420., 300., 0.), 200., 150.);
    detail.id = 4;
    detail.view_center = Vector3::new(13000., 22000., 0.);
    detail.view_height = 7500.;
    doc.add_entity_to_layout(EntityType::Viewport(Box::new(detail)), "Layout1").unwrap();
    DxfWriter::new(&doc).write_to_file(&src).unwrap();
    let frames = [
        ("nested".to_string(), (0., 0., 841., 594.)),
        ("intact".to_string(), (1000., 0., 1841., 594.)),
    ];
    super::super::export_pdf_frames(
        src.to_str().unwrap(),
        pdf.to_str().unwrap(),
        "Layout1",
        false,
        "color",
        &frames,
        None,
        None,
    )
    .unwrap();
    let parsed = lopdf::Document::load(&pdf).unwrap();
    let pages = parsed.get_pages();
    let nested = parsed.get_dictionary(pages[&1]).unwrap();
    assert!(nested.get(b"VP").is_err(), "overlapping scales must not publish /VP");
    assert!(nested.get(b"MaiyulaoUncalibratedFrame").unwrap().as_bool().unwrap());
    let intact = parsed.get_dictionary(pages[&2]).unwrap();
    assert_eq!(intact.get(b"VP").unwrap().as_array().unwrap().len(), 1);
    assert!(intact.get(b"MaiyulaoUncalibratedFrame").is_err());
    let back =
        load_single_pdf_page_for_export(&pdf, 1, PdfScaleMode::Auto, PdfCurveMode::Native).unwrap();
    assert_eq!(back.scale_ratio, None);
    assert_eq!(back.scale_source, "frame_viewport_uncalibrated");
    assert_eq!(back.doc.header.insertion_units, 0);
    let sibling =
        load_single_pdf_page_for_export(&pdf, 2, PdfScaleMode::Auto, PdfCurveMode::Native).unwrap();
    assert_eq!(sibling.scale_source, "pdf_vp_measure");
    assert_eq!(sibling.doc.header.insertion_units, 4);
}
