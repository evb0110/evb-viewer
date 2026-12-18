use crate::{protocol::ImageOptions, Result};
use evb_native_support::job::Host;
use evb_pdf_image_combine::job::write_images;
use evb_pdf_page_ops::structure::{self, Operation, Report, Selection};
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
    Memory(Vec<u8>),
}

impl<H: Host> ByteSource for CombinePart<'_, H> {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        match self {
            Self::Host { host, index } => {
                evb_pdf_page_ops::job_source(*host, *index).read_at(offset, buffer)
            }
            Self::Memory(bytes) => bytes.as_slice().read_at(offset, buffer),
        }
    }

    fn copy_range(&self, offset: u64, len: u64, output: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Host { host, index } => {
                evb_pdf_page_ops::job_source(*host, *index).copy_range(offset, len, output)
            }
            Self::Memory(bytes) => bytes.as_slice().copy_range(offset, len, output),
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

pub(super) fn combine(host: &impl Host, options: &ImageOptions) -> Result<usize> {
    let names = &options.names;
    let width = options.image_page_width_points;
    if !names.iter().any(|name| is_document(name)) {
        return write_images(host, host.create("output")?, names, 0, names.len(), width);
    }
    // Keep a run of images together, so a mixed book is assembled once.
    let mut parts = Vec::new();
    let mut at = 0;
    while at < names.len() {
        if is_document(&names[at]) {
            if is_djvu(&names[at]) {
                let data = host.input(at)?;
                let pdf = evb_djvu::convert(&data, &Default::default(), |_, _| {
                    host.progress(at as u32, names.len() as u32).is_ok()
                })?
                .pdf;
                let len = pdf.len() as u64;
                parts.push((CombinePart::Memory(pdf), len));
            } else {
                let len = host.input_len(at)?;
                parts.push((CombinePart::Host { host, index: at }, len));
            }
            at += 1;
            host.progress(at as u32, names.len() as u32)?;
        } else {
            let first = at;
            while at < names.len() && !is_document(&names[at]) {
                at += 1;
            }
            let mut part = Vec::new();
            write_images(
                host,
                &mut part,
                &names[first..at],
                first,
                names.len(),
                width,
            )?;
            let len = part.len() as u64;
            parts.push((CombinePart::Memory(part), len));
        }
    }
    let op = Operation::AssemblePages {
        primary: Some(0),
        selections: (0..parts.len())
            .map(|input| Selection { input, range: None })
            .collect(),
        coalesce: false,
    };
    let mut output = LazyOutput { host, file: None };
    let report = structure::execute_sources(&op, &parts, &mut output)?;
    output.flush()?;
    Ok(report.page_count as usize)
}
