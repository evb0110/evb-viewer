//! Replay a viewport against the base preview's cleanup geometry and tone.
use super::*;
use crate::engine::render::interpolate_dewarp_output_to_source;
use crate::protocol::manifest_v3::{DetailPixelRect as Rect, DetailRenderGeometry};
use crate::{OrthogonalRotation, OutputMode};
use scan_primitives::Point;

fn edges(x: f64, y: f64, right: f64, bottom: f64) -> Rect {
    Rect {
        x_px: x,
        y_px: y,
        width_px: (right - x).max(1.),
        height_px: (bottom - y).max(1.),
    }
}
fn samples(a: f64, b: f64, n: usize, span: usize) -> Vec<f64> {
    let mut values = vec![a, b];
    for k in 1..n.saturating_sub(1) {
        let edge = span as f64 * k as f64 / (n - 1) as f64;
        if a < edge && edge < b {
            values.push(edge);
        }
    }
    values
}
/// The corners alone do not bound a curved page. Include each intersected
/// cell of the piecewise bilinear dewarp map.
fn source_crop(
    m: &CleanupMetadata,
    region: &Rect,
    scale: f64,
    (w, h): (usize, usize),
) -> ResultJob<Rect> {
    let grid = m
        .dewarp_mapping
        .as_ref()
        .filter(|_| m.inverse_transform.is_none());
    let xs = samples(
        region.x_px / scale,
        (region.x_px + region.width_px) / scale,
        grid.map_or(0, |g| g.columns),
        m.output_width,
    );
    let ys = samples(
        region.y_px / scale,
        (region.y_px + region.height_px) / scale,
        grid.map_or(0, |g| g.rows),
        m.output_height,
    );
    let (mut left, mut top, mut right, mut bottom) = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    for x in xs {
        for &y in &ys {
            let p = Point::new(x, y);
            let p = if let Some(inverse) = m.inverse_transform {
                inverse.apply(p)
            } else {
                grid.and_then(|g| interpolate_dewarp_output_to_source(g, p))
                    .ok_or("Missing preview mapping")?
            };
            // Crop boundaries are pixel edges, unlike samples at pixel indices.
            let (x, y) = match m.rotation {
                OrthogonalRotation::None => (p.x, p.y),
                OrthogonalRotation::Clockwise90 => (p.y, m.input_height as f64 - p.x),
                OrthogonalRotation::Clockwise180 => {
                    (m.input_width as f64 - p.x, m.input_height as f64 - p.y)
                }
                OrthogonalRotation::Clockwise270 => (m.input_width as f64 - p.y, p.x),
            };
            left = left.min(x * scale);
            top = top.min(y * scale);
            right = right.max(x * scale);
            bottom = bottom.max(y * scale);
        }
    }
    let (x, y) = ((left.floor() - 24.).max(0.), (top.floor() - 24.).max(0.));
    let (r, b) = (
        (right.ceil() + 24.).min(w as f64),
        (bottom.ceil() + 24.).min(h as f64),
    );
    if r <= x || b <= y {
        return Err("Detail viewport lies outside the source".into());
    }
    Ok(edges(x, y, r, b))
}

