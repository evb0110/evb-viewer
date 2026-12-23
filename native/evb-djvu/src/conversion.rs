//! Sequential DjVu to PDF conversion. Only one decoded page and its compressed
//! streams are live at once. A file destination never buffers the complete PDF.
mod layers;
mod pdf;

use crate::{Document, Error, Result};
use evb_native_support::job::Host;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap},
    fs::File,
    io::{BufWriter, Seek, Write},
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
    pub source_text_not_preserved: bool,
}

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
        1,
    )?;
    Ok(ConversionResult {
        pdf: bytes,
        page_count: result.page_count,
        strategy: result.strategy,
        source_text_not_preserved: result.source_text_not_preserved,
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
        1,
    )
}

/// `convert` of a job's single-file input `index` into its scratch file `name`, written page by
/// page so the PDF is never held in memory.
pub fn convert_part(
    host: &impl Host,
    index: usize,
    name: &str,
    progress: impl FnMut(u32, u32) -> bool,
) -> Result<bool> {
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
        None,
        host.workers(),
    )?;
    Ok(result.source_text_not_preserved)
}

/// Components are the DIRM IDs of already authorized snapshots, never paths.
pub fn convert_job(
    host: &impl Host,
    options: &ConversionOptions,
    components: &[String],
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
        options.resumable.then_some(host as &dyn Host),
        host.workers(),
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
    scratch: Option<&dyn Host>,
    workers: usize,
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
    let mut checkpoint = |n: u32| {
        completed = completed.max(n);
        if progress(completed, total) {
            Ok(())
        } else {
            Err(Error::Cancelled)
        }
    };
    checkpoint(0)?;
    if options.preserve_bookmarks {
        pdf::check_outline_size(&doc.outline)?;
    }
    let metadata = doc.metadata(&mut read)?;
    let mut source_text_not_preserved = false;
    let mut attempt = |strategy| {
        if strategy == PdfStrategy::Direct && options.pdf_strategy == PdfStrategy::CompactDjvuAware
        {
            checkpoint(0)?;
        }
        reset(output)?;
        let mut pdf = pdf::Pdf::new(BufWriter::new(&mut *output), options.max_output_bytes)?;
        #[cfg(target_arch = "wasm32")]
        let _ = workers;
        #[cfg(not(target_arch = "wasm32"))]
        let parallel_batch = workers.clamp(1, 8);
        #[cfg(not(target_arch = "wasm32"))]
        if parallel_batch > 1 && pages.len() > 1 {
            use rayon::prelude::*;
            type PreparedPage = (usize, usize, Option<String>, Result<(layers::Page, bool)>);
            enum BatchPage {
                Cached {
                    index: usize,
                    number: usize,
                    encoded: Box<layers::Page>,
                    had_text: bool,
                },
                Pending {
                    index: usize,
                    number: usize,
                    key: String,
                    page: Box<crate::DjVuPage>,
                },
            }

            let subsample = options.subsample.max(1);
            let report_source_text = options.report_source_text;
            let mut offset = 0usize;
            while offset < pages.len() {
                let end = (offset + parallel_batch).min(pages.len());
                let mut batch = Vec::with_capacity(end - offset);
                for (rel, &number) in pages[offset..end].iter().enumerate() {
                    let index = offset + rel;
                    let key = format!("djvu-{strategy:?}-{number}");
                    let cached = scratch
                        .map(|host| host.scratch(&key))
                        .transpose()?
                        .flatten();
                    if let Some(data) = cached {
                        let (encoded, had_text) = layers::Page::restore(&data)?;
                        batch.push(BatchPage::Cached {
                            index,
                            number,
                            encoded: Box::new(encoded),
                            had_text,
                        });
                    } else {
                        let page = Box::new(doc.page(number, &mut read)?.clone());
                        batch.push(BatchPage::Pending {
                            index,
                            number,
                            key,
                            page,
                        });
                    }
                }
                let prepared: Vec<PreparedPage> = batch
                    .into_par_iter()
                    .map(|item| match item {
                        BatchPage::Cached {
                            index,
                            number,
                            encoded,
                            had_text,
                        } => (index, number, None, Ok((*encoded, had_text))),
                        BatchPage::Pending {
                            index,
                            number,
                            key,
                            page,
                        } => {
                            let res = (|| {
                                // Damaged text does not prevent a visual export, but still warrants a warning.
                                let had_text = report_source_text
                                    && page.text_layer_shared().map_or(true, |layer| {
                                        layer.is_some_and(|l| !l.text.trim().is_empty())
                                    });
                                let encoded = layers::encode(&page, strategy, subsample)?;
                                Ok((encoded, had_text))
                            })();
                            (index, number, Some(key), res)
                        }
                    })
                    .collect();
                for (index, number, key, result) in prepared {
                    let (encoded, had_text) = result?;
                    if let (Some(host), Some(key)) = (scratch, key) {
                        host.checkpoint(&key, &encoded.checkpoint(had_text)?)?;
                    }
                    source_text_not_preserved |= had_text;
                    pdf.page(number, encoded)?;
                    if index + 1 < pages.len() {
                        checkpoint(index as u32 + 1)?;
                    }
                }
                offset = end;
            }
            pdf.finish(&doc, &metadata, options.preserve_bookmarks)?;
            checkpoint(total)?;
            return Ok(ConversionResult {
                pdf: (),
                page_count: total,
                strategy,
                source_text_not_preserved,
            });
        }
        for (i, &number) in pages.iter().enumerate() {
            let key = format!("djvu-{strategy:?}-{number}");
            let cached = scratch
                .map(|host| host.scratch(&key))
                .transpose()?
                .flatten();
            let (encoded, had_text) = if let Some(data) = cached {
                layers::Page::restore(&data)?
            } else {
                let page = doc.page(number, &mut read)?;
                // Damaged text does not prevent a visual export, but still warrants a warning.
                let had_text = options.report_source_text
                    && page.text_layer_shared().map_or(true, |layer| {
                        layer.is_some_and(|l| !l.text.trim().is_empty())
                    });
                let encoded = layers::encode(page, strategy, options.subsample.max(1))?;
                if let Some(host) = scratch {
                    host.checkpoint(&key, &encoded.checkpoint(had_text)?)?;
                }
                (encoded, had_text)
            };
            source_text_not_preserved |= had_text;
            pdf.page(number, encoded)?;
            if i + 1 < pages.len() {
                checkpoint(i as u32 + 1)?;
            }
        }
        pdf.finish(&doc, &metadata, options.preserve_bookmarks)?;
        checkpoint(total)?;
        Ok(ConversionResult {
            pdf: (),
            page_count: total,
            strategy,
            source_text_not_preserved,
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
