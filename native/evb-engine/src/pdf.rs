use crate::{protocol::ImageOptions, Result};
use evb_native_support::job::Host;
use evb_pdf_image_combine::job::write_images;
use evb_pdf_page_ops::structure::{self, Operation, Report, Selection};
use std::{io::Write, path::Path};

pub(super) fn structure(host: &impl Host, op: &Operation, count: usize) -> Result<Report> {
    let inputs = (0..count)
        .map(|i| host.input(i))
        .collect::<std::io::Result<Vec<_>>>()?;
    execute(host, op, &inputs)
}

fn execute(host: &impl Host, op: &Operation, inputs: &[Vec<u8>]) -> Result<Report> {
    let sources: Vec<_> = inputs.iter().map(Vec::as_slice).collect();
    match op {
        Operation::Check | Operation::PageCount | Operation::Inspect { .. } => {
            structure::execute(op, &sources, &mut std::io::sink())
        }
        _ => {
            let mut output = host.create("output")?;
            let report = structure::execute(op, &sources, &mut output)?;
            output.flush()?;
            Ok(report)
        }
    }
}

fn is_pdf(name: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
}

pub(super) fn combine(host: &impl Host, options: &ImageOptions) -> Result<usize> {
    let names = &options.names;
    let width = options.image_page_width_points;
    if !names.iter().any(|name| is_pdf(name)) {
        return write_images(host, host.create("output")?, names, 0, names.len(), width);
    }
    // Keep a run of images together, so a mixed book is assembled once.
    let mut parts = Vec::new();
    let mut at = 0;
    while at < names.len() {
        if is_pdf(&names[at]) {
            parts.push(host.input(at)?);
            at += 1;
            host.progress(at as u32, names.len() as u32)?;
        } else {
            let first = at;
            while at < names.len() && !is_pdf(&names[at]) {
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
            parts.push(part);
        }
    }
    let op = Operation::AssemblePages {
        primary: Some(0),
        selections: (0..parts.len())
            .map(|input| Selection { input, range: None })
            .collect(),
        coalesce: false,
    };
    Ok(execute(host, &op, &parts)?.page_count as usize)
}
