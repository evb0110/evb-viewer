//! The files attached to a PDF. Everything the document says about them is untrusted.
use super::{
    OutputNotice, Source,
    publication::{Destination, Failure, Part},
    run_job, snapshot,
};
use crate::{
    engine::Error,
    jobs::{self, Spec, Stop},
    shell::catalog::Strings,
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(serde::Deserialize)]
pub struct Attachment {
    pub name: String,
    /// As the document states it.
    pub size: Option<u64>,
    /// The annotations on pages that open it: paper clips and links.
    pub links: Vec<String>,
}

#[derive(serde::Deserialize)]
pub struct Attachments {
    pub files: Vec<Attachment>,
    /// Some of the list cannot be read.
    pub damaged: bool,
}

/// Where the reader wants the files, and when the dialog closed.
pub enum Place {
    File(PathBuf, SystemTime),
    Folder(PathBuf),
}

impl Place {
    pub fn path(&self) -> &Path {
        match self {
            Self::File(path, _) | Self::Folder(path) => path,
        }
    }
}

pub struct Saved {
    pub lost_rights: bool,
    pub paths: Vec<PathBuf>,
    /// The names of damaged files.
    pub failed: Vec<String>,
}

fn job(pages: &[u32]) -> Value {
    json!({"kind": "pdf-operation", "options": {"operation": "attachedFiles", "pages": pages}})
}

impl Source {
    pub fn attachments(&self) -> Result<Attachments, Error> {
        self.grant.recheck()?;
        let spec = Spec {
            owner: self.owner,
            inputs: vec![self.grant.path.clone()],
            job: job(&[]),
            storage: jobs::Storage::Scratch,
        };
        let (_, mut report) = jobs::app()?
            .run_short(spec, &Stop::default())
            .map_err(|error| error.unwrap_or_else(|| Error::new("cancelled", "Job stopped")))?;
        let mut list: Attachments = serde_json::from_value(report["data"].take())
            .map_err(|error| Error::new("protocol", error))?;
        for file in &mut list.files {
            file.name = safe_name(&file.name);
        }
        Ok(list)
    }

    /// Saves the attached `files`, each with its place in the list from one and its name. `None`:
    /// stopped, and nothing was written.
    pub fn save_attachments(
        self,
        place: Place,
        files: &[(u32, String)],
        stop: &Stop,
        strings: &Strings,
        progress: &mut dyn FnMut(u32, u32),
    ) -> Result<Option<Saved>, OutputNotice> {
        let chosen = match &place {
            Place::File(path, closed) => {
                let target = self
                    .approve(path)
                    .map_err(|error| OutputNotice::selection_failure(path, error, strings))?;
                super::in_time(path, *closed, strings)?;
                Some(target)
            }
            Place::Folder(_) => None,
        };
        let written = (|| -> Result<_, Error> {
            let snapshot = self.snapshot(stop)?;
            let pages: Vec<u32> = files.iter().map(|(at, _)| *at).collect();
            let inputs = snapshot.inputs.clone();
            let (output, mut report) = run_job(self.owner, inputs, job(&pages), stop, progress)?;
            let parts: Vec<Option<Part>> = serde_json::from_value(report["data"].take())
                .map_err(|error| Error::new("protocol", error))?;
            Ok((output, parts))
        })();
        let (output, parts) = match written {
            Ok(written) => written,
            Err(_) if stop.stopped() => return Ok(None),
            Err(error) => {
                return Err(OutputNotice::failed(
                    error,
                    "errors.export.writeFailed",
                    strings,
                ));
            }
        };
        let mut failed = Vec::new();
        let (mut names, mut whole) = (Vec::new(), Vec::new());
        for ((_, name), part) in files.iter().zip(parts) {
            match part {
                Some(part) => {
                    names.push(name.as_str());
                    whole.push(part);
                }
                None => failed.push(name.clone()),
            }
        }
        if whole.is_empty() {
            let paths = Vec::new();
            return Ok(Some(Saved {
                paths,
                failed,
                lost_rights: false,
            }));
        }
        let targets = match chosen {
            Some(target) => target
                .resolve("", &mut Default::default())
                .map(|target| vec![target]),
            None => Destination::new_files(place.path(), &names),
        };
        let check = || snapshot::check(stop);
        let (store, origin) = (self.store.root(), Some(self.destination.as_path()));
        let published = targets.map_err(Failure::from).and_then(|targets| {
            Destination::publish_to(targets, store, &output.path, &whole, origin, &check)
        });
        match published {
            Ok((paths, lost_rights)) => Ok(Some(Saved {
                paths,
                failed,
                lost_rights,
            })),
            Err(failure) if failure.cancelled(stop) => Ok(None),
            Err(failure) => Err(failure.report(strings)),
        }
    }
}

/// What a control or menu item that saves the attached file `name` says.
pub fn save_label(name: &str, strings: &Strings) -> String {
    let save = strings.text("toolbar.saveAs");
    format!("{} {name}", save.trim_end_matches(['…', '.']))
}

/// How a listed name writes `c`.
pub fn safe_char(c: char) -> Option<char> {
    // Marks that change the direction of the text around them, or cannot be seen.
    let hidden = c.is_control()
        || matches!(c, '\u{61c}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}');
    (!hidden).then_some(if "<>:\"|?*".contains(c) { '_' } else { c })
}

/// The last part of `name` without what a system forbids or what hides its real ending. The list shows
/// this name, and the file gets it.
fn safe_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = last.chars().filter_map(safe_char).collect();
    // Windows drops dots and spaces at the end. A dot in front hides a file.
    let name = name.trim_matches(|c: char| c == '.' || c.is_whitespace());
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let stem = stem.to_ascii_uppercase();
    let port = |port| {
        let number = stem.strip_prefix(port).map(|rest| rest.chars());
        number.is_some_and(|mut n| {
            n.next().is_some_and(|n| "0123456789¹²³".contains(n)) && n.next().is_none()
        })
    };
    let device = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str());
    let name = if device || port("COM") || port("LPT") {
        format!("_{name}")
    } else {
        name.to_owned()
    };
    crate::store::publication::name_with_suffix(&name, "")
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "attachment".to_owned())
}

#[test]
fn an_attached_name_stays_in_its_folder_and_shows_its_real_ending() {
    for (name, safe) in [
        ("report.pdf", "report.pdf"),
        ("../../etc/passwd", "passwd"),
        ("C:\\Windows\\a.dll", "a.dll"),
        ("a\u{202e}fdp.exe", "afdp.exe"),
        ("a\0b\n.txt", "ab.txt"),
        ("x.exe. .", "x.exe"),
        ("data.txt:stream", "data.txt_stream"),
        ("con.txt", "_con.txt"),
        ("LPT¹", "_LPT¹"),
        ("command.txt", "command.txt"),
        (".bashrc", "bashrc"),
        ("..", "attachment"),
        ("", "attachment"),
        ("счёт.xml", "счёт.xml"),
    ] {
        assert_eq!(safe_name(name), safe, "{name:?}");
    }
    let long = safe_name(&format!("{}.exe", "ы".repeat(400)));
    assert!(long.len() <= 255 && long.ends_with(".exe"), "{long}");
}
