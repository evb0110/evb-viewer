//! Optimize PDF (A14, M18 piece 3b), after `useDocumentWorkspaceOptimizeDialog.ts` and
//! `optimizePdfCandidates.ts`. The engine's `optimize` job writes a candidate from the document's saved
//! bytes with a preset; a candidate is offered only when it is valid and smaller. Save Copy writes it to
//! a new file the reader names, and the source file is never written. A signed, encrypted or XFA PDF is
//! refused, and a PDF/A one until the reader accepts that the copy loses its conformance.
use super::Error;
use crate::{
    jobs::{self, OwnerId, Spec, Stop, Supervisor},
    store::fsio,
};
use serde_json::json;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

/// The presets the dialog offers, by engine id and label key (`optimizePdf.presets`).
pub const PRESETS: [(&str, &str); 5] = [
    ("lossless", "optimizePdf.presets.lossless.label"),
    ("highQuality", "optimizePdf.presets.highQuality.label"),
    (
        "balancedScanned",
        "optimizePdf.presets.balancedScanned.label",
    ),
    ("smallScanned", "optimizePdf.presets.smallScanned.label"),
    ("blackAndWhite", "optimizePdf.presets.blackAndWhite.label"),
];

/// A valid copy smaller than its input, in scratch until it is saved or dropped.
pub struct Candidate {
    pub output: jobs::Output,
    pub original: u64,
    pub optimized: u64,
    pub optimized_pages: u32,
    pub pages: u32,
}

