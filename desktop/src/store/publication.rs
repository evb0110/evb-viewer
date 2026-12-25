//! Publication to files on this computer: `electron/file-access/documentPublication.ts`.
//!
//! The revision is copied beside the destination under a name the pending publish records before the file
//! exists. The journal uses the copy's metadata as the witness a rename keeps. Before replacement, the
//! copy's bytes are checked against the revision. A Save checks the destination against the baseline
//! as close to the replacement as it can and moves the replaced file aside. That file is deleted only
//! when it holds the bytes the document knows (`Original`). Size, time and file id can survive a change,
//! so other bytes stay beside the file as "(original)".

use super::lease;
use super::manifest::PendingPublish;
use super::replace::{self, PathState, Target};
use super::{StoreError, access, attributes, drill, fsio, witness};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

pub(crate) const MAX_PATH_COMPONENT_BYTES: usize = 255;

pub enum Outcome {
    /// `witness`: the destination's witness after the write, the new baseline.
    Published {
        witness: String,
        kept_original: Option<PathBuf>,
        /// The volume refused the access rights the replaced file had of its own.
        lost_rights: bool,
    },
    Conflict {
        kept_original: Option<PathBuf>,
    },
}

/// The destination state the caller approved.
#[derive(Default)]
pub enum Expected {
    #[default]
    Any,
    Missing,
    Version(String),
}

impl Expected {
    pub fn version(&self) -> Option<&str> {
        match self {
            Self::Any | Self::Missing => None,
            Self::Version(version) => Some(version),
        }
    }

    fn matches(&self, found: Option<&str>) -> bool {
        match self {
            Self::Any => true,
            Self::Missing => found.is_none(),
            Self::Version(expected) => witness::same(found, Some(expected)),
        }
    }
}

/// The bytes a destination held when the document was opened from it or last saved to it, or when the
/// reader approved replacing it. Only a displaced file with these bytes may be deleted.
pub enum Original {
    /// A copy the store keeps.
    Copy(lease::ReadLease),
    /// A `content-v2` fact.
    Content(String),
}

impl Original {
    /// Reads the whole file.
    fn compare(&self, path: &Path) -> io::Result<bool> {
        let length = fs::metadata(path)?.len();
        match self {
            Self::Copy(copy) => {
                Ok(length == copy.length && witness::same_bytes(path, &copy.path, length)?)
            }
            Self::Content(content) => Ok(witness::content_of_path(path, length)? == *content),
        }
    }

    /// As `compare`. A file that cannot be read counts as different, so it is kept.
    fn is_at(&self, path: &Path) -> bool {
        self.compare(path).unwrap_or_else(|error| {
            log::warn!("Cannot compare a replaced file, so it is kept: {error}");
            false
        })
    }

    fn of_version(version: Option<&str>) -> Option<Self> {
        version
            .and_then(witness::content_fact)
            .map(|content| Self::Content(content.into()))
    }
}

/// What the file at a destination is to the version `baseline` names, after a time in which nobody watched it.
#[derive(Debug, PartialEq)]
pub enum Destination {
    /// That version, under this fact.
    Same(String),
    /// Its size and time under other file numbers, and nothing is known of its bytes: too little to
    /// replace the file on.
    Unproven,
    /// Another version. So is one whose size or time differs while nothing is known of the bytes.
    Other,
    Missing,
}

/// Judges the file at `path` by what was known of the baseline's bytes before: the content its witness
/// carries, or `original`. Only `Same` allows naming the baseline anew. Reads the whole file where the
/// metadata does not settle it, and always when the baseline names its content.
pub fn judge(path: &Path, baseline: &str, original: Option<Original>) -> io::Result<Destination> {
    let Some(fact) = witness::path_fact(path)? else {
        return Ok(Destination::Missing);
    };
    let named = Original::of_version(Some(baseline));
    if named.is_none() && witness::same(Some(&fact), Some(baseline)) {
        return Ok(Destination::Same(fact));
    }
    let Some(known) = named.or(original) else {
        return Ok(if witness::same_version(Some(&fact), Some(baseline)) {
            Destination::Unproven
        } else {
            Destination::Other
        });
    };
    // The bytes just read are those of `fact` only if nothing changed the file meanwhile.
    if known.compare(path)? && witness::path_fact(path)?.as_deref() == Some(&*fact) {
        return Ok(Destination::Same(fact));
    }
    Ok(Destination::Other)
}

