//! Bounds of PDF, DWF and DGN underlays.
use super::*;
use acadrust::entities::{Underlay, UnderlayDisplayFlags};
use acadrust::types::{Vector2, Vector3};

const EXTENT_UNKNOWN: &str = "underlay_extent_unknown";

/// The number of emitted underlay rows that stand on the insertion point alone.
///
/// Counted from the final rows rather than while visiting, so an underlay dropped by an XCLIP, the
/// coordinate guard or the entity budget is not reported, and a row replayed from a shared viewport
/// snapshot without a second visit is still reported once per row. A missing extent concerns only bounds, never the
/// wire lengths or areas.
pub(in crate::scene_ir) fn count_unknown_extents(rows: &[SceneEntity]) -> usize {
    rows.iter().filter(|row| stands_on_insertion_point(row)).count()
}

/// Only [`BuildCtx::visit_underlay`] emits `UNDERLAY` rows, and it emits a single point exactly
/// when no clip boundary gives the extent; a clip boundary always yields at least four points.
fn stands_on_insertion_point(row: &SceneEntity) -> bool {
    row.etype == "UNDERLAY"
        && matches!(row.representation, Representation::BoundingBox)
        && row.points.len() == 1
}

pub(in crate::scene_ir) fn unknown_extents_reason(count: usize) -> Option<String> {
    (count > 0).then(|| format!("{EXTENT_UNKNOWN}({count})"))
}

/// The clip boundary in the coordinates of the owner. Without an active one the whole page is
/// shown, and the drawing does not store its size.
fn clip_outline(underlay: &Underlay) -> Option<Vec<Vector3>> {
    if !underlay.flags.contains(UnderlayDisplayFlags::CLIPPING) {
        return None;
    }
    match *underlay.clip_boundary_vertices.as_slice() {
        [] | [_] => None,
        // Opposite corners of a rectangle along the axes of the page.
        [a, b] => {
            let mut rectangle = underlay.clone();
            rectangle.clip_boundary_vertices =
                vec![a, Vector2::new(b.x, a.y), b, Vector2::new(a.x, b.y)];
            Some(rectangle.world_clip_boundary())
        }
        _ => Some(underlay.world_clip_boundary()),
    }
}

