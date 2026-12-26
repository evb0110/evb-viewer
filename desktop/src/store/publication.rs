//! Publication to files on this computer: `electron/file-access/documentPublication.ts`.
//!
//! The revision is copied beside the destination under a name the pending publish records before copying
//! any bytes. The journal uses the copy's metadata as the witness a rename keeps. Before replacement, the
//! copy's bytes are checked against the revision. A Save checks the destination against the baseline
//! as close to the replacement as it can and moves the replaced file aside. That file is deleted only
//! when it holds the bytes the document knows (`Original`). Size, time and file id can survive a change,
//! so other bytes stay beside the file as "(original)".

use super::lease;
use super::manifest::PendingPublish;
use super::replace::{self, PathState, Target};
use super::{StoreError, access, attributes, drill, fsio, reach, witness};
use crate::bounded_json::is_place;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

pub(crate) const MAX_PATH_COMPONENT_BYTES: usize = 255;

pub enum Outcome {
    Published {
        /// Asked once more right before the acknowledgement.
        installed: Installed,
        /// The SHA-256 of the bytes this publication wrote, whatever the destination holds since.
        sha256: Option<String>,
        kept_original: Option<PathBuf>,
        /// The volume refused the access rights the replaced file had of its own.
        lost_rights: bool,
    },
    Conflict {
        kept_original: Option<PathBuf>,
    },
}

/// The new file of a Save, and how to tell that it is still there as the Save left it.
pub struct Installed {
    destination: PathBuf,
    revision: PathBuf,
    length: u64,
    /// The metadata fact of the staged copy.
    staged: String,
    stamp: replace::Stamp,
    /// The approval of the file when its content was last compared and equal. Where it tells no last change, it
    /// proves nothing later, and the content is compared each time.
    compared: Option<String>,
}

impl Installed {
    /// The witness of the file while it holds what the Save approved. Reads it where the time of its last change
    /// moved or is not told, and where the move into place gave it another time or id.
    pub fn witness(&mut self) -> Option<String> {
        let found = witness::approval(&self.destination).ok().flatten()?;
        let fact = witness::approved_fact(&found)?;
        let is_compared = self
            .compared
            .as_deref()
            .is_some_and(|compared| witness::proves_unchanged(compared, &found));
        if is_compared || (fact == self.staged && self.stamp.proves(&found)) {
            return Some(fact.into());
        }
        self.compare().ok().flatten()
    }

    /// The fact of the file if it holds the bytes of the revision and nothing changes it meanwhile.
    fn compare(&mut self) -> io::Result<Option<String>> {
        let compared = witness::read_approved(&self.destination, |file, length| {
            drill::point("installed-compare")?;
            let is_same =
                length == self.length && witness::same_as_file(&self.revision, file, length)?;
            drill::point("installed-compared")?;
            Ok(is_same)
        })?;
        let Some((true, approval)) = compared else {
            return Ok(None);
        };
        let fact = witness::approved_fact(&approval).map(str::to_owned);
        self.compared = Some(approval);
        Ok(fact)
    }
}

/// The destination state the caller approved.
#[derive(Default)]
pub enum Expected {
    #[default]
    Any,
    Missing,
    /// As `Missing`, and the file is created in one step that replaces nothing. A volume that cannot do that
    /// answers with a conflict.
    New,
    /// As `New`, for a name that this Save makes up (`lease::fresh`), with its lock if there is one. Nobody else can
    /// know it before the file is there, and then its Save can be under way. So this one looks for nothing beside it.
    Fresh(#[allow(dead_code, reason = "held, never read")] Option<lease::DestinationLock>),
    Version(String),
}

impl Expected {
    pub fn version(&self) -> Option<&str> {
        match self {
            Self::Any | Self::Missing | Self::New | Self::Fresh(_) => None,
            Self::Version(version) => Some(version),
        }
    }

    fn matches(&self, found: Option<&str>) -> bool {
        match self {
            Self::Any => true,
            Self::Missing | Self::New | Self::Fresh(_) => found.is_none(),
            Self::Version(expected) => witness::same(found, Some(expected)),
        }
    }

