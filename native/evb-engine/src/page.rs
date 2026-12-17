//! PDF operations stream to one private stage. Append-only edits seed it on
//! the first write, so an empty revision never copies or publishes a document.
use crate::{
    protocol::{PdfOptions, PdfReport},
    Files, Result,
};
use evb_pdf_page_ops::{FileOperation, FileRequest, FileRequestIo, FileRequestRunner};
use std::{
    cell::{Cell, RefCell},
    io::{self, Write},
};

struct Stage<'a> {
    files: &'a Files<'a>,
    writer: RefCell<Option<Box<dyn Write + 'a>>>,
    position: Cell<u64>,
    appended: Cell<bool>,
}

impl Stage<'_> {
    fn flush(&self) -> io::Result<()> {
        if let Some(writer) = self.writer.borrow_mut().as_mut() {
            writer.flush()?;
        }
        Ok(())
    }
}

impl FileRequestIo for &Stage<'_> {
    fn source_len(&self, index: u32) -> io::Result<u64> {
        self.files.input_len(index as usize)
    }

    fn source_read(&self, index: u32, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.files.read_at(index as usize, offset, buffer)
    }

    fn source_copy(&self, _: u32, _: u64, _: u64, _: u64) -> io::Result<bool> {
        // Let the PDF writer stream the selected byte ranges in order.
        Ok(false)
    }

    fn sink_write(&self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        let mut slot = self.writer.borrow_mut();
        let writer = match slot.as_mut() {
            Some(writer) => writer,
            None if offset != 0 && offset == self.files.input_len(0)? => {
                self.position.set(offset);
                self.appended.set(true);
                slot.insert(self.files.append_input()?)
            }
            None => slot.insert(self.files.create("output")?),
        };
        if offset != self.position.get() {
            return Err(io::Error::other("Unexpected PDF output offset"));
        }
        writer.write_all(bytes)?;
        self.position.set(offset + bytes.len() as u64);
        Ok(())
    }

    fn sink_read(&self, offset: u64, bytes: &mut [u8]) -> io::Result<()> {
        self.flush()?;
        self.files.read_output(offset, bytes)
    }
}

pub(super) fn execute(files: &Files<'_>, count: usize, options: &PdfOptions) -> Result<PdfReport> {
    let stage = Stage {
        files,
        writer: RefCell::new(None),
        position: Cell::new(0),
        appended: Cell::new(false),
    };
    let runner = FileRequestRunner::new(&stage);
    let text;
    let payload = match options
        .payload
        .as_deref()
        .map(serde_json::value::RawValue::get)
    {
        None => &[][..],
        Some(value) if value.starts_with('"') => {
            text = serde_json::from_str::<String>(value)?;
            text.as_bytes()
        }
        Some(json) => json.as_bytes(),
    };
    let report = runner.execute(FileRequest {
        operation: options.operation,
        source_count: count.try_into()?,
        after_page: options.after_page.unwrap_or_default(),
        pages: options.pages.as_deref().unwrap_or_default(),
        payload,
    })?;
    stage.flush()?;
    use FileOperation::*;
    if matches!(
        options.operation,
        DeletePages | ExtractPages | ReorderPages | InsertPages | MergePages
    ) {
        runner.execute(FileRequest {
            operation: VerifyWritten,
            source_count: 0,
            after_page: 0,
            pages: &[],
            payload: &[],
        })?;
    }
    Ok(PdfReport {
        page_count: report.page_count,
        bytes: stage.position.get(),
        appended: stage.appended.get(),
        data: if report.data.is_empty() {
            None
        } else {
            Some(serde_json::value::RawValue::from_string(
                String::from_utf8(report.data)?,
            )?)
        },
    })
}
