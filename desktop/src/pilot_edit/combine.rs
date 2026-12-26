//! Combine Files to PDF and images-to-PDF import (M18 piece 3b, section 9.3 "Images to PDF and
//! combine"), after `pdfConversion.ts` and `openCombinedInputPaths`. The engine's `images-to-pdf` job
//! makes one PDF of PDFs, DjVu documents and images in the order given; the result becomes a new unsaved
//! document (`generated_in`) that opens in a tab of its own, as BASE opens it. Inserting images as pages
//! converts them the same way first (`prepareInsertionSourcePdf`).
use super::{
    Error, PilotEdit,
    combine_progress::{Counter, Progress},
    store_error,
};
use crate::{
    application::{ending, format},
    engine::{self, Scratch},
    jobs::{self, OwnerId, Spec, Stop, Supervisor},
    store::{Store, directory::DocumentDirectory},
};
use serde_json::json;
use std::{
    collections::{HashSet, VecDeque},
    fs::File,
    io::{self, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

/// Upper bound on pages counted in a single multi-page TIFF file before leaving the count unknown.
const MAX_TIFF_PAGES: u32 = 200_000;
/// A name for startup notices only. It never proves a copy can be removed.
pub(crate) const ADOPTION_PREFIX: &str = "combine-";

/// Each image page 210 mm wide when the reader asks for equal widths (`PDF_COMBINE_MATCHED_IMAGE_PAGE_WIDTH_POINTS`).
pub const MATCHED_IMAGE_PAGE_WIDTH_POINTS: f64 = 595.276;

/// `COMBINE_PDF_EXTENSIONS`.
pub const COMBINABLE: [&str; 12] = [
    "pdf", "djvu", "djv", "png", "jpg", "jpeg", "jp2", "tif", "tiff", "bmp", "webp", "gif",
];

/// Result of checking one queued Combine row's size and presence without reading pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputAdmission {
    /// Regular, non-empty supported file with its current byte size.
    Admitted(u64),
    /// Proven unsupported format, empty (0 bytes), non-file, or missing.
    Refused,
    /// Metadata could not be checked right now (transient I/O, permission error, etc.).
    Unknown,
}

/// Checks whether one Combine row is a non-empty regular supported file without counting pages.
pub fn admit_input(path: &Path) -> InputAdmission {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() > 0 => {
            if combinable(path) {
                InputAdmission::Admitted(meta.len())
            } else {
                InputAdmission::Refused
            }
        }
        Ok(_) => InputAdmission::Refused,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            InputAdmission::Refused
        }
        Err(_) => InputAdmission::Unknown,
    }
}

/// Informational inspection result for one queued Combine input.
#[derive(Clone, Debug, PartialEq)]
pub enum ProbeStatus {
    /// Size and presence succeeded; optional page counting is still queued.
    Admitted,
    /// The size check found no readable file. Reject the row just like an empty file.
    Unavailable,
    /// Page count is known for this file revision.
    Pages(u32),
    /// Could not inspect right now (transient I/O, locked, slow, too large, engine unavailable,
    /// or changed mid-read). Shows no count and never disables Combine.
    Unknown,
    /// Positively proven invalid or password-protected at this revision.
    Invalid(Error),
}

/// Complete background probe result for one Combine row, including file size read off the UI thread.
#[derive(Clone, Debug, PartialEq)]
pub struct ProbeOutcome {
    pub size: Option<u64>,
    pub status: ProbeStatus,
}

/// One probe result bound to the Combine page generation, row ID, and cancellation token.
#[derive(Clone)]
pub struct ProbeDelivery {
    pub generation: u64,
    pub row_id: u64,
    pub stop: Stop,
    pub outcome: ProbeOutcome,
}

fn is_proven_pdf_invalid(code: &str) -> bool {
    matches!(
        code,
        "encrypted"
            | "needs-password"
            | "empty-pdf"
            | "no-pages"
            | "corrupt-xref"
            | "invalid-source"
            | "invalid"
    )
}

fn is_proven_djvu_invalid(code: &str) -> bool {
    matches!(
        code,
        "invalid-djvu"
            | "not-djvu-html"
            | "not-djvu-pdf"
            | "not-djvu-zip"
            | "not-djvu-empty"
            | "not-djvu"
            | "no-pages"
    )
}

fn classify_io_read(error: &io::Error, invalid_msg: &'static str) -> ProbeStatus {
    if error.kind() == io::ErrorKind::UnexpectedEof {
        ProbeStatus::Invalid(Error::new("invalid", invalid_msg))
    } else {
        ProbeStatus::Unknown
    }
}

/// Inspects one Combine input file off the UI thread, reading its size and page count or proving
/// it invalid/password-protected. Returns `None` once `stop` is triggered.
pub fn probe_file(path: &Path, stop: &Stop) -> Option<ProbeOutcome> {
    let supervisor = jobs::app().ok();
    probe_file_with(supervisor.as_ref(), path, stop)
}

fn probe_file_with(
    supervisor: Option<&Supervisor>,
    path: &Path,
    stop: &Stop,
) -> Option<ProbeOutcome> {
    if stop.stopped() || supervisor.is_some_and(|s| !s.wait_for_idle(stop)) {
        return None;
    }
    let meta = match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => meta,
        Ok(_) => {
            return Some(ProbeOutcome {
                size: None,
                status: ProbeStatus::Unavailable,
            });
        }
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Some(ProbeOutcome {
                size: None,
                status: ProbeStatus::Unavailable,
            });
        }
        Err(_) => {
            return Some(ProbeOutcome {
                size: None,
                status: ProbeStatus::Unknown,
            });
        }
    };
    let stamp = |m: &std::fs::Metadata| (m.len(), m.modified().ok());
    let stamp_before = stamp(&meta);
    let file_len = meta.len();
    let Some(ext) = format(path) else {
        return Some(ProbeOutcome {
            size: Some(file_len),
            status: ProbeStatus::Invalid(Error::new("file-type", "Unsupported file type")),
        });
    };
    if file_len == 0 {
        let code = match ext {
            "pdf" => "empty-pdf",
            "djvu" | "djv" => "not-djvu-empty",
            _ => "invalid",
        };
        return Some(ProbeOutcome {
            size: Some(0),
            status: ProbeStatus::Invalid(Error::new(code, "The file is empty")),
        });
    }

    let status = match ext {
        "pdf" | "djvu" | "djv" if !engine::engine_path().is_ok_and(|path| path.is_file()) => {
            ProbeStatus::Unknown
        }
        "pdf" => probe_pdf(supervisor, path, stop)?,
        "djvu" | "djv" => probe_djvu(supervisor, path, stop)?,
        "tif" | "tiff" => probe_tiff(path, file_len, stop)?,
        "jp2" => probe_jp2(path, file_len, stop)?,
        _ => probe_raster_image(path, ext, file_len, stop)?,
    };
    if stop.stopped() {
        return None;
    }

    // Re-check file metadata so a mid-read modification never sticks as a stale result.
    let stamp_after = std::fs::metadata(path)
        .ok()
        .filter(std::fs::Metadata::is_file)
        .as_ref()
        .map(stamp);
    if stamp_after.as_ref() != Some(&stamp_before) {
        return Some(ProbeOutcome {
            size: stamp_after.map(|(size, _)| size),
            status: ProbeStatus::Unknown,
        });
    }

    Some(ProbeOutcome {
        size: Some(file_len),
        status,
    })
}

fn probe_pdf(supervisor: Option<&Supervisor>, path: &Path, stop: &Stop) -> Option<ProbeStatus> {
    let Some(supervisor) = supervisor else {
        return Some(ProbeStatus::Unknown);
    };
    let Ok(scratch) = Scratch::create() else {
        return Some(ProbeStatus::Unknown);
    };
    let job = json!({"kind": "pdf-structure", "options": {"kind": "page-count"}});
    // Do not own an admission slot while a drive is stalled. Yield the optional
    // child process as soon as a real job starts.
    let stopped = || stop.stopped() || supervisor.running() != 0;
    match engine::run_cancellable(&[path], &scratch, job, &stopped, |_, _| {}) {
        Ok(result) => match result.report["pageCount"]
            .as_u64()
            .and_then(|count| u32::try_from(count).ok())
        {
            Some(0) => Some(ProbeStatus::Invalid(Error::new(
                "no-pages",
                "This PDF has no pages",
            ))),
            Some(pages) => Some(ProbeStatus::Pages(pages)),
            None => Some(ProbeStatus::Unknown),
        },
        Err(_) if stop.stopped() => None,
        // The structure reader can return the parser's specific xref refusal under
        // the generic native-failure code. Other native failures remain advisory.
        Err(error)
            if error.code == "native-failure"
                && error.message == "failed parsing cross reference table" =>
        {
            Some(ProbeStatus::Invalid(Error::new(
                "corrupt-xref",
                error.message,
            )))
        }
        Err(error) => {
            if is_proven_pdf_invalid(&error.code) {
                Some(ProbeStatus::Invalid(error))
            } else {
                Some(ProbeStatus::Unknown)
            }
        }
    }
}

fn probe_djvu(supervisor: Option<&Supervisor>, path: &Path, stop: &Stop) -> Option<ProbeStatus> {
    let Some(supervisor) = supervisor else {
        return Some(ProbeStatus::Unknown);
    };

    let Ok(revision) = engine::file_revision(path) else {
        return Some(ProbeStatus::Unknown);
    };
    let stopped = || stop.stopped() || supervisor.running() != 0;
    match crate::djvu::probe(path, revision, &stopped) {
        Ok(0) => Some(ProbeStatus::Invalid(Error::new(
            "no-pages",
            "This DjVu has no pages",
        ))),
        Ok(pages) => Some(ProbeStatus::Pages(pages)),
        Err(None) if stop.stopped() => None,
        Err(None) => Some(ProbeStatus::Unknown),
        Err(Some(error)) => {
            if is_proven_djvu_invalid(&error.code) {
                Some(ProbeStatus::Invalid(error))
            } else {
                Some(ProbeStatus::Unknown)
            }
        }
    }
}

