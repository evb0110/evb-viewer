//! Optimize a snapshot. The host owns publication, and only a smaller,
//! structurally valid candidate is exposed as "output".
use crate::job_source::{scratch_source, ChainedSource};
use crate::*;
use evb_native_support::job::Host;
use evb_pdf_reader::pdf_source::RangeCacheSource;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

mod policy;
mod raster;
pub use policy::*;
const LOSSY_RATIO: f64 = 0.90;
const LOSSY_TAIL: &str = "opt-pass0-tail";

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[serde(rename_all = "kebab-case")]
pub enum OptimizeOutcome {
    Ready,
    NotSmaller,
    Invalid,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct OptimizeDiagnostics {
    pub replaced_pages: u32,
    pub recompressed_images: u32,
    pub flate_converted_images: u32,
    pub lossless_jpeg_stripped: u32,
    pub lossless_bilevel_reencoded: u32,
    pub thumbnails_stripped: u32,
    pub changed_page_numbers: Vec<u32>,
}

impl OptimizeDiagnostics {
    fn record_pass(&mut self, changed: &mut BTreeSet<u32>, report: &PassReport) {
        changed.extend(report.changed_pages.iter().copied());
        let s = &report.summary;
        self.recompressed_images += s.jpeg_recompressed;
        self.flate_converted_images += s.flate_converted;
        self.lossless_jpeg_stripped += s.lossless_jpeg_stripped;
        self.lossless_bilevel_reencoded += s.lossless_bilevel_reencoded;
        self.thumbnails_stripped += s.thumbnails_stripped;
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "bindings", ts(rename = "OptimizeReport"))]
pub struct Report {
    pub outcome: OptimizeOutcome,
    pub preset: OptimizePreset,
    #[cfg_attr(feature = "bindings", ts(type = "number"))]
    pub original_bytes: u64,
    #[cfg_attr(feature = "bindings", ts(type = "number"))]
    pub optimized_bytes: u64,
    pub optimized_pages: u32,
    pub page_count: u32,
    pub diagnostics: OptimizeDiagnostics,
    pub validation_error: Option<String>,
    pub warnings: Vec<String>,
}

/// Two ticks per page (render, assemble), then images, rewrite, validation and completion.
/// The input is read by range, and what is large goes to scratch files.
pub fn optimize(host: &impl Host, options: &OptimizeOptions) -> Result<Report> {
    let settings = options.resolve();
    if settings.scope == OptimizeScope::EmbeddedImagesOnly
        && settings.color_mode == OptimizeColor::BlackAndWhite
    {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            "Black and white (1-bit) is unavailable for embedded images only. Choose grayscale or change the scope.",
        ));
    }
    let original_bytes = host.input_len(0)?;
    #[cfg(target_family = "wasm")]
    if original_bytes > MAX_ENCODED_PDF_BYTES as u64 {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            format!(
                "Encoded PDF input ({original_bytes} bytes) exceeds the {MAX_ENCODED_PDF_BYTES}-byte admission ceiling"
            ),
        ));
    }
    let result = optimize_source(host, options, &settings, original_bytes);
    for tail in [raster::TAIL, LOSSY_TAIL] {
        let _ = host.remove(tail);
    }
    if !matches!(&result, Ok(report) if report.outcome == OptimizeOutcome::Ready) {
        let _ = host.remove("output");
    }
    result
}

fn write_optimized_from_incremental<S: ByteSource>(
    host: &impl Host,
    source: &S,
    pdf: SourcePdf<evb_pdf_reader::pdf_source::RangeCacheSource<&S>>,
    base: IncrementalDocument,
) -> Result<u64> {
    // `take_append_base` moved the spellings of the source's numbers here.
    let reals = base.base_reals;
    let mut doc = base.previous_document;
    let mut overridden = HashSet::with_capacity(base.new_document.objects.len());
    for (id, obj) in base.new_document.objects {
        overridden.insert(id);
        doc.objects.insert(id, obj);
    }
    for (key, value) in base.new_document.trailer.iter() {
        if key.as_slice() != b"Prev" {
            doc.trailer.set(key.clone(), value.clone());
        }
    }
    let mut out = host.create("output")?;
    crate::structure::write_modern_document(
        &mut doc,
        &reals,
        source,
        |id| {
            if overridden.contains(&id) {
                None
            } else {
                pdf.stream_range(id)
                    .map(|(_, offset, stream_len)| (offset, stream_len))
            }
        },
        true,
        &mut out,
    )?;
    out.flush()?;
    drop(out);
    Ok(host.scratch_len("output")?.ok_or("Missing optimized PDF")?)
}