/// Adds the content of the file at `destination` to the version the caller approved, while it is that
/// version. The publish record then carries what a crash recovery needs to know the file by. An `approval`
/// the file has left since, even with its size and time as they were, stays one that matches no file.
pub fn with_content(destination: &Path, expected: Expected) -> io::Result<Expected> {
    let Expected::Version(version) = &expected else {
        return Ok(expected);
    };
    if witness::content_fact(version).is_some() {
        return Ok(expected);
    }
    if let Some(fact) = witness::approved_fact(version) {
        let is_approved = || witness::is_approved(destination, Some(version));
        if !is_approved()? {
            return Ok(expected);
        }
        let length = fs::metadata(destination)?.len();
        let content = witness::content_of_path(destination, length)?;
        // The bytes just read are the approved ones only if nothing changed the file meanwhile.
        return Ok(if is_approved()? {
            Expected::Version(format!("{fact} {content}"))
        } else {
            expected
        });
    }
    let Some(stat) = witness::path_stat(destination)? else {
        return Ok(expected);
    };
    if !expected.matches(Some(&stat.fact())) {
        return Ok(expected);
    }
    let content = witness::content_of_path(destination, stat.size)?;
    Ok(Expected::Version(format!("{version} {content}")))
}

/// Bytes to publish: exactly `[0, length)` of the revision file at `path`.
pub struct Source<'a> {
    pub path: &'a Path,
    pub length: u64,
}

/// What the publish records in the manifest before it changes anything: `reserve` names the staging file
/// before it exists, `stage` the witness the destination is about to have.
pub struct Journal<'a> {
    pub reserve: &'a mut dyn FnMut(&Path) -> Result<(), StoreError>,
    pub stage: &'a mut dyn FnMut(&str) -> Result<(), StoreError>,
}

/// `fileWitness`.
pub fn witness(destination: &Path, content: bool) -> io::Result<Option<String>> {
    witness::file_witness(destination, content)
}

/// Where a save moves the file it replaces until it knows whose bytes those were. The volume decides
/// whether the usual name is too long, as limits differ: such a file gets a short name of its own.
pub fn displaced_path(destination: &Path) -> PathBuf {
    let name = destination
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let displaced = destination.with_file_name(format!(".{name}.evb-replaced"));
    if !fs::symlink_metadata(&displaced).is_err_and(|error| fsio::is_name_refused(&error)) {
        return displaced;
    }
    let digest = witness::hex(&Sha256::digest(name.as_bytes())[..8]);
    destination.with_file_name(format!(".{digest}.evb-replaced"))
}

/// `buildOutputFileNameWithSuffix`: `stem<suffix>.ext` within the file-name byte limit.
pub(crate) fn name_with_suffix(file_name: &str, suffix: &str) -> io::Result<String> {
    let extension = match file_name.rfind('.') {
        Some(dot) if dot > 0 && file_name != ".." => &file_name[dot..],
        _ => "",
    };
    let stem = &file_name[..file_name.len() - extension.len()];
    let tail = format!("{suffix}{extension}");
    if tail.len() > MAX_PATH_COMPONENT_BYTES {
        return Err(fsio::invalid(
            "output filename suffix exceeds the file name limit",
        ));
    }
    let mut kept = String::new();
    for character in stem.chars() {
        if kept.len() + character.len_utf8() > MAX_PATH_COMPONENT_BYTES - tail.len() {
            break;
        }
        kept.push(character);
    }
    Ok(format!("{kept}{tail}"))
}

