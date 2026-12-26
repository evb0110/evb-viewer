use crate::{
    policy::*,
    source::{affine, point, Sheet},
    Result,
};
use evb_pdf_image_combine::*;
use evb_scan_cleanup::job::Output;
use serde_json::{json, Value as V};

fn image<'a>(o: &'a Output, role: &str) -> Result<InputSource<'a>> {
    let data = o
        .planes
        .get(role)
        .ok_or_else(|| format!("Missing scan plane {role}"))?;
    let file_name = match data.get(..2) {
        Some(b"P4") => "scan.pbm",
        Some(b"P5") => "scan.pgm",
        Some(b"P6") => "scan.ppm",
        _ => "scan.png",
    };
    Ok(InputSource::Bytes { file_name, data })
}
pub fn write(o: &Output, workers: usize) -> Result<(Vec<u8>, V)> {
    let m = &o.metadata;
    let mut spec = json!({"metadata":m,"resolvedOutputMode":m["outputMode"],"dpi":m["renderDpi"],"backgroundIsColor":m["outputMode"]=="color"});
    for k in o.planes.keys() {
        spec[*k] = json!(k);
    }
    let plan = composition(&spec);
    let size = &plan["pageSize"];
    let page_size = PdfPageSize {
        width_points: num(&size[0]),
        height_points: num(&size[1]),
    };
    let placement = plan.get("placement").map(|v| PdfImagePlacement {
        x_points: num(&v[0]),
        y_points: num(&v[1]),
        width_points: num(&v[2]),
        height_points: num(&v[3]),
    });
    let compression = match plan["quality"].as_u64() {
        Some(q) => ImageCompression::Jpeg { quality: q as u8 },
        None => ImageCompression::Auto,
    };
    let layer = |key: &str| -> Result<_> {
        Ok(ImageSpec {
            source: image(o, key)?,
            compression,
            processing: ImageProcessing::None,
            size_guardrail: None,
        })
    };
    let page = match plan["kind"].as_str() {
        Some("layered-jpeg") => PageSpec::Layered {
            page_size,
            placement,
            background: layer("backgroundPath")?,
            foreground_mask: image(o, "foregroundMaskPath")?,
            foreground_color: None,
        },
        Some("soft-layered-jpeg") => PageSpec::SoftLayered {
            page_size,
            placement,
            background: layer("backgroundPath")?,
            foreground_alpha: image(o, "foregroundAlphaPath")?,
            foreground_color: None,
        },
        _ => PageSpec::Image {
            page_size: Some(page_size),
            placement,
            rotation_degrees: 0,
            image: layer(if o.planes.contains_key("bilevelPath") {
                "bilevelPath"
            } else {
                "path"
            })?,
            frames: FramePolicy::ExactlyOne,
        },
    };
    let opts = PdfBuildOptions {
        max_pixels: limit(m["outputMode"].as_str().unwrap_or("color")),
        max_output_bytes: 512 * 1024 * 1024,
        allow_large_output: true,
        worker_threads: workers.clamp(1, 4),
        ..Default::default()
    };
    Ok((write_pdf(Vec::new(), [page], &opts, |_| {})?, size.clone()))
}

fn retained_mark(view: &V, page: &V, m: &V, evidence: &V) -> bool {
    use evb_scan_cleanup::domain::source_geometry::SourceCleanupGeometry;
    let geometry = page
        .get("sourceCleanupGeometry")
        .filter(|g| !g.is_null())
        .unwrap_or(&evidence["sourceCleanupGeometry"]);
    if geometry.is_null() {
        return false;
    }
    let Ok(geometry) = serde_json::from_value::<SourceCleanupGeometry>(geometry.clone()) else {
        return true;
    };
    let placement = &m["sourcePdfPlacement"];
    let rect = placement
        .get("sourceClipRect")
        .filter(|r| !r.is_null())
        .unwrap_or(&placement["cropRect"]);
    geometry.retained_mark(
        ["xPoints", "yPoints", "widthPoints", "heightPoints"].map(|key| num(&view[key])),
        ["x", "y", "width", "height"].map(|key| num(&rect[key])),
    )
}

