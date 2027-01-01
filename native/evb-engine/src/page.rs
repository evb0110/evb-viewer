//! PDF operations stream to one private stage. Append-only edits seed it on
//! the first write, so an empty revision never copies or publishes a document.
use crate::{
    protocol::{PdfOptions, PdfReport, Request},
    Context, Result,
};
use evb_native_support::job::Host;
use evb_pdf_page_ops::{FileRequest, FileRequestIo, FileRequestRunner};
use std::{
    cell::{Cell, RefCell},
    io::{self, Write},
};

/// The decoded samples that may be inspected per page validation or tile.
/// The reader checks this limit against input dimensions and validates the
/// declared rows (including alpha) and keeps only scanlines and the visible crop.
#[cfg(not(any(target_family = "wasm", target_os = "android")))]
pub(super) fn image_budget(
    memory_mb: Option<usize>,
    total_mb: Option<usize>,
    cancelled: impl Fn() -> bool + Send + Sync + 'static,
) -> evb_pdf_tile::ImageBudget {
    // One eighth of the host's allowance. Keep ordinary 24 MP RGBA pictures
    // usable on small hosts and bound replay even on very large hosts.
    let memory_mb = memory_mb.unwrap_or(2048);
    let bytes = memory_mb.clamp(1024, 8192) * ((1 << 20) / 8);
    // One picture may hold a quarter of physical RAM. Streaming 80M
    // four-component samples has always been allowed, even on small hosts.
    let picture = evb_native_support::job::picture_bytes(total_mb.or(Some(memory_mb)));
    evb_pdf_tile::ImageBudget::new(bytes, cancelled)
        .with_scan_bytes(picture.max(320 << 20))
        .with_picture_bytes(picture)
        .with_cache_bytes(image_cache_bytes(memory_mb))
        // Drawing one very long path takes ten times its instructions.
        .with_content_bytes(bytes / 4)
}

/// An eighth of what a page's pictures may take decoded. At most 128 MiB: a
/// 600 dpi page in color with its drawn copy, so zooming and scrolling do not
/// decode it again. The smallest keeps a 300 dpi A4 or Letter page (~25 MiB).
/// This is a ceiling for one prepared page, not a reservation per image.
#[cfg(not(any(target_family = "wasm", target_os = "android")))]
pub(super) fn image_cache_bytes(memory_mb: usize) -> usize {
    memory_mb.clamp(2048, 8192) * ((1 << 20) / 64)
}

/// Ceiling shared by the pages a view session keeps between requests (at most
/// 80 MiB per open tab, 32 MiB on small hosts). One active page may still use
/// the full [`image_cache_bytes`] budget while scrolled or zoomed.
#[cfg(not(any(target_family = "wasm", target_os = "android")))]
pub(super) fn session_cache_bytes(memory_mb: Option<usize>) -> usize {
    image_cache_bytes(memory_mb.unwrap_or(2048)).min(80 << 20)
}

struct Stage<'a> {
    host: &'a Context<'a>,
    writer: RefCell<Option<Box<dyn Write + 'a>>>,
    position: Cell<u64>,
    appended: Cell<bool>,
    partial: Cell<bool>,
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
    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
    fn tile_source(&self) -> Option<(&str, std::time::SystemTime)> {
        self.host.files.tile_source()
    }

    // As in the view session, keep the readable rows and tell the caller.
    fn shows_partial_tile(&self) -> bool {
        self.partial.set(true);
        true
    }

    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
    fn tile_image_budget(&self) -> evb_pdf_tile::ImageBudget {
        let cancelled = self.host.control.cancelled.clone();
        image_budget(self.host.memory_mb, self.host.total_mb, move || {
            cancelled.load(std::sync::atomic::Ordering::Relaxed)
        })
    }

    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
    fn tile_scan_file(&self) -> io::Result<std::fs::File> {
        self.host.files.tile_scan_file()
    }

    fn source_len(&self, index: u32) -> io::Result<u64> {
        self.host.input_len(index as usize)
    }

    fn source_read(&self, index: u32, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.host.read_at(index as usize, offset, buffer)
    }

    fn sink_write(&self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        let mut slot = self.writer.borrow_mut();
        let writer = match slot.as_mut() {
            Some(writer) => writer,
            None if offset != 0 && offset == self.host.input_len(0)? => {
                self.position.set(offset);
                self.appended.set(true);
                slot.insert(self.host.files.append_input()?)
            }
            None => slot.insert(self.host.create("output")?),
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
        self.host.files.read_output(offset, bytes)
    }

    fn progress(&self, completed: u32, total: u32) -> io::Result<()> {
        self.host.progress(completed, total)
    }
}

pub(super) fn execute(
    host: &Context<'_>,
    request: &Request,
    options: &PdfOptions,
) -> Result<PdfReport> {
    let stage = Stage {
        host,
        writer: RefCell::new(None),
        position: Cell::new(0),
        appended: Cell::new(false),
        partial: Cell::new(false),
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
        source_count: request.inputs.len().try_into()?,
        after_page: options.after_page.unwrap_or_default(),
        pages: options.pages.as_deref().unwrap_or_default(),
        payload,
    })?;
    stage.flush()?;
    Ok(PdfReport {
        page_count: report.page_count,
        bytes: stage.position.get(),
        appended: stage.appended.get(),
        data: if !report.data.is_empty() {
            Some(serde_json::value::RawValue::from_string(
                String::from_utf8(report.data)?,
            )?)
        } else if stage.partial.get() {
            Some(serde_json::value::to_raw_value(
                &serde_json::json!({"partial": true}),
            )?)
        } else {
            None
        },
    })
}

#[cfg(all(test, not(any(target_family = "wasm", target_os = "android"))))]
#[test]
fn image_cache_follows_the_job_tier_and_retains_a_full_scan() {
    for (memory, mib) in [
        (0, 32),
        (2048, 32),
        (4096, 64),
        (8192, 128),
        (usize::MAX, 128),
    ] {
        let bytes = image_cache_bytes(memory);
        assert_eq!(bytes, mib << 20);
        assert_eq!(session_cache_bytes(Some(memory)), mib.min(80) << 20);
        for scan in [2480 * 3508 * 3, 2550 * 3300 * 3] {
            assert!(bytes >= scan);
        }
    }
    assert_eq!(session_cache_bytes(None), 32 << 20);
}