pub fn detail(
    page: &Page,
    base: &Output,
    input: &[u8],
    viewport: &Value,
    requested: f64,
    mut read: impl FnMut(&DetailRenderGeometry) -> ResultJob<Vec<u8>>,
) -> ResultJob<Option<Output>> {
    let m: CleanupMetadata = serde_json::from_value(base.metadata.clone())?;
    let dpi = page.options.dpi;
    if m.render_dpi > dpi + 1e-6 || matches!(m.output_mode, OutputMode::Mixed | OutputMode::Auto) {
        return Ok(None);
    }
    if viewport["rotationDegrees"] != m.rotation.degrees() {
        return Err("Detail viewport rotation is stale".into());
    }
    let unit = |key: &str| {
        viewport[key]
            .as_f64()
            .filter(|x| (0.0..=1.0).contains(x))
            .ok_or("Invalid scan viewport")
    };
    let (x, y, w, h) = (
        unit("xNormalized")?,
        unit("yNormalized")?,
        unit("widthNormalized")?,
        unit("heightNormalized")?,
    );
    if w <= 0. || h <= 0. || x + w > 1.000001 || y + h > 1.000001 {
        return Err("Invalid scan viewport bounds".into());
    }
    let visible = m.output_width as f64 * m.output_height as f64 * w * h;
    let mut target = requested
        .min(dpi * (3_920_000. / visible.max(1.)).sqrt())
        .floor();
    while target > dpi {
        let scale = target / dpi;
        let (width, height) = (
            m.output_width as f64 * scale,
            m.output_height as f64 * scale,
        );
        let render = edges(
            (x * width).floor(),
            (y * height).floor(),
            ((x + w) * width).ceil().min(width.round()),
            ((y + h) * height).ceil().min(height.round()),
        );
        let apron = if m.output_mode == OutputMode::Bw {
            256.
        } else {
            8.
        };
        let sampled = edges(
            (render.x_px - apron).max(0.),
            (render.y_px - apron).max(0.),
            (render.x_px + render.width_px + apron).min(width.round()),
            (render.y_px + render.height_px + apron).min(height.round()),
        );
        let g = page.geometry;
        let factor = g.user_unit.unwrap_or(1.) * target / 72.;
        let (mut fw, mut fh) = (
            (g.width_points * factor).ceil() as usize,
            (g.height_points * factor).ceil() as usize,
        );
        if g.rotation % 180 != 0 {
            std::mem::swap(&mut fw, &mut fh);
        }
        let crop = source_crop(&m, &sampled, scale, (fw, fh))?;
        let ratio = |r: &Rect| {
            (r.width_px * r.height_px / 4_000_000.)
                .sqrt()
                .max(r.width_px.max(r.height_px) / 40_000.)
        };
        let worst = ratio(&crop).max(ratio(&sampled));
        if worst > 1. {
            if target <= dpi.floor() + 1. {
                break;
            }
            target = (target / worst.max(1.01))
                .floor()
                .min(target - 1.)
                .max(dpi.floor() + 1.);
            continue;
        }
        let geometry = DetailRenderGeometry {
            source_crop: crop,
            full_source_width_px: fw,
            full_source_height_px: fh,
            scale,
            render_region: render,
            sampled_region: sampled,
        };
        let bytes = read(&geometry)?;
        let metadata = serde_json::to_vec(&m)?;
        let source = RequestRasters {
            input: &bytes,
            analysis: AnalysisRaster::None,
            trusted_foreground_selection: None,
            trusted_foreground_jbig2: false,
            trusted_mrc_background: None,
            detail_base_metadata: Some(&metadata),
            detail_base_source: Some(input),
            detail_base_cleaned: base.planes.get("path").map(Vec::as_slice),
            source_page_index: page.index,
        };
        let mut options = page.options.clone();
        options.output_mode = m.output_mode;
        options.dpi = target;
        options.requested_render_dpi = Some(requested);
        options.match_page_size = false;
        let rendered = render_page(
            &source,
            PageRenderRequest {
                options: &options,
                source_page_index: page.index,
                analysis_dpi: None,
                document_prior: None,
                detail_render_plan: Some(&geometry),
                canvas_scope: CanvasScope::Document,
                final_render: false,
                layer_destinations: false,
                tone_alpha_destination: false,
                page_ink_consistency: None,
            },
            &RUNNING,
        )?;
        let planes = vec![OutputPlanes::default(); rendered.outputs.len()];
        let mut out = finish_page(rendered, false, None, planes)?
            .outputs
            .pop()
            .ok_or("Missing detail tile")?;
        let mut tile = Output::default();
        out.publish(&mut tile)?;
        tile.metadata = serde_json::to_value(&out.result.metadata)?;
        return Ok(Some(tile));
    }
    Ok(None)
}
