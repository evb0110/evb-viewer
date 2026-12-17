//! Optimize a snapshot. The host owns publication, and only a smaller,
//! structurally valid candidate is exposed as "output".
use crate::*;
use evb_native_support::job::Host;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use ts_rs::TS;

mod policy;
mod raster;
pub use policy::*;
const LOSSY_RATIO: f64 = 0.90;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, TS, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum OptimizeOutcome {
    Ready,
    NotSmaller,
    Invalid,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct OptimizeDiagnostics {
    pub replaced_pages: u32,
    pub recompressed_images: u32,
    pub flate_converted_images: u32,
    pub lossless_jpeg_stripped: u32,
    pub lossless_bilevel_reencoded: u32,
    pub thumbnails_stripped: u32,
    pub linearize_requested: bool,
    pub changed_page_numbers: Vec<u32>,
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename = "OptimizeReport")]
pub struct Report {
    pub outcome: OptimizeOutcome,
    pub preset: OptimizePreset,
    #[ts(type = "number")]
    pub original_bytes: u64,
    #[ts(type = "number")]
    pub optimized_bytes: u64,
    pub optimized_pages: u32,
    pub page_count: u32,
    pub diagnostics: OptimizeDiagnostics,
    pub validation_error: Option<String>,
    pub warnings: Vec<String>,
}

fn rewrite(input: &[u8]) -> Result<Vec<u8>> {
    use crate::structure::{execute, Operation};
    let mut output = Vec::new();
    execute(
        &Operation::OptimizeRewrite { recompress: true },
        &[input],
        &mut output,
    )?;
    Ok(output)
}

fn validate(data: &[u8], expected_pages: u32) -> Result<Vec<String>> {
    use crate::structure::{execute, Operation};
    let checked = execute(&Operation::Check, &[data], &mut std::io::sink())?;
    if checked.page_count != expected_pages {
        return Err("Optimize changed the page count".into());
    }
    Ok(checked.warnings)
}

fn recompress(
    input: &mut Vec<u8>,
    instructions: RecompressImagesFile,
    check_cancel: impl Fn() -> Result<()>,
) -> Result<PassReport> {
    let mut pdf = SourcePdf::open_append_base(input.as_slice(), input.len() as u64)?;
    let mut base = pdf.take_append_base()?;
    let report = recompress_images_with_pin_budget(
        &mut base,
        Some(&pdf as StructuralSource),
        &instructions,
        MAX_PIN_TRAVERSAL_NODES,
        check_cancel,
    )?;
    if report.changed {
        input.extend_from_slice(&appended_revision_bytes(&mut base)?);
    }
    Ok(report)
}

/// Two ticks per page (render, assemble), then images, rewrite, validation and completion.
pub fn optimize(host: &impl Host, options: &OptimizeOptions) -> Result<Report> {
    let settings = options.resolve();
    let original_bytes = host.input_len(0)?;
    if original_bytes > MAX_ENCODED_PDF_BYTES as u64 {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            format!(
                "Encoded PDF input ({original_bytes} bytes) exceeds the {MAX_ENCODED_PDF_BYTES}-byte admission ceiling"
            ),
        ));
    }
    let mut input = host.input(0)?;
    let facts = pdf_conformance_facts_from_source(&input.as_slice(), original_bytes, false)?;
    let remove = options.remove_pdfa.unwrap_or(false);
    if let Some(reason) = refusal(
        facts.is_signed,
        facts.is_encrypted,
        facts.pdfa_level.as_deref(),
        facts.has_xfa,
        remove,
    ) {
        return Err(format!(
            "Optimize PDF does not rewrite a {reason}: it would no longer be one."
        )
        .into());
    }
    let strip_pdfa = remove && facts.pdfa_level.is_some();
    let page_count = {
        let pdf = SourcePdf::open_append_base(input.as_slice(), original_bytes)?;
        PageTreeResolver::new(&pdf.document)?.page_count()
    };
    let total = page_count * 2 + 4;
    let replaced = if settings.raster() {
        let (tail, replaced) = raster::replace(host, &input, &settings, page_count)?;
        input.extend_from_slice(&tail);
        replaced
    } else {
        Vec::new()
    };
    host.progress(total - 3, total)?;
    let mut diagnostics = OptimizeDiagnostics {
        replaced_pages: replaced.len() as u32,
        linearize_requested: settings.linearize,
        ..Default::default()
    };
    let mut changed = BTreeSet::from_iter(replaced.iter().copied());
    let lossy = settings.mode == OptimizeMode::Lossy;
    for lossless in [false, true] {
        let metadata = !lossless || !lossy;
        if (!lossless && !lossy)
            || (lossless
                && !settings.lossless_image_optimization
                && !(metadata && (settings.strip_thumbnails || strip_pdfa)))
        {
            continue;
        }
        let instructions = RecompressImagesFile {
            lossless_only: lossless,
            target_dpi: if lossless {
                None
            } else {
                settings.max_dpi.map(f64::from)
            },
            quality: settings.jpeg_quality,
            max_byte_ratio: if lossless { 1. } else { LOSSY_RATIO },
            skip_pages: if lossless && !settings.lossless_image_optimization {
                (1..=page_count).collect()
            } else {
                replaced.clone()
            },
            color_mode: if settings.color_mode == OptimizeColor::Original {
                RecompressColorMode::Original
            } else {
                RecompressColorMode::Grayscale
            },
            recompress_flate_images: !lossless && settings.recompress_flate_images,
            image_scale: (!lossless && settings.image_scale < 1.).then_some(settings.image_scale),
            strip_thumbnails: metadata && settings.strip_thumbnails,
            strip_pdfa: metadata && strip_pdfa,
        };
        let report = recompress(&mut input, instructions, || {
            Ok(host.progress(total - 3, total)?)
        })?;
        changed.extend(report.changed_pages);
        let s = report.summary;
        diagnostics.recompressed_images += s.jpeg_recompressed;
        diagnostics.flate_converted_images += s.flate_converted;
        diagnostics.lossless_jpeg_stripped += s.lossless_jpeg_stripped;
        diagnostics.lossless_bilevel_reencoded += s.lossless_bilevel_reencoded;
        diagnostics.thumbnails_stripped += s.thumbnails_stripped;
    }
    let optimized_pages = changed.len() as u32;
    diagnostics.changed_page_numbers = changed.into_iter().take(50).collect();
    host.progress(total - 2, total)?;
    let candidate = rewrite(&input)?;
    drop(input);
    let optimized_bytes = candidate.len() as u64;
    host.progress(total - 1, total)?;
    let (outcome, validation_error, warnings) = match validate(&candidate, page_count) {
        Err(error) => (
            OptimizeOutcome::Invalid,
            Some(error.to_string()),
            Vec::new(),
        ),
        Ok(notes) if optimized_bytes >= original_bytes => {
            (OptimizeOutcome::NotSmaller, None, notes)
        }
        Ok(notes) => {
            let mut file = host.create("output")?;
            file.write_all(&candidate)?;
            file.flush()?;
            (OptimizeOutcome::Ready, None, notes)
        }
    };
    host.progress(total, total)?;
    Ok(Report {
        outcome,
        preset: options.preset,
        original_bytes,
        optimized_bytes,
        page_count,
        optimized_pages,
        diagnostics,
        validation_error,
        warnings,
    })
}

#[cfg(test)]
mod tests;