impl BuildCtx<'_> {
    /// One row per underlay: its clip boundary, or the insertion point alone. The rows that stand on
    /// the insertion point alone are counted by [`count_unknown_extents`].
    pub(super) fn visit_underlay(
        &mut self,
        underlay: &Underlay,
        leaf: LeafVisitCtx<'_>,
    ) -> Option<[f64; 4]> {
        let outline = clip_outline(underlay).unwrap_or_else(|| vec![underlay.insertion_point]);
        let points: Vec<[f64; 2]> = outline
            .into_iter()
            .map(|p| leaf.world.apply_xyz_xy(p.x, p.y, p.z).into())
            .collect();
        let bbox = bbox_from_points(&points)?;
        self.push_entity(
            SceneEntity {
                representation: Representation::BoundingBox,
                handle: leaf.handle,
                handle_hex: leaf.handle_hex,
                etype: leaf.etype,
                layer: leaf.layer,
                space: leaf.space.to_string(),
                block_path: Arc::clone(leaf.block_path),
                bbox,
                points,
                ..Default::default()
            },
            leaf.clips,
        );
        Some(bbox)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{Insert, Line, UnderlayType};

    fn underlay(x: f64, y: f64) -> Underlay {
        Underlay::at_point(UnderlayType::Pdf, Vector3::new(x, y, 0.0))
    }

    fn scene(doc: &CadDocument) -> NormalizedScene {
        build_normalized_scene_with_opts(doc, None, "Model", false, &[]).unwrap()
    }

    fn boxes(scene: &NormalizedScene) -> Vec<[f64; 4]> {
        scene.entities.iter().filter(|e| e.etype == "UNDERLAY").map(|e| e.bbox).collect()
    }

    fn assert_box(got: [f64; 4], want: [f64; 4]) {
        assert!(got.iter().zip(&want).all(|(a, b)| (a - b).abs() < 1e-9), "{got:?} != {want:?}");
    }

    #[test]
    fn underlay_without_a_clip_boundary_reports_its_unknown_extent() {
        // The origin is where a page is attached by default.
        for (x, y) in [(0.0, 0.0), (16.0, 15.0)] {
            let mut doc = CadDocument::new();
            doc.add_entity(EntityType::Underlay(underlay(x, y))).unwrap();
            let scene = scene(&doc);
            assert_eq!(boxes(&scene), [[x, y, x, y]]);
            assert_eq!(scene.degraded_reasons(), ["underlay_extent_unknown(1)"]);
            assert!(scene.quantity_degradations().is_empty());
        }
    }

    #[test]
    fn stored_vertices_bound_the_underlay_only_while_clipping_is_on() {
        let mut page = underlay(10.0, 20.0);
        page.set_rectangular_clip(Vector2::new(1.0, 0.0), Vector2::new(3.0, 1.0));
        page.set_scale(2.0);
        page.rotation = std::f64::consts::FRAC_PI_4;
        let corners = page.clip_boundary_vertices.clone();
        for (vertices, clipping) in [(corners.clone(), true), (vec![corners[0], corners[2]], true), (corners, false)] {
            page.clip_boundary_vertices = vertices;
            page.flags.set(UnderlayDisplayFlags::CLIPPING, clipping);
            let mut doc = CadDocument::new();
            doc.add_entity(EntityType::Underlay(page.clone())).unwrap();
            let scene = scene(&doc);
            let [bbox] = boxes(&scene)[..] else { panic!("one underlay row") };
            if clipping {
                // Corners 2,0 6,0 6,2 2,2 turned by 45 degrees.
                let s = std::f64::consts::SQRT_2;
                assert_box(bbox, [10.0, 20.0 + s, 10.0 + 3.0 * s, 20.0 + 4.0 * s]);
                assert!(scene.degraded_reasons().is_empty(), "{:?}", scene.degraded_reasons());
            } else {
                assert_eq!(bbox, [10.0, 20.0, 10.0, 20.0]);
                assert_eq!(scene.degraded_reasons(), ["underlay_extent_unknown(1)"]);
            }
        }
    }

    #[test]
    fn canonical_view_reports_the_unknown_extent_of_an_unclipped_underlay() {
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Underlay(underlay(5.0, 7.0))).unwrap();
        let scene = scene(&doc);
        let view = scene.to_canonical_scene();
        assert_eq!(view.diagnostics.degraded_reasons, ["underlay_extent_unknown(1)"]);
        // The budget-denied empty view keeps the same geometry reasons ahead of its own.
        let denied = crate::memory_budget::with_test_limit(1, || scene.canonical_scene());
        assert_eq!(
            denied.diagnostics.degraded_reasons.first().map(String::as_str),
            Some("underlay_extent_unknown(1)"),
            "{:?}",
            denied.diagnostics.degraded_reasons
        );
    }

    #[test]
    fn canonical_view_of_a_clipped_underlay_is_not_degraded() {
        let mut page = underlay(0.0, 0.0);
        page.set_rectangular_clip(Vector2::new(0.0, 0.0), Vector2::new(4.0, 3.0));
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Underlay(page)).unwrap();
        let scene = scene(&doc);
        let view = scene.to_canonical_scene();
        assert!(view.diagnostics.degraded_reasons.is_empty(), "{:?}", view.diagnostics.degraded_reasons);
    }

    #[test]
    fn clip_bounds_hold_at_tiny_and_huge_scales() {
        // Rectangle 0,0..4,3 on the page; the scale multiplies it about the insertion point.
        for (scale, origin) in [(1e-6, [1e-3, -2e-3]), (1e6, [-5e8, 3e8])] {
            let mut page = underlay(origin[0], origin[1]);
            page.set_rectangular_clip(Vector2::new(0.0, 0.0), Vector2::new(4.0, 3.0));
            page.set_scale(scale);
            let mut doc = CadDocument::new();
            doc.add_entity(EntityType::Underlay(page)).unwrap();
            let scene = scene(&doc);
            let [bbox] = boxes(&scene)[..] else { panic!("one underlay row") };
            let want = [origin[0], origin[1], origin[0] + 4.0 * scale, origin[1] + 3.0 * scale];
            let tol = 1e-9 * want.iter().fold(1.0_f64, |m, v| m.max(v.abs()));
            assert!(bbox.iter().zip(&want).all(|(a, b)| (a - b).abs() <= tol), "{bbox:?} != {want:?}");
            assert!(scene.degraded_reasons().is_empty(), "{:?}", scene.degraded_reasons());
        }
    }

    #[test]
    fn nested_blocks_transform_and_count_each_unclipped_placement() {
        // INNER holds the page; OUTER places INNER twice; the model places OUTER once, scaled.
        fn add_block(doc: &mut CadDocument, name: &str) -> acadrust::types::Handle {
            let mut record = acadrust::tables::BlockRecord::new(name);
            record.handle = doc.allocate_handle();
            let handle = record.handle;
            doc.block_records.add(record).unwrap();
            handle
        }
        let mut doc = CadDocument::new();
        let inner = add_block(&mut doc, "INNER");
        let outer = add_block(&mut doc, "OUTER");
        let mut page = EntityType::Underlay(underlay(1.0, 1.0));
        page.common_mut().owner_handle = inner;
        doc.add_entity(page).unwrap();
        for x in [10.0, 20.0] {
            let mut insert = EntityType::Insert(Insert::new("INNER", Vector3::new(x, 0.0, 0.0)));
            insert.common_mut().owner_handle = outer;
            doc.add_entity(insert).unwrap();
        }
        let mut top = Insert::new("OUTER", Vector3::new(1000.0, 0.0, 0.0));
        top.set_x_scale(2.0);
        top.set_y_scale(2.0);
        doc.add_entity(EntityType::Insert(top)).unwrap();
        let scene = scene(&doc);
        assert_eq!(boxes(&scene), [[1022.0, 2.0, 1022.0, 2.0], [1042.0, 2.0, 1042.0, 2.0]]);
        assert_eq!(scene.degraded_reasons(), ["underlay_extent_unknown(2)"]);
        assert!(scene.quantity_degradations().is_empty(), "{:?}", scene.quantity_degradations());
    }

    #[test]
    fn an_underlay_rejected_by_the_coordinate_guard_is_not_counted() {
        // Beyond the safe coordinate range the row is skipped, so nothing of it is in the bounds.
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Underlay(underlay(1e300, 0.0))).unwrap();
        doc.add_entity(EntityType::Underlay(underlay(2.0, 3.0))).unwrap();
        let scene = scene(&doc);
        assert_eq!(boxes(&scene), [[2.0, 3.0, 2.0, 3.0]]);
        let reasons = scene.degraded_reasons();
        assert!(reasons.iter().any(|r| r == "underlay_extent_unknown(1)"), "{reasons:?}");
        assert!(!reasons.iter().any(|r| r == "underlay_extent_unknown(2)"), "{reasons:?}");
    }

    #[test]
    fn a_single_stored_clip_vertex_is_not_an_extent() {
        let mut page = underlay(3.0, 4.0);
        page.clip_boundary_vertices = vec![Vector2::new(9.0, 9.0)];
        page.flags.set(UnderlayDisplayFlags::CLIPPING, true);
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Underlay(page)).unwrap();
        let scene = scene(&doc);
        assert_eq!(boxes(&scene), [[3.0, 4.0, 3.0, 4.0]]);
        assert_eq!(scene.degraded_reasons(), ["underlay_extent_unknown(1)"]);
    }

    #[test]
    fn every_placed_underlay_counts() {
        let mut doc = CadDocument::new();
        let mut record = acadrust::tables::BlockRecord::new("SHEET");
        record.handle = doc.allocate_handle();
        let owner = record.handle;
        doc.block_records.add(record).unwrap();
        let mut page = EntityType::Underlay(underlay(1.0, 2.0));
        page.common_mut().owner_handle = owner;
        doc.add_entity(page).unwrap();
        for x in [100.0, 200.0] {
            let mut insert = Insert::new("SHEET", Vector3::new(x, 0.0, 0.0));
            insert.set_x_scale(3.0);
            doc.add_entity(EntityType::Insert(insert)).unwrap();
        }
        doc.add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 5.0, 0.0, 0.0))).unwrap();
        let scene = scene(&doc);
        assert_eq!(boxes(&scene), [[103.0, 2.0, 103.0, 2.0], [203.0, 2.0, 203.0, 2.0]]);
        assert_eq!(scene.placement_reasons(), ["underlay_extent_unknown(2)"]);
    }
}
