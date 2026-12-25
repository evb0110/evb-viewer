//! Unsaved work written while a Save holds the document's directory. The manifest cannot name it then, so
//! its file names the revision it belongs to: `drafts-meanwhile-<n>-r<revision>.json`. The next start takes it for
//! the drafts of that revision, unless the manifest says that later drafts ended the numbers up to `n`.
use super::fsio;
use serde_json::Value;
use std::{
    io,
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

/// The number and name of the latest file over `revision` that later drafts did not end.
pub(super) fn latest(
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
