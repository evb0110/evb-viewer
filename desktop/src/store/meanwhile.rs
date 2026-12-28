//! Unsaved work written while a Save holds the document's directory. The manifest cannot name it then, so
//! `drafts-meanwhile-<n>.json` holds it once for each revision a start may find: the one the Save began with
//! and the one it makes. Both come with one replacement, so whichever is current, it has the latest state that
//! reached the disk. The next start takes it for the drafts of that revision, unless the manifest says that
//! later drafts ended the numbers up to `n`. Version 0.2.0 wrote a file for each revision,
//! `drafts-meanwhile-<n>-r<revision>.json`, which is still read.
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

    pub fn next_drafts(&self) -> io::Result<Option<(String, Value)>> {
        let bytes = fs::read(self.dir.join(MANIFEST_NAME))?;
        next_drafts(
            &self.dir,
            &manifest::decode_bytes(&bytes).map_err(fsio::invalid)?,
        )
    }

    /// The whole unsaved state over each of these revisions; `null` where nothing is unsaved.
    pub fn write(&self, states: &[(u64, Value)]) -> io::Result<()> {
        super::drill::point("meanwhile")?;
        let name = format!("{PREFIX}{}{SUFFIX}", self.number);
        fsio::write_atomic(&self.dir.join(name), &encode(states)?)
    }

    /// A manifest replacement may have landed despite a directory sync error.
    /// Keep the side record until the regular drafts and manifest are durable.
    pub fn remove_after_commit(&self) -> io::Result<()> {
        fsio::sync_dir(&self.dir)?;
        self.remove()
    }

    /// Removes the files up to this number that are not over yet.
    pub fn remove(&self) -> io::Result<()> {
        for name in fsio::list(&self.dir)? {
            if parse(&name)
                .is_some_and(|(number, _)| (self.ended + 1..=self.number).contains(&number))
            {
                fsio::remove(&self.dir.join(name))?;
            }
        }
        Ok(())
    }
}

const PREFIX: &str = "drafts-meanwhile-";
const SUFFIX: &str = ".json";

/// The revision a Save begins with, and the one it makes.
const MAX_REVISIONS: usize = 2;

/// The largest file for all revisions: a whole record for each and what names them.
pub(super) fn max_states() -> u64 {
    MAX_REVISIONS as u64 * fsio::max_record() + 1024
}

/// The file with `states`. Each of them has to fit into a record of its own, which a start makes of it.
fn encode(states: &[(u64, Value)]) -> io::Result<Vec<u8>> {
    let mut bytes = vec![b'{'];
    for (index, (revision, drafts)) in states.iter().enumerate() {
        if index > 0 {
            bytes.push(b',');
        }
        bytes.extend(format!("\"{revision}\":").bytes());
        let start = bytes.len();
        serde_json::to_writer(&mut bytes, drafts)?;
        if (bytes.len() - start) as u64 > fsio::max_record() {
            return Err(fsio::invalid("the unsaved work is too large for a record"));
        }
    }
    bytes.push(b'}');
    if states.len() > MAX_REVISIONS || bytes.len() as u64 > max_states() {
        return Err(fsio::invalid("the record of a Save is too large"));
    }
    Ok(bytes)
}

/// The number a file name gives, and the revision where the file is of one alone.
fn parse(name: &str) -> Option<(u64, Option<u64>)> {
    let name = name.strip_prefix(PREFIX)?.strip_suffix(SUFFIX)?;
    let (number, revision) = match name.split_once("-r") {
        Some((number, revision)) => (number, Some(revision.parse().ok()?)),
        None => (name, None),
    };
    Some((number.parse().ok()?, revision))
}

/// A combined record has a revision key above each draft. Older records hold a single draft.
pub(super) fn is_combined(name: &str) -> bool {
    matches!(parse(name), Some((_, None)))
}

/// What the next open makes of a document whose last Save did not end.
pub struct Adopted {
    /// Names the file as the drafts, if it holds any.
    pub manifest: Manifest,
    /// Those drafts, where the file holds them among others: the open writes them to a file of their own.
    pub drafts: Option<Value>,
}

