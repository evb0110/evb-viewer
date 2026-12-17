//! Sequential DjVu to PDF conversion. Only one decoded page and its compressed
//! streams are live at once. A file destination never buffers the complete PDF.
mod layers;
mod pdf;

use crate::{Document, Error, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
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
}
impl Default for ConversionOptions {
    fn default() -> Self {
        Self {
            page_numbers: None,
            pdf_strategy: PdfStrategy::Direct,
            subsample: 1,
            preserve_bookmarks: true,
            report_source_text: true,
            max_output_bytes: i32::MAX as u64,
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
    let result = run(input, options, read, progress, &mut bytes, |v| {
        v.clear();
        Ok(())
    })?;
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
    run(input, options, read, progress, file, |file| {
        file.set_len(0)?;
        file.rewind()?;
        Ok(())
    })
}

fn run<W: Write>(
    input: &[u8],
    options: &ConversionOptions,
    mut read: impl FnMut(&str) -> Result<Vec<u8>>,
    mut progress: impl FnMut(u32, u32) -> bool,
    output: &mut W,
    reset: impl Fn(&mut W) -> Result<()>,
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
        for (i, &number) in pages.iter().enumerate() {
            let page = doc.page(number, &mut read)?;
            if options.report_source_text && !source_text_not_preserved {
                // A corrupt text layer cannot prevent a visual export. Warn if
                // text is present but unreadable, as for a readable layer.
                source_text_not_preserved = page.text_layer_shared().map_or(true, |layer| {
                    layer.is_some_and(|l| !l.text.trim().is_empty())
                });
            }
            let encoded = layers::encode(page, strategy, options.subsample.max(1))?;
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