/// `keepOriginalBeside`: moves `source` to "<stem> (original)<ext>", then "(original 2)" and on, never over
/// another file. A taken name that already is this file (a move a crash cut short) is used.
pub fn keep_original_beside(source: &Path, target: &Path) -> io::Result<PathBuf> {
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    for copy in 1u32.. {
        let suffix = if copy == 1 {
            " (original)".to_string()
        } else {
            format!(" (original {copy})")
        };
        let kept = target.with_file_name(name_with_suffix(&name, &suffix)?);
        let taken = fs::symlink_metadata(&kept).is_ok();
        if !taken || fsio::same_file(&kept, source) {
            if taken {
                fsio::remove(source)?;
            } else {
                fsio::move_to_missing(source, &kept, false)?;
            }
            return Ok(kept);
        }
    }
    unreachable!("the copy counter is unbounded")
}

/// `settleDisplacedOriginal`: puts the displaced file back when the save never installed its bytes, removes
/// it when the destination holds what the save installed and its bytes are the `original`, and otherwise
/// keeps it beside the destination. Returns where it was kept. Records of earlier builds name no content:
/// only then the metadata of `baseline` decides. `kept`: the attributes the new file took from the displaced
/// one, which the reader may have changed until the replacement.
fn settle_displaced(
    destination: &Path,
    baseline: Option<&str>,
    installed: bool,
    original: Option<&Original>,
    kept: Option<&attributes::Attributes>,
) -> io::Result<Option<PathBuf>> {
    let displaced = displaced_path(destination);
    let Some(found) = witness::path_fact(&displaced)? else {
        return Ok(None);
    };
    if replace::inspect(destination) == PathState::Missing {
        match fsio::move_to_missing(&displaced, destination, false) {
            Ok(()) => {
                fsio::sync_parent(destination);
                return Ok(None);
            }
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
            Err(_) if fsio::same_file(destination, &displaced) => {
                fsio::remove(&displaced)?;
                fsio::sync_parent(destination);
                return Ok(None);
            }
            // Another file appeared at the destination meanwhile: never overwrite it.
            Err(_) => return keep_original_beside(&displaced, destination).map(Some),
        }
    }
    if fsio::same_file(destination, &displaced) {
        fsio::remove(&displaced)?;
        fsio::sync_parent(destination);
        return Ok(None);
    }
    let known = || match original {
        Some(original) => original.is_at(&displaced),
        None => witness::same(Some(&found), baseline),
    };
    if installed && known() {
        if let Some(kept) = kept {
            attributes::follow(kept, &displaced, destination);
        }
        fsio::remove(&displaced)?;
        return Ok(None);
    }
    keep_original_beside(&displaced, destination).map(Some)
}

/// Whether the staging name holds nothing of anyone else's: missing, no witness staged yet, or the staged copy.
fn holds_only_staged(temp: &Path, staged: Option<&str>) -> bool {
    match witness::path_fact(temp) {
        Ok(None) => true,
        Ok(Some(found)) => staged.is_none_or(|staged| witness::same(Some(&found), Some(staged))),
        Err(_) => false,
    }
}

/// Result of settling an interrupted publish (`settleInterruptedPublish`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settled {
    pub witness: Option<String>,
    pub kept_originals: Vec<PathBuf>,
}