pub(super) fn next_drafts(dir: &Path, manifest: &Manifest) -> io::Result<Option<(String, Value)>> {
    let found = adopted(dir, &fsio::list(dir)?, manifest)?;
    let (name, drafts) = found.map_or((manifest.drafts.clone(), None), |found| {
        (found.manifest.drafts, found.drafts)
    });
    let Some(name) = name else { return Ok(None) };
    let drafts = match drafts {
        Some(drafts) => drafts,
        None => crate::bounded_json::from_slice(&fs::read(dir.join(&name))?)?,
    };
    Ok(Some((name, drafts)))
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
    Ok(adopted.map_or(manifest, |adopted| adopted.manifest))
}

/// `manifest` with what was written during a Save that the last session did not finish as its drafts, if that
/// is of the revision that is current now. `None` where there is no such file.
pub(super) fn adopted(
    dir: &Path,
    names: &[String],
    manifest: &Manifest,
) -> io::Result<Option<Adopted>> {
    let revision = manifest.current.as_ref().map_or(1, |current| current.id);
    let ended = manifest.meanwhile_ended();
    let mut files: Vec<_> = names
        .iter()
        .filter_map(|name| parse(name).map(|(number, of)| (number, of, name)))
        .filter(|(number, of, _)| *number > ended && of.is_none_or(|of| of == revision))
        .collect();
    files.sort_unstable();
    // The latest that knows this revision. An old and a new file can have the same number only where a profile
    // was put together from two.
    let mut latest: Option<(u64, &String, Vec<u8>, Option<Value>)> = None;
    for (number, of, name) in files.into_iter().rev() {
        if latest.as_ref().is_some_and(|(last, ..)| *last != number) {
            break;
        }
        let path = dir.join(name);
        let length = path.metadata().map(|meta| meta.len());
        let bytes = length.and_then(|length| {
            if of.is_none() && length > max_states() {
                return Err(fsio::invalid("the record of a Save is too large"));
            }
            fs::read(&path)
        });
        let bytes = bytes.map_err(|error| {
            // It was listed, so it must not pass for a document that is gone.
            if fsio::is_missing(&error) {
                io::Error::other(error)
            } else {
                error
            }
        })?;
        let drafts = if of.is_none() {
            let Some(drafts) = states(&bytes, dir)?.remove(&revision.to_string()) else {
                continue;
            };
            Some(drafts)
        } else {
            None
        };
        if let Some((_, _, other, _)) = &latest {
            let other: Option<Value> = crate::bounded_json::from_slice(other).ok();
            if other != drafts {
                return Err(fsio::invalid("two records of one Save differ"));
            }
            continue;
        }
        latest = Some((number, name, bytes, drafts));
    }
    let Some((number, name, bytes, drafts)) = latest else {
        return Ok(None);
    };
    let is_nothing = drafts.as_ref().map_or(bytes == b"null", Value::is_null);
    // Bytes that no draft can have stay the document's drafts, whose reader refuses them.
    let mut next = Manifest {
        drafts: (!is_nothing).then(|| name.clone()),
        ..manifest.clone()
    };
    next.end_meanwhile(number);
    Ok(Some(Adopted {
        manifest: next,
        drafts: drafts.filter(|_| !is_nothing),
    }))
}

/// The states a file for all revisions holds. One that is damaged in any part is no answer at all: read as
/// empty, it would end the records before it.
fn states(bytes: &[u8], dir: &Path) -> io::Result<serde_json::Map<String, Value>> {
    let states = crate::bounded_json::files_from_slice(bytes)
        .map_err(|error| fsio::invalid(error.to_string()))?;
    if states.is_empty() || states.len() > MAX_REVISIONS {
        return Err(fsio::invalid("damaged record of a Save"));
    }
    for (revision, drafts) in &states {
        if !revision
            .parse::<u64>()
            .is_ok_and(|number| number.to_string() == *revision)
        {
            return Err(fsio::invalid("invalid revision in a record of a Save"));
        }
        if !drafts.is_null() {
            crate::pilot_edit::recovery::check_save_state(drafts, dir, revision)
                .map_err(fsio::invalid)?;
        }
    }
    // A smaller file has no state that is too large.
    if bytes.len() as u64 > fsio::max_record() {
        for drafts in states.values() {
            if serde_json::to_vec(drafts)?.len() as u64 > fsio::max_record() {
                return Err(fsio::invalid("the unsaved work is too large for a record"));
            }
        }
    }
    Ok(states)
}