/// Reads only JPEG SOF header markers via a buffer, seeking past metadata segments without
/// ever loading the compressed image payload into RAM.
fn probe_jpeg(path: &Path, file_len: u64, stop: &Stop) -> Option<ProbeStatus> {
    if stop.stopped() {
        return None;
    }
    let file = match File::open(path) {
        Ok(file) => file,
        Err(_) => return Some(ProbeStatus::Unknown),
    };
    let mut reader = BufReader::new(file);
    let mut soi = [0u8; 2];
    if let Err(error) = reader.read_exact(&mut soi) {
        return Some(classify_io_read(&error, "Truncated JPEG header"));
    }
    if soi != [0xFF, 0xD8] {
        return Some(ProbeStatus::Invalid(Error::new(
            "invalid",
            "Invalid JPEG signature",
        )));
    }
    for _ in 0..4096 {
        if stop.stopped() {
            return None;
        }
        let mut byte = [0u8; 1];
        if let Err(error) = reader.read_exact(&mut byte) {
            return Some(classify_io_read(&error, "Truncated JPEG marker"));
        }
        if byte[0] != 0xFF {
            return Some(ProbeStatus::Invalid(Error::new(
                "invalid",
                "Invalid JPEG marker alignment",
            )));
        }
        let marker = loop {
            if stop.stopped() {
                return None;
            }
            let mut m = [0u8; 1];
            if let Err(error) = reader.read_exact(&mut m) {
                return Some(classify_io_read(&error, "Truncated JPEG marker"));
            }
            if m[0] != 0xFF {
                break m[0];
            }
        };
        match marker {
            // Standalone markers with no length field.
            0x01 | 0xD0..=0xD8 => continue,
            // EOI or SOS before any SOF means no valid frame header was found.
            0xD9 | 0xDA => {
                return Some(ProbeStatus::Invalid(Error::new(
                    "invalid",
                    "Missing JPEG frame header",
                )));
            }
            _ => {}
        }
        let mut len_buf = [0u8; 2];
        if let Err(error) = reader.read_exact(&mut len_buf) {
            return Some(classify_io_read(&error, "Truncated JPEG segment length"));
        }
        let seg_len = u16::from_be_bytes(len_buf);
        if seg_len < 2 {
            return Some(ProbeStatus::Invalid(Error::new(
                "invalid",
                "Invalid JPEG segment length",
            )));
        }
        let is_sof = matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        );
        if is_sof {
            if seg_len < 7 {
                return Some(ProbeStatus::Invalid(Error::new(
                    "invalid",
                    "Truncated JPEG frame header",
                )));
            }
            let mut sof = [0u8; 5];
            if let Err(error) = reader.read_exact(&mut sof) {
                return Some(classify_io_read(&error, "Truncated JPEG frame header"));
            }
            let height = u16::from_be_bytes([sof[1], sof[2]]);
            let width = u16::from_be_bytes([sof[3], sof[4]]);
            if width == 0 || height == 0 {
                return Some(ProbeStatus::Invalid(Error::new(
                    "invalid",
                    "JPEG image has zero dimensions",
                )));
            }
            return Some(ProbeStatus::Pages(1));
        }
        let skip = i64::from(seg_len - 2);
        let Ok(pos) = reader.stream_position() else {
            return Some(ProbeStatus::Unknown);
        };
        if pos
            .checked_add(skip as u64)
            .is_none_or(|end| end > file_len)
        {
            return Some(ProbeStatus::Invalid(Error::new(
                "invalid",
                "Truncated JPEG segment",
            )));
        }
        if reader.seek_relative(skip).is_err() {
            return Some(ProbeStatus::Unknown);
        }
    }
    Some(ProbeStatus::Unknown)
}

fn probe_raster_image(path: &Path, ext: &str, file_len: u64, stop: &Stop) -> Option<ProbeStatus> {
    if stop.stopped() {
        return None;
    }
    if matches!(ext, "jpg" | "jpeg") {
        return probe_jpeg(path, file_len, stop);
    }
    let format = match ext {
        "png" => image::ImageFormat::Png,
        "bmp" => image::ImageFormat::Bmp,
        "webp" => image::ImageFormat::WebP,
        "gif" => image::ImageFormat::Gif,
        _ => {
            return Some(ProbeStatus::Invalid(Error::new(
                "file-type",
                "Unsupported image format",
            )));
        }
    };
    let file = match File::open(path) {
        Ok(file) => file,
        Err(_) => return Some(ProbeStatus::Unknown),
    };
    // Dimension decoders can read entire chunks (including compressed WebP data).
    // A signature is enough to count these single-page formats. The engine validates pixels.
    let mut header = [0u8; 16];
    let n = file_len.min(header.len() as u64) as usize;
    if let Err(error) = BufReader::new(file).read_exact(&mut header[..n]) {
        return Some(classify_io_read(&error, "Truncated image header"));
    }
    match image::guess_format(&header[..n]) {
        Ok(found) if found == format => Some(ProbeStatus::Pages(1)),
        Ok(_) => Some(ProbeStatus::Unknown),
        Err(_) => Some(ProbeStatus::Invalid(Error::new(
            "invalid",
            "Invalid image signature",
        ))),
    }
}

fn read_u16(bytes: &[u8], little: bool) -> u16 {
    let arr = [bytes[0], bytes[1]];
    if little {
        u16::from_le_bytes(arr)
    } else {
        u16::from_be_bytes(arr)
    }
}

fn read_u32(bytes: &[u8], little: bool) -> u32 {
    let arr = [bytes[0], bytes[1], bytes[2], bytes[3]];
    if little {
        u32::from_le_bytes(arr)
    } else {
        u32::from_be_bytes(arr)
    }
}

fn read_u64(bytes: &[u8], little: bool) -> u64 {
    let arr = [
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ];
    if little {
        u64::from_le_bytes(arr)
    } else {
        u64::from_be_bytes(arr)
    }
}

/// Streams classic TIFF (42) and BigTIFF (43) IFD headers through a buffer via seek without reading
/// pixel buffers or imposing a compressed file-size ceiling, matching streamed multi-page TIFF support.
fn probe_tiff(path: &Path, file_len: u64, stop: &Stop) -> Option<ProbeStatus> {
    let raw = match File::open(path) {
        Ok(file) => file,
        Err(_) => return Some(ProbeStatus::Unknown),
    };
    let mut file = BufReader::new(raw);
    let mut header = [0u8; 8];
    if let Err(error) = file.read_exact(&mut header) {
        return Some(classify_io_read(&error, "Truncated TIFF header"));
    }
    let little = match &header[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => {
            return Some(ProbeStatus::Invalid(Error::new(
                "invalid",
                "Invalid TIFF byte order",
            )));
        }
    };
    let version = read_u16(&header[2..4], little);
    let (big_tiff, mut offset) = match version {
        42 => (false, u64::from(read_u32(&header[4..8], little))),
        43 => {
            let offset_size = read_u16(&header[4..6], little);
            let reserved = read_u16(&header[6..8], little);
            if offset_size != 8 || reserved != 0 {
                return Some(ProbeStatus::Invalid(Error::new(
                    "invalid",
                    "Invalid BigTIFF header",
                )));
            }
            let mut first = [0u8; 8];
            if let Err(error) = file.read_exact(&mut first) {
                return Some(classify_io_read(&error, "Truncated BigTIFF header"));
            }
            (true, read_u64(&first, little))
        }
        _ => {
            return Some(ProbeStatus::Invalid(Error::new(
                "invalid",
                "Unsupported TIFF version",
            )));
        }
    };

    let min_offset = if big_tiff { 16u64 } else { 8u64 };
    let mut seen = HashSet::new();
    let mut pages = 0u32;
    while offset != 0 {
        if stop.stopped() {
            return None;
        }
        if offset < min_offset || offset >= file_len || !seen.insert(offset) {
            return Some(ProbeStatus::Invalid(Error::new(
                "invalid",
                "Invalid TIFF IFD offset",
            )));
        }
        if file.seek(SeekFrom::Start(offset)).is_err() {
            return Some(ProbeStatus::Unknown);
        }

        let (entry_count, entry_size, next_size) = if big_tiff {
            let mut buf = [0u8; 8];
            if let Err(error) = file.read_exact(&mut buf) {
                return Some(classify_io_read(&error, "Truncated BigTIFF IFD"));
            }
            (read_u64(&buf, little), 20u64, 8u64)
        } else {
            let mut buf = [0u8; 2];
            if let Err(error) = file.read_exact(&mut buf) {
                return Some(classify_io_read(&error, "Truncated TIFF IFD"));
            }
            (u64::from(read_u16(&buf, little)), 12u64, 4u64)
        };
        if entry_count > 65_536 {
            return Some(ProbeStatus::Unknown);
        }
        if entry_count == 0 {
            return Some(ProbeStatus::Invalid(Error::new(
                "invalid",
                "Invalid TIFF IFD entry count",
            )));
        }
        let header_len = if big_tiff { 8u64 } else { 2u64 };
        let Some(entries_bytes) = entry_count
            .checked_mul(entry_size)
            .and_then(|n| n.checked_add(header_len + next_size))
            .and_then(|n| offset.checked_add(n))
        else {
            return Some(ProbeStatus::Invalid(Error::new(
                "invalid",
                "TIFF IFD overflow",
            )));
        };
        if entries_bytes > file_len {
            return Some(ProbeStatus::Invalid(Error::new(
                "invalid",
                "Truncated TIFF IFD entries",
            )));
        }

        let mut width: Option<u32> = None;
        let mut height: Option<u32> = None;
        let mut entry = [0u8; 20];
        for idx in 0..entry_count {
            if idx % 64 == 0 && stop.stopped() {
                return None;
            }
            if let Err(error) = file.read_exact(&mut entry[..entry_size as usize]) {
                return Some(classify_io_read(&error, "Truncated TIFF entry"));
            }
            let tag = read_u16(&entry[0..2], little);
            if tag != 256 && tag != 257 {
                continue;
            }
            let field_type = read_u16(&entry[2..4], little);
            let count = if big_tiff {
                read_u64(&entry[4..12], little)
            } else {
                u64::from(read_u32(&entry[4..8], little))
            };
            if count != 1 {
                continue;
            }
            let val_slice = if big_tiff {
                &entry[12..20]
            } else {
                &entry[8..12]
            };
            let dim = match field_type {
                3 => Some(u32::from(read_u16(&val_slice[0..2], little))),
                4 => Some(read_u32(&val_slice[0..4], little)),
                16 if big_tiff => u32::try_from(read_u64(val_slice, little)).ok(),
                _ => None,
            };
            if tag == 256 {
                width = dim;
            } else {
                height = dim;
            }
        }
        if width == Some(0) || height == Some(0) {
            return Some(ProbeStatus::Invalid(Error::new(
                "invalid",
                "TIFF page has zero dimensions",
            )));
        }

        let next = if big_tiff {
            let mut buf = [0u8; 8];
            if let Err(error) = file.read_exact(&mut buf) {
                return Some(classify_io_read(&error, "Truncated TIFF next IFD"));
            }
            read_u64(&buf, little)
        } else {
            let mut buf = [0u8; 4];
            if let Err(error) = file.read_exact(&mut buf) {
                return Some(classify_io_read(&error, "Truncated TIFF next IFD"));
            }
            u64::from(read_u32(&buf, little))
        };
        let Some(count) = pages
            .checked_add(1)
            .filter(|&count| count <= MAX_TIFF_PAGES)
        else {
            return Some(ProbeStatus::Unknown);
        };
        pages = count;
        offset = next;
    }
    if pages == 0 {
        return Some(ProbeStatus::Invalid(Error::new(
            "invalid",
            "TIFF contains no pages",
        )));
    }
    Some(ProbeStatus::Pages(pages))
}

