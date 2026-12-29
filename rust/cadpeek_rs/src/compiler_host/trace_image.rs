//! Trace a binary mask on the pixel grid using the same union as cad.booleanPolygons.
use super::{CadCompilerHost, HostReturn};
use crate::rich_ir::raster_vpclip::decode_raster_image_safe;
use crate::scene_ir::{boolean_polygons_i_overlay, OverlayPolygon, PolygonBoolOp};
use crate::CadError;
use image::{Pixel, Rgb};
use serde_json::{json, Value};

impl CadCompilerHost {
    pub(super) fn trace_image(&self, args: &[Value]) -> Result<HostReturn, CadError> {
        let [Value::String(raw), Value::Object(opts)] = args else {
            return Err(CadError::invalid_args(
                "traceImage(path, {threshold}) required",
            ));
        };
        let threshold = opts
            .get("threshold")
            .and_then(Value::as_u64)
            .and_then(|n| u8::try_from(n).ok())
            .filter(|_| opts.len() == 1)
            .ok_or_else(|| {
                CadError::invalid_args("traceImage expects only threshold, an integer in 0..255")
            })?;
        let path = self.resolve_path(raw).map_err(CadError::from)?;
        if !path.is_file() {
            return Err(CadError::invalid_args(
                "traceImage requires a regular image file",
            ));
        }
        let image = decode_raster_image_safe(&path).map_err(CadError::invalid_args)?;
        let mut runs = Vec::new();
        let mut selected = 0usize;
        let stride = image.width as usize * 4;
        for (row, pixels) in image.rgba_premul.chunks_exact(stride).enumerate() {
            crate::cache_version::check_cancelled_typed()?;
            let y = f64::from(image.height) - row as f64;
            let mut start = None;
            let mask = pixels.chunks_exact(4).map(|p| {
                // Composite premultiplied channels onto white before measuring luminance.
                let white = u8::MAX - p[3];
                Rgb([p[0] + white, p[1] + white, p[2] + white]).to_luma()[0] < threshold
            });
            for (x, dark) in mask.chain(std::iter::once(false)).enumerate() {
                if dark {
                    start.get_or_insert(x);
                } else if let Some(left) = start.take() {
                    if runs.len() >= crate::drawing::MAX_DRAWING_ENTITIES {
                        return Err(CadError::invalid_args(
                            "traceImage exceeds drawing run budget, crop the input",
                        ));
                    }
                    selected += x - left;
                    let (a, b) = (left as f64, x as f64);
                    runs.push(OverlayPolygon {
                        exterior: vec![[a, y - 1.], [b, y - 1.], [b, y], [a, y]],
                        holes: Vec::new(),
                    });
                }
            }
        }
        let out = boolean_polygons_i_overlay(PolygonBoolOp::Union, &runs, &[])?;
        if out.area != selected as f64 {
            return Err(CadError::runtime("traceImage pixel area mismatch"));
        }
        let polygons: Vec<_> = out
            .polygons
            .into_iter()
            .map(|p| json!({"exterior":p.exterior,"holes":p.holes}))
            .collect();
        Ok(HostReturn::Json(json!({
            "polygons": polygons, "area": out.area, "perimeter": out.perimeter,
            "width": image.width, "height": image.height, "selected_pixels": selected,
        })))
    }
}
