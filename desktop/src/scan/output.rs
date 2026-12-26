//! Where a cleaned document is proposed to be saved: beside its source, named as Electron's
//! `formatScanCleanupOutputName` names it, under the first name no file has yet. The output is a store
//! document until Save As writes it (D28), so the name is only a proposal; a free one keeps an
//! unrelated file of the same name from ever being taken for it.
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// `SCAN_CLEANUP_OUTPUT_LEAF_MAX_BYTES`.
const LEAF_MAX_BYTES: usize = 255;
const HASH_HEX: usize = 12;

/// `formatScanCleanupOutputName`: the name for a source named `stem` (without its extension).
pub fn name(stem: &str, partial: bool, copy: u32) -> String {
    let stem = stem.trim();
    let stem = if stem.is_empty() { "document" } else { stem };
    let number = if copy > 1 {
        format!(" ({copy})")
    } else {
        String::new()
    };
    let suffix = format!(
        " — cleaned{}{number}.pdf",
        if partial { " selection" } else { "" }
    );
    let full = format!("{stem}{suffix}");
    if full.len() <= LEAF_MAX_BYTES {
        return full;
    }
    let digest = Sha256::digest(stem.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let disambiguator = format!("…-{}", &hex[..HASH_HEX]);
    let room = LEAF_MAX_BYTES - disambiguator.len() - suffix.len();
    let mut prefix = String::new();
    for character in stem.chars() {
        if prefix.len() + character.len_utf8() > room {
            break;
        }
        prefix.push(character);
    }
    format!("{}{disambiguator}{suffix}", prefix.trim_end())
}

/// The proposed path for the cleaned copy of `source`: the first free name in its folder.
pub fn path(source: &Path, partial: bool) -> PathBuf {
    let folder = source.parent().unwrap_or(Path::new("."));
    let stem = source
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    (1..)
        .map(|copy| folder.join(name(&stem, partial, copy)))
        .find(|candidate| !candidate.exists())
        .expect("some name is free")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_electron() {
        assert_eq!(
            name("Сканы книги 書", false, 1),
            "Сканы книги 書 — cleaned.pdf"
        );
        assert_eq!(name("  ", true, 1), "document — cleaned selection.pdf");
        assert_eq!(name("book", false, 3), "book — cleaned (3).pdf");
        let long = "ж".repeat(200);
        let named = name(&long, false, 1);
        assert!(named.len() <= LEAF_MAX_BYTES, "{}", named.len());
        assert!(named.ends_with(" — cleaned.pdf") && named.contains("…-"));
        assert_ne!(
            named,
            name(&format!("{long}x"), false, 1),
            "distinct when cut"
        );
    }

    #[test]
    fn a_taken_name_is_skipped() {
        let dir = std::env::temp_dir().join(format!("evb-scan-output-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("book.pdf");
        assert_eq!(path(&source, false), dir.join("book — cleaned.pdf"));
        std::fs::write(dir.join("book — cleaned.pdf"), b"x").unwrap();
        assert_eq!(path(&source, false), dir.join("book — cleaned (2).pdf"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