fn probe_jp2(path: &Path, file_len: u64, stop: &Stop) -> Option<ProbeStatus> {
    if stop.stopped() {
        return None;
    }
    let raw = match File::open(path) {
        Ok(file) => file,
        Err(_) => return Some(ProbeStatus::Unknown),
    };
    let mut file = BufReader::new(raw);
    let mut lead = [0u8; 12];
    if let Err(error) = file.read_exact(&mut lead) {
        return Some(classify_io_read(&error, "Truncated JPEG 2000 signature"));
    }
    const JP2_SIG: [u8; 12] = [
        0x00, 0x00, 0x00, 0x0C, b'j', b'P', b' ', b' ', 0x0D, 0x0A, 0x87, 0x0A,
    ];
    if lead != JP2_SIG {
        return Some(ProbeStatus::Invalid(Error::new(
            "invalid",
            "Invalid JPEG 2000 signature",
        )));
    }
    let mut pos = 12u64;
    let mut hit_box_cap = true;
    for _ in 0..256 {
        if stop.stopped() {
            return None;
        }
        if pos + 8 > file_len {
            hit_box_cap = false;
            break;
        }
        if file.seek(SeekFrom::Start(pos)).is_err() {
            return Some(ProbeStatus::Unknown);
        }
        let mut box_hdr = [0u8; 8];
        if let Err(error) = file.read_exact(&mut box_hdr) {
            return Some(classify_io_read(&error, "Truncated JP2 box"));
        }
        let lbox = u32::from_be_bytes([box_hdr[0], box_hdr[1], box_hdr[2], box_hdr[3]]);
        let tbox = &box_hdr[4..8];
        let (hdr_len, box_len) = match lbox {
            0 => (8u64, file_len - pos),
            1 => {
                let mut xl = [0u8; 8];
                if let Err(error) = file.read_exact(&mut xl) {
                    return Some(classify_io_read(&error, "Truncated JP2 extended box"));
                }
                let len = u64::from_be_bytes(xl);
                if len < 16 || pos.checked_add(len).is_none_or(|end| end > file_len) {
                    return Some(ProbeStatus::Invalid(Error::new(
                        "invalid",
                        "Invalid JP2 box length",
                    )));
                }
                (16u64, len)
            }
            n if n >= 8 => {
                let len = u64::from(n);
                if pos.checked_add(len).is_none_or(|end| end > file_len) {
                    return Some(ProbeStatus::Invalid(Error::new(
                        "invalid",
                        "Invalid JP2 box length",
                    )));
                }
                (8u64, len)
            }
            _ => {
                return Some(ProbeStatus::Invalid(Error::new(
                    "invalid",
                    "Invalid JP2 box length",
                )));
            }
        };
        let payload_start = pos + hdr_len;
        let box_end = pos + box_len;
        if tbox == b"jp2h" {
            let mut sub = payload_start;
            let mut hit_sub_cap = true;
            for _ in 0..64 {
                if stop.stopped() {
                    return None;
                }
                if sub + 8 > box_end {
                    hit_sub_cap = false;
                    break;
                }
                if file.seek(SeekFrom::Start(sub)).is_err() {
                    return Some(ProbeStatus::Unknown);
                }
                let mut sh = [0u8; 8];
                if let Err(error) = file.read_exact(&mut sh) {
                    return Some(classify_io_read(&error, "Truncated jp2h sub-box"));
                }
                let sl = u32::from_be_bytes([sh[0], sh[1], sh[2], sh[3]]);
                let st = &sh[4..8];
                let (shdr_len, slen) = match sl {
                    0 => (8u64, box_end - sub),
                    1 => {
                        let mut xl = [0u8; 8];
                        if let Err(error) = file.read_exact(&mut xl) {
                            return Some(classify_io_read(
                                &error,
                                "Truncated jp2h extended sub-box",
                            ));
                        }
                        let len = u64::from_be_bytes(xl);
                        if len < 16 || sub.checked_add(len).is_none_or(|end| end > box_end) {
                            return Some(ProbeStatus::Invalid(Error::new(
                                "invalid",
                                "Invalid jp2h sub-box length",
                            )));
                        }
                        (16u64, len)
                    }
                    n if n >= 8 && sub.checked_add(u64::from(n)).is_some_and(|e| e <= box_end) => {
                        (8u64, u64::from(n))
                    }
                    _ => {
                        return Some(ProbeStatus::Invalid(Error::new(
                            "invalid",
                            "Invalid jp2h sub-box length",
                        )));
                    }
                };
                if st == b"ihdr" {
                    if slen < shdr_len + 14 {
                        return Some(ProbeStatus::Invalid(Error::new(
                            "invalid",
                            "Truncated JP2 ihdr box",
                        )));
                    }
                    let mut ihdr = [0u8; 14];
                    if let Err(error) = file.read_exact(&mut ihdr) {
                        return Some(classify_io_read(&error, "Truncated JP2 ihdr payload"));
                    }
                    let height = u32::from_be_bytes([ihdr[0], ihdr[1], ihdr[2], ihdr[3]]);
                    let width = u32::from_be_bytes([ihdr[4], ihdr[5], ihdr[6], ihdr[7]]);
                    let components = u16::from_be_bytes([ihdr[8], ihdr[9]]);
                    if components == 0 || width == 0 || height == 0 {
                        return Some(ProbeStatus::Invalid(Error::new(
                            "invalid",
                            "Invalid JP2 image dimensions",
                        )));
                    }
                    return Some(ProbeStatus::Pages(1));
                }
                sub += slen;
            }
            return Some(if hit_sub_cap {
                ProbeStatus::Unknown
            } else {
                ProbeStatus::Invalid(Error::new("invalid", "Missing JP2 image header box"))
            });
        }
        pos = box_end;
    }
    Some(if hit_box_cap {
        ProbeStatus::Unknown
    } else {
        ProbeStatus::Invalid(Error::new("invalid", "Missing JP2 header"))
    })
}

struct ProbeRequest {
    generation: u64,
    row_id: u64,
    path: PathBuf,
    stop: Stop,
    reply: futures::channel::mpsc::UnboundedSender<ProbeDelivery>,
}

#[derive(Default)]
struct ProbeLaneState {
    admit_queue: VecDeque<ProbeRequest>,
    queue: VecDeque<ProbeRequest>,
    current: Option<(u64, u64, Stop, Stop)>,
    reads: usize,
    worker_started: bool,
}

type AdmitRunner = dyn Fn(&Path) -> InputAdmission + Send + Sync;
type ProbeRunner = dyn Fn(&Path, &Stop) -> Option<ProbeOutcome> + Send + Sync;

/// One extra reader can replace a timed-out OS call. Further rows stay unknown
/// while both readers are blocked.
const READ_LIMIT: usize = 2;
const READ_TIMEOUT: Duration = Duration::from_secs(3);
/// The one serial queue shared by all Combine pages.
pub struct ProbeLane {
    state: Mutex<ProbeLaneState>,
    admitter: Option<Arc<AdmitRunner>>,
    runner: Arc<ProbeRunner>,
}

