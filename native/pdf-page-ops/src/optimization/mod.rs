//! Optimize a snapshot. The host owns publication, and only a smaller,
//! structurally valid candidate is exposed as "output".
use crate::*;
use evb_native_support::job::Host;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

mod policy;
mod raster;
pub use policy::*;

// A desktop pass retains the replacement streams and can also hold their
// serialized revision. Leave RAM for that copy, page decoding and the reader
// on an 8 GiB machine. Each pass drops its document before opening the next.
#[cfg(not(target_family = "wasm"))]
const MAX_REPLACEMENT_BYTES: u64 = 128 * 1024 * 1024;

const LOSSY_RATIO: f64 = 0.90;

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

#[cfg(target_family = "wasm")]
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

#[cfg(target_family = "wasm")]
fn validate(data: &[u8], expected_pages: u32) -> Result<Vec<String>> {
    use crate::structure::{execute, Operation};
    let checked = execute(&Operation::Check, &[data], &mut std::io::sink())?;
    if checked.page_count != expected_pages {
        return Err("Optimize changed the page count".into());
    }
    Ok(checked.warnings)
}

#[cfg(target_family = "wasm")]
fn recompress(
    input: &mut Vec<u8>,
    instructions: RecompressImagesFile,
    workers: usize,
    check_cancel: impl Fn() -> Result<()>,
) -> Result<PassReport> {
    let mut pdf = SourcePdf::open_append_base(input.as_slice(), input.len() as u64)?;
    let mut base = pdf.take_append_base()?;
    let report = recompress_images_with_pin_budget(
        &mut base,
        Some(&pdf as StructuralSource),
        &instructions,
        MAX_PIN_TRAVERSAL_NODES,
        u64::MAX,
        workers,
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
    if settings.scope == OptimizeScope::EmbeddedImagesOnly
        && settings.color_mode == OptimizeColor::BlackAndWhite
    {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            "Black and white (1-bit) is unavailable for embedded images only. Choose grayscale or change the scope.",
        ));
    }
    let original_bytes = host.input_len(0)?;
    #[cfg(not(target_family = "wasm"))]
    {
        optimize_file_backed(host, options, &settings, original_bytes)
    }
    #[cfg(target_family = "wasm")]
    {
        optimize_wasm(host, options, &settings, original_bytes)
    }
}

#[cfg(target_family = "wasm")]
fn optimize_wasm(
    host: &impl Host,
    options: &OptimizeOptions,
    settings: &Settings,
    original_bytes: u64,
) -> Result<Report> {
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
        let (tail, replaced) = raster::replace(
            host,
            &input.as_slice(),
            original_bytes,
            settings,
            page_count,
        )?;
        input.extend_from_slice(&tail);
        replaced
    } else {
        Vec::new()
    };
    host.progress(total - 3, total)?;
    let mut diagnostics = OptimizeDiagnostics {
        replaced_pages: replaced.len() as u32,
        ..Default::default()
    };
    let mut changed = BTreeSet::from_iter(replaced.iter().copied());
    let lossy = settings.mode == OptimizeMode::Lossy;
    let mut skip_followup_lossless = false;
    for lossless in [false, true] {
        let metadata = !lossless || !lossy;
        if (!lossless && !lossy)
            || (lossless && skip_followup_lossless && !metadata)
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
        let report = recompress(&mut input, instructions, host.workers(), || {
            Ok(host.progress(total - 3, total)?)
        })?;
        if !lossless && !report.has_remaining_lossless_candidates {
            skip_followup_lossless = true;
        }
        diagnostics.record_pass(&mut changed, &report);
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
        Ok(notes) if optimized_bytes >= options.comparison_bytes.unwrap_or(original_bytes) => {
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

#[cfg(not(target_family = "wasm"))]
struct LazyCountingOutput<'a, H> {
    host: &'a H,
    file: Option<Box<dyn Write + 'a>>,
    written: u64,
}

#[cfg(not(target_family = "wasm"))]
impl<H: Host> Write for LazyCountingOutput<'_, H> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let file = match &mut self.file {
            Some(file) => file,
            None => self.file.insert(self.host.create("output")?),
        };
        let n = file.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match &mut self.file {
            Some(file) => file.flush(),
            None => Ok(()),
        }
    }
}

#[cfg(not(target_family = "wasm"))]
fn write_scratch_file(host: &impl Host, name: &str, bytes: &[u8]) -> Result<u64> {
    let mut file = host.create(name)?;
    file.write_all(bytes)?;
    file.flush()?;
    Ok(bytes.len() as u64)
}

#[cfg(not(target_family = "wasm"))]
fn write_optimized_from_incremental<S: ByteSource>(
    host: &impl Host,
    source: &S,
    pdf: SourcePdf<evb_pdf_reader::pdf_source::RangeCacheSource<&S>>,
    base: IncrementalDocument,
) -> Result<u64> {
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
    let mut out = LazyCountingOutput {
        host,
        file: None,
        written: 0,
    };
    let rewrite_result = crate::structure::write_modern_document(
        &mut doc,
        pdf.reals(),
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
    );
    if let Err(error) = rewrite_result {
        let created = out.file.is_some();
        drop(out);
        if created {
            let _ = host.remove("output");
        }
        return Err(error);
    }
    out.flush()?;
    Ok(out.written)
}