    /// Whether the file at `destination` is the approved one. Under another time or other numbers its bytes
    /// decide, where they are known: that reads the whole file.
    fn is_at(&self, destination: &Path, original: Option<&Original>) -> io::Result<bool> {
        let found = witness::path_fact(destination)?;
        if self.matches(found.as_deref()) {
            return Ok(true);
        }
        match original {
            Some(original) if witness::same_length(found.as_deref(), self.version()) => {
                original.compare(destination)
            }
            _ => Ok(false),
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
    /// Reads the whole file. One that changes meanwhile counts as different.
    pub(super) fn compare(&self, path: &Path) -> io::Result<bool> {
        match self {
            Self::Copy(copy) => Ok(witness::read_unchanged(path, |file, length| {
                Ok(length == copy.length && witness::same_as_file(&copy.path, file, length)?)
            })? == Some(true)),
            Self::Content(content) => witness::holds(path, content),
        }
    }

    /// As `compare`, by a single read, which is enough to show a document but not to replace the file. One
    /// of another length is not read. `lasting` takes the `witness::Seen::lasting` of a file that is the same.
    fn compare_once(&self, path: &Path, lasting: &mut Option<String>) -> io::Result<bool> {
        let read = witness::read_once(path, |file, length| match self {
            Self::Copy(copy) => {
                Ok(length == copy.length && witness::same_as_file(&copy.path, file, length)?)
            }
            Self::Content(content) => Ok(content.starts_with(&format!("content-v2:{length}:"))
                && witness::content_of_file(file, length)? == *content),
        })?;
        let is_same = matches!(read, Some((true, _)));
        *lasting = read.and_then(|(_, look)| look).filter(|_| is_same);
        Ok(is_same)
    }

    /// As `compare`. A file that cannot be read counts as different, so it is kept.
    pub(super) fn is_at(&self, path: &Path) -> bool {
        self.compare(path).unwrap_or_else(|error| {
            log::warn!("Cannot compare a replaced file, so it is kept: {error}");
            false
        })
    }

    pub(super) fn of_version(version: Option<&str>) -> Option<Self> {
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
/// carries, or `original`. Only `Same` allows naming the baseline anew. Bytes that are known always decide,
/// by a read of the whole file: equal metadata counts only where nothing is known of them.
pub fn judge(path: &Path, baseline: &str, original: Option<Original>) -> io::Result<Destination> {
    judge_by(path, baseline, original, |known| known.compare(path))
}

/// As `judge`, to show the document after a crash: reads the file once. A Save judges it again. With the
/// `witness::Seen::lasting` of the file, where a read proved it to be `Same`.
pub fn judge_to_show(
    path: &Path,
    baseline: &str,
    original: Option<Original>,
) -> io::Result<(Destination, Option<String>)> {
    let mut lasting = None;
    let found = judge_by(path, baseline, original, |known| {
        known.compare_once(path, &mut lasting)
    })?;
    Ok((found, lasting))
}

fn judge_by(
    path: &Path,
    baseline: &str,
    original: Option<Original>,
    mut compare: impl FnMut(&Original) -> io::Result<bool>,
) -> io::Result<Destination> {
    let known = Original::of_version(Some(baseline)).or(original);
    for _ in 0..2 {
        let Some(fact) = witness::path_fact(path)? else {
            return Ok(Destination::Missing);
        };
        let Some(known) = &known else {
            return Ok(if witness::same(Some(&fact), Some(baseline)) {
                Destination::Same(fact)
            } else if witness::same_version(Some(&fact), Some(baseline)) {
                Destination::Unproven
            } else {
                Destination::Other
            });
        };
        if !compare(known)? {
            break;
        }
        // The bytes just read are those of `fact` only if nothing changed the file meanwhile.
        if witness::path_fact(path)?.as_deref() == Some(&*fact) {
            return Ok(Destination::Same(fact));
        }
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

pub(super) const RESERVED: &str = "evbReservedFile";
pub(super) const CONTENT: &str = "evbStagedContent";
const FOLDER: &str = "evbSaveFolder";
const BEFORE: &str = "evbReplacedFile";

/// Folder identity is independent of the directory's changing size and modification time.
fn folder_id(folder: &Path) -> io::Result<String> {
    fsio::assert_no_symlink(folder)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // A drop folder may allow creation and traversal but forbid listing.
        let meta = fs::symlink_metadata(folder)?;
        if !meta.is_dir() {
            return Err(fsio::invalid("expected the Save folder"));
        }
        Ok(format!("{}:{}", meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let file = witness::open_for_metadata(folder)?;
        if !file.metadata()?.is_dir() {
            return Err(fsio::invalid("expected the Save folder"));
        }
        let stat = witness::stat(&file)?;
        Ok(format!("{}:{}", stat.dev, stat.ino))
    }
}

/// No future probe can prove that a folder with no recorded id is the same one.
pub(super) fn unknown_folder(record: &PendingPublish) -> bool {
    record
        .extra
        .get(FOLDER)
        .and_then(|value| value.as_str())
        .is_some_and(|id| id.ends_with(":0"))
}

pub(super) fn check_folder(record: &PendingPublish, folder: &Path) -> io::Result<()> {
    if let Some(saved) = record.extra.get(FOLDER) {
        let found = folder_id(folder)?;
        if saved.as_str() != Some(&found) {
            return Err(io::ErrorKind::NotConnected.into());
        }
    } else if !fs::metadata(folder)?.is_dir() {
        return Err(io::ErrorKind::NotConnected.into());
    }
    Ok(())
}

#[cfg(windows)]
fn sync_recovery(folder: &Path) -> io::Result<()> {
    fsio::sync_dir(folder)
}

#[cfg(unix)]
fn sync_recovery(folder: &Path) -> io::Result<()> {
    // A drop folder may allow traversal and creation but no read handle.
    // Once opened, a permission failure during the flush is a real failure.
    let directory = match fs::File::open(folder) {
        Err(error) if error.raw_os_error() == Some(libc::EACCES) => return Ok(()),
        result => result?,
    };
    match drill::point("settle-sync").and_then(|()| fsio::sync_file(&directory)) {
        // Some Unix volumes can flush files but do not implement directory fsync.
        Err(error)
            if matches!(
                error.raw_os_error(),
                Some(libc::EINVAL | libc::ENOTSUP | libc::ENOTTY | libc::ENOSYS)
            ) =>
        {
            Ok(())
        }
        result => result,
    }
}

/// Reserve the empty file by name and identity, then record the witness before replacement.
pub struct Journal<'a> {
    pub reserve: &'a mut dyn FnMut(&Path, Reservation) -> Result<(), StoreError>,
    pub stage: &'a mut dyn FnMut(&str, &str) -> Result<(), StoreError>,
}

pub type Reservation = serde_json::Map<String, serde_json::Value>;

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
    if !fsio::entry(&displaced).is_err_and(|error| fsio::is_name_refused(&error)) {
        return displaced;
    }
    let digest = witness::hex(&Sha256::digest(name.as_bytes())[..8]);
    destination.with_file_name(format!(".{digest}.evb-replaced"))
}

/// Whether a publish to a place that cannot be told may have left a version of the file under a name that only
/// its record gives. Only lists the folder.
pub(super) fn may_have_left(destination: &str, temp: Option<&str>) -> bool {
    let folder = Path::new(destination).parent();
    let Some(folder) = folder.filter(|folder| folder.to_str().is_some_and(is_place)) else {
        return true;
    };
    let folder = folder.to_owned();
    let temp = temp.filter(|temp| is_place(temp)).map(str::to_owned);
    if reach::is_known_silent(Path::new(destination)) || reach::is_known_silent(&folder) {
        return true;
    }
    // A plain limit. The folder can answer from memory for ever while its list never comes.
    let asked = folder.clone();
    let left = reach::within(&asked, reach::BRIEF, move || {
        holds_left(&folder, temp.as_deref())
    });
    left.unwrap_or_else(|| {
        reach::give_up(&asked);
        true
    })
}

fn holds_left(folder: &Path, temp: Option<&str>) -> bool {
    if temp.is_some_and(staging_may_remain) {
        return true;
    }
    let is_moved_aside = |name: &str| {
        let backup = name.rsplit_once(".bak-").map(|(_, id)| id);
        name.starts_with('.') && name.ends_with(".evb-replaced")
            || backup.is_some_and(|id| id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    // A folder that is away or cannot be read says nothing.
    fs::read_dir(folder).map_or(true, |mut entries| {
        entries.any(|entry| {
            entry.map_or(true, |entry| {
                is_moved_aside(&entry.file_name().to_string_lossy())
            })
        })
    })
}

/// `buildOutputFileNameWithSuffix`: `stem<suffix>.ext` within the file-name byte limit.
pub(crate) fn name_with_suffix(file_name: &str, suffix: &str) -> io::Result<String> {
    name_within(MAX_PATH_COMPONENT_BYTES, file_name, suffix)
}

fn name_within(limit: usize, file_name: &str, suffix: &str) -> io::Result<String> {
    let extension = match file_name.rfind('.') {
        Some(dot) if dot > 0 && file_name != ".." => &file_name[dot..],
        _ => "",
    };
    let stem = &file_name[..file_name.len() - extension.len()];
    let tail = format!("{suffix}{extension}");
    if tail.len() > limit {
        return Err(fsio::invalid(
            "output filename suffix exceeds the file name limit",
        ));
    }
    let mut kept = String::new();
    for character in stem.chars() {
        if kept.len() + character.len_utf8() > limit - tail.len() {
            break;
        }
        kept.push(character);
    }
    Ok(format!("{kept}{tail}"))
}

/// `keepOriginalBeside`: moves `source` to "<stem> (original)<ext>", then "(original 2)" and on, never over
/// another file. A taken name that already is this file (a move a crash cut short) is used. Where the volume
/// takes no name that long, the stem gives way: a name as long as that of `target` is one it takes.
pub fn keep_original_beside(source: &Path, target: &Path) -> io::Result<PathBuf> {
    keep_beside(source, target, None, &mut None)
}

fn keep_beside(
    source: &Path,
    target: &Path,
    mut retained_sources: Option<&mut Vec<PathBuf>>,
    linked: &mut Option<PathBuf>,
) -> io::Result<PathBuf> {
    if !fsio::regular_file(source)? {
        return Err(replace::changed());
    }
    fsio::regular_file(target)?;
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let mut limit = MAX_PATH_COMPONENT_BYTES;
    let mut lost = 0;
    let mut get_lost = |error| {
        lost += 1;
        if lost > 8 { Err(error) } else { Ok(()) }
    };
    for copy in 1u32.. {
        let suffix = if copy == 1 {
            " (original)".to_string()
        } else {
            format!(" (original {copy})")
        };
        let mut kept = target.with_file_name(name_within(limit, &name, &suffix)?);
        let mut found = fsio::entry(&kept);
        if limit > name.len() && found.as_ref().is_err_and(fsio::is_name_refused) {
            limit = name.len();
            kept = target.with_file_name(name_within(limit, &name, &suffix)?);
            found = fsio::entry(&kept);
        }
        // Skip occupied numbers without waiting on another writer. An
        // installed staging retry may need to report an unproved source.
        if found.is_ok() && matches!(fsio::is_proved_same_file(&kept, source), Ok(false)) {
            continue;
        }
        let _lock = match lease::beside(&kept) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                get_lost(error)?;
                continue;
            }
            lock => lock?,
        };
        let was_free = found.is_err();
        if fsio::entry(&kept).is_err_and(|error| error.kind() == io::ErrorKind::NotFound) {
            let moved = if retained_sources.is_some() {
                fsio::create_from(source, &kept)
            } else {
                fsio::move_for_keep(source, &kept, fsio::Keep::New)
            };
            match moved {
                Ok(left) => {
                    if let Some(retained) = retained_sources.as_deref_mut() {
                        retained.extend(left);
                    } else if let Some(left) = left {
                        *linked = Some(kept);
                        return Ok(left);
                    }
                    return Ok(kept);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        match fsio::is_proved_same_file(&kept, source) {
            Ok(true) => {
                drill::point("kept-proved")?;
                fsio::finish_keep(source, &kept)?;
                return Ok(kept);
            }
            // A staging retry after a failed flush may see the link we just made.
            Err(error)
                if retained_sources.is_some() && error.kind() == io::ErrorKind::Unsupported =>
            {
                return Ok(source.to_owned());
            }
            _ if was_free && fsio::lacks_identity(source) => {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            _ if was_free => get_lost(io::ErrorKind::AlreadyExists.into())?,
            _ => {}
        }
    }
    unreachable!("the copy counter is unbounded")
}

/// `settleDisplacedOriginal`: puts the displaced file back when the save never installed its bytes, removes
/// it when its bytes are the `original` and the destination then holds what the save `installed`, and otherwise
/// keeps it beside the destination. Returns where it was kept. Without an `original` the metadata of `baseline`
/// decides. `kept`: the attributes the new file took from the displaced
/// one, which the reader may have changed until the replacement. `staging`: the free name the staged copy had.
fn settle_displaced(
    destination: &Path,
    baseline: Option<&str>,
    installed: Option<&mut Installed>,
    original: Option<&Original>,
    kept: Option<&attributes::Attributes>,
    staging: Option<&Path>,
    linked: &mut Option<PathBuf>,
) -> io::Result<Option<PathBuf>> {
    let displaced = displaced_path(destination);
    let destination_exists = fsio::regular_file(destination)?;
    if !fsio::regular_file(&displaced)? {
        return Ok(None);
    }
    let Some(found) = witness::path_fact(&displaced)? else {
        return Ok(None);
    };
    if !destination_exists {
        match fsio::move_for_keep(&displaced, destination, fsio::Keep::Restore) {
            Ok(left) => {
                if left.is_some() {
                    *linked = Some(destination.to_owned());
                }
                fsio::sync_parent(destination);
                return Ok(left);
            }
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
            Err(_) if fsio::is_proved_same_file(destination, &displaced).unwrap_or(false) => {
                fsio::remove_file(&displaced)?;
                fsio::sync_parent(destination);
                return Ok(None);
            }
            // Another file appeared at the destination meanwhile: never overwrite it.
            Err(_) => return keep_beside(&displaced, destination, None, linked).map(Some),
        }
    }
    // In doubt it is another file: its bytes decide below, or it is kept.
    if fsio::is_proved_same_file(destination, &displaced).unwrap_or(false) {
        fsio::remove_file(&displaced)?;
        fsio::sync_parent(destination);
        return Ok(None);
    }
    let known = || match original {
        Some(original) => original.is_at(&displaced),
        None => witness::same(Some(&found), baseline),
    };
    // The new file is looked at last: reading the replaced one can take long.
    if let Some(installed) = installed
        && known()
        && installed.witness().is_some()
    {
        if let Some(kept) = kept {
            installed.stamp.renew(destination, || {
                io::Result::Ok(attributes::follow(kept, &displaced, destination))
            })?;
        }
        // A share, and a FAT volume under Windows, keeps the name of a removed file while a program has it
        // open, as this one has what it opened, and the next Save needs this name. The record names the other.
        if witness::path_fact(&displaced)?.as_ref() != Some(&found) {
            return Ok(Some(displaced));
        }
        let removed =
            staging.filter(|staging| fsio::rename_to_missing(&displaced, staging).is_ok());
        let path = removed.unwrap_or(&displaced);
        // A retry refusal can mean the name has already changed hands.
        let before = witness::path_fact(path)?.ok_or_else(replace::changed)?;
        drill::point("s5-set-aside")?;
        if witness::path_fact(path)?.as_ref() != Some(&before) {
            return Ok(Some(path.to_owned()));
        }
        if let Err(error) = fsio::remove_file(path) {
            // A lock can outlast the unlink proof. Never retry deletion on weaker evidence.
            if installed.compare()?.is_none() || !fsio::regular_file(path)? {
                return Err(error);
            }
            let now = witness::path_fact(path)?.ok_or_else(replace::changed)?;
            if !owns_reservation(&before, &now)
                || now != before
                || original.is_some_and(|original| !original.is_at(path))
            {
                return Ok(Some(path.to_owned()));
            }
            let kept = match keep_original_beside(path, destination) {
                Ok(kept) => kept,
                Err(_) if fsio::regular_file(path)? => path.to_owned(),
                Err(error) => return Err(error),
            };
            fsio::sync_parent(destination);
            return Ok(Some(kept));
        }
        fsio::sync_parent(destination);
        return Ok(None);
    }
    keep_beside(&displaced, destination, None, linked).map(Some)
}

/// Puts back or keeps beside the destination what a Save that failed or never finished moved aside.
fn keep_displaced(destination: &Path, linked: &mut Option<PathBuf>) -> io::Result<Option<PathBuf>> {
    settle_displaced(destination, None, None, None, None, None, linked)
}

pub(super) fn staging_may_remain(temp: &str) -> bool {
    #[cfg(test)]
    reach::drills::wait(Path::new(temp));
    fsio::regular_file(Path::new(temp)).unwrap_or(true)
}

/// Result of settling an interrupted publish (`settleInterruptedPublish`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settled {
    pub witness: Option<String>,
    pub kept_originals: Vec<PathBuf>,
    /// Kept names must still be reported when the folder could not be flushed.
    pub durable: bool,
}

/// `settleInterruptedPublish`: ends what an interrupted publish left at its destination and answers the
/// destination's witness afterwards, along with any kept-original files moved beside it (ED-24).
/// `expected` is the content the publish was to install. The witness names it only where the destination holds
/// it: after a crash another program can have changed the file since, with its size, time and id as they were,
/// and a rename can renumber it. Errors while the destination cannot be read, so the record stays for later.
///
/// A Save removes the version it replaced before anyone hears that it is done. One that is still here belongs to
/// a Save that failed or never finished, even where the new bytes are installed, so it is never removed.
pub fn settle(
    record: &PendingPublish,
    mut expected: Option<&mut dyn FnMut() -> io::Result<String>>,
) -> io::Result<Settled> {
    let destination = Path::new(&record.destination);
    let folder = destination
        .parent()
        .ok_or_else(|| fsio::invalid("missing Save folder"))?;
    let verify =
        || check_folder(record, folder).map_err(|_| io::Error::from(io::ErrorKind::NotConnected));
    verify()?;
    let _lock = lease::lock_destination(destination)?;
    verify()?;
    fsio::regular_file(destination)?;
    replace::recover(destination)?;
    let published = record.witness.as_deref();
    let field = |key: &str| record.extra.get(key).and_then(|value| value.as_str());
    let reserved = field(RESERVED).or(published);
    let content = field(CONTENT);
    let prior = field(BEFORE).or(record.baseline.as_deref());
    let is_original = |path: &Path, found: &str| {
        if let Some(prior) = prior
            && witness::file_id(prior).is_some()
        {
            return owns_reservation(prior, found);
        }
        record
            .baseline
            .as_deref()
            .and_then(witness::content_fact)
            .is_some_and(|content| witness::holds(path, content).unwrap_or(false))
    };
    let mut kept_originals = Vec::new();
    let mut staging_removed = Ok(());
    if let Some(temp) = record.temp.as_deref().map(Path::new) {
        let ours = temp.parent() == destination.parent()
            && temp
                .file_name()
                .is_some_and(|name| replace::is_sibling_temp_name(&name.to_string_lossy()));
        if ours && fsio::regular_file(temp)? {
            let found = witness::path_fact(temp)?.ok_or_else(replace::changed)?;
            let same_id = reserved.is_some_and(|fact| owns_reservation(fact, &found));
            let no_id = reserved.is_some_and(|fact| witness::file_id(fact).is_none())
                && witness::file_id(&found).is_none();
            let matches_content =
                || content.is_some_and(|known| witness::holds(temp, known).unwrap_or(false));
            if record.is_installed() {
                let same = match fsio::is_proved_same_file(temp, destination) {
                    Err(error) if error.kind() == io::ErrorKind::Unsupported => false,
                    same => same?,
                };
                if !same {
                    drill::point("settle-apart")?;
                }
                fsio::regular_file(destination)?;
                if fsio::regular_file(temp)? {
                    if !(same_id || witness::file_id(&found).is_none())
                        || !matches_content()
                        || witness::path_fact(temp)?.as_ref() != Some(&found)
                    {
                        kept_originals.push(temp.to_owned());
                    } else if same {
                        staging_removed = fsio::remove_file(temp);
                    } else {
                        // Creating the visible copy completes the keep. A link can
                        // succeed without enough evidence to unlink its source.
                        let kept =
                            keep_beside(temp, destination, Some(&mut kept_originals), &mut None)?;
                        kept_originals.push(kept);
                    }
                }
            } else {
                // A full staged copy needs both the reservation and its bytes. Earlier
                // records can still get the content proof from their working revision.
                let staged = match published {
                    None => same_id,
                    Some(_) if same_id || no_id => {
                        let known = content
                            .map(str::to_owned)
                            .or_else(|| expected.as_mut().and_then(|read| read().ok()));
                        known.is_some_and(|known| witness::holds(temp, &known).unwrap_or(false))
                    }
                    _ => false,
                };
                if staged && witness::path_fact(temp)?.as_ref() == Some(&found) {
                    staging_removed = fsio::remove_file(temp);
                } else if published.is_some() && is_original(temp, &found) {
                    // An interrupted exchange can leave the displaced version at the staging name.
                    kept_originals.push(keep_original_beside(temp, destination)?);
                } else {
                    kept_originals.push(temp.to_owned());
                }
            }
        }
    }
    let after = witness::path_fact(destination)?;
    let mut installed_content = None;
    if let (Some(found), Some(expected)) = (&after, expected)
        && witness::same_length(Some(found), published)
        && let Some((content, approval)) =
            witness::read_approved(destination, witness::content_of_file)?
        && witness::approved_fact(&approval) == Some(found)
        && expected().is_ok_and(|expected| expected == content)
    {
        installed_content = Some(content);
    }
    let displaced = displaced_path(destination);
    if field(FOLDER).is_some()
        && fsio::regular_file(&displaced)?
        && !witness::path_fact(&displaced)?.is_some_and(|found| is_original(&displaced, &found))
    {
        kept_originals.push(displaced);
    } else {
        kept_originals.extend(keep_displaced(destination, &mut None)?);
    }
    let last = witness::path_fact(destination)?;
    verify()?;
    staging_removed?;
    let durable = sync_recovery(folder).is_ok();
    let witness = match installed_content {
        Some(content) if last == after => last.map(|fact| format!("{fact} {content}")),
        _ => last,
    };
    Ok(Settled {
        durable,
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

fn owns_reservation(reserved: &str, found: &str) -> bool {
    witness::file_id(reserved).is_some_and(|id| Some(id) == witness::file_id(found))
}

/// A same-size write can leave the timestamp unchanged. Compare the full logical revision, which
/// may be shorter than its backing file, and recheck the staging name after reading it. Returns the
/// SHA-256 of the bytes.
fn check_staged(source: &Source<'_>, temp: &Path, fact: &str) -> io::Result<String> {
    let Some(stat) = witness::path_stat(temp)? else {
        return Err(replace::changed());
    };
    if stat.size != source.length || stat.fact() != fact {
        return Err(replace::changed());
    }
    let Some(sha256) = witness::same_bytes_hash(source.path, temp, source.length)? else {
        return Err(replace::changed());
    };
    if witness::path_fact(temp)?.as_deref() != Some(fact) {
        return Err(replace::changed());
    }
    Ok(sha256)
}

struct VisibleVersion {
    id: Option<(u64, u64)>,
    content: String,
}

impl VisibleVersion {
    fn read(path: &Path) -> io::Result<Option<Self>> {
        // The visible copy was a regular file. A folder or symlink in its
        // place is another entry. Never follow it or relax the hidden check.
        if fsio::entry(path).is_ok_and(|entry| !entry.is_file()) || !fsio::regular_file(path)? {
            return Ok(None);
        }
        let (content, approval) =
            witness::read_approved(path, witness::content_of_file)?.ok_or_else(replace::changed)?;
        Ok(Some(Self {
            id: witness::file_id(&approval),
            content,
        }))
    }

    fn differs(&self, other: &Self) -> bool {
        self.content != other.content || self.id.zip(other.id).is_some_and(|(a, b)| a != b)
    }
}

/// The two names can already hold different bytes when the unlink fails.
pub struct BlockedBackup {
    visible: PathBuf,
    version: Option<VisibleVersion>,
    content: String,
}

impl BlockedBackup {
    fn retry(&self, displaced: &Path) -> io::Result<()> {
        if !fsio::regular_file(displaced)? {
            return Ok(());
        }
        let _lock = lease::beside(&self.visible)?;
        let Some(current) = VisibleVersion::read(&self.visible)? else {
            return Ok(());
        };
        // A missing or replaced copy frees Save to make a new exclusive keep.
        // A mismatch between the two names alone does not prove a replacement.
        if self
            .version
            .as_ref()
            .is_some_and(|old| old.differs(&current))
            || !witness::holds(displaced, &self.content)?
        {
            return Ok(());
        }
        // Only the ordinary same-file proof permits removal, even on a retry.
        fsio::finish_keep(displaced, &self.visible)
    }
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
    blocked: &mut BTreeMap<PathBuf, BlockedBackup>,
) -> Result<Outcome, StoreError> {
    let is_fresh = matches!(expected, Expected::Fresh(_));
    let _lock = (!is_fresh)
        .then(|| lease::lock_destination(destination))
        .transpose()?;
    let approved = Original::of_version(expected.version());
    let original = original.or(approved.as_ref());
    // Another document may have left it, or a Save reported as failed: it is not this Save's to remove.
    let displaced = displaced_path(destination);
    if !is_fresh {
        if let Some(previous) = blocked.get(&displaced) {
            previous
                .retry(&displaced)
                .map_err(|_| StoreError::NameTaken)?;
            blocked.remove(&displaced);
        }
        let mut linked = None;
        if matches!(expected, Expected::Missing)
            && replace::inspect(destination) == PathState::Missing
            && replace::inspect(&displaced) == PathState::File
        {
            // The reader chose a free name: an old version put back there would refuse this Save.
            kept_originals.push(keep_beside(&displaced, destination, None, &mut linked)?);
        } else {
            kept_originals.extend(keep_displaced(destination, &mut linked)?);
        }
        // A retained name is still occupied. Never reuse it as this Save's backup.
        if let Some(visible) = linked {
            if fsio::regular_file(&displaced).unwrap_or(false)
                && let Ok(Some((content, _))) =
                    witness::read_approved(&displaced, witness::content_of_file)
            {
                let version = VisibleVersion::read(&visible).ok().flatten();
                blocked.insert(
                    displaced,
                    BlockedBackup {
                        visible,
                        version,
                        content,
                    },
                );
            }
            return Err(StoreError::NameTaken);
        }
    }
    fsio::assert_no_symlink(destination)?;
    let existing = witness::path_fact(destination)?;
    if !expected.is_at(destination, original)? {
        return Ok(Outcome::Conflict {
            kept_original: None,
        });
    }
    if replace::inspect(destination) == PathState::File {
        assert_writable(destination)?;
    }
    let parent = destination
        .parent()
        .ok_or_else(|| fsio::invalid("missing Save folder"))?;
    let folder = folder_id(parent)?;
    let temp = replace::sibling_temp(destination);
    reach::still_wanted()?;
    let mut file =
        fsio::private_file(OpenOptions::new().write(true).create_new(true)).open(&temp)?;
    let reserved = match drill::point("s3-metadata").and_then(|()| witness::metadata_fact(&file)) {
        Ok(fact) => fact,
        Err(error) => {
            kept_originals.push(temp);
            return Err(error.into());
        }
    };
    let mut staged: Option<String> = None;
    let result = (|| -> Result<Outcome, StoreError> {
        if folder_id(parent)? != folder {
            return Err(replace::changed().into());
        }
        let mut reservation = Reservation::new();
        reservation.insert(RESERVED.into(), reserved.as_str().into());
        reservation.insert(FOLDER.into(), folder.as_str().into());
        if let Some(before) = existing.as_deref() {
            reservation.insert(BEFORE.into(), before.into());
        }
        (journal.reserve)(&temp, reservation)?;
        drill::point("s3-reserved")?;
        let mut input = fs::File::open(source.path)?.take(source.length);
        let mut hash = witness::ContentHasher::default();
        let mut buffer = vec![0; 4 * witness::BLOCK_BYTES];
        while input.limit() > 0 {
            let n = input.read(&mut buffer)?;
            if n == 0 {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
            }
            reach::still_wanted()?;
            file.write_all(&buffer[..n])?;
            hash.update(&buffer[..n]);
        }
        let content = hash.finish();
        #[cfg(windows)]
        drop(file);
        if witness::file_id(&reserved).is_some()
            && !witness::path_fact(&temp)?.is_some_and(|found| owns_reservation(&reserved, &found))
        {
            return Err(replace::changed().into());
        }
        let kept = existing
            .is_some()
            .then(|| attributes::keep(destination, &temp));
        drill::point("s3-copied")?;
        // Finalize the reserved handle before prepare syncs it and before any promotion.
        #[cfg(unix)]
        if existing.is_none() {
            use std::os::unix::fs::PermissionsExt;
            let mode = input.get_ref().metadata()?.permissions().mode() & 0o666;
            reach::still_wanted()?;
            file.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        let fact = witness::path_fact(&temp)?.ok_or_else(|| fsio::invalid("staging vanished"))?;
        if witness::file_id(&reserved).is_some() && !owns_reservation(&reserved, &fact) {
            return Err(replace::changed().into());
        }
        staged = Some(fact.clone());
        (journal.stage)(&fact, &content)?;
        drill::point("s3-staged")?;
        let backup;
        let target = match expected {
            // Do not give a late arrival the revision's rights.
            #[cfg(unix)]
            Expected::Any if existing.is_none() => Target::Missing,
            Expected::Any => Target::Any,
            Expected::Missing => Target::Missing,
            Expected::New => Target::New,
            Expected::Fresh(_) => Target::Fresh,
            Expected::Version(_) => {
                backup = displaced_path(destination);
                Target::BackUp(&backup)
            }
        };
        let mut sha256 = None;
        let replaced = replace::atomic_replace(&temp, destination, target, &mut || {
            if folder_id(parent)? != folder {
                return Err(replace::changed());
            }
            sha256 = Some(check_staged(&source, &temp, &fact)?);
            if matches!(expected, Expected::Any) {
                return assert_writable(destination);
            }
            if !expected.is_at(destination, original)? {
                return Err(replace::changed());
            }
            if existing.is_some() {
                assert_writable(destination)?;
            }
            Ok(())
        });
        let replace::Replaced { lost_rights, stamp } = match replaced {
            Err(error) if replace::is_changed(&error) => {
                return Ok(Outcome::Conflict {
                    kept_original: None,
                });
            }
            Err(error) => return Err(error.into()),
            Ok(replaced) => replaced,
        };
        drill::point("s4-replaced")?;
        let mut installed = Installed {
            destination: destination.into(),
            revision: source.path.into(),
            length: source.length,
            staged: fact,
            stamp,
            compared: None,
        };
        // A successful hard link can leave its source behind. Compare the
        // installed bytes independently before settling the displaced version.
        let linked = fsio::regular_file(&temp).unwrap_or(true);
        if linked && installed.compare()?.is_none() {
            return Err(replace::changed().into());
        }
        let kept_original = if is_fresh {
            None
        } else if linked {
            // The same refusal can leave the displaced version under its old name too.
            match keep_displaced(destination, &mut None) {
                Ok(kept) => kept,
                Err(_) if fsio::regular_file(&displaced)? => Some(displaced.clone()),
                Err(error) => return Err(error.into()),
            }
        } else {
            settle_displaced(
                destination,
                expected.version(),
                Some(&mut installed),
                original,
                kept.as_ref(),
                Some(&temp),
                &mut None,
            )?
        };
        Ok(if installed.witness().is_some() {
            if linked {
                kept_originals.push(temp.clone());
            }
            Outcome::Published {
                installed,
                sha256,
                kept_original,
                lost_rights,
            }
        } else {
            Outcome::Conflict { kept_original }
        })
    })();
    // The caller hears that this Save failed, so the version it moved aside gets a name of its own now. What
    // cannot be moved stays for `settle`.
    if !folder_id(parent).is_ok_and(|now| now == folder) {
        return Err(io::Error::from(io::ErrorKind::NotConnected).into());
    }
    if result.is_err() && !is_fresh {
        match keep_displaced(destination, &mut None) {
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
    let is_staged = |found: &str| {
        staged.as_deref().map_or_else(
            || owns_reservation(&reserved, found),
            |staged| {
                found == staged
                    && witness::read_unchanged(&temp, |file, length| {
                        Ok(length == source.length
                            && witness::same_as_file(source.path, file, length)?)
                    })
                    .is_ok_and(|same| same == Some(true))
            },
        )
    };
    // A successful promotion already attempted its unlink. Only recovery may
    // reconsider the leftover, with the installed record and its proof.
    let retained = matches!(&result, Ok(Outcome::Published { .. }))
        || matches!(&result, Ok(Outcome::Conflict { kept_original: Some(path) }) if path == &temp);
    if !retained
        && fsio::regular_file(&temp).unwrap_or(false)
        && fsio::regular_file(destination).is_ok()
        && drill::point("staged-removal").is_ok()
        && witness::path_fact(&temp).is_ok_and(|fact| fact.as_deref().is_some_and(is_staged))
    {
        let _ = fsio::remove_file(&temp);
    }
    if staged.is_none() && result.is_err() && fsio::regular_file(&temp).unwrap_or(false) {
        kept_originals.push(temp);
    }
    result
}
