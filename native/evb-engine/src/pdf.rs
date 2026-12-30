use crate::{
    protocol::{ImageOptions, ImageReport, LostText},
    Result,
};
use evb_native_support::job::{Host, InputProgress};
use evb_pdf_image_combine::job::{count_pages, report_tiff_pages, write_images};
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
        Operation::Check | Operation::PageCount => {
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

/// The pages `combine` would take from its one input, told by the readers it uses. A picture's own
/// data is not read, so damage inside it shows only when it is combined.
fn check(host: &impl Host, name: &str) -> Result<usize> {
    let len = host.input_len(0)?;
    let pages = if is_djvu(name) {
        djvu_pages(host)
    } else if is_document(name) {
        evb_pdf_page_ops::merged_pages(evb_pdf_page_ops::job_source(host, 0), len)
    } else {
        count_pages(host, name)
    };
    if pages.is_err() {
        // A drive that went away says nothing about the file.
        host.read_at(0, len.saturating_sub(1), &mut [0])?;
    }
    pages
}

fn djvu_pages(host: &impl Host) -> Result<usize> {
    // The directory of a book that is all there is enough.
    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
    if let Ok(source) = crate::djvu_read::DjvuSource::open(host) {
        let mut form = [0; 4];
        host.read_at(0, 8, &mut form)?;
        if 12 + u64::from(u32::from_be_bytes(form)) <= host.input_len(0)? {
            return Ok(source.page_count());
        }
    }
    Ok(evb_djvu::Document::open(&host.input(0)?)?.page_count)
}

pub(super) fn combine(host: &impl Host, options: &ImageOptions) -> Result<ImageReport> {
    let names = &options.names;
    if options.check_only == Some(true) {
        return check(host, &names[0]).map(|page_count| ImageReport {
            page_count,
            ..Default::default()
        });
    }
    let width = options.image_page_width_points;
    report_tiff_pages(host, names)?;
    if !names.iter().any(|name| is_document(name)) {
        let output = LazyOutput { host, file: None };
        let result = write_images(host, output, names, 0, names.len(), width);
        if result.is_err() {
            host.remove("output")?;
        }
        return result.map(|page_count| ImageReport {
            page_count,
            ..Default::default()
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
            parts.push((CombinePart::Host { host, index: at }, host.input_len(at)?));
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
                })?;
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
            let mut part = host.create(&name)?;
            write_images(
                host,
                &mut part,
                &names[first..at],
                first,
                names.len(),
                width,
            )?;
            part.flush()?;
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
