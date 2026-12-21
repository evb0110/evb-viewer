//! New Whiteboard (C9, ED-34): a blank A4 portrait PDF created under
//! `<profile>/Whiteboards/Whiteboard YYYY-MM-DD HH.MM.pdf`, matching
//! `packages/pdf-core/blankPdf.ts`, `packages/pdf-core/whiteboard.ts`, and
//! `electron/features/documents/main/whiteboardFiles.ts`.
//!
//! A whiteboard opens in a new right pane when a document is active (or in the
//! current tab when empty), arms the draw tool, and auto-saves on close without
//! prompting. A copy saved elsewhere (`Save As`) is an ordinary PDF.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Folder name under the profile directory where whiteboards live.
pub const WHITEBOARD_DIRECTORY_NAME: &str = "Whiteboards";

/// A4 portrait page size in PDF points (`A4_PORTRAIT_PAGE_SIZE`).
pub const A4_PORTRAIT_WIDTH: u32 = 595;
pub const A4_PORTRAIT_HEIGHT: u32 = 842;

const MAX_NAME_ATTEMPTS: usize = 100;

/// Builds a valid PDF 1.7 document of `page_count` blank A4 portrait pages
/// with exact byte-accurate cross-reference offsets (`buildBlankPdf`).
pub fn build_blank_pdf(page_count: usize) -> Vec<u8> {
    assert!(page_count >= 1, "A blank PDF needs at least one page");
    let page_ids: Vec<usize> = (0..page_count).map(|i| i + 3).collect();
    let kids = page_ids
        .iter()
        .map(|id| format!("{id} 0 R"))
        .collect::<Vec<_>>()
        .join(" ");
    let mut objects = Vec::with_capacity(page_count + 2);
    objects.push("<< /Type /Catalog /Pages 2 0 R >>".to_owned());
    objects.push(format!(
        "<< /Type /Pages /Kids [{kids}] /Count {page_count} >>"
    ));
    for _ in 0..page_count {
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {A4_PORTRAIT_WIDTH} {A4_PORTRAIT_HEIGHT}] /Resources << >> >>"
        ));
    }
    let mut out: Vec<u8> = b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets = Vec::with_capacity(objects.len());
    for (index, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
    }
    let xref_offset = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

/// Converts days since 1970-01-01 to `(year, month, day)` (Howard Hinnant's algorithm).
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

/// Formats `"Whiteboard YYYY-MM-DD HH.MM"` from epoch seconds (`whiteboardBaseName`).
pub fn whiteboard_base_name_at(unix_secs: i64) -> String {
    let days = unix_secs.div_euclid(86_400);
    let rem = unix_secs.rem_euclid(86_400);
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let (year, month, day) = civil_from_days(days);
    format!("Whiteboard {year:04}-{month:02}-{day:02} {hour:02}.{minute:02}")
}

/// Creates a new one-page blank PDF in `<root>/Whiteboards/Whiteboard YYYY-MM-DD HH.MM.pdf`,
/// appending ` (2)`..` (100)` on collision (`createWhiteboardFile`).
pub fn create_whiteboard_file(root: &Path) -> io::Result<PathBuf> {
    let unix_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    create_whiteboard_file_at(root, unix_secs)
}

fn create_whiteboard_file_at(root: &Path, unix_secs: i64) -> io::Result<PathBuf> {
    let directory = root.join(WHITEBOARD_DIRECTORY_NAME);
    fs::create_dir_all(&directory)?;
    let base_name = whiteboard_base_name_at(unix_secs);
    let bytes = build_blank_pdf(1);
    for attempt in 1..=MAX_NAME_ATTEMPTS {
        let file_name = if attempt == 1 {
            format!("{base_name}.pdf")
        } else {
            format!("{base_name} ({attempt}).pdf")
        };
        let path = directory.join(file_name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                file.write_all(&bytes)?;
                file.sync_all()?;
                return Ok(path);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "No free whiteboard file name",
    ))
}

