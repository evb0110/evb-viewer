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
    cancelled: impl Fn() -> bool + Send + Sync + 'static,
) -> evb_pdf_tile::ImageBudget {
    // One eighth of the host's allowance. Keep ordinary 24 MP RGBA pictures
    // usable on small hosts and bound replay even on very large hosts.
    let memory_mb = memory_mb.unwrap_or(2048);
    let bytes = memory_mb.clamp(1024, 8192) * ((1 << 20) / 8);
    // A single direct scan can have up to 80M four-component samples,
    // including an extra predictor byte per row. This is cumulative work.
    // The scan never occupies that much memory, even at the smallest tier.
    evb_pdf_tile::ImageBudget::new(bytes, cancelled)
        .with_scan_bytes(320 << 20)
        .with_cache_bytes(image_cache_bytes(memory_mb))
        // Drawing one very long path takes ten times its instructions.
        .with_content_bytes(bytes / 4)
}

/// The host supplies its effective job allowance, including any low-memory
/// setting or cgroup cap. Follow the desktop ledger's tiers. Even the smallest
/// retains one 300 dpi A4 or Letter RGB plane (~25 MiB) across visible tiles.
/// This is a ceiling for one prepared page, not a reservation per image. The
/// pages a view session keeps share the same ceiling.
#[cfg(not(any(target_family = "wasm", target_os = "android")))]
pub(super) fn image_cache_bytes(memory_mb: usize) -> usize {
    let mib = match memory_mb {
        ..=2048 => 32,
        2049..=4096 => 40,
        4097..=8192 => 48,
        _ => 64,
    };
    mib << 20
}

/// Maximum bytes one visible page may retain for its prepared slice, image
/// cache, and one oversized decoded picture between zoom steps while staying
/// on that page:
/// - `<= 2 GiB`: 96 MiB (32 MiB cache + up to 64 MiB held picture)
/// - `<= 4 GiB`: 128 MiB (40 MiB cache + up to 88 MiB held picture)
/// - `<= 8 GiB`: 160 MiB (48 MiB cache + up to 112 MiB held picture)
/// - `> 8 GiB`: 224 MiB (64 MiB cache + up to 160 MiB held picture)
#[cfg(not(any(target_family = "wasm", target_os = "android")))]
pub(super) fn held_picture_bytes(memory_mb: usize) -> usize {
    let mib = match memory_mb {
        ..=2048 => 96,
        2049..=4096 => 128,
        4097..=8192 => 160,
        _ => 224,
    };
    mib << 20
}

/// Minimum free host memory below which an idle oversized picture is dropped at
/// once (matches the section 5.5 free-memory reserve table).
#[cfg(all(
    not(any(target_family = "wasm", target_os = "android")),
    any(target_os = "linux", test)
))]
pub(super) fn free_reserve_bytes(memory_mb: usize) -> u64 {
    let mib: u64 = match memory_mb {
        ..=2048 => 384,
        2049..=4096 => 512,
        4097..=8192 => 768,
        _ => 1024,
    };
    mib << 20
}

/// How long an idle visible page keeps its oversized decoded picture before
/// releasing it on its own. Constrained hosts drop earlier so settled memory
/// returns to baseline well before the 45 s G03 check.
#[cfg(not(any(target_family = "wasm", target_os = "android")))]
pub(super) fn picture_hold_duration(memory_mb: usize) -> std::time::Duration {
    let secs = if memory_mb <= 2048 { 15 } else { 30 };
    std::time::Duration::from_secs(secs)
}

struct Stage<'a> {
    host: &'a Context<'a>,
    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
    memory_mb: Option<usize>,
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
        image_budget(self.memory_mb, move || {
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
        #[cfg(not(any(target_family = "wasm", target_os = "android")))]
        memory_mb: request.memory_mb,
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
        (1024, 32),
        (2048, 32),
        (2049, 40),
        (4096, 40),
        (4097, 48),
        (8192, 48),
        (8193, 64),
        (usize::MAX, 64),
    ] {
        let bytes = image_cache_bytes(memory);
        assert_eq!(bytes, mib << 20);
        for scan in [2480 * 3508 * 3, 2550 * 3300 * 3] {
            assert!(bytes >= scan);
        }
    }
}

#[cfg(all(test, not(any(target_family = "wasm", target_os = "android"))))]
#[test]
fn held_picture_ceiling_and_reserve_follow_host_tiers() {
    for (memory, held_mib, reserve_mib, hold_secs) in [
        (1024, 96, 384, 15),
        (2048, 96, 384, 15),
        (4096, 128, 512, 30),
        (8192, 160, 768, 30),
        (16384, 224, 1024, 30),
    ] {
        assert_eq!(held_picture_bytes(memory), held_mib << 20);
        assert_eq!(free_reserve_bytes(memory), reserve_mib << 20);
        assert_eq!(
            picture_hold_duration(memory),
            std::time::Duration::from_secs(hold_secs)
        );
        assert!(held_picture_bytes(memory) > image_cache_bytes(memory));
    }
}