impl ProbeLane {
    fn new(admitter: Option<Arc<AdmitRunner>>, runner: Arc<ProbeRunner>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(ProbeLaneState::default()),
            admitter,
            runner,
        })
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(
        runner: impl Fn(&Path, &Stop) -> Option<ProbeOutcome> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Self::new(None, Arc::new(runner))
    }

    #[cfg(test)]
    pub(crate) fn new_for_test_with_admitter(
        admitter: impl Fn(&Path) -> InputAdmission + Send + Sync + 'static,
        runner: impl Fn(&Path, &Stop) -> Option<ProbeOutcome> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Self::new(Some(Arc::new(admitter)), Arc::new(runner))
    }

    /// Queues one row for inspection on the shared background worker and returns its `Stop` handle.
    #[cfg(test)]
    pub fn enqueue(
        self: &Arc<Self>,
        generation: u64,
        row_id: u64,
        path: PathBuf,
        reply: futures::channel::mpsc::UnboundedSender<ProbeDelivery>,
    ) -> Stop {
        self.enqueue_batch(generation, [(row_id, path)], reply)
            .into_iter()
            .next()
            .expect("one row queued")
            .1
    }

    /// Queues a batch of rows atomically before starting the background worker so every row's
    /// admission runs before any optional page count begins.
    pub fn enqueue_batch(
        self: &Arc<Self>,
        generation: u64,
        items: impl IntoIterator<Item = (u64, PathBuf)>,
        reply: futures::channel::mpsc::UnboundedSender<ProbeDelivery>,
    ) -> Vec<(u64, Stop)> {
        let mut stops = Vec::new();
        let spawn_worker = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            for (row_id, path) in items {
                let stop = Stop::default();
                let request = ProbeRequest {
                    generation,
                    row_id,
                    path,
                    stop: stop.clone(),
                    reply: reply.clone(),
                };
                if self.admitter.is_some() {
                    state.admit_queue.push_back(request);
                } else {
                    state.queue.push_back(request);
                }
                stops.push((row_id, stop));
            }
            if stops.is_empty() || state.worker_started {
                false
            } else {
                state.worker_started = true;
                true
            }
        };
        if spawn_worker {
            let lane = Arc::clone(self);
            let spawned = std::thread::Builder::new()
                .name("evb-combine-probe".into())
                .spawn(move || lane.run_loop());
            if spawned.is_err() {
                let pending: Vec<ProbeRequest> = {
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    let state = &mut *guard;
                    state.worker_started = false;
                    state
                        .admit_queue
                        .drain(..)
                        .chain(state.queue.drain(..))
                        .collect()
                };
                for req in pending {
                    if !req.stop.stopped() {
                        let _ = req.reply.unbounded_send(ProbeDelivery {
                            generation: req.generation,
                            row_id: req.row_id,
                            stop: req.stop,
                            outcome: ProbeOutcome {
                                size: None,
                                status: ProbeStatus::Unknown,
                            },
                        });
                    }
                }
                return stops;
            }
        }
        stops
    }

    /// Discard queued work and signal the active reader outside the queue lock.
    pub fn cancel(&self, generation: u64, row: Option<u64>) {
        let matches = |page, id| page == generation && row.is_none_or(|wanted| id == wanted);
        let active = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state
                .admit_queue
                .retain(|req| !matches(req.generation, req.row_id));
            state
                .queue
                .retain(|req| !matches(req.generation, req.row_id));
            state
                .current
                .as_ref()
                .and_then(|(page, id, row_stop, read_stop)| {
                    matches(*page, *id).then(|| (row_stop.clone(), read_stop.clone()))
                })
        };
        if let Some((row_stop, read_stop)) = active {
            row_stop.stop();
            read_stop.stop();
        }
    }

    fn read_admit(
        self: &Arc<Self>,
        admitter: &Arc<AdmitRunner>,
        path: PathBuf,
        stop: &Stop,
    ) -> Option<InputAdmission> {
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.reads >= READ_LIMIT {
                return None;
            }
            state.reads += 1;
        }
        struct Permit(Arc<ProbeLane>);
        impl Drop for Permit {
            fn drop(&mut self) {
                self.0.state.lock().unwrap_or_else(|e| e.into_inner()).reads -= 1;
            }
        }
        let permit = Permit(self.clone());
        let admitter = Arc::clone(admitter);
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("evb-combine-admit".into())
            .spawn(move || {
                let admission = admitter(&path);
                drop(permit);
                let _ = tx.send(admission);
            });
        if worker.is_err() {
            return None;
        }
        match rx.recv_timeout(READ_TIMEOUT) {
            Ok(admission) => Some(admission),
            Err(_) => {
                stop.stop();
                None
            }
        }
    }

    fn read(self: &Arc<Self>, path: PathBuf, stop: &Stop) -> ProbeOutcome {
        let unknown = ProbeOutcome {
            size: None,
            status: ProbeStatus::Unknown,
        };
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.reads >= READ_LIMIT {
                return unknown;
            }
            state.reads += 1;
        }
        // A blocked kernel call cannot be interrupted by Stop. Keep it charged
        // until the thread returns, even if its result is no longer wanted.
        struct Permit(Arc<ProbeLane>);
        impl Drop for Permit {
            fn drop(&mut self) {
                self.0.state.lock().unwrap_or_else(|e| e.into_inner()).reads -= 1;
            }
        }
        let permit = Permit(self.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        let token = stop.clone();
        let worker = std::thread::Builder::new()
            .name("evb-combine-read".into())
            .spawn(move || {
                let outcome = (permit.0.runner)(&path, &token);
                drop(permit);
                let _ = tx.send(outcome);
            });
        if worker.is_err() {
            return unknown;
        }
        match rx.recv_timeout(READ_TIMEOUT) {
            Ok(Some(outcome)) => outcome,
            _ => {
                stop.stop();
                unknown
            }
        }
    }

    fn run_loop(self: Arc<Self>) {
        enum NextProbe {
            Admit(ProbeRequest),
            Count(ProbeRequest),
        }
        loop {
            let read_stop = Stop::default();
            let next = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let next = if let Some(req) = state.admit_queue.pop_front() {
                    NextProbe::Admit(req)
                } else if let Some(req) = state.queue.pop_front() {
                    NextProbe::Count(req)
                } else {
                    state.worker_started = false;
                    return;
                };
                let req = match &next {
                    NextProbe::Admit(req) | NextProbe::Count(req) => req,
                };
                state.current = Some((
                    req.generation,
                    req.row_id,
                    req.stop.clone(),
                    read_stop.clone(),
                ));
                next
            };
            match next {
                NextProbe::Admit(req) => {
                    let admitted = self.admitter.as_ref().and_then(|admitter| {
                        self.read_admit(admitter, req.path.clone(), &read_stop)
                    });
                    let delivery = {
                        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        state.current = None;
                        if req.stop.stopped() {
                            None
                        } else {
                            match admitted {
                                Some(InputAdmission::Refused) => Some((
                                    req.reply,
                                    ProbeDelivery {
                                        generation: req.generation,
                                        row_id: req.row_id,
                                        stop: req.stop,
                                        outcome: ProbeOutcome {
                                            size: None,
                                            status: ProbeStatus::Unavailable,
                                        },
                                    },
                                )),
                                Some(InputAdmission::Admitted(size)) => {
                                    let reply = req.reply.clone();
                                    let delivery = ProbeDelivery {
                                        generation: req.generation,
                                        row_id: req.row_id,
                                        stop: req.stop.clone(),
                                        outcome: ProbeOutcome {
                                            size: Some(size),
                                            status: ProbeStatus::Admitted,
                                        },
                                    };
                                    state.queue.push_back(req);
                                    Some((reply, delivery))
                                }
                                Some(InputAdmission::Unknown) => {
                                    state.queue.push_back(req);
                                    None
                                }
                                None => Some((
                                    req.reply,
                                    ProbeDelivery {
                                        generation: req.generation,
                                        row_id: req.row_id,
                                        stop: req.stop,
                                        outcome: ProbeOutcome {
                                            size: None,
                                            status: ProbeStatus::Unknown,
                                        },
                                    },
                                )),
                            }
                        }
                    };
                    if let Some((reply, delivery)) = delivery {
                        let _ = reply.unbounded_send(delivery);
                    }
                }
                NextProbe::Count(req) => {
                    let outcome = self.read(req.path, &read_stop);
                    self.state.lock().unwrap_or_else(|e| e.into_inner()).current = None;
                    if req.stop.stopped() {
                        continue;
                    }
                    let _ = req.reply.unbounded_send(ProbeDelivery {
                        generation: req.generation,
                        row_id: req.row_id,
                        stop: req.stop,
                        outcome,
                    });
                }
            }
        }
    }
}

/// One serial queue across every tab and window.
pub fn probe_lane() -> &'static Arc<ProbeLane> {
    static LANE: OnceLock<Arc<ProbeLane>> = OnceLock::new();
    LANE.get_or_init(|| ProbeLane::new(Some(Arc::new(admit_input)), Arc::new(probe_file)))
}

/// A file Combine takes.
pub fn combinable(path: &Path) -> bool {
    format(path).is_some()
}

/// An image file, which opens as a new PDF of its pages.
pub fn is_image(path: &Path) -> bool {
    ending(path).is_some_and(image_format)
}

pub(crate) fn image_format(format: &str) -> bool {
    !matches!(format, "pdf" | "djvu" | "djv")
}

/// `buildCombinedPdfOutputPath`: where Save proposes to write the result. One input keeps its stem;
/// several are `combined-<ms>.pdf` beside the first.
pub fn combined_name(inputs: &[PathBuf]) -> PathBuf {
    let Some(first) = inputs.first() else {
        return PathBuf::from("combined.pdf");
    };
    let dir = first.parent().map(Path::to_owned).unwrap_or_default();
    if inputs.len() == 1 {
        // In "Invoice 12.2024" the year is no ending.
        let stem = match ending(first) {
            Some(_) => first.file_stem(),
            None => first.file_name(),
        };
        let stem = stem.unwrap_or_default().to_string_lossy();
        return dir.join(format!("{stem}.pdf"));
    }
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    dir.join(format!("combined-{ms}.pdf"))
}

/// A conversion makes one decision per input. In particular, an unfamiliar name
/// must not be reopened just to decide which suffix to send to the engine.
fn input_formats(inputs: &[PathBuf]) -> Result<Vec<&'static str>, Option<Error>> {
    inputs
        .iter()
        .map(|input| {
            format(input).ok_or_else(|| Some(Error::new("invalid-request", "Unsupported input")))
        })
        .collect()
}

fn job(inputs: &[PathBuf], formats: &[&str], match_widths: bool) -> serde_json::Value {
    let names: Vec<String> = inputs
        .iter()
        .zip(formats)
        .map(|(path, &format)| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            // The engine goes by the plain ending of a name, so it gets one.
            if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case(format))
            {
                name.into_owned()
            } else {
                format!("{name}.{format}")
            }
        })
        .collect();
    let mut options = json!({"names": names, "reportSourceText": true});
    if match_widths {
        options["imagePageWidthPoints"] = json!(MATCHED_IMAGE_PAGE_WIDTH_POINTS);
    }
    json!({"kind": "images-to-pdf", "options": options})
}

/// The result must reopen with the pages the engine reports.
fn checked(
    output: &Path,
    report: &serde_json::Value,
    stopped: &dyn Fn() -> bool,
) -> Result<u64, Error> {
    let reported = report["pageCount"].as_u64();
    let read = engine::read_page_sizes_cancellable(output, stopped)?
        .pages
        .len() as u64;
    if read == 0 || reported != Some(read) {
        return Err(Error::new(
            "protocol",
            "The combined PDF did not reopen as reported",
        ));
    }
    Ok(read)
}

