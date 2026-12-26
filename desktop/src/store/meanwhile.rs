//! Unsaved work written while a Save holds the document's directory. The manifest cannot name it then, so
//! its file names the revision it belongs to: `drafts-meanwhile-<n>-r<revision>.json`. The next start takes it for
//! the drafts of that revision, unless the manifest says that later drafts ended the numbers up to `n`.
use super::{
    fsio,
    manifest::{self, MANIFEST_NAME, Manifest},
};
use serde_json::Value;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug)]
pub struct Meanwhile {
    dir: PathBuf,
    pub(super) number: u64,
    /// The numbers that were over when this Save started. The manifest may name such a file as its drafts.
    ended: u64,
}

impl Meanwhile {
    pub(super) fn new(dir: &Path, number: u64, ended: u64) -> Self {
        Self {
            dir: dir.to_owned(),
            number,
            ended,
        }
    }

    /// The whole unsaved state over `revision`; `null` where nothing is unsaved.
    pub fn write(&self, revision: u64, drafts: &Value) -> io::Result<()> {
        super::drill::point("meanwhile")?;
        let name = format!("drafts-meanwhile-{}-r{revision}.json", self.number);
        fsio::write_atomic(&self.dir.join(name), &serde_json::to_vec(drafts)?)
    }

    /// Removes the files that are not over yet up to this number, but not those over the revision `keep`.
    pub fn remove(&self, keep: Option<u64>) -> io::Result<()> {
        for name in fsio::list(&self.dir)? {
            if parse(&name).is_some_and(|(number, of)| {
                (self.ended + 1..=self.number).contains(&number) && Some(of) != keep
            }) {
                fsio::remove(&self.dir.join(name))?;
            }
        }
        Ok(())
    }
}

/// The number and revision a file name gives.
fn parse(name: &str) -> Option<(u64, u64)> {
    let (number, revision) = name
        .strip_prefix("drafts-meanwhile-")?
        .strip_suffix(".json")?
        .split_once("-r")?;
    Some((number.parse().ok()?, revision.parse().ok()?))
}

/// The number of a file `drafts-meanwhile-<n>.json`, which holds the work over each revision.
fn number_of_later_version(name: &str) -> Option<u64> {
    let number = name
        .strip_prefix("drafts-meanwhile-")?
        .strip_suffix(".json")?;
    number.parse().ok()
}

/// The manifest of a document that nobody has open, as the next open takes it. Whether such a document holds
/// unsaved work, comes back or goes is decided by this one, never by the file alone. An empty file is the mark
/// that `left_out` puts where there is no manifest.
pub fn read_manifest(dir: &Path) -> io::Result<Manifest> {
    let bytes = fs::read(dir.join(MANIFEST_NAME))?;
    if bytes.is_empty() {
        return Err(io::ErrorKind::NotFound.into());
    }
    let manifest = manifest::decode_bytes(&bytes).map_err(fsio::invalid)?;
    let adopted = adopted(dir, &fsio::list(dir)?, &manifest)?;
    Ok(adopted.unwrap_or(manifest))
}

/// `manifest` with what was written during a Save that the last session did not finish as its drafts, if that
/// is of the revision that is current now. `None` where there is no such file.
pub(super) fn adopted(
    dir: &Path,
    names: &[String],
    manifest: &Manifest,
) -> io::Result<Option<Manifest>> {
    let revision = manifest.current.as_ref().map_or(1, |current| current.id);
    let ended = manifest.meanwhile_ended();
    // A later version keeps the work of a Save so. This one cannot read it, and must not clean it away.
    if names
        .iter()
        .any(|name| number_of_later_version(name).is_some_and(|number| number > ended))
    {
        return Err(fsio::invalid("unsaved work of a later version"));
    }
    let Some((number, name)) = latest(names.iter().cloned(), revision, ended) else {
        return Ok(None);
    };
    let drafts = fs::read(dir.join(&name)).map_err(|error| {
        // It was listed, so it must not pass for a document that is gone.
        if fsio::is_missing(&error) {
            io::Error::other(error)
        } else {
            error
        }
    })?;
    // Bytes that no draft can have stay the document's drafts, whose reader refuses them.
    let mut next = Manifest {
        drafts: (drafts != b"null").then_some(name),
        ..manifest.clone()
    };
    next.end_meanwhile(number);
    Ok(Some(next))
}

/// The number and name of the latest file over `revision` that later drafts did not end.
fn latest(
    names: impl IntoIterator<Item = String>,
    revision: u64,
    ended: u64,
) -> Option<(u64, String)> {
    names
        .into_iter()
        .filter_map(|name| {
            let (number, of) = parse(&name)?;
            (of == revision && number > ended).then_some((number, name))
        })
        .max()
}