fn matches_whiteboard_file_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".pdf") else {
        return false;
    };
    let Some(rest) = stem.strip_prefix("Whiteboard ") else {
        return false;
    };
    // "YYYY-MM-DD HH.MM" is 16 ASCII bytes.
    if rest.len() < 16 || !rest.is_ascii() {
        return false;
    }
    let bytes = rest.as_bytes();
    let digit = |i: usize| bytes[i].is_ascii_digit();
    let date_ok = digit(0)
        && digit(1)
        && digit(2)
        && digit(3)
        && bytes[4] == b'-'
        && digit(5)
        && digit(6)
        && bytes[7] == b'-'
        && digit(8)
        && digit(9)
        && bytes[10] == b' '
        && digit(11)
        && digit(12)
        && bytes[13] == b'.'
        && digit(14)
        && digit(15);
    if !date_ok {
        return false;
    }
    let suffix = &rest[16..];
    if suffix.is_empty() {
        return true;
    }
    let Some(inner) = suffix.strip_prefix(" (").and_then(|s| s.strip_suffix(')')) else {
        return false;
    };
    !inner.is_empty() && inner.bytes().all(|b| b.is_ascii_digit())
}

/// True when `path` is a whiteboard in a `Whiteboards` folder with a generated
/// whiteboard filename (`isWhiteboardDocument`). A copy saved elsewhere is an ordinary PDF.
pub fn is_whiteboard_path(path: &Path) -> bool {
    let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let Some(parent_name) = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
    else {
        return false;
    };
    parent_name == WHITEBOARD_DIRECTORY_NAME && matches_whiteboard_file_name(file_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_pdf_has_valid_header_a4_mediabox_and_exact_xref_offsets() {
        let bytes = build_blank_pdf(2);
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.starts_with("%PDF-1.7\n"));
        assert!(text.contains("/Count 2"));
        assert!(text.contains("/MediaBox [0 0 595 842]"));
        assert!(text.ends_with("%%EOF\n"));

        // Verify startxref points directly at "xref\n".
        let startxref_line = text
            .lines()
            .skip_while(|line| *line != "startxref")
            .nth(1)
            .expect("startxref offset");
        let xref_offset: usize = startxref_line.parse().expect("numeric xref offset");
        assert!(bytes[xref_offset..].starts_with(b"xref\n0 5\n"));

        // Verify each object offset points directly at "<n> 0 obj\n".
        for (index, line) in text
            .lines()
            .skip_while(|line| *line != "0000000000 65535 f ")
            .skip(1)
            .take(4)
            .enumerate()
        {
            let offset: usize = line[..10].parse().expect("object offset");
            let expected = format!("{} 0 obj\n", index + 1);
            assert!(
                bytes[offset..].starts_with(expected.as_bytes()),
                "offset {offset} did not point at {expected:?}"
            );
        }
    }

    #[test]
    fn create_whiteboard_file_creates_unique_names_and_is_recognized() {
        let dir = tempfile::tempdir().unwrap();
        // 2026-12-21 12:30:00 UTC
        let ts = 1_797_856_200_i64;
        assert_eq!(whiteboard_base_name_at(ts), "Whiteboard 2026-12-21 12.30");

        let first = create_whiteboard_file_at(dir.path(), ts).unwrap();
        let second = create_whiteboard_file_at(dir.path(), ts).unwrap();
        assert_eq!(
            first.file_name().unwrap().to_str().unwrap(),
            "Whiteboard 2026-12-21 12.30.pdf"
        );
        assert_eq!(
            second.file_name().unwrap().to_str().unwrap(),
            "Whiteboard 2026-12-21 12.30 (2).pdf"
        );
        assert!(is_whiteboard_path(&first));
        assert!(is_whiteboard_path(&second));
        assert!(fs::read(&first).unwrap().starts_with(b"%PDF-1.7\n"));

        // A copy saved elsewhere is an ordinary PDF, not a whiteboard.
        let copy = dir.path().join("Whiteboard 2026-12-21 12.30.pdf");
        assert!(!is_whiteboard_path(&copy));
        let renamed = dir.path().join(WHITEBOARD_DIRECTORY_NAME).join("notes.pdf");
        assert!(!is_whiteboard_path(&renamed));
    }
}