/// An indirect DjVu input is a document of several files: the engine converts it with its components
/// first (`createPdfFileFromInputPaths`), with `convert`. Other inputs stay as they are. Returns the
/// inputs to combine and what keeps the converted ones; `None` once `stopped`.
fn expand_indirect<T>(
    inputs: &[PathBuf],
    formats: &mut [&'static str],
    stopped: &dyn Fn() -> bool,
    convert: &mut dyn FnMut(Vec<PathBuf>, serde_json::Value) -> Result<(PathBuf, T), Option<Error>>,
) -> Result<(Vec<PathBuf>, Vec<T>), Option<Error>> {
    let mut effective = Vec::with_capacity(inputs.len());
    let mut kept = Vec::new();
    for (input, format) in inputs.iter().zip(formats) {
        if stopped() {
            return Err(None);
        }
        let grants = if matches!(*format, "djvu" | "djv") {
            let revision = engine::file_revision(input)
                .map_err(|e| classify_input_error(e, std::slice::from_ref(input)))?;
            crate::djvu::components(input, revision, stopped).map_err(|error| {
                error.map(|e| classify_input_error(e, std::slice::from_ref(input)))
            })?
        } else {
            Vec::new()
        };
        if grants.is_empty() {
            effective.push(input.clone());
            continue;
        }
        let ids: Vec<&str> = grants.iter().map(|grant| grant.name.as_str()).collect();
        let job =
            json!({"kind": "djvu-to-pdf", "options": {"components": ids, "resumable": false}});
        let files: Vec<PathBuf> = std::iter::once(input.clone())
            .chain(grants.iter().map(|grant| grant.path.clone()))
            .collect();
        let files_for_error = files.clone();
        let (pdf, holder) = convert(files, job)
            .map_err(|error| error.map(|e| classify_input_error(e, &files_for_error)))?;
        // The engine tells a PDF input by its name.
        let named = pdf.with_extension("pdf");
        std::fs::rename(&pdf, &named).map_err(|error| Some(super::scratch_error(error)))?;
        *format = "pdf";
        effective.push(named);
        kept.push(holder);
    }
    Ok((effective, kept))
}

fn no_pdf() -> Error {
    Error::new("protocol", "No PDF was produced")
}

const INPUT_FAILURE_PREFIX: &str = "EVB_COMBINE_INPUT\n";

#[derive(serde::Deserialize, serde::Serialize)]
pub(crate) struct InputFailure {
    pub input: usize,
    pub name: String,
    pub page: Option<u32>,
    pub detail: String,
}

pub(crate) fn input_failure(error: &Error) -> Option<InputFailure> {
    let found: InputFailure =
        serde_json::from_str(error.message.strip_prefix(INPUT_FAILURE_PREFIX)?).ok()?;
    (!found.name.is_empty() && found.page != Some(0)).then_some(found)
}

pub(super) fn classify_input_error(mut error: Error, inputs: &[PathBuf]) -> Error {
    // Already classified by conversion. The message can now be a filename.
    if matches!(error.code.as_str(), "online-only" | "online-only-part") {
        return error;
    }
    // Progress describes completed work. Only the engine's source index
    // identifies a failed input. Never scan its name or detail for OS error numbers.
    let mut failure = input_failure(&error);
    let inputs = if let Some(found) = &mut failure {
        let Some(source) = inputs.get(found.input) else {
            return Error::new("protocol", "Invalid combine failure source");
        };
        found.name = source
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        error.message = std::mem::take(&mut found.detail);
        std::slice::from_ref(source)
    } else {
        inputs
    };
    // A full disk can be the output or scratch volume even during a read.
    if matches!(
        error.code.as_str(),
        "disk-full" | "app-disk-full" | "temporary-disk-full"
    ) {
        return error;
    }
    if inputs.iter().any(|input| {
        crate::application::online::is_online_only_engine_error(input, &error.code, &error.message)
    }) {
        // An indirect conversion reads the index and all its parts.
        let [input] = inputs else {
            return Error {
                code: "online-only-part".into(),
                ..error
            };
        };
        if failure.is_none() {
            return Error::new(
                "online-only",
                input.file_name().unwrap_or_default().to_string_lossy(),
            );
        }
        error.code = "online-only".into();
    }
    if let Some(mut found) = failure {
        found.detail = error.message;
        let Ok(encoded) = serde_json::to_string(&found) else {
            return Error::new("protocol", "Invalid combine failure detail");
        };
        error.message = format!("{INPUT_FAILURE_PREFIX}{encoded}");
    }
    error
}

pub struct Combined {
    pub output: jobs::Output,
    pub pages: u64,
    pub losses: Vec<FileLoss>,
}

/// What the PDF does not hold in full of one input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileLoss {
    pub file: String,
    pub lost: Lost,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Lost {
    /// The text of these pages of a DjVu, by its own page numbers.
    Text(Vec<u32>),
    /// Attached files: the list of them is damaged.
    Attachments,
    Calculation,
    Formatting,
    Validation,
    Submit,
    Reset,
    Button,
    Signature,
    Xfa,
    Script,
    Visibility,
    Keystroke,
    Import,
}

/// Shared by Combine and the final Insert step, whose input numbers refer
/// to the current document and the PDF being inserted.
pub(super) fn pdf_losses(report: &serde_json::Value) -> impl Iterator<Item = (usize, Lost)> + '_ {
    let index = |value: &serde_json::Value| usize::try_from(value.as_u64()?).ok();
    let actions = report["disabledActions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(move |entry| {
            let lost = match entry["action"].as_str()? {
                "calculation" => Lost::Calculation,
                "formatting" => Lost::Formatting,
                "validation" => Lost::Validation,
                "submit" => Lost::Submit,
                "reset" => Lost::Reset,
                "button" => Lost::Button,
                "signature" => Lost::Signature,
                "xfa" => Lost::Xfa,
                "script" => Lost::Script,
                "visibility" => Lost::Visibility,
                "keystroke" => Lost::Keystroke,
                "import" => Lost::Import,
                _ => return None,
            };
            Some((index(&entry["input"])?, lost))
        });
    let damaged = report["damagedAttachments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(move |at| Some((index(at)?, Lost::Attachments)));
    actions.chain(damaged)
}

/// The files that lost something, in the order of `inputs`: the DjVu documents of several files, which
/// were converted before (`converted`), and those the engine's `report` names by their place.
fn losses(
    inputs: &[PathBuf],
    converted: Vec<(PathBuf, Vec<u32>)>,
    report: &serde_json::Value,
) -> Vec<FileLoss> {
    // A file given twice has the place of the first.
    let place = |path: &PathBuf| inputs.iter().position(|input| input == path);
    let input = |at: &serde_json::Value| {
        let at = usize::try_from(at.as_u64()?).ok()?;
        inputs.get(at).and_then(place)
    };
    let mut found: Vec<(usize, Lost)> = converted
        .into_iter()
        .filter_map(|(path, pages)| Some((place(&path)?, Lost::Text(pages))))
        .collect();
    for lost in report["sourceTextLost"].as_array().into_iter().flatten() {
        if let Some(input) = input(&lost["input"]) {
            found.push((input, Lost::Text(lost_pages(&lost["pages"]))));
        }
    }
    found.retain(|(_, lost)| *lost != Lost::Text(Vec::new()));
    found.extend(pdf_losses(report).filter_map(|(at, lost)| Some((place(inputs.get(at)?)?, lost))));
    found.sort();
    found.dedup();
    found
        .into_iter()
        .filter_map(|(input, lost)| {
            Some(FileLoss {
                file: file_name(inputs.get(input)?)?,
                lost,
            })
        })
        .collect()
}

pub(super) fn file_name(path: &Path) -> Option<String> {
    Some(path.file_name()?.to_string_lossy().into_owned())
}

fn lost_pages(pages: &serde_json::Value) -> Vec<u32> {
    serde_json::from_value(pages.clone()).unwrap_or_default()
}

/// Combine: `inputs` into one PDF through the job supervisor, which `stop` cancels at any point.
/// `None` when it was stopped. An attributed input error names the source and TIFF frame, and
/// nothing is made; every input stays as it was.
pub fn combine(
    supervisor: &Supervisor,
    owner: OwnerId,
    inputs: &[PathBuf],
    match_widths: bool,
    stop: &Stop,
    progress: &mut dyn FnMut(Progress),
) -> Result<Combined, Option<Error>> {
    if stop.stopped() {
        return Err(None);
    }
    if inputs.is_empty() {
        return Err(Some(Error::new("invalid-request", "Unsupported input")));
    }
    let mut formats = input_formats(inputs)?;
    // Each conversion is a job of its own, which `stop` kills and whose output the next start
    // removes if this process dies.
    let mut converted_lost = Vec::new();
    let (effective, _converted) = expand_indirect(
        inputs,
        &mut formats,
        &|| stop.stopped(),
        &mut |files, job| {
            let source = files[0].clone();
            let spec = Spec {
                owner,
                job,
                inputs: files,
                resumable: false,
            };
            let (output, report) = supervisor.run(spec, stop, &mut |_, _| {})?;
            converted_lost.push((source, lost_pages(&report["sourceTextLostPages"])));
            let output = output.ok_or_else(no_pdf)?;
            Ok((output.path.clone(), output))
        },
    )?;
    if stop.stopped() {
        return Err(None);
    }
    let job = job(&effective, &formats, match_widths);
    let spec = Spec {
        owner,
        job,
        inputs: effective,
        resumable: false,
    };
    let mut place = Counter::new(inputs.len());
    let (output, report) = supervisor
        .run_user_with_progress(spec, jobs::UserJobKind::Combine, stop, &mut |event| {
            progress(place.engine(&event, Instant::now()))
        })
        .map_err(|error| error.map(|error| classify_input_error(error, inputs)))?;
    let output = output.ok_or_else(no_pdf)?;
    progress(place.opening());
    let pages = checked(&output.path, &report, &|| stop.stopped())
        .map_err(|error| (!stop.stopped()).then_some(error))?;
    Ok(Combined {
        output,
        pages,
        losses: losses(inputs, converted_lost, &report),
    })
}

#[cfg(test)]
pub fn one_pdf(sources: &[PathBuf]) -> Result<(Option<Scratch>, PathBuf, Vec<FileLoss>), Error> {
    one_pdf_reporting(sources, &Stop::default(), &mut |_| {})
        .map_err(|error| error.unwrap_or_else(no_pdf))
}

/// `sources` as one PDF, for an insertion or an image opened as a document: a single PDF as it is,
/// anything else converted first into scratch that lives as long as the returned holder. On a worker.
/// `None` when `stop` ended it, within a moment and leaving nothing.
pub fn one_pdf_reporting(
    sources: &[PathBuf],
    stop: &Stop,
    progress: &mut dyn FnMut(Progress),
) -> Result<(Option<Scratch>, PathBuf, Vec<FileLoss>), Option<Error>> {
    let stopped = || stop.stopped();
    let ended = |error: Error| (!stop.stopped()).then_some(error);
    if stopped() {
        return Err(None);
    }
    let mut formats = input_formats(sources)?;
    match sources {
        [] => Err(Some(Error::new("invalid-request", "Nothing to insert"))),
        [only] if formats[0] == "pdf" => Ok((None, only.clone(), Vec::new())),
        _ => {
            let mut converted_lost = Vec::new();
            let (effective, _converted) =
                expand_indirect(sources, &mut formats, &stopped, &mut |files, job| {
                    let source = files[0].clone();
                    let scratch = Scratch::create().map_err(|e| Some(super::scratch_error(e)))?;
                    let files: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
                    let result =
                        engine::run_cancellable(&files, &scratch, job, &stopped, |_, _| {})
                            .map_err(ended)?;
                    let pages = lost_pages(&result.report["sourceTextLostPages"]);
                    converted_lost.push((source, pages));
                    let output = result.output.ok_or_else(no_pdf)?;
                    Ok((output, scratch))
                })?;
            let scratch = Scratch::create().map_err(|e| Some(super::scratch_error(e)))?;
            let mut place = Counter::new(sources.len());
            let result = engine::run_reporting(
                &effective.iter().map(PathBuf::as_path).collect::<Vec<_>>(),
                &scratch,
                job(&effective, &formats, false),
                &stopped,
                |event| progress(place.engine(&event, Instant::now())),
            )
            .map_err(|error| (!stop.stopped()).then(|| classify_input_error(error, sources)))?;
            progress(place.opening());
            let output = result.output.ok_or_else(no_pdf)?;
            checked(&output, &result.report, &stopped).map_err(ended)?;
            let lost = losses(sources, converted_lost, &result.report);
            Ok((Some(scratch), output, lost))
        }
    }
}