#[cfg(not(target_family = "wasm"))]
fn run_file_backed_recompress_and_rewrite<S: ByteSource>(
    host: &impl Host,
    source: &S,
    source_len: u64,
    settings: &Settings,
    page_count: u32,
    strip_pdfa: bool,
    replaced: &[u32],
) -> Result<(u64, OptimizeDiagnostics, BTreeSet<u32>)> {
    use crate::job_source::{scratch_source, ChainedSource};
    use evb_pdf_reader::pdf_source::RangeCacheSource;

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
            replaced.to_vec()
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
            MAX_REPLACEMENT_BYTES,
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
            pass0_tail_len = Some(write_scratch_file(host, "opt-pass0-tail", &tail)?);
        }
    }

    if let Some(tail_len) = pass0_tail_len {
        drop(base);
        drop(pdf);
        let mut run = || -> Result<u64> {
            let chained = ChainedSource {
                base: source,
                base_len: source_len,
                tail: scratch_source(host, "opt-pass0-tail"),
                tail_len,
            };
            let chained_len = source_len
                .checked_add(tail_len)
                .ok_or("Optimized PDF size overflow")?;
            let mut pdf2 =
                SourcePdf::open_append_base(RangeCacheSource::new(&chained), chained_len)?;
            let mut base2 = pdf2.take_append_base()?;
            let instructions = make_instructions(true, false);
            let report = recompress_images_with_pin_budget(
                &mut base2,
                Some(&pdf2 as StructuralSource),
                &instructions,
                MAX_PIN_TRAVERSAL_NODES,
                MAX_REPLACEMENT_BYTES,
                host.workers(),
                || Ok(host.progress(total - 3, total)?),
            )?;
            diagnostics.record_pass(&mut changed, &report);
            host.progress(total - 2, total)?;
            write_optimized_from_incremental(host, &chained, pdf2, base2)
        };
        let result = run();
        let _ = host.remove("opt-pass0-tail");
        return Ok((result?, diagnostics, changed));
    }

    if need_lossless_pass {
        let instructions = make_instructions(true, !lossy);
        let report = recompress_images_with_pin_budget(
            &mut base,
            Some(&pdf as StructuralSource),
            &instructions,
            MAX_PIN_TRAVERSAL_NODES,
            MAX_REPLACEMENT_BYTES,
            host.workers(),
            || Ok(host.progress(total - 3, total)?),
        )?;
        diagnostics.record_pass(&mut changed, &report);
    }
    host.progress(total - 2, total)?;
    let written = write_optimized_from_incremental(host, source, pdf, base)?;
    Ok((written, diagnostics, changed))
}

#[cfg(not(target_family = "wasm"))]
fn optimize_file_backed(
    host: &impl Host,
    options: &OptimizeOptions,
    settings: &Settings,
    original_bytes: u64,
) -> Result<Report> {
    use crate::job_source::{scratch_source, ChainedSource};
    use crate::structure::{execute_sources, Operation};
    use evb_pdf_reader::pdf_source::RangeCacheSource;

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
        let mut pdf = SourcePdf::open_append_base(RangeCacheSource::new(&source), original_bytes)?;
        let page_count = PageTreeResolver::new(&pdf.document)?.page_count();
        pdf.document.prune_objects();
        for (&id, obj) in &pdf.document.objects {
            if let Object::Stream(stream) = obj {
                let raw_len = pdf
                    .stream_range(id)
                    .map_or(stream.content.len() as u64, |(_, _, stream_len)| stream_len);
                if raw_len > MAX_ENCODED_PDF_BYTES as u64 {
                    return Err(domain_error(
                        NativeErrorCode::TooLarge,
                        format!(
                            "Encoded PDF stream ({raw_len} bytes) exceeds the {MAX_ENCODED_PDF_BYTES}-byte admission ceiling"
                        ),
                    ));
                }
            }
        }
        page_count
    };
    let total = page_count * 2 + 4;
    let (raster_tail, replaced) = if settings.raster() {
        raster::replace(host, &source, original_bytes, settings, page_count)?
    } else {
        (Vec::new(), Vec::new())
    };
    host.progress(total - 3, total)?;

    let (optimized_bytes, mut diagnostics, changed) = if !raster_tail.is_empty() {
        let tail_len = write_scratch_file(host, "opt-raster-tail", &raster_tail)?;
        drop(raster_tail);
        let run = || -> Result<(u64, OptimizeDiagnostics, BTreeSet<u32>)> {
            let chained = ChainedSource {
                base: &source,
                base_len: original_bytes,
                tail: scratch_source(host, "opt-raster-tail"),
                tail_len,
            };
            let chained_len = original_bytes
                .checked_add(tail_len)
                .ok_or("Optimized PDF size overflow")?;
            run_file_backed_recompress_and_rewrite(
                host,
                &chained,
                chained_len,
                settings,
                page_count,
                strip_pdfa,
                &replaced,
            )
        };
        let result = run();
        let _ = host.remove("opt-raster-tail");
        result?
    } else {
        run_file_backed_recompress_and_rewrite(
            host,
            &source,
            original_bytes,
            settings,
            page_count,
            strip_pdfa,
            &replaced,
        )?
    };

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
        Err(error) => {
            let _ = host.remove("output");
            (
                OptimizeOutcome::Invalid,
                Some(error.to_string()),
                Vec::new(),
            )
        }
        Ok(notes) if optimized_bytes >= options.comparison_bytes.unwrap_or(original_bytes) => {
            let _ = host.remove("output");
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
