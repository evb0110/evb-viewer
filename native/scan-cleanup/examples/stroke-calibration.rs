//! Feed the oracle's original source crops directly to the production renderer.
use evb_scan_cleanup::{
    engine::lossless_placement::PdfPageGeometry,
    io::raster::decode_image_bytes,
    job::{self, Destination, Page, Rasters},
};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .ok_or("Missing calibration output directory")?,
    );
    let manifest: Value = serde_json::from_str(include_str!(
        "../../../scripts/diagnostics/stroke-weight-oracle/calibration/render-manifest.json"
    ))?;
    for (index, row) in manifest["pages"]
        .as_array()
        .ok_or("Missing calibration inputs")?
        .iter()
        .enumerate()
    {
        let path = |v: &Value| -> Result<PathBuf, Box<dyn std::error::Error>> {
            Ok(root.join(
                Path::new(v.as_str().ok_or("Invalid output")?)
                    .file_name()
                    .ok_or("Missing filename")?,
            ))
        };
        let input = fs::read(
            row["inputPath"]
                .as_str()
                .ok_or("Missing calibration crop")?,
        )?;
        let options: evb_scan_cleanup::CleanupOptions =
            serde_json::from_value(row["options"].clone())?;
        let image = decode_image_bytes(&input, options.max_pixels, options.max_dimension)?;
        let geometry = PdfPageGeometry {
            x_points: 0.,
            y_points: 0.,
            width_points: image.rgb.width() as f64 * 72. / options.dpi,
            height_points: image.rgb.height() as f64 * 72. / options.dpi,
            rotation: 0,
            source_dpi: options.dpi,
            user_unit: None,
        };
        let page = Page {
            index,
            options,
            geometry,
            alternate: None,
            document_prior: None,
        };
        let (metadata, outputs) = job::render(
            &page,
            Rasters {
                input: &input,
                analysis: None,
                mask: None,
                background: None,
            },
            None,
            None,
            None,
            Destination::Composite,
        )?;
        fs::write(
            path(&row["pageMetadataPath"])?,
            serde_json::to_vec(&metadata)?,
        )?;
        let [output] = outputs.as_slice() else {
            return Err("Expected one stroke calibration output".into());
        };
        let dest = &row["outputs"][0];
        fs::write(
            path(&dest["outputPath"])?,
            output.planes.get("path").ok_or("Missing composite")?,
        )?;
        fs::write(
            path(&dest["metadataPath"])?,
            serde_json::to_vec(&output.metadata)?,
        )?;
    }
    Ok(())
}
