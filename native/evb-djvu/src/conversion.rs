//! Sequential DjVu to PDF conversion. Only one decoded page and its compressed
//! streams are live at once. A file destination never buffers the complete PDF.
mod layers;
mod pdf;
mod text;

pub use text::{DrawText, DrawnFont, DrawnText, SourceLine, SourceText, SourceWord};

use crate::{Document, Error, Result};
use evb_native_support::{
    batch::{decoded_batch_budget, run_ordered_batch, BatchOutput, BatchStep},
    job::Host,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap},
    fs::File,
    io::{BufWriter, Seek, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum PdfStrategy {
    #[default]
    Direct,
    Auto,
    CompactDjvuAware,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ConversionOptions {
    /// One-based, in output order. None selects every page.
    #[serde(alias = "pages")]
    pub page_numbers: Option<Vec<u32>>,
    #[serde(alias = "strategy")]
    pub pdf_strategy: PdfStrategy,
    pub subsample: u32,
    pub preserve_bookmarks: bool,
    pub report_source_text: bool,
    pub max_output_bytes: u64,
    /// False when nothing will run this job again in the same scratch
    /// directory: `convert_job` then writes no page checkpoints.
    pub resumable: bool,
}
impl Default for ConversionOptions {
    fn default() -> Self {
        Self {
            page_numbers: None,
            pdf_strategy: PdfStrategy::Direct,
            subsample: 1,
            preserve_bookmarks: true,
            report_source_text: true,
            // The PDF xref writes offsets with 10 digits.
            max_output_bytes: if cfg!(target_arch = "wasm32") {
                i32::MAX as u64
            } else {
                9_999_999_999
            },
            resumable: true,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversionResult<T = Vec<u8>> {
    pub pdf: T,
    pub page_count: u32,
    pub strategy: PdfStrategy,
    /// Set when `source_text_lost_pages` names a page.
    pub source_text_not_preserved: bool,
    /// The DjVu's own numbers of the selected pages whose text the PDF does not hold in full.
    pub source_text_lost_pages: Vec<u32>,
    pub unresolved_bookmarks: u32,
}

/// The PDF holds no text: `convert_job` and `convert_part` take what draws it.
/// The progress callback receives (completed, total). Return false to cancel.
/// A compact export retries as direct only on the configured size ceiling.
pub fn convert(
    input: &[u8],
    options: &ConversionOptions,
    progress: impl FnMut(u32, u32) -> bool,
) -> Result<ConversionResult> {
    convert_with_resolver(
        input,
        options,
        |id| Err(Error::Missing(id.to_owned())),
        progress,
    )
}

/// The resolver receives component IDs from DIRM. As with Document::page, the
/// caller must restrict lookups to components the user has granted access to.
pub fn convert_with_resolver(
    input: &[u8],
    options: &ConversionOptions,
    read: impl FnMut(&str) -> Result<Vec<u8>>,
    progress: impl FnMut(u32, u32) -> bool,
) -> Result<ConversionResult> {
    let mut bytes = Vec::new();
    let result = run(
        input,
        options,
        read,
        progress,
        &mut bytes,
        |v| {
            v.clear();
            Ok(())
        },
        None,
        None,
        None,
        1,
        decoded_batch_budget(None),
    )?;
    Ok(ConversionResult {
        pdf: bytes,
        page_count: result.page_count,
        strategy: result.strategy,
        source_text_not_preserved: result.source_text_not_preserved,
        source_text_lost_pages: result.source_text_lost_pages,
        unresolved_bookmarks: result.unresolved_bookmarks,
    })
}

/// Write into an already-open scratch file. The file is truncated on entry and
/// on fallback. Publish it only after success. A failed attempt may be partial.
pub fn convert_to_file(
    input: &[u8],
    options: &ConversionOptions,
    read: impl FnMut(&str) -> Result<Vec<u8>>,
    progress: impl FnMut(u32, u32) -> bool,
    file: &mut File,
) -> Result<ConversionResult<()>> {
    run(
        input,
        options,
        read,
        progress,
        file,
        |file| {
            file.set_len(0)?;
            file.rewind()?;
            Ok(())
        },
        None,
        None,
        None,
        1,
        decoded_batch_budget(None),
    )
}

/// `convert` of a job's single-file input `index` into its scratch file `name`, written page by
/// page so the PDF is never held in memory. Gives the pages whose text was lost.
pub fn convert_part(
    host: &impl Host,
    index: usize,
    name: &str,
    draw: DrawText,
    progress: impl FnMut(u32, u32) -> bool,
) -> Result<Vec<u32>> {
    let mut writer: Box<dyn Write + '_> = Box::new(std::io::sink());
    let result = run(
        &host.input(index)?,
        &Default::default(),
        |id| Err(Error::Missing(id.to_owned())),
        progress,
        &mut writer,
        |writer| {
            *writer = host.create(name)?;
            Ok(())
        },
        Some(draw),
        None,
        host.cancel_flag(),
        host.workers(),
        decoded_batch_budget(host.memory_mb()),
    )?;
    Ok(result.source_text_lost_pages)
}

/// Components are the DIRM IDs of already authorized snapshots, never paths.
pub fn convert_job(
    host: &impl Host,
    options: &ConversionOptions,
    components: &[String],
    draw: DrawText,
) -> Result<ConversionResult<()>> {
    let mut inputs = HashMap::new();
    for (index, id) in components.iter().enumerate() {
        inputs.entry(id.as_str()).or_insert(index + 1);
    }
    let mut writer: Box<dyn Write + '_> = Box::new(std::io::sink());
    run(
        &host.input(0)?,
        options,
        |id| {
            let &index = inputs
                .get(id)
                .ok_or_else(|| Error::Missing(id.to_owned()))?;
            Ok(host.input(index)?)
        },
        |done, total| host.progress(done, total).is_ok(),
        &mut writer,
        |writer| {
            *writer = host.create("output")?;
            Ok(())
        },
        Some(draw),
        options.resumable.then_some(host as &dyn Host),
        host.cancel_flag(),
        host.workers(),
        decoded_batch_budget(host.memory_mb()),
    )
}

#[allow(clippy::too_many_arguments)]
fn run<W: Write>(
    input: &[u8],
    options: &ConversionOptions,
    mut read: impl FnMut(&str) -> Result<Vec<u8>>,
    mut progress: impl FnMut(u32, u32) -> bool,
    output: &mut W,
    reset: impl Fn(&mut W) -> Result<()>,
    draw: Option<DrawText>,
    scratch: Option<&dyn Host>,
    cancel: Option<Arc<AtomicBool>>,
    workers: usize,
    budget_bytes: u64,
) -> Result<ConversionResult<()>> {
    let mut doc = Document::open(input)?;
    let pages: Vec<_> = if let Some(selection) = &options.page_numbers {
        let mut seen = BTreeSet::new();
        selection
            .iter()
            .map(|&p| p as usize)
            .filter(|p| (1..=doc.page_count).contains(p) && seen.insert(*p))
            .collect()
    } else {
        (1..=doc.page_count).collect()
    };
    if pages.is_empty() {
        return Err(Error::Invalid("No DjVu pages are selected"));
    }
    let total = pages.len() as u32;
    let mut completed = 0;
    let local_stop = Arc::new(AtomicBool::new(false));
    let is_cancelled: layers::CancelCheck = {
        let local_stop = Arc::clone(&local_stop);
        Arc::new(move || {
            local_stop.load(Ordering::Relaxed)
                || cancel
                    .as_ref()
                    .is_some_and(|flag| flag.load(Ordering::Relaxed))
        })
    };
    let mut checkpoint = |n: u32| {
        completed = completed.max(n);
        if !is_cancelled() && progress(completed, total) {
            Ok(())
        } else {
            local_stop.store(true, Ordering::Relaxed);
            Err(Error::Cancelled)
        }
    };
    checkpoint(0)?;
    if options.preserve_bookmarks {
        crate::validate_outline(&doc.outline)?;
    }
    let metadata = doc.metadata(&mut read)?;
    let mut attempt = |strategy| {
        if strategy == PdfStrategy::Direct && options.pdf_strategy == PdfStrategy::CompactDjvuAware
        {
            checkpoint(0)?;
        }
        reset(output)?;
        let mut source_text_lost_pages = Vec::new();
        let mut pdf = pdf::Pdf::new(BufWriter::new(&mut *output), options.max_output_bytes)?;
        let subsample = options.subsample.max(1);

        // Compact masks and their colours use the native grid.
        let sub = match strategy {
            PdfStrategy::CompactDjvuAware => 1,
            _ => u64::from(subsample),
        };
        run_ordered_batch(
            pages.iter().copied().enumerate(),
            workers,
            budget_bytes,
            |(index, number)| -> Result<_> {
                if is_cancelled() {
                    return Err(Error::Cancelled);
                }
                let key = format!("djvu-layers-{strategy:?}-{number}");
                if let Some(data) = scratch
                    .map(|host| host.scratch(&key))
                    .transpose()?
                    .flatten()
                {
                    let encoded = layers::Page::restore(&data)?;
                    return Ok(BatchStep::Ready((index, number, Box::new(encoded))));
                }
                let page = Box::new(doc.page(number, &mut read)?.clone());
                let (w, h, _) = crate::dimensions(&page);
                let weight = (w as u64)
                    .div_ceil(sub)
                    .saturating_mul((h as u64).div_ceil(sub))
                    .saturating_mul(4);
                Ok(BatchStep::Work {
                    input: (index, number, key, page),
                    weight,
                })
            },
            |(index, number, key, page), _| -> Result<_> {
                let mut encoded = layers::encode(&page, strategy, subsample, &is_cancelled)?;
                encoded.text = text::read(&page);
                Ok((index, number, key, Box::new(encoded)))
            },
            |out| {
                let (index, number, key, encoded) = match out {
                    BatchOutput::Ready((index, number, encoded)) => (index, number, None, encoded),
                    BatchOutput::Worked((index, number, key, encoded)) => {
                        (index, number, Some(key), encoded)
                    }
                };
                if let (Some(host), Some(key)) = (scratch, key) {
                    host.checkpoint(&key, &encoded.checkpoint()?)?;
                }
                let source = &encoded.text;
                let drawn = draw
                    .filter(|_| !source.lines.is_empty())
                    .and_then(|draw| draw(source, encoded.points));
                if source.damaged || (!source.lines.is_empty() && drawn.is_none()) {
                    source_text_lost_pages.push(number as u32);
                }
                pdf.page(number, *encoded, drawn)?;
                if index + 1 < pages.len() {
                    checkpoint(index as u32 + 1)?;
                }
                Ok(())
            },
        )?;
        let unresolved_bookmarks = pdf.finish(&doc, &metadata, options.preserve_bookmarks)?;
        checkpoint(total)?;
        if !options.report_source_text {
            source_text_lost_pages.clear();
        }
        source_text_lost_pages.sort_unstable();
        Ok(ConversionResult {
            pdf: (),
            page_count: total,
            strategy,
            source_text_not_preserved: !source_text_lost_pages.is_empty(),
            source_text_lost_pages,
            unresolved_bookmarks,
        })
    };
    if options.pdf_strategy == PdfStrategy::CompactDjvuAware {
        match attempt(PdfStrategy::CompactDjvuAware) {
            Err(Error::OutputTooLarge) => {}
            result => return result,
        }
    }
    attempt(PdfStrategy::Direct)
}