/// `settleInterruptedPublish`: ends what an interrupted publish left at its destination and answers the
/// destination's witness afterwards, along with any kept-original files moved beside it (ED-24).
/// `original` is what the document knows of the bytes there before, unless the record names them itself.
/// `expected` verifies the pending revision's bytes where a rename renumbers files. Errors while the
/// destination cannot be read, so the record stays for later.
/// The version a Save reported as failed replaced is never removed, nor any with `keep_replaced`.
pub fn settle(
    record: &PendingPublish,
    baseline: Option<&str>,
    original: Option<&Original>,
    keep_replaced: bool,
    expected: Option<(u64, &mut dyn FnMut() -> io::Result<String>)>,
) -> io::Result<Settled> {
    let recorded = Original::of_version(record.baseline.as_deref());
    let original = recorded.as_ref().or(original);
    let baseline = record.baseline.as_deref().or(baseline);
    let destination = Path::new(&record.destination);
    let _lock = lease::lock_destination(destination);
    replace::recover(destination)?;
    let published = record.witness.as_deref();
    let folder = || match destination.parent() {
        // Windows also reports an unreachable share or drive as "not found". While the folder is away, a
        // missing file says nothing, and a staged save may have moved the original aside.
        Some(folder) if published.is_some() => fs::metadata(folder).map(drop),
        _ => Ok(()),
    };
    folder()?;
    let mut kept_originals = Vec::new();
    let mut staging_removed = Ok(());
    if let Some(temp) = record.temp.as_deref().map(Path::new) {
        let ours = temp.parent() == destination.parent()
            && temp
                .file_name()
                .is_some_and(|name| replace::is_sibling_temp_name(&name.to_string_lossy()));
        if ours {
            if holds_only_staged(temp, published) {
                // Another program may still hold it: that must not keep the original under its hidden name.
                staging_removed = fsio::remove(temp);
            } else {
                // An exchange left the version it displaced at the staging name: keep it, never delete it.
                match fsio::move_to_missing(temp, &displaced_path(destination), false) {
                    Ok(()) => {}
                    Err(error) if error.kind() != io::ErrorKind::AlreadyExists => {
                        return Err(error);
                    }
                    Err(_) if fsio::same_file(&displaced_path(destination), temp) => {
                        fsio::remove(temp)?;
                    }
                    Err(_) => {
                        kept_originals.push(keep_original_beside(temp, destination)?);
                    }
                }
            }
        }
    }
    let after = witness::path_fact(destination)?;
    let mut renumbered_content = None;
    if let (Some(found), Some((length, expected))) = (&after, expected)
        && witness::renumbered(Some(found), published)
    {
        let content = witness::content_of_path(destination, length)?;
        if content == expected()? && witness::path_fact(destination)?.as_ref() == Some(found) {
            renumbered_content = Some(content);
        }
    }
    let installed = witness::same(after.as_deref(), published) || renumbered_content.is_some();
    let may_remove = installed && !keep_replaced && !record.is_reported_failed();
    if let Some(kept) = settle_displaced(destination, baseline, may_remove, original, None)? {
        kept_originals.push(kept);
    }
    let last = witness::path_fact(destination)?;
    folder()?;
    staging_removed?;
    let witness = match renumbered_content {
        Some(content) if last == after => last.map(|fact| format!("{fact} {content}")),
        _ => last,
    };
    Ok(Settled {
        witness,
        kept_originals,
    })
}

/// `assertDestinationWritable`: refuses an existing destination this process cannot open for writing
/// or replace, without creating, truncating or keeping a handle. An absent path is admissible.
pub fn assert_writable(destination: &Path) -> io::Result<()> {
    fsio::assert_no_symlink(destination)?;
    if replace::inspect(destination) != PathState::File {
        return Ok(());
    }
    match fsio::retry_windows(|| OpenOptions::new().write(true).open(destination)) {
        Ok(_) => access::assert_removable(destination),
        Err(error) if fsio::is_missing(&error) => Ok(()),
        Err(error) => Err(error),
    }
}

/// Copies exactly the revision's bytes to the absent staging path.
fn copy_revision(source: &Source<'_>, temp: &Path) -> io::Result<()> {
    fsio::copy_new(source.path, temp)?;
    let file = OpenOptions::new().write(true).open(temp)?;
    if file.metadata()?.len() != source.length {
        file.set_len(source.length)?;
    }
    Ok(())
}

/// A same-size write can leave the timestamp unchanged. Compare the full logical revision, which
/// may be shorter than its backing file, and recheck the staging name after reading it.
fn check_staged(source: &Source<'_>, temp: &Path, fact: &str) -> io::Result<()> {
    let Some(stat) = witness::path_stat(temp)? else {
        return Err(replace::changed());
    };
    if stat.size != source.length || stat.fact() != fact {
        return Err(replace::changed());
    }
    if !witness::same_bytes(source.path, temp, source.length)? {
        return Err(replace::changed());
    }
    if witness::path_fact(temp)?.as_deref() != Some(fact) {
        return Err(replace::changed());
    }
    Ok(())
}

