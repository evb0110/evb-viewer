//! New Whiteboard (C9, ED-34): a blank A4 portrait PDF created under
//! `<profile>/Whiteboards/Whiteboard YYYY-MM-DD HH.MM.pdf`, matching
//! `packages/pdf-core/blankPdf.ts`, `packages/pdf-core/whiteboard.ts`, and
//! `electron/features/documents/main/whiteboardFiles.ts`.
//!
//! A whiteboard opens in a new right pane when a document is active (or in the
//! current tab when empty), arms the draw tool, and auto-saves on close without
//! prompting. A copy saved elsewhere (`Save As`) is an ordinary PDF.

use crate::store::{fsio, replace};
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

fn format_pdf_number(value: f64) -> String {
    let rounded = (value * 100.0).round() / 100.0;
    if (rounded - rounded.round()).abs() < 1e-6 {
        format!("{}", rounded.round() as i64)
    } else {
        let text = format!("{rounded:.2}");
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

/// Builds a valid PDF 1.7 document of `page_count` blank pages with the given
/// MediaBox dimensions in PDF points (falling back to A4 portrait if invalid)
/// and exact byte-accurate cross-reference offsets.
pub fn build_blank_pdf_with_size(page_count: usize, width: f64, height: f64) -> Vec<u8> {
    assert!(page_count >= 1, "A blank PDF needs at least one page");
    let (width, height) =
        if width.is_finite() && width >= 1.0 && height.is_finite() && height >= 1.0 {
            (width, height)
        } else {
            (f64::from(A4_PORTRAIT_WIDTH), f64::from(A4_PORTRAIT_HEIGHT))
        };
    let width = format_pdf_number(width);
    let height = format_pdf_number(height);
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
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] /Resources << >> >>"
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

/// Builds a valid PDF 1.7 document of `page_count` blank A4 portrait pages
/// with exact byte-accurate cross-reference offsets (`buildBlankPdf`).
pub fn build_blank_pdf(page_count: usize) -> Vec<u8> {
    build_blank_pdf_with_size(
        page_count,
        f64::from(A4_PORTRAIT_WIDTH),
        f64::from(A4_PORTRAIT_HEIGHT),
    )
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

/// Breaks `unix_secs` into local `(year, month, day, hour, minute)` via the
/// shared `local_time` helper (`jiff`) so non-UTC offsets, midnight rollovers,
/// and DST match Stable's `whiteboardBaseName(new Date())`.
fn local_calendar_parts(unix_secs: i64) -> Option<(i64, u32, u32, u32, u32)> {
    let dt = unix_secs
        .checked_mul(1_000)
        .and_then(crate::local_time::local_datetime)?;
    Some((
        i64::from(dt.year()),
        u32::try_from(dt.month()).ok()?,
        u32::try_from(dt.day()).ok()?,
        u32::try_from(dt.hour()).ok()?,
        u32::try_from(dt.minute()).ok()?,
    ))
}

/// Formats `"Whiteboard YYYY-MM-DD HH.MM"` in local time from epoch seconds
/// (`whiteboardBaseName`), falling back to UTC only if the OS rejects the timestamp.
pub fn whiteboard_base_name_at(unix_secs: i64) -> String {
    let (year, month, day, hour, minute) = local_calendar_parts(unix_secs).unwrap_or_else(|| {
        let days = unix_secs.div_euclid(86_400);
        let rem = unix_secs.rem_euclid(86_400);
        let hour = (rem / 3_600) as u32;
        let minute = ((rem % 3_600) / 60) as u32;
        let (year, month, day) = civil_from_days(days);
        (year, month, day, hour, minute)
    });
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
    // A full disk or a crash must not leave half a PDF that looks like a board of the reader.
    let staged = replace::sibling_temp(&directory.join("board"));
    let created = write_blank(&staged)
        .and_then(|()| publish_under_free_name(&staged, &directory, &base_name));
    if created.is_err() {
        let _ = fs::remove_file(&staged);
    }
    created
}

fn write_blank(staged: &Path) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(staged)?;
    file.write_all(&build_blank_pdf(1))?;
    fsio::sync_file(&file)
}

fn publish_under_free_name(
    staged: &Path,
    directory: &Path,
    base_name: &str,
) -> io::Result<PathBuf> {
    for attempt in 1..=MAX_NAME_ATTEMPTS {
        let file_name = if attempt == 1 {
            format!("{base_name}.pdf")
        } else {
            format!("{base_name} ({attempt}).pdf")
        };
        let path = directory.join(file_name);
        match fsio::move_to_missing(staged, &path, true) {
            Ok(()) => {
                fsio::sync_parent(&path);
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

/// Whether a file system can take the name of `path` for one of a whiteboard: some know no letter case,
/// and Windows drops dots and spaces at the end.
pub fn has_whiteboard_name(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let name = name.trim_end_matches(['.', ' ']).to_ascii_lowercase();
    name.strip_prefix("whiteboard ")
        .is_some_and(|rest| matches_whiteboard_file_name(&format!("Whiteboard {rest}")))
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

/// True while the whiteboard at `path` still holds exactly the blank page it was made with.
pub fn is_untouched(path: &Path) -> bool {
    if !is_whiteboard_path(path) {
        return false;
    }
    let blank = build_blank_pdf(1);
    fs::metadata(path).is_ok_and(|file| file.len() == blank.len() as u64)
        && fs::read(path).is_ok_and(|bytes| bytes == blank)
}

/// Whether `path` is a whiteboard in the app's own folder under `root`, whatever links lead there.
/// Only such a board saves on close without asking. A file elsewhere with a board's name is the reader's.
pub fn is_managed(path: &Path, root: &Path) -> bool {
    if !is_whiteboard_path(path) {
        return false;
    }
    let folder = match fs::canonicalize(path) {
        Ok(file) => file.parent().map(Path::to_owned),
        // The file is gone: its folder still tells whose board it was.
        Err(_) => path.parent().and_then(|folder| folder.canonicalize().ok()),
    };
    let own = root.join(WHITEBOARD_DIRECTORY_NAME).canonicalize().ok();
    own.is_some() && folder == own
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
    fn blank_pdf_with_size_uses_custom_dimensions_and_falls_back_to_a4() {
        let letter = build_blank_pdf_with_size(1, 612.0, 792.0);
        let text = String::from_utf8_lossy(&letter);
        assert!(text.contains("/MediaBox [0 0 612 792]"));
        let xref_offset: usize = text
            .lines()
            .skip_while(|line| *line != "startxref")
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        assert!(letter[xref_offset..].starts_with(b"xref\n0 4\n"));

        let fractional = build_blank_pdf_with_size(1, 792.5, 612.25);
        assert!(String::from_utf8_lossy(&fractional).contains("/MediaBox [0 0 792.5 612.25]"));

        assert_eq!(build_blank_pdf_with_size(1, 0.0, 792.0), build_blank_pdf(1));
        assert_eq!(
            build_blank_pdf_with_size(1, 0.001, 792.0),
            build_blank_pdf(1)
        );
        assert_eq!(
            build_blank_pdf_with_size(1, f64::NAN, 792.0),
            build_blank_pdf(1)
        );
    }

    #[test]
    fn create_whiteboard_file_creates_unique_names_and_is_recognized() {
        let dir = tempfile::tempdir().unwrap();
        // 2026-12-21 12:30:00 UTC (formatted in the host's local timezone).
        let ts = 1_797_856_200_i64;
        let base = whiteboard_base_name_at(ts);
        assert!(matches_whiteboard_file_name(&format!("{base}.pdf")));

        let first = create_whiteboard_file_at(dir.path(), ts).unwrap();
        let second = create_whiteboard_file_at(dir.path(), ts).unwrap();
        assert_eq!(
            first.file_name().unwrap().to_str().unwrap(),
            format!("{base}.pdf")
        );
        assert_eq!(
            second.file_name().unwrap().to_str().unwrap(),
            format!("{base} (2).pdf")
        );
        assert!(is_whiteboard_path(&first));
        assert!(is_whiteboard_path(&second));
        assert!(fs::read(&first).unwrap().starts_with(b"%PDF-1.7\n"));

        // A copy saved elsewhere is an ordinary PDF, not a whiteboard.
        let copy = dir.path().join(format!("{base}.pdf"));
        assert!(!is_whiteboard_path(&copy));
        let renamed = dir.path().join(WHITEBOARD_DIRECTORY_NAME).join("notes.pdf");
        assert!(!is_whiteboard_path(&renamed));
    }

    #[test]
    fn only_a_board_in_the_apps_own_folder_is_managed() {
        let dir = tempfile::tempdir().unwrap();
        let (profile, outside) = (dir.path().join("profile"), dir.path().join("outside"));
        let board = create_whiteboard_file_at(&profile, 1_797_856_200).unwrap();
        let lookalike = create_whiteboard_file_at(&outside, 1_797_856_200).unwrap();
        assert!(is_managed(&board, &profile));
        assert!(is_whiteboard_path(&lookalike) && !is_managed(&lookalike, &profile));
        #[cfg(unix)]
        {
            // The same folder under another name, and a foreign file under a board's name.
            let alias = dir.path().join("alias");
            std::os::unix::fs::symlink(&profile, &alias).unwrap();
            let name = board.file_name().unwrap();
            let folder = alias.join(WHITEBOARD_DIRECTORY_NAME);
            assert!(is_managed(&folder.join(name), &profile));
            assert!(is_managed(&board, &alias));
            fs::remove_file(&board).unwrap();
            std::os::unix::fs::symlink(&lookalike, &board).unwrap();
            assert!(!is_managed(&board, &profile));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_share_without_a_full_sync_takes_a_whiteboard_and_a_disk_error_stops_it() {
        use crate::store::drill::testing;
        let dir = tempfile::tempdir().unwrap();
        testing::full_sync_answers(testing::EIO);
        assert!(create_whiteboard_file_at(dir.path(), 0).is_err());
        testing::full_sync_answers(testing::ENOTSUP);
        let path = create_whiteboard_file_at(dir.path(), 0).unwrap();
        testing::clear();
        assert_eq!(fs::read(path).unwrap(), build_blank_pdf(1));
    }

    #[cfg(unix)]
    #[test]
    fn a_full_disk_leaves_no_half_whiteboard_and_the_next_one_takes_the_same_name() {
        use crate::store::drill::testing;
        const ENOSPC: i32 = 28;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(WHITEBOARD_DIRECTORY_NAME);
        let first = create_whiteboard_file_at(dir.path(), 0).unwrap();
        fs::write(&first, b"drawn on").unwrap();

        testing::full_sync_answers(ENOSPC);
        let error = create_whiteboard_file_at(dir.path(), 0).unwrap_err();
        testing::clear();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);

        let second = create_whiteboard_file_at(dir.path(), 0).unwrap();
        let name = format!("{} (2).pdf", whiteboard_base_name_at(0));
        assert_eq!(second, folder.join(name));
        assert_eq!(fs::read(second).unwrap(), build_blank_pdf(1));
        assert_eq!(fs::read(first).unwrap(), b"drawn on");
        assert_eq!(fs::read_dir(folder).unwrap().count(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn whiteboard_base_name_uses_local_time_across_midnight_and_dst() {
        // Subprocess probe avoids mutating process-wide TZ in parallel test threads.
        if let Ok(zone) = std::env::var("EVB_WHITEBOARD_TZ_PROBE") {
            match zone.as_str() {
                "yerevan" => {
                    // 2026-12-21 21:43:00 UTC -> 2026-12-22 01:43 in Asia/Yerevan (UTC+4, across midnight).
                    assert_eq!(
                        whiteboard_base_name_at(1_797_889_380),
                        "Whiteboard 2026-12-22 01.43"
                    );
                }
                "new_york" => {
                    // Spring-forward DST 2026-03-08: 06:30Z -> 01:30 EST; 07:30Z -> 03:30 EDT.
                    assert_eq!(
                        whiteboard_base_name_at(1_772_951_400),
                        "Whiteboard 2026-03-08 01.30"
                    );
                    assert_eq!(
                        whiteboard_base_name_at(1_772_955_000),
                        "Whiteboard 2026-03-08 03.30"
                    );
                    // Cross-midnight negative offset: 2026-07-02 02:15Z -> 2026-07-01 22:15 EDT.
                    assert_eq!(
                        whiteboard_base_name_at(1_782_958_500),
                        "Whiteboard 2026-07-01 22.15"
                    );
                    // Fall-back DST 2026-11-01: 05:30Z (EDT) and 06:30Z (EST) both format as 01.30.
                    assert_eq!(
                        whiteboard_base_name_at(1_793_511_000),
                        "Whiteboard 2026-11-01 01.30"
                    );
                    assert_eq!(
                        whiteboard_base_name_at(1_793_514_600),
                        "Whiteboard 2026-11-01 01.30"
                    );
                }
                other => panic!("unknown probe zone {other}"),
            }
            return;
        }
        let exe = std::env::current_exe().unwrap();
        for (probe, tz) in [
            ("yerevan", "Asia/Yerevan"),
            ("new_york", "America/New_York"),
        ] {
            let out = std::process::Command::new(&exe)
                .arg("--exact")
                .arg("whiteboard::tests::whiteboard_base_name_uses_local_time_across_midnight_and_dst")
                .env("EVB_WHITEBOARD_TZ_PROBE", probe)
                .env("TZ", tz)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "TZ={tz} probe failed:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}