fn recompress_and_rewrite<S: ByteSource>(
    host: &impl Host,
    source: &S,
    source_len: u64,
    settings: &Settings,
    page_count: u32,
    strip_pdfa: bool,
    replaced: Vec<u32>,
) -> Result<(u64, OptimizeDiagnostics, BTreeSet<u32>)> {
    let total = page_count * 2 + 4;
    let lossy = settings.mode == OptimizeMode::Lossy;
    let mut diagnostics = OptimizeDiagnostics {
        replaced_pages: replaced.len() as u32,
        ..Default::default()
    };
    let mut changed = BTreeSet::from_iter(replaced.iter().copied());
    let make_instructions = |lossless: bool, metadata: bool| RecompressImagesFile {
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

    let mut pdf = SourcePdf::open_append_base(RangeCacheSource::new(source), source_len)?;
    let mut base = pdf.take_append_base()?;
    let mut pass0_tail_len: Option<u64> = None;
    let mut need_lossless_pass = settings.lossless_image_optimization
        || (!lossy && (settings.strip_thumbnails || strip_pdfa));

    if lossy {
        let instructions = make_instructions(false, true);
        let report = recompress_images_with_pin_budget(
            &mut base,
            Some(&pdf as StructuralSource),
            &instructions,
            MAX_PIN_TRAVERSAL_NODES,
            host.workers(),
            || Ok(host.progress(total - 3, total)?),
        )?;
        if !report.has_remaining_lossless_candidates {
            need_lossless_pass = false;
        }
        diagnostics.record_pass(&mut changed, &report);

        if !need_lossless_pass {
            host.progress(total - 2, total)?;
            let written = write_optimized_from_incremental(host, source, pdf, base)?;
            return Ok((written, diagnostics, changed));
        }
        if report.changed {
            let tail = appended_revision_bytes(&mut base)?;
            let mut file = host.create(LOSSY_TAIL)?;
            file.write_all(&tail)?;
            file.flush()?;
            pass0_tail_len = Some(tail.len() as u64);
        }
    }

    if let Some(tail_len) = pass0_tail_len {
        drop(base);
        drop(pdf);
        let chained = ChainedSource {
            base: source,
            base_len: source_len,
            tail: scratch_source(host, LOSSY_TAIL),
            tail_len,
        };
        let chained_len = source_len
            .checked_add(tail_len)
            .ok_or("Optimized PDF size overflow")?;
        let mut pdf2 = SourcePdf::open_append_base(RangeCacheSource::new(&chained), chained_len)?;
        let mut base2 = pdf2.take_append_base()?;
        let instructions = make_instructions(true, false);
        let report = recompress_images_with_pin_budget(
            &mut base2,
            Some(&pdf2 as StructuralSource),
            &instructions,
            MAX_PIN_TRAVERSAL_NODES,
            host.workers(),
            || Ok(host.progress(total - 3, total)?),
        )?;
        diagnostics.record_pass(&mut changed, &report);
        host.progress(total - 2, total)?;
        let written = write_optimized_from_incremental(host, &chained, pdf2, base2)?;
        return Ok((written, diagnostics, changed));
    }

    if need_lossless_pass {
        let instructions = make_instructions(true, !lossy);
        let report = recompress_images_with_pin_budget(
            &mut base,
            Some(&pdf as StructuralSource),
            &instructions,
            MAX_PIN_TRAVERSAL_NODES,
            host.workers(),
            || Ok(host.progress(total - 3, total)?),
        )?;
        diagnostics.record_pass(&mut changed, &report);
    }
    host.progress(total - 2, total)?;
    let written = write_optimized_from_incremental(host, source, pdf, base)?;
    Ok((written, diagnostics, changed))
}

fn optimize_source(
    host: &impl Host,
    options: &OptimizeOptions,
    settings: &Settings,
    original_bytes: u64,
) -> Result<Report> {
    use crate::structure::{execute_sources, Operation};

    let source = job_source(host, 0);
    let facts =
        pdf_conformance_facts_from_source(&RangeCacheSource::new(&source), original_bytes, false)?;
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
        let pdf = SourcePdf::open_append_base(RangeCacheSource::new(&source), original_bytes)?;
        PageTreeResolver::new(&pdf.document)?.page_count()
    };
    let total = page_count * 2 + 4;
    let (tail_len, replaced) = if settings.raster() {
        raster::replace(host, &source, original_bytes, settings, page_count)?
    } else {
        (0, Vec::new())
    };
    host.progress(total - 3, total)?;

    let (optimized_bytes, mut diagnostics, changed) = recompress_and_rewrite(
        host,
        &ChainedSource {
            base: source,
            base_len: original_bytes,
            tail: scratch_source(host, raster::TAIL),
            tail_len,
        },
        original_bytes + tail_len,
        settings,
        page_count,
        strip_pdfa,
        replaced,
    )?;

    let optimized_pages = changed.len() as u32;
    diagnostics.changed_page_numbers = changed.into_iter().take(50).collect();

    host.progress(total - 1, total)?;
    let checked = execute_sources(
        &Operation::Check,
        &[(scratch_source(host, "output"), optimized_bytes)],
        &mut std::io::sink(),
    )
    .and_then(|report| {
        if report.page_count != page_count {
            Err("Optimize changed the page count".into())
        } else {
            Ok(report.warnings)
        }
    });
    let (outcome, validation_error, warnings) = match checked {
        Err(error) => (
            OptimizeOutcome::Invalid,
            Some(error.to_string()),
            Vec::new(),
        ),
        Ok(notes) if optimized_bytes >= options.comparison_bytes.unwrap_or(original_bytes) => {
            (OptimizeOutcome::NotSmaller, None, notes)
        }
        Ok(notes) => (OptimizeOutcome::Ready, None, notes),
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
