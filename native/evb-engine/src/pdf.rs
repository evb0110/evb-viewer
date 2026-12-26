use crate::{
    protocol::{ImageOptions, ImageReport, LostText},
    Result,
};
use evb_native_support::job::{Host, InputProgress};
use evb_pdf_image_combine::job::{input_error, plan_images, write_images_planned};
use evb_pdf_page_ops::structure::{self, Operation, Report};
use evb_pdf_reader::pdf_source::ByteSource;
use std::{
    io::{self, Write},
    path::Path,
};

pub(super) fn structure(host: &impl Host, op: &Operation, count: usize) -> Result<Report> {
    let sources = (0..count)
        .map(|i| Ok((evb_pdf_page_ops::job_source(host, i), host.input_len(i)?)))
        .collect::<io::Result<Vec<_>>>()?;
    match op {
        Operation::Check | Operation::PageCount | Operation::Inspect { .. } => {
            structure::execute_sources(op, &sources, &mut io::sink())
        }
        _ => {
            let mut output = LazyOutput { host, file: None };
            let report = structure::execute_sources(op, &sources, &mut output)?;
            output.flush()?;
            Ok(report)
        }
    }
}

struct LazyOutput<'a, H> {
    host: &'a H,
    file: Option<Box<dyn Write + 'a>>,
}

impl<H: Host> Write for LazyOutput<'_, H> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let file = match &mut self.file {
            Some(file) => file,
            None => self.file.insert(self.host.create("output")?),
        };
        file.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.file {
            Some(file) => file.flush(),
            None => Ok(()),
        }
    }
}

enum CombinePart<'a, H> {
    Host { host: &'a H, index: usize },
    Scratch { host: &'a H, name: String },
}

impl<H: Host> ByteSource for CombinePart<'_, H> {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        match self {
            Self::Host { host, index } => {
                evb_pdf_page_ops::job_source(*host, *index).read_at(offset, buffer)
            }
            Self::Scratch { host, name } => {
                evb_pdf_page_ops::scratch_source(*host, name).read_at(offset, buffer)
            }
        }
    }

    fn copy_range(&self, offset: u64, len: u64, output: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Host { host, index } => {
                evb_pdf_page_ops::job_source(*host, *index).copy_range(offset, len, output)
            }
            Self::Scratch { host, name } => {
                evb_pdf_page_ops::scratch_source(*host, name).copy_range(offset, len, output)
            }
        }
    }
}

fn is_djvu(name: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("djvu") || ext.eq_ignore_ascii_case("djv"))
}

fn is_document(name: &str) -> bool {
    is_djvu(name)
        || Path::new(name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
}

pub(super) fn combine(host: &impl Host, options: &ImageOptions) -> Result<ImageReport> {
    let result = combine_inner(host, options);
    if result.is_err() {
        // The job owns only private scratch. Do not confuse a cleanup failure
        // with the original rejected input, and never return a partial output.
        let _ = host.remove("output");
    }
    result
}

fn combine_inner(host: &impl Host, options: &ImageOptions) -> Result<ImageReport> {
    let names = &options.names;
    let width = options.image_page_width_points;
    let plan = plan_images(host, names, 0, names.len())?;
    if !names.iter().any(|name| is_document(name)) {
        let output = LazyOutput { host, file: None };
        let result = write_images_planned(host, output, names, 0, &plan, width);
        return result.map(|page_count| ImageReport {
            page_count,
            source_text_lost: None,
            damaged_attachments: None,
            disabled_actions: None,
        });
    }
    // Keep a run of images together, so a mixed book is assembled once. A made part waits in
    // the job's scratch, which goes with the job, rather than in memory.
    let mut parts = Vec::new();
    let mut part_inputs = Vec::new();
    let mut at = 0;
    let mut source_text_lost = Vec::new();
    while at < names.len() {
        let name = format!("part-{}", parts.len());
        part_inputs.push(at as u32);
        if is_document(&names[at]) && !is_djvu(&names[at]) {
            let len = host
                .input_len(at)
                .map_err(|error| input_error(at, &names[at], None, error.into()))?;
            parts.push((CombinePart::Host { host, index: at }, len));
            at += 1;
            host.progress(at as u32, names.len() as u32)?;
            continue;
        }
        if is_djvu(&names[at]) {
            let lost =
                evb_djvu::convert_part(host, at, &name, crate::djvu_text::draw, |page, pages| {
                    let place = InputProgress {
                        input: at as u32,
                        page: Some(page),
                        pages: Some(pages),
                    };
                    host.progress_input(at as u32, names.len() as u32, "pages", place)
                        .is_ok()
                })
                .map_err(|error| input_error(at, &names[at], None, error.into()))?;
            if !lost.is_empty() {
                source_text_lost.push(LostText {
                    input: at as u32,
                    pages: lost,
                });
            }
            at += 1;
            host.progress(at as u32, names.len() as u32)?;
        } else {
            let first = at;
            while at < names.len() && !is_document(&names[at]) {
                at += 1;
            }
            let result = (|| -> Result<()> {
                let mut part = host.create(&name)?;
                write_images_planned(host, &mut part, &names[first..at], first, &plan, width)?;
                part.flush()?;
                Ok(())
            })();
            if result.is_err() {
                let _ = host.remove(&name);
            }
            result?;
        }
        let len = host
            .scratch_len(&name)?
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        parts.push((CombinePart::Scratch { host, name }, len));
    }
    let files = names.len() as u32;
    host.progress_detail(files, files, Some("writing"), None)?;
    let mut output = LazyOutput { host, file: None };
    let merged = evb_pdf_page_ops::merge_sources(&parts, &mut output)?;
    output.flush()?;
    if host
        .cancel_flag()
        .is_some_and(|cancelled| cancelled.load(std::sync::atomic::Ordering::Relaxed))
    {
        return Err(io::Error::from(io::ErrorKind::Interrupted).into());
    }
    Ok(ImageReport {
        page_count: merged.page_count as usize,
        source_text_lost: (options.report_source_text == Some(true)
            && !source_text_lost.is_empty())
        .then_some(source_text_lost),
        disabled_actions: (!merged.disabled_actions.is_empty()).then(|| {
            let mut actions = merged.disabled_actions;
            for entry in &mut actions {
                entry.input = part_inputs[entry.input] as usize;
            }
            actions
        }),
        damaged_attachments: (!merged.damaged_attachments.is_empty()).then(|| {
            let inputs = merged.damaged_attachments.iter();
            inputs.map(|&part| part_inputs[part]).collect()
        }),
    })
}