/// Publishes `source` after checking the destination state approved by the caller. `original` is what the
/// document knows of the bytes there; without it the content in `expected` counts. `kept_originals` gets the
/// versions an interrupted or failed Save replaced, which stay beside the file whatever comes next.
pub fn publish(
    destination: &Path,
    source: Source<'_>,
    expected: &Expected,
    original: Option<&Original>,
    journal: Journal<'_>,
    kept_originals: &mut Vec<PathBuf>,
) -> Result<Outcome, StoreError> {
    let _lock = lease::lock_destination(destination);
    let approved = Original::of_version(expected.version());
    let original = original.or(approved.as_ref());
    // Another document may have left it, or a Save reported as failed: it is not this Save's to remove.
    kept_originals.extend(settle_displaced(destination, None, false, None, None)?);
    fsio::assert_no_symlink(destination)?;
    let existing = witness::path_fact(destination)?;
    if !expected.matches(existing.as_deref()) {
        return Ok(Outcome::Conflict {
            kept_original: None,
        });
    }
    if replace::inspect(destination) == PathState::File {
        assert_writable(destination)?;
    }
    let temp = replace::sibling_temp(destination);
    (journal.reserve)(&temp)?;
    drill::point("s3-reserved")?;
    let mut staged: Option<String> = None;
    let result = (|| -> Result<Outcome, StoreError> {
        copy_revision(&source, &temp)?;
        let kept = existing
            .is_some()
            .then(|| attributes::keep(destination, &temp));
        drill::point("s3-copied")?;
        let fact = witness::path_fact(&temp)?.ok_or_else(|| fsio::invalid("staging vanished"))?;
        staged = Some(fact.clone());
        (journal.stage)(&fact)?;
        drill::point("s3-staged")?;
        let backup;
        let target = match expected {
            Expected::Any => Target::Any,
            Expected::Missing => Target::Missing,
            Expected::Version(_) => {
                backup = displaced_path(destination);
                Target::BackUp(&backup)
            }
        };
        let replaced = replace::atomic_replace(&temp, destination, target, &mut || {
            check_staged(&source, &temp, &fact)?;
            if matches!(expected, Expected::Any) {
                return assert_writable(destination);
            }
            let found = witness::path_fact(destination)?;
            if !expected.matches(found.as_deref()) {
                return Err(replace::changed());
            }
            if found.is_some() {
                assert_writable(destination)?;
            }
            Ok(())
        });
        let lost_rights = match replaced {
            Err(error) if replace::is_changed(&error) => {
                return Ok(Outcome::Conflict {
                    kept_original: None,
                });
            }
            Err(error) => return Err(error.into()),
            Ok(lost_rights) => lost_rights,
        };
        drill::point("s4-replaced")?;
        let after = witness::path_fact(destination)?;
        let installed = after.as_deref() == Some(fact.as_str())
            || (witness::renumbered(after.as_deref(), Some(&fact)) && {
                let found = witness::content_of_path(destination, source.length).ok();
                let published = witness::content_of_path(source.path, source.length).ok();
                found.is_some()
                    && found == published
                    && witness::path_fact(destination).ok().flatten() == after
            });
        let kept_original = settle_displaced(
            destination,
            expected.version(),
            installed,
            original,
            kept.as_ref(),
        )?;
        Ok(match after {
            Some(witness) if installed => Outcome::Published {
                witness,
                kept_original,
                lost_rights,
            },
            _ => Outcome::Conflict { kept_original },
        })
    })();
    // The caller hears that this Save failed, so the version it moved aside gets a name of its own now: a
    // later start takes the new bytes for saved. What cannot be moved stays for `settle`.
    if result.is_err() {
        match settle_displaced(destination, None, false, None, None) {
            Ok(kept) => kept_originals.extend(kept),
            Err(error) => {
                stderr_line!(
                    "evb-viewer-next: cannot put back a file a failed Save moved aside: {error}"
                );
            }
        }
    }
    // What is left at the staging name, a displaced version or a copy that cannot be removed now, stays for
    // `settle`: the caller keeps its record while there is something.
    if holds_only_staged(&temp, staged.as_deref()) {
        let _ = drill::point("staged-removal").and_then(|()| fsio::remove(&temp));
    }
    result
}