/// What a run found.
pub enum Optimized {
    Ready(Candidate),
    /// The copy would be `optimized` bytes, not smaller than `original`.
    NotSmaller {
        original: u64,
        optimized: u64,
    },
    /// The copy failed validation and was discarded.
    Invalid,
    /// The engine refuses this kind of PDF: `signed`, `encrypted` or `xfa`.
    Ineligible(&'static str),
    /// A PDF/A document, refused until the reader accepts losing `level` in the copy.
    Pdfa(String),
}

/// The kind a refusal names (`readPdfOptimizeIneligibleReason`, `readPdfOptimizePdfaRefusalLevel`).
fn refusal(message: &str) -> Option<Optimized> {
    let rest = message.split("does not rewrite ").nth(1)?;
    let rest = rest
        .strip_prefix("an ")
        .or_else(|| rest.strip_prefix("a "))?;
    let kind = rest
        .split(':')
        .next()?
        .trim()
        .trim_end_matches(" PDF")
        .trim();
    Some(match kind.to_ascii_lowercase().as_str() {
        "signed" => Optimized::Ineligible("signed"),
        "encrypted" => Optimized::Ineligible("encrypted"),
        "xfa" => Optimized::Ineligible("xfa"),
        _ if kind.to_ascii_uppercase().starts_with("PDF/A") => Optimized::Pdfa(kind.to_owned()),
        _ => return None,
    })
}

/// Optimizes the PDF at `input` with `preset` through the job supervisor, which `stop` cancels at any
/// point. `None` when it was stopped. On a worker.
pub fn optimize(
    supervisor: &Supervisor,
    owner: OwnerId,
    input: &Path,
    preset: &str,
    remove_pdfa: bool,
    stop: &Stop,
    progress: &mut dyn FnMut(u32, u32),
) -> Result<Optimized, Option<Error>> {
    let mut options = json!({"preset": preset});
    if remove_pdfa {
        options["removePdfa"] = json!(true);
    }
    let spec = Spec {
        owner,
        job: json!({"kind": "optimize", "options": options}),
        inputs: vec![input.to_owned()],
        resumable: false,
    };
    let (output, report) = match supervisor.run(spec, stop, progress) {
        Ok(ran) => ran,
        Err(Some(error)) => return refusal(&error.message).ok_or(Some(error)),
        Err(None) => return Err(None),
    };
    let number = |key: &str| report[key].as_u64();
    let original = number("originalBytes").unwrap_or_default();
    let optimized = number("optimizedBytes").unwrap_or_default();
    match (report["outcome"].as_str(), output) {
        (Some("ready"), Some(output)) => {
            // Checked again here: a valid copy, strictly smaller, with every page.
            let bytes = fs::metadata(&output.path)
                .map_err(|error| Some(error.into()))?
                .len();
            let pages = number("pageCount").unwrap_or_default() as u32;
            let read = crate::engine::read_page_sizes(&output.path)
                .map(|sizes| sizes.pages.len() as u32)
                .unwrap_or_default();
            if bytes != optimized || bytes >= original || read != pages || pages == 0 {
                return Ok(Optimized::Invalid);
            }
            Ok(Optimized::Ready(Candidate {
                output,
                original,
                optimized,
                optimized_pages: number("optimizedPages").unwrap_or_default() as u32,
                pages,
            }))
        }
        (Some("not-smaller"), _) => Ok(Optimized::NotSmaller {
            original,
            optimized,
        }),
        (Some("invalid"), _) => Ok(Optimized::Invalid),
        _ => Err(Some(Error::new("protocol", "Malformed optimize report"))),
    }
}

/// `<stem>-optimized.pdf` beside `source`, as Save Copy proposes it.
pub fn copy_name(source: &Path) -> String {
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    format!("{stem}-optimized.pdf")
}

/// Writes the candidate at `candidate` to `destination`, a new file the reader named: never over the
/// document's own file `source`. Written beside the destination and renamed into place, so a failure
/// leaves no partial file.
pub fn save_copy(candidate: &Path, destination: &Path, source: &Path) -> Result<(), Error> {
    if fsio::same_file(destination, source) || destination == source {
        return Err(Error::new(
            "destination",
            "Choose a new file name: the copy never replaces the document's file.",
        ));
    }
    let dir = destination
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut staged = tempfile_in(dir)?;
    let mut input = fs::File::open(candidate)?;
    std::io::copy(&mut input, &mut staged.1)?;
    staged.1.flush()?;
    staged.1.sync_all()?;
    drop(staged.1);
    fs::rename(&staged.0, destination).inspect_err(|_| {
        let _ = fs::remove_file(&staged.0);
    })?;
    Ok(())
}

fn tempfile_in(dir: &Path) -> std::io::Result<(PathBuf, fs::File)> {
    for attempt in 0..16u32 {
        let path = dir.join(format!(
            ".evb-optimized-{}-{attempt}.tmp",
            std::process::id()
        ));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::other("no staging name is free"))
}

/// The reduction as the dialog shows it (`formatPdfOptimizeReduction`).
pub fn reduction(original: u64, optimized: u64) -> String {
    if original == 0 || optimized >= original {
        return "0%".into();
    }
    let percent = (1. - optimized as f64 / original as f64) * 100.;
    if percent < 1. {
        "<1%".into()
    } else {
        format!("{}%", (percent.round() as u64).min(99))
    }
}

/// A byte count for people: `1.2 MB`.
pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024. && unit + 1 < UNITS.len() {
        value /= 1024.;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_name_their_kind_as_the_dialog_reads_them() {
        let message = |kind: &str| {
            format!("Optimize PDF does not rewrite a {kind} PDF: it would no longer be one.")
        };
        assert!(matches!(
            refusal(&message("signed")),
            Some(Optimized::Ineligible("signed"))
        ));
        assert!(matches!(
            refusal(&message("encrypted")),
            Some(Optimized::Ineligible("encrypted"))
        ));
        assert!(matches!(
            refusal(&message("XFA")),
            Some(Optimized::Ineligible("xfa"))
        ));
        assert!(
            matches!(refusal(&message("PDF/A-2b")), Some(Optimized::Pdfa(level)) if level == "PDF/A-2b")
        );
        assert!(refusal("something else").is_none());
        assert_eq!(reduction(1000, 300), "70%");
        assert_eq!(reduction(1000, 995), "<1%");
        assert_eq!(reduction(1000, 1000), "0%");
        assert_eq!(
            copy_name(Path::new("/books/Scan.PDF")),
            "Scan-optimized.pdf"
        );
    }
}