impl PilotEdit {
    /// A new unsaved document of `bytes` in `store`, which Save offers to write as `name`.
    pub fn generated_in(
        store: &Store,
        name: PathBuf,
        bytes: &Path,
        id: Option<String>,
    ) -> Result<PilotEdit, Error> {
        let file = name
            .file_name()
            .map(|file| file.to_string_lossy().into_owned())
            .ok_or_else(|| Error::new("name", "The document has no file name"))?;
        let directory =
            DocumentDirectory::generated(store, &file, id, bytes).map_err(store_error)?;
        let mut edits = PilotEdit::with_opened(name, Some(store.clone()), None);
        edits.unpublished = directory.snapshot().needs_publication();
        *edits.document.directory.lock().unwrap() = Some(directory);
        Ok(edits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_pdf_conversion_requests_source_text_report_and_keeps_pdf_passthrough() {
        let request = job(&[PathBuf::from("book.djvu")], &["djvu"], false);
        assert_eq!(
            request["options"]["reportSourceText"],
            json!(true),
            "insert conversion job must ask the engine to report DjVu source-text loss"
        );
        let single_pdf = PathBuf::from("/tmp/passthrough.pdf");
        let (scratch, path, lost) = one_pdf(std::slice::from_ref(&single_pdf)).unwrap();
        assert!(scratch.is_none());
        assert_eq!(path, single_pdf);
        assert!(lost.is_empty());
    }

    #[test]
    fn the_engine_gets_a_name_with_the_ending_the_window_read() {
        let dir = tempfile::tempdir().unwrap();
        let unnamed = dir.path().join("Invoice 12.2024");
        std::fs::write(&unnamed, b"\xff\xd8\xff\xe0").unwrap();
        let inputs = ["scan.tiff ", "Photo.PNG", "book.djvu\"", "a.pdf"].map(PathBuf::from);
        let names = |inputs: &[PathBuf]| {
            job(inputs, &input_formats(inputs).unwrap(), false)["options"]["names"].take()
        };
        assert_eq!(
            names(&inputs),
            json!(["scan.tiff .tiff", "Photo.PNG", "book.djvu\".djvu", "a.pdf"])
        );
        assert_eq!(
            names(std::slice::from_ref(&unnamed)),
            json!(["Invoice 12.2024.jpg"])
        );
        let paths = std::slice::from_ref(&unnamed);
        let formats = input_formats(paths).unwrap();
        std::fs::remove_file(&unnamed).unwrap();
        assert_eq!(
            job(paths, &formats, false)["options"]["names"],
            json!(["Invoice 12.2024.jpg"])
        );
        // Save proposes the whole name; only an ending the app knows gives way.
        assert_eq!(
            combined_name(std::slice::from_ref(&unnamed)),
            dir.path().join("Invoice 12.2024.pdf")
        );
        assert_eq!(combined_name(&inputs[..1]), PathBuf::from("scan.pdf"));
    }

    #[test]
    fn a_loss_names_each_file_once_in_the_order_given() {
        let inputs = [
            "a/several.djvu",
            "a/photo.png",
            "b/one.djvu",
            "b/one.djvu",
            "c/a.pdf",
        ];
        let inputs = inputs.map(PathBuf::from);
        let report = json!({"sourceTextLost": [
            {"input": 2, "pages": [3, 4]},
            {"input": 3, "pages": [3, 4]},
        ], "damagedAttachments": [4, 9]});
        let converted = vec![(inputs[0].clone(), vec![12])];
        let lost = |file: &str, lost: Lost| FileLoss {
            file: file.into(),
            lost,
        };
        assert_eq!(
            losses(&inputs, converted, &report),
            [
                lost("several.djvu", Lost::Text(vec![12])),
                lost("one.djvu", Lost::Text(vec![3, 4])),
                lost("a.pdf", Lost::Attachments),
            ]
        );
        let kept = vec![(inputs[0].clone(), Vec::new())];
        assert!(losses(&inputs, kept, &json!({"pageCount": 4})).is_empty());
    }

    #[test]
    fn probe_file_counts_images_streamed_large_tiffs_and_reports_unreadable_inputs() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let stop = Stop::default();

        // Valid PNG and JPEG count as 1 page with file size populated off the UI thread.
        let png = dir.path().join("photo.png");
        let jpg = dir.path().join("scan.jpg");
        image::RgbImage::from_pixel(12, 8, image::Rgb([10, 20, 30]))
            .save(&png)
            .unwrap();
        image::RgbImage::from_pixel(16, 10, image::Rgb([40, 50, 60]))
            .save(&jpg)
            .unwrap();
        let png_out = probe_file_with(None, &png, &stop).unwrap();
        assert_eq!(png_out.status, ProbeStatus::Pages(1));
        assert!(png_out.size.unwrap() > 0);
        assert_eq!(
            probe_file_with(None, &jpg, &stop).unwrap().status,
            ProbeStatus::Pages(1)
        );

        // Build a 3-page classic TIFF helper; also test a sparse >512 MiB TIFF book.
        let build_tiff = |pages: u32| {
            let mut out = Vec::new();
            out.extend_from_slice(b"II");
            out.extend_from_slice(&42u16.to_le_bytes());
            out.extend_from_slice(&8u32.to_le_bytes());
            let push_entry = |buf: &mut Vec<u8>, tag: u16, ty: u16, count: u32, val: u32| {
                buf.extend_from_slice(&tag.to_le_bytes());
                buf.extend_from_slice(&ty.to_le_bytes());
                buf.extend_from_slice(&count.to_le_bytes());
                buf.extend_from_slice(&val.to_le_bytes());
            };
            for page in 0..pages {
                let ifd_start = 8 + page * 118;
                let data_offset = ifd_start + 102;
                let next_ifd = if page + 1 < pages { ifd_start + 118 } else { 0 };
                out.extend_from_slice(&8u16.to_le_bytes());
                push_entry(&mut out, 256, 4, 1, 4);
                push_entry(&mut out, 257, 4, 1, 4);
                push_entry(&mut out, 258, 3, 1, 8);
                push_entry(&mut out, 259, 3, 1, 1);
                push_entry(&mut out, 262, 3, 1, 1);
                push_entry(&mut out, 273, 4, 1, data_offset);
                push_entry(&mut out, 278, 4, 1, 4);
                push_entry(&mut out, 279, 4, 1, 16);
                out.extend_from_slice(&next_ifd.to_le_bytes());
                out.extend_from_slice(&[page as u8 * 40; 16]);
            }
            out
        };

        let tif = dir.path().join("multi.tif");
        std::fs::write(&tif, build_tiff(3)).unwrap();
        assert_eq!(
            probe_file_with(None, &tif, &stop).unwrap().status,
            ProbeStatus::Pages(3)
        );

        // Streamed >512 MiB multi-page TIFF book (600 MiB sparse file) is counted, NEVER refused!
        let huge_tif = dir.path().join("book-600mib.tif");
        {
            let mut file = File::create(&huge_tif).unwrap();
            file.write_all(&build_tiff(3)).unwrap();
            file.set_len(600 * 1024 * 1024).unwrap();
        }
        let huge_out = probe_file_with(None, &huge_tif, &stop).unwrap();
        assert_eq!(huge_out.size, Some(600 * 1024 * 1024));
        assert_eq!(huge_out.status, ProbeStatus::Pages(3));

        // Valid JP2 (including very large dimensions) counts as 1 page and never hard-refuses.
        let jp2 = dir.path().join("valid.jp2");
        let mut jp2_bytes = vec![
            0x00, 0x00, 0x00, 0x0C, b'j', b'P', b' ', b' ', 0x0D, 0x0A, 0x87, 0x0A,
        ];
        jp2_bytes.extend_from_slice(&30u32.to_be_bytes());
        jp2_bytes.extend_from_slice(b"jp2h");
        jp2_bytes.extend_from_slice(&22u32.to_be_bytes());
        jp2_bytes.extend_from_slice(b"ihdr");
        jp2_bytes.extend_from_slice(&200u32.to_be_bytes());
        jp2_bytes.extend_from_slice(&100u32.to_be_bytes());
        jp2_bytes.extend_from_slice(&3u16.to_be_bytes());
        jp2_bytes.extend_from_slice(&[7, 7, 0, 0]);
        std::fs::write(&jp2, &jp2_bytes).unwrap();
        assert_eq!(
            probe_file_with(None, &jp2, &stop).unwrap().status,
            ProbeStatus::Pages(1)
        );

        let huge_jp2 = dir.path().join("huge.jp2");
        let mut huge = jp2_bytes.clone();
        huge[28..32].copy_from_slice(&30_000u32.to_be_bytes());
        huge[32..36].copy_from_slice(&25_000u32.to_be_bytes());
        std::fs::write(&huge_jp2, &huge).unwrap();
        assert_eq!(
            probe_file_with(None, &huge_jp2, &stop).unwrap().status,
            ProbeStatus::Pages(1)
        );

        // Corrupt PNG, corrupt TIFF, corrupt JP2, and 0-byte PDF are positively proven Invalid.
        let bad_png = dir.path().join("broken.png");
        std::fs::write(&bad_png, b"not a png at all").unwrap();
        assert!(matches!(
            probe_file_with(None, &bad_png, &stop).unwrap().status,
            ProbeStatus::Invalid(err) if err.code == "invalid"
        ));

        let bad_tif = dir.path().join("broken.tif");
        std::fs::write(&bad_tif, b"II*\0\xff\xff\xff\xff").unwrap();
        assert!(matches!(
            probe_file_with(None, &bad_tif, &stop).unwrap().status,
            ProbeStatus::Invalid(err) if err.code == "invalid"
        ));

        let bad_jp2 = dir.path().join("broken.jp2");
        std::fs::write(&bad_jp2, b"corrupt jp2 payload").unwrap();
        assert!(matches!(
            probe_file_with(None, &bad_jp2, &stop).unwrap().status,
            ProbeStatus::Invalid(err) if err.code == "invalid"
        ));

        // Raw J2K codestream is rejected by the real JP2 combine path and therefore Invalid.
        let raw_j2k = dir.path().join("raw.jp2");
        std::fs::write(&raw_j2k, [0xFF, 0x4F, 0xFF, 0x51, 0, 40, 0, 0]).unwrap();
        assert!(matches!(
            probe_file_with(None, &raw_j2k, &stop).unwrap().status,
            ProbeStatus::Invalid(err) if err.code == "invalid"
        ));

        // Valid JP2 with an extended 64-bit length (`sl == 1`) ihdr sub-box inside jp2h.
        let ext_jp2 = dir.path().join("ext.jp2");
        {
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&[
                0x00, 0x00, 0x00, 0x0C, b'j', b'P', b' ', b' ', 0x0D, 0x0A, 0x87, 0x0A,
            ]);
            // jp2h box containing one extended 30-byte ihdr sub-box (16 hdr + 14 payload).
            let jp2h_len = 8u32 + 30u32;
            bytes.extend_from_slice(&jp2h_len.to_be_bytes());
            bytes.extend_from_slice(b"jp2h");
            bytes.extend_from_slice(&1u32.to_be_bytes());
            bytes.extend_from_slice(b"ihdr");
            bytes.extend_from_slice(&30u64.to_be_bytes());
            bytes.extend_from_slice(&120u32.to_be_bytes()); // height
            bytes.extend_from_slice(&80u32.to_be_bytes()); // width
            bytes.extend_from_slice(&3u16.to_be_bytes()); // components
            bytes.extend_from_slice(&[7, 7, 0, 0]);
            std::fs::write(&ext_jp2, bytes).unwrap();
        }
        assert_eq!(
            probe_file_with(None, &ext_jp2, &stop).unwrap().status,
            ProbeStatus::Pages(1)
        );

        // Huge sparse JPEG: header-only SOF scan reads only header markers (never read_to_end).
        let huge_jpg = dir.path().join("huge.jpg");
        {
            use std::io::Write;
            let mut f = File::create(&huge_jpg).unwrap();
            let mut hdr = Vec::new();
            hdr.extend_from_slice(&[0xFF, 0xD8]); // SOI
            hdr.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x08, 0, 0, 0, 0, 0, 0]); // APP1 (len 8)
            // SOF0: len=11, precision=8, height=2000, width=1500, comps=1
            hdr.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 8]);
            hdr.extend_from_slice(&2000u16.to_be_bytes());
            hdr.extend_from_slice(&1500u16.to_be_bytes());
            hdr.extend_from_slice(&[1, 1, 0x11, 0]);
            f.write_all(&hdr).unwrap();
            f.set_len(600 * 1024 * 1024).unwrap();
        }
        let jpg_out = probe_file_with(None, &huge_jpg, &stop).unwrap();
        assert_eq!(jpg_out.size, Some(600 * 1024 * 1024));
        assert_eq!(jpg_out.status, ProbeStatus::Pages(1));

        let bad_jpg = dir.path().join("broken.jpg");
        std::fs::write(&bad_jpg, [0xFF, 0xD8, 0xFF, 0xDA]).unwrap();
        assert!(matches!(
            probe_file_with(None, &bad_jpg, &stop).unwrap().status,
            ProbeStatus::Invalid(err) if err.code == "invalid"
        ));

        let empty_pdf = dir.path().join("empty.pdf");
        std::fs::write(&empty_pdf, b"").unwrap();
        assert!(matches!(
            probe_file_with(None, &empty_pdf, &stop).unwrap().status,
            ProbeStatus::Invalid(err) if err.code == "empty-pdf"
        ));

        // A missing file is refused when the initial size check fails.
        let missing = dir.path().join("gone.png");
        let missing_out = probe_file_with(None, &missing, &stop).unwrap();
        assert_eq!(missing_out.size, None);
        assert_eq!(missing_out.status, ProbeStatus::Unavailable);

        // Missing engine for PDF probe returns Unknown (NEVER Invalid).
        let some_pdf = dir.path().join("doc.pdf");
        std::fs::write(&some_pdf, b"%PDF-1.7\n").unwrap();
        assert_eq!(
            probe_file_with(None, &some_pdf, &stop).unwrap().status,
            ProbeStatus::Unknown
        );

        // Cancellation stops immediately with None.
        let cancelled = Stop::default();
        cancelled.stop();
        assert!(probe_file_with(None, &png, &cancelled).is_none());
    }

    #[test]
    fn stuck_reads_time_out_and_do_not_create_unlimited_workers() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let started = Arc::new(AtomicUsize::new(0));
        let count = started.clone();
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = Mutex::new(held);
        let lane = ProbeLane::new_for_test(move |_, _| {
            count.fetch_add(1, Ordering::SeqCst);
            let _ = held.lock().unwrap().recv_timeout(Duration::from_secs(30));
            Some(ProbeOutcome {
                size: Some(12),
                status: ProbeStatus::Pages(1),
            })
        });
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        for row in 1..=8 {
            lane.enqueue(1, row, "offline.tif".into(), tx.clone());
        }
        drop(tx);
        use futures::StreamExt;
        for row in 1..=8 {
            let delivery = futures::executor::block_on(rx.next()).expect("missing row");
            assert_eq!(delivery.row_id, row);
            assert!(!delivery.stop.stopped());
            assert_eq!(delivery.outcome.status, ProbeStatus::Unknown);
        }
        assert_eq!(started.load(Ordering::SeqCst), 2);
        drop(release);
    }

    #[test]
    fn probe_lane_serializes_across_pages_and_remove_cancels_active_read() {
        use std::sync::{
            Barrier,
            atomic::{AtomicUsize, Ordering},
            mpsc,
        };

        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let row1_entered = Arc::new(Barrier::new(2));
        let (row1_done_tx, row1_done_rx) = mpsc::channel::<()>();
        let row1_done_tx = Mutex::new(Some(row1_done_tx));

        let active_c = Arc::clone(&active);
        let peak_c = Arc::clone(&peak);
        let entered_c = Arc::clone(&row1_entered);

        let lane = ProbeLane::new_for_test(move |path, stop| {
            let now = active_c.fetch_add(1, Ordering::SeqCst) + 1;
            peak_c.fetch_max(now, Ordering::SeqCst);
            let outcome = if path.ends_with("stalled.pdf") {
                entered_c.wait();
                // Wait until Remove triggers `stop`, then return a late Invalid result that must be dropped.
                while !stop.stopped() {
                    std::thread::yield_now();
                }
                if let Some(tx) = row1_done_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                Some(ProbeOutcome {
                    size: Some(123),
                    status: ProbeStatus::Invalid(Error::new("corrupt-xref", "late error")),
                })
            } else {
                Some(ProbeOutcome {
                    size: Some(4096),
                    status: ProbeStatus::Pages(5),
                })
            };
            active_c.fetch_sub(1, Ordering::SeqCst);
            outcome
        });

        let (tx1, mut rx1) = futures::channel::mpsc::unbounded();
        let (tx2, mut rx2) = futures::channel::mpsc::unbounded();

        // Enqueue a stalled row on page gen 1, a second row on page gen 1, and a row on page gen 2.
        let stop1 = lane.enqueue(1, 1, PathBuf::from("stalled.pdf"), tx1.clone());
        let _stop2 = lane.enqueue(1, 2, PathBuf::from("next.pdf"), tx1);
        let _stop3 = lane.enqueue(2, 1, PathBuf::from("other-tab.pdf"), tx2);

        // Wait until row 1 is actively reading.
        row1_entered.wait();

        // Removing row 1 cancels its active read, drops its late Invalid result, and unblocks the queue.
        lane.cancel(1, Some(1));
        assert!(stop1.stopped());
        row1_done_rx.recv().unwrap();

        let next_delivery = futures::executor::block_on(async {
            use futures::StreamExt;
            rx1.next().await.unwrap()
        });
        assert_eq!(next_delivery.generation, 1);
        assert_eq!(next_delivery.row_id, 2);
        assert_eq!(next_delivery.outcome.status, ProbeStatus::Pages(5));

        let other_delivery = futures::executor::block_on(async {
            use futures::StreamExt;
            rx2.next().await.unwrap()
        });
        assert_eq!(other_delivery.generation, 2);
        assert_eq!(other_delivery.row_id, 1);
        assert_eq!(other_delivery.outcome.status, ProbeStatus::Pages(5));

        assert_eq!(
            peak.load(Ordering::SeqCst),
            1,
            "at most one background Combine reader may run across all pages"
        );
    }

    #[test]
    fn admit_input_separates_nonempty_files_from_empty_missing_and_directories() {
        let dir = tempfile::tempdir().unwrap();
        let valid_pdf = dir.path().join("valid.pdf");
        let empty_tif = dir.path().join("empty.tif");
        let missing_png = dir.path().join("missing.png");
        let dir_as_pdf = dir.path().join("folder.pdf");
        let unsupported = dir.path().join("notes.txt");
        std::fs::write(&valid_pdf, b"%PDF-1.7\n").unwrap();
        std::fs::write(&empty_tif, b"").unwrap();
        std::fs::create_dir(&dir_as_pdf).unwrap();
        std::fs::write(&unsupported, b"plain text").unwrap();

        assert_eq!(admit_input(&valid_pdf), InputAdmission::Admitted(9));
        assert_eq!(admit_input(&empty_tif), InputAdmission::Refused);
        assert_eq!(admit_input(&missing_png), InputAdmission::Refused);
        assert_eq!(admit_input(&dir_as_pdf), InputAdmission::Refused);
        assert_eq!(admit_input(&unsupported), InputAdmission::Refused);
    }

    #[test]
    fn probe_lane_admits_and_rejects_empty_rows_before_slow_page_counts() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc,
        };

        let counted_rows = Arc::new(Mutex::new(Vec::<String>::new()));
        let counted_c = Arc::clone(&counted_rows);
        let (allow_admit_tx, allow_admit_rx) = mpsc::channel::<()>();
        let allow_admit_rx = Mutex::new(allow_admit_rx);
        let (allow_count_tx, allow_count_rx) = mpsc::channel::<()>();
        let allow_count_rx = Mutex::new(allow_count_rx);
        let count_calls = Arc::new(AtomicUsize::new(0));
        let count_calls_c = Arc::clone(&count_calls);

        let lane = ProbeLane::new_for_test_with_admitter(
            move |path| {
                if path.ends_with("large.pdf") {
                    let _ = allow_admit_rx.lock().unwrap().recv();
                    InputAdmission::Admitted(50_000_000)
                } else {
                    InputAdmission::Refused
                }
            },
            move |path, _| {
                count_calls_c.fetch_add(1, Ordering::SeqCst);
                counted_c
                    .lock()
                    .unwrap()
                    .push(path.file_name().unwrap().to_string_lossy().into_owned());
                let _ = allow_count_rx.lock().unwrap().recv();
                Some(ProbeOutcome {
                    size: Some(50_000_000),
                    status: ProbeStatus::Pages(120),
                })
            },
        );

        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        lane.enqueue_batch(
            1,
            [
                (1, PathBuf::from("large.pdf")),
                (2, PathBuf::from("empty.tif")),
            ],
            tx,
        );
        allow_admit_tx.send(()).unwrap();

        use futures::StreamExt;
        // Admission for BOTH rows finishes before the slow page count is released.
        let first = futures::executor::block_on(rx.next()).unwrap();
        assert_eq!(first.row_id, 1);
        assert_eq!(first.outcome.size, Some(50_000_000));
        assert_eq!(first.outcome.status, ProbeStatus::Admitted);

        let second = futures::executor::block_on(rx.next()).unwrap();
        assert_eq!(second.row_id, 2);
        assert_eq!(second.outcome.size, None);
        assert_eq!(second.outcome.status, ProbeStatus::Unavailable);

        // Now allow the optional page count for large.pdf to finish.
        allow_count_tx.send(()).unwrap();
        let third = futures::executor::block_on(rx.next()).unwrap();
        assert_eq!(third.row_id, 1);
        assert_eq!(third.outcome.size, Some(50_000_000));
        assert_eq!(third.outcome.status, ProbeStatus::Pages(120));

        assert_eq!(count_calls.load(Ordering::SeqCst), 1);
        assert_eq!(*counted_rows.lock().unwrap(), vec!["large.pdf"]);
    }

    #[test]
    fn temp_disk_full_and_engine_failures_do_not_blame_an_innocent_combine_input() {
        let inputs = [
            PathBuf::from("a/first.pdf"),
            PathBuf::from("b/innocent.pdf"),
        ];
        #[cfg(unix)]
        let enospc = std::io::Error::from_raw_os_error(28);
        #[cfg(windows)]
        let enospc = std::io::Error::from_raw_os_error(112);
        let enospc_text = enospc.to_string();
        let full = Error::from(enospc);
        let mapped = classify_input_error(full, &inputs);
        assert_eq!(mapped.code, "disk-full");
        assert!(
            !mapped.message.contains("innocent.pdf"),
            "disk-full error must not blame the next good input: {}",
            mapped.message
        );
        let explicit_temp = classify_input_error(
            super::super::scratch_error(std::io::Error::from(std::io::ErrorKind::StorageFull)),
            &inputs,
        );
        assert_eq!(explicit_temp.code, "temporary-disk-full");
        assert!(matches!(
            explicit_temp.user_reason,
            Some(crate::engine::UserReason::TemporaryDiskFull(_))
        ));

        let crash = classify_input_error(Error::new("exited", "engine exited"), &inputs);
        assert_eq!(crash.code, "exited");

        let attributed = |code: &str, detail: &str| {
            let source = json!({"input": 1, "name": format!("scratch ({enospc_text}).pdf"), "page": 7, "detail": detail});
            Error::new(code, format!("{INPUT_FAILURE_PREFIX}{source}"))
        };
        let damaged = classify_input_error(attributed("corrupt-xref", "bad xref"), &inputs);
        let source = input_failure(&damaged).unwrap();
        assert_eq!(source.name, "innocent.pdf");
        assert_eq!(source.page, Some(7));
        assert_eq!(source.detail, "bad xref");
        let unknown = classify_input_error(attributed("io", "read failed"), &inputs[..1]);
        assert_eq!(unknown.code, "protocol");
        assert!(input_failure(&unknown).is_none());
        let full = classify_input_error(
            attributed("disk-full", &format!("write failed: {enospc_text}")),
            &inputs,
        );
        assert_eq!(full.code, "disk-full");
        assert!(!full.message.contains("innocent.pdf"));
        assert!(!full.message.contains(INPUT_FAILURE_PREFIX));

        // An oversized image whose literal name includes "(os error 28)" / "(os error 112)"
        // must stay `too-large` with its input attribution instead of becoming `disk-full`.
        for os_err in [28, 112] {
            let literal = format!("scan (os error {os_err}).png");
            let oversized_inputs = [PathBuf::from("a/first.pdf"), PathBuf::from(&literal)];
            let oversized = Error::new(
                "too-large",
                format!(
                    "{INPUT_FAILURE_PREFIX}{}",
                    json!({
                        "input": 1,
                        "name": literal,
                        "page": null,
                        "detail": format!("Image is too large to combine: {literal}"),
                    })
                ),
            );
            let mapped = classify_input_error(oversized, &oversized_inputs);
            assert_eq!(
                mapped.code, "too-large",
                "filename containing os error {os_err} must not be classified as disk-full"
            );
            let found = input_failure(&mapped).expect("oversized input attribution preserved");
            assert_eq!(found.name, literal);
            assert!(crate::shell::catalog::disk_full_key(&mapped).is_none());
        }

        // Online-only input reports online-only on positive recall failure, without
        // overriding unrelated scratch or format failures.
        let dir = tempfile::tempdir().unwrap();
        let cloud = dir.path().join("remote.pdf");
        std::fs::write(&cloud, b"%PDF-1.4\n").unwrap();
        let _online = crate::application::online::FakeOnline::mark(&cloud);
        let cloud_inputs = [inputs[0].clone(), cloud.clone()];
        #[cfg(target_os = "macos")]
        let recall = std::io::Error::from_raw_os_error(60);
        #[cfg(all(unix, not(target_os = "macos")))]
        let recall = std::io::Error::from_raw_os_error(110);
        #[cfg(windows)]
        let recall = std::io::Error::from_raw_os_error(
            windows_sys::Win32::Foundation::ERROR_CLOUD_FILE_PROVIDER_NOT_RUNNING as i32,
        );
        let cloud_err = classify_input_error(
            attributed("io", &format!("could not read: {recall}")),
            &cloud_inputs,
        );
        assert_eq!(cloud_err.code, "online-only");
        let source = input_failure(&cloud_err).unwrap();
        assert_eq!(source.name, "remote.pdf");
        assert_eq!(source.page, Some(7));

        // A different online-only entry cannot explain a timeout on the local file.
        #[cfg(unix)]
        {
            let local_err = classify_input_error(
                attributed("io", &format!("could not read: {recall}")),
                &[cloud.clone(), inputs[0].clone()],
            );
            assert_eq!(local_err.code, "io");
            assert_eq!(input_failure(&local_err).unwrap().name, "first.pdf");
        }

        // Indirect DjVu component recall failure also classifies as online-only.
        let indirect_err = classify_input_error(
            Error::new("io", format!("component read failed: {recall}")),
            std::slice::from_ref(&cloud),
        );
        assert_eq!(indirect_err.code, "online-only");
        assert_eq!(indirect_err.message, "remote.pdf");

        let scratch_err = classify_input_error(
            Error::new("native-failure", "failed to create scratch dir"),
            &cloud_inputs,
        );
        assert_eq!(scratch_err.code, "native-failure");
        assert!(input_failure(&scratch_err).is_none());

        // The engine has no code of its own for a picture that does not decode;
        // attributed native-failure names the failed input, unattributed names none.
        let picture = [
            PathBuf::from("a/good.png"),
            PathBuf::from("b/truncated.webp"),
        ];
        let attributed_picture = Error::new(
            "native-failure",
            format!(
                "{INPUT_FAILURE_PREFIX}{}",
                json!({
                    "input": 1,
                    "name": "engine-name.webp",
                    "page": null,
                    "detail": "WebP image is not decodable",
                })
            ),
        );
        let truncated = classify_input_error(attributed_picture, &picture);
        let source = input_failure(&truncated).unwrap();
        assert_eq!(
            (
                source.input,
                source.name.as_str(),
                source.page,
                source.detail.as_str()
            ),
            (1, "truncated.webp", None, "WebP image is not decodable")
        );
        let unattributed = classify_input_error(
            Error::new("native-failure", "WebP image is not decodable"),
            &picture,
        );
        assert_eq!(unattributed.code, "native-failure");
        assert!(input_failure(&unattributed).is_none());
    }

    #[test]
    fn indirect_recall_without_identification_keeps_the_diagnostic_and_names_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("local-index.djvu");
        let part = dir.path().join("page.djvu");
        let _online = crate::application::online::FakeOnline::mark(&part);
        #[cfg(unix)]
        let cause = std::io::Error::from_raw_os_error(libc::ETIMEDOUT);
        #[cfg(windows)]
        let cause = std::io::Error::from_raw_os_error(
            windows_sys::Win32::Foundation::ERROR_CLOUD_FILE_PROVIDER_NOT_RUNNING as i32,
        );
        let diagnostic = format!("reading indirect document: {cause}");
        let mapped = classify_input_error(Error::new("io", &diagnostic), &[index, part]);
        assert_eq!(mapped.message, diagnostic);
        assert_eq!(mapped.code, "online-only-part");
    }

    #[test]
    fn combine_engine_enospc_uses_neutral_disk_full_instead_of_claiming_temporary_disk() {
        let inputs = [
            PathBuf::from("a/first.pdf"),
            PathBuf::from("b/innocent.pdf"),
        ];
        #[cfg(unix)]
        let enospc = std::io::Error::from_raw_os_error(28);
        #[cfg(windows)]
        let enospc = std::io::Error::from_raw_os_error(112);
        let mapped = classify_input_error(
            Error::new("disk-full", format!("write failed: {enospc}")),
            &inputs,
        );
        assert_eq!(mapped.code, "disk-full");
        assert!(
            mapped.user_reason.is_none(),
            "unknown-volume engine ENOSPC must not claim TemporaryDiskFull: {mapped:?}"
        );
    }
}