pub fn preserved(s: &Sheet, settings: &V, n: usize, page: &V, m: &V, evidence: &V) -> bool {
    let p = override_for(settings, n);
    let mixed = m["outputMode"] == "mixed" && m["trustedMrcBackgroundPreserved"] == true;
    p["outputModeOverride"]
        .as_str()
        .or(settings["outputMode"].as_str())
        == Some("auto")
        && s.binary
        && s.background.is_some()
        && (mixed
            || m["outputMode"] == "color"
                && m["illuminationNormalized"] != true
                && m["textToneDiagnostics"]["applied"] != true
                && m["binarizationMode"].is_null())
        && s.view["rotation"] == 0
        && p["rotationDegrees"] == 0
        && page["layoutClassification"] == "single-uncut-page"
        && page["outputCount"] == 1
        && m["half"] == "full"
        && m["skewApplied"] != true
        && m["dewarpModel"].is_null()
        && p["manualSkewDegrees"].is_null()
        && ["picture", "fill"]
            .iter()
            .all(|k| p["manualZones"][k].as_array().is_none_or(Vec::is_empty))
        && !m["sourcePdfPlacement"]["contentTransform"].is_null()
        && !retained_mark(&s.view, page, m, evidence)
}
pub fn split(index: usize, half: &V, rotation: &V, placement: &V) -> Result<V> {
    if placement["cropRect"].is_null() {
        return Err("Missing source crop for lossless scan output".into());
    }
    Ok(
        json!({"sourcePageIndex":index,"wholePage":half=="full","rotationQuarterTurns":rotation.as_i64().unwrap_or_default()/90,"outputs":[{"cropRect":placement["cropRect"],"sourceClipRect":placement["sourceClipRect"],"contentTransform":placement["contentTransform"]}]}),
    )
}
pub fn link(index: usize, placement: &V) -> V {
    let t = &placement["contentTransform"];
    let scale = t["scale"].as_f64().unwrap_or(1.);
    json!({"sourcePageIndex":index,"linkOnly":true,"matrix":[scale,0,0,scale,num(&t["translateX"]),num(&t["translateY"])]})
}

/// Maps the user space of page view `v` onto the raster that `m` describes.
fn on_raster<'a>(v: &'a V, m: &V, rotation: &V) -> impl Fn(f64, f64) -> (f64, f64) + 'a {
    let (w, h) = (num(&m["inputWidthPx"]), num(&m["inputHeightPx"]));
    let rotation = rotation.as_i64();
    move |x, y| {
        let (x, y) = point(v, w, h, x, y);
        match rotation {
            Some(90) => (h - y, x),
            Some(180) => (w - x, h - y),
            Some(270) => (y, w - x),
            _ => (x, y),
        }
    }
}
/// The part of the source page one output was made from, up to the cut.
pub fn region(v: &V, m: &V, rotation: &V) -> V {
    let r = &m["sourceRegion"];
    if r.is_null() {
        return V::Null;
    }
    json!({"matrix":affine(on_raster(v, m, rotation)),"rect":{"x":r["xPx"],"y":r["yPx"],"width":r["widthPx"],"height":r["heightPx"]}})
}

pub fn overlay(index: usize, v: &V, annotated: bool, m: &V, size: &V) -> Result<V> {
    let f = &m["forwardTransform"]["matrix"];
    let (w, h) = (num(&m["inputWidthPx"]), num(&m["inputHeightPx"]));
    if !m["dewarpMapping"].is_null() || f.is_null() || w <= 0. || h <= 0. {
        if annotated {
            return Err(format!(
                "Page {} has annotations that cannot be placed after non-affine cleanup",
                index + 1
            )
            .into());
        }
        let mut out = link(index, &V::Null);
        out["unmappedGeometry"] = json!(true);
        return Ok(out);
    }
    let source = on_raster(v, m, &m["rotationDegrees"]);
    let px = |k: &str| num(&m[k]);
    let scale = |target: &str, intrinsic: &str, output: &str| {
        m[target].as_f64().unwrap_or(px(output)) / m[intrinsic].as_f64().unwrap_or(px(output))
    };
    let sx = scale(
        "matchedCanvasContentWidthPx",
        "intrinsicRasterWidthPx",
        "outputWidthPx",
    );
    let sy = scale(
        "matchedCanvasContentHeightPx",
        "intrinsicRasterHeightPx",
        "outputHeightPx",
    );
    let matrix = affine(|x, y| {
        let (x, y) = source(x, y);
        let map = |row: usize| x * num(&f[row][0]) + y * num(&f[row][1]) + num(&f[row][2]);
        let u = sx * map(0) + px("placementOffsetXPx") - px("matchedCanvasIntrinsicOverflowLeftPx");
        let v = sy * map(1) + px("placementOffsetYPx") - px("matchedCanvasIntrinsicOverflowTopPx");
        (
            num(&size[0]) * u / px("canvasWidthPx"),
            num(&size[1]) * (1. - v / px("canvasHeightPx")),
        )
    });
    let mut instruction =
        json!({"sourcePageIndex":index,"matrix":matrix,"filterToOutputPage":m["half"]!="full"});
    let region = region(v, m, &m["rotationDegrees"]);
    if !region.is_null() {
        instruction["sourceRegion"] = region;
    }
    Ok(instruction)
}
