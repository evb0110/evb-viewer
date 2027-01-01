//! Publication to files on this computer: `electron/file-access/documentPublication.ts`.
//!
//! The revision is copied beside the destination under a name the pending publish records before the file
//! exists. The journal uses the copy's metadata as the witness a rename keeps. Before replacement, the
//! copy's bytes are checked against the revision. A Save checks the destination against the baseline
//! as close to the replacement as it can and moves the replaced file aside. That file is deleted only
//! when it holds the bytes the document knows (`Original`). Size, time and file id can survive a change,
//! so other bytes stay beside the file as "(original)".

use super::kept_notices::{self, KeptCause, KeptOriginal};
use super::lease;
use super::manifest::PendingPublish;
use super::replace::{self, PathState, Target};
use super::{StoreError, access, attributes, drill, fsio, reach, witness};
use crate::bounded_json::is_place;
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

pub(crate) const MAX_PATH_COMPONENT_BYTES: usize = 255;

// Save and exports both know the file they replaced. Tell the live session only after
// publication succeeds, even when adopting the new name or recording the save fails.
type Replacement = (PathBuf, String);
static REPLACED: std::sync::OnceLock<futures::channel::mpsc::UnboundedSender<Replacement>> =
    std::sync::OnceLock::new();

pub(crate) fn replacements() -> futures::channel::mpsc::UnboundedReceiver<Replacement> {
    let (send, receive) = futures::channel::mpsc::unbounded();
    let _ = REPLACED.set(send);
    receive
}

pub(crate) fn report_replacement(path: &Path, before: Option<&str>, after: &str) {
    if let (Some(send), Some(before)) = (REPLACED.get(), before)
        && !witness::same(Some(before), Some(after))
    {
        let _ = send.unbounded_send((path.to_owned(), before.to_owned()));
    }
}

pub enum Outcome {
    Published {
        /// Asked once more right before the acknowledgement.
        installed: Installed,
        /// The SHA-256 of the bytes this publication wrote, whatever the destination holds since.
        sha256: Option<String>,
        kept_original: Option<KeptOriginal>,
        /// The volume refused the access rights the replaced file had of its own.
        lost_rights: bool,
    },
    Conflict {
        missing: bool,
        kept_original: Option<KeptOriginal>,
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
    /// The local swap stamp or the stamp checked against the revision.
    pub(super) verified: Option<String>,
    /// The approval of the file when its content was last compared and equal. Where it tells no last change, it
    /// proves nothing later, and the content is compared each time.
    compared: Option<String>,
}

impl Installed {
    /// The witness of the file while it holds what the Save approved. Reads it where the time of its last change
    /// moved or is not told, and where the move into place gave it another time or id.
    pub fn witness(&mut self) -> Option<String> {
        let seen = witness::Seen::at_path(&self.destination, true)
            .ok()
            .flatten()?;
        let found = seen.approval();
        let fact = seen.fact();
        let is_compared = self
            .compared
            .as_deref()
            .is_some_and(|compared| witness::proves_unchanged(compared, found));
        if is_compared || (fact == self.staged && self.stamp.proves(found)) {
            let fact = fact.to_owned();
            self.verified = seen.lasting();
            return Some(fact);
        }
        self.compare().ok().flatten()
    }

    /// The fact of the file if it holds the bytes of the revision and nothing changes it meanwhile.
    fn compare(&mut self) -> io::Result<Option<String>> {
        let lasting =
            witness::Seen::at_path(&self.destination, true)?.and_then(witness::Seen::lasting);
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
        self.verified = lasting.filter(|stamp| *stamp == approval);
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
    /// The same version, with a lasting local approval from when its bytes were known. Its volume keeps size, time
    /// and file id, so without an `Original` another file with these bytes is not the approved one.
    Stamped(String, String),
}

impl Expected {
    pub fn version(&self) -> Option<&str> {
        match self {
            Self::Any | Self::Missing | Self::New | Self::Fresh(_) => None,
            Self::Version(version) | Self::Stamped(version, _) => Some(version),
        }
    }

    fn matches(&self, found: Option<&str>) -> bool {
        match self {
            Self::Any => true,
            Self::Missing | Self::New | Self::Fresh(_) => found.is_none(),
            Self::Version(expected) | Self::Stamped(expected, _) => {
                witness::same(found, Some(expected))
            }
        }
    }

    /// At replacement an exact local stamp can stand for the bytes. File numbers alone cannot.
    fn is_at(
        &self,
        destination: &Path,
        original: Option<&Original>,
        verified: &mut Option<String>,
    ) -> io::Result<bool> {
        if let Some(stamp) = verified.as_deref()
            && witness::Seen::at_path(destination, true)?.is_some_and(|now| now.proves(stamp))
        {
            return Ok(true);
        }
        let found = witness::path_fact(destination)?;
        let Some(version) = self.version() else {
            return Ok(self.matches(found.as_deref()));
        };
        let Some(original) = original else {
            return if let Some(content) = witness::content_fact(version) {
                if matches!(self, Self::Stamped(..)) {
                    return Ok(
                        self.matches(found.as_deref()) && witness::holds(destination, content)?
                    );
                }
                Ok(witness::same_length(found.as_deref(), Some(version))
                    && witness::holds_choice(destination, content)?)
            } else {
                Ok(self.matches(found.as_deref()))
            };
        };
        if !witness::same_length(found.as_deref(), Some(version)) {
            return Ok(false);
        }
        // One read proves the bytes if the file was already lasting when that read began.
        if witness::Seen::at_path(destination, false)?
            .and_then(witness::Seen::lasting)
            .is_some()
        {
            if !original.compare_once(destination, verified)? {
                return Ok(false);
            }
            if verified.is_some() {
                return Ok(true);
            }
        }
        original.compare(destination)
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
pub fn judge(path: &Path, baseline: &str, original: Option<&Original>) -> io::Result<Destination> {
    judge_by(path, baseline, original, |known| known.compare(path))
}

/// As `judge`, to show the document after a crash: reads the file once. A Save judges it again. With the
/// `witness::Seen::lasting` after a read. The last flag reports a metadata-only match.
pub fn judge_to_show(
    path: &Path,
    baseline: &str,
    original: Option<&Original>,
) -> io::Result<(Destination, Option<String>, bool)> {
    let mut lasting = None;
    let mut metadata_only = true;
    let found = judge_by(path, baseline, original, |known| {
        metadata_only = false;
        known.compare_once(path, &mut lasting)
    })?;
    let metadata_only = metadata_only && matches!(&found, Destination::Same(_));
    Ok((found, lasting, metadata_only))
}

fn judge_by(
    path: &Path,
    baseline: &str,
    original: Option<&Original>,
    mut compare: impl FnMut(&Original) -> io::Result<bool>,
) -> io::Result<Destination> {
    let version = Original::of_version(Some(baseline));
    let known = version.as_ref().or(original);
    for _ in 0..2 {
        let Some(fact) = witness::path_fact(path)? else {
            return Ok(Destination::Missing);
        };
        let Some(known) = known else {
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
    if let Some(fact) = witness::approved_fact(version) {
        if let Some(content) = witness::content_fact(fact) {
            let approval = version.replacen(&format!(" {content}"), "", 1);
            return Ok(Expected::Stamped(fact.into(), approval));
        }
        let is_approved = || witness::is_approved(destination, Some(version));
        if !is_approved()? {
            return Ok(expected);
        }
        let stamp = witness::Seen::at_path(destination, false)?.and_then(witness::Seen::lasting);
        let length = fs::metadata(destination)?.len();
        let content = witness::content_of_path(destination, length)?;
        // The bytes just read are the approved ones only if nothing changed the file meanwhile.
        return Ok(if is_approved()? {
            let known = format!("{fact} {content}");
            if stamp.as_ref() == Some(version) {
                Expected::Stamped(known, version.clone())
            } else {
                Expected::Version(known)
            }
        } else {
            expected
        });
    }
    if witness::content_fact(version).is_some() {
        return Ok(expected);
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
/// before it exists, `stage` the witness the destination is about to have. `owe` names a version about to be kept
/// that the list of kept originals did not take, or with `false` one that did not get that name.
pub struct Journal<'a> {
    pub reserve: &'a mut dyn FnMut(&Path) -> Result<(), StoreError>,
    pub stage: &'a mut dyn FnMut(&str) -> Result<(), StoreError>,
    pub owe: Owe<'a>,
}

type Owe<'a> = &'a mut dyn FnMut(&Path, Option<(&Path, &str)>, KeptCause, bool) -> io::Result<()>;

/// `fileWitness`.
pub fn witness(destination: &Path, content: bool) -> io::Result<Option<String>> {
    witness::file_witness(destination, content)
}

fn displaced_name(destination: &Path, short: bool) -> String {
    let name = destination
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    if short {
        let digest = witness::hex(&Sha256::digest(name.as_bytes())[..8]);
        format!(".{digest}.evb-replaced")
    } else {
        format!(".{name}.evb-replaced")
    }
}

/// Where a save moves the file it replaces until it knows whose bytes those were. The volume decides
/// whether the usual name is too long, as limits differ: such a file gets a short name of its own.
pub fn displaced_path(destination: &Path) -> PathBuf {
    let displaced = destination.with_file_name(displaced_name(destination, false));
    if !fsio::entry(&displaced).is_err_and(|error| fsio::is_name_refused(&error)) {
        return displaced;
    }
    destination.with_file_name(displaced_name(destination, true))
}

/// Whether a publish to a place that cannot be told may have left a version of the file under a name that only
/// its record gives. Only lists the folder.
pub(super) fn may_have_left(destination: &str, temp: Option<&str>) -> bool {
    let folder = Path::new(destination).parent();
    let Some(folder) = folder.filter(|folder| folder.to_str().is_some_and(is_place)) else {
        return true;
    };
    let folder = folder.to_owned();
    let temp = temp.filter(|temp| is_place(temp)).map(PathBuf::from);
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

fn holds_left(folder: &Path, temp: Option<&Path>) -> bool {
    let is_left =
        |path: &Path| !fs::symlink_metadata(path).is_err_and(|error| fsio::is_missing(&error));
    if temp.is_some_and(is_left) {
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

fn file_extension(file_name: &str) -> &str {
    match file_name.rfind('.') {
        Some(dot) if dot > 0 && file_name != ".." => &file_name[dot..],
        _ => "",
    }
}

fn name_within(limit: usize, file_name: &str, suffix: &str) -> io::Result<String> {
    let extension = file_extension(file_name);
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
/// takes no name that long, the stem gives way: a name as long as that of `target` is one it takes. After too many
/// free names that it could not get, it leaves `source` where it is.
/// With a `cause` the list of kept originals has the name before the file does.
pub fn keep_original_beside(
    source: &Path,
    target: &Path,
    cause: Option<KeptCause>,
) -> io::Result<KeptOriginal> {
    keep_beside(source, target, cause, None, false, None)
}

/// The metadata and content witness of `source`, read undisturbed before an owed move is recorded.
fn source_witness(source: &Path) -> io::Result<String> {
    let Some(fact) = witness::path_fact(source)? else {
        return Err(io::ErrorKind::NotFound.into());
    };
    let Some((content, _)) = witness::read_once(source, witness::content_of_file)? else {
        return Err(replace::changed());
    };
    if witness::path_fact(source)?.as_deref() != Some(fact.as_str()) {
        return Err(replace::changed());
    }
    Ok(format!("{fact} {content}"))
}

/// Whether `source` still holds `witness` and `kept` is absent in a reachable parent folder.
fn failed_before_move(source: &Path, kept: &Path, witness: &str) -> bool {
    let reachable = || {
        kept.parent()
            .is_some_and(|dir| !dir.as_os_str().is_empty() && fs::metadata(dir).is_ok())
    };
    if !reachable() {
        return false;
    }
    let source_stayed = witness::path_fact(source)
        .ok()
        .flatten()
        .is_some_and(|now| witness::same(Some(&now), Some(witness)));
    let kept_missing =
        fs::symlink_metadata(kept).is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
    source_stayed && kept_missing && reachable()
}

/// Where the list takes nothing, `owe` gets the name before the file does. Without it, or when that fails too,
/// `source` stays where it is; with `allow_left_owed` an owed notice naming `source` is returned instead of failing.
pub(crate) fn keep_beside(
    source: &Path,
    target: &Path,
    cause: Option<KeptCause>,
    mut owe: Option<Owe<'_>>,
    allow_left_owed: bool,
    folder: Option<&Path>,
) -> io::Result<KeptOriginal> {
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let mut limit = MAX_PATH_COMPONENT_BYTES;
    let mut lost = 0;
    let mut get_lost = |error| {
        lost += 1;
        if lost > 8 { Err(error) } else { Ok(()) }
    };
    let pending = match folder {
        Some(dir) => kept_notices::pending_link(dir, source)?,
        None => None,
    };
    let same = if folder.is_some() {
        fsio::linked
    } else {
        fsio::is_proved_same_file
    };
    for copy in 1u32.. {
        let suffix = if copy == 1 {
            " (original)".to_string()
        } else {
            format!(" (original {copy})")
        };
        let mut kept = target.with_file_name(name_within(limit, &name, &suffix)?);
        let found = if let Some(path) = &pending {
            // A receipt may only finish the same link, never authorize installing a file.
            kept = path.clone();
            true
        } else {
            let mut found = fsio::entry(&kept);
            if limit > name.len() && found.as_ref().is_err_and(fsio::is_name_refused) {
                limit = name.len();
                kept = target.with_file_name(name_within(limit, &name, &suffix)?);
                found = fsio::entry(&kept);
            }
            if found.is_ok() && !same(&kept, source).unwrap_or(false) {
                continue;
            }
            found.is_ok()
        };
        // Held until the other name is gone: another Save may take this one as soon as it is there.
        let _lock = match lease::beside(&kept) {
            Err(error) if pending.is_none() && error.kind() == io::ErrorKind::AlreadyExists => {
                get_lost(error)?;
                continue;
            }
            lock => lock?,
        };
        if pending.is_some() && !same(&kept, source)? {
            return Err(replace::changed());
        }
        let mut owed = None;
        let mut from_witness = None;
        let mut notice = None;
        if let Some(cause) = cause {
            let (expected, written) = kept_notices::expect(folder, target, source, &kept, cause);
            if let Err(error) = written {
                let written = match &mut owe {
                    Some(owe) => source_witness(source).and_then(|witness| {
                        owe(&kept, Some((source, &witness)), cause, true)?;
                        from_witness = Some(witness);
                        Ok(())
                    }),
                    None if allow_left_owed && expected.is_owed() => {
                        return Ok(expected.at(source.to_owned()));
                    }
                    None => Err(error),
                };
                written?;
                owed = Some(cause);
            }
            notice = Some(expected);
            drill::point("kept-listed")?;
        }
        let finish = |notice: Option<KeptOriginal>, kept: PathBuf| {
            let notice =
                notice.unwrap_or_else(|| KeptOriginal::new(target, kept, KeptCause::OtherProgram));
            if cause.is_some() && owed.is_none() {
                kept_notices::established(&notice);
            }
            notice
        };
        if !found {
            let install = if folder.is_some() {
                fsio::move_exclusive
            } else {
                fsio::move_to_new
            };
            match install(source, &kept) {
                Ok(()) => return Ok(finish(notice, kept)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    if let Some((owe, cause)) = owe.as_mut().zip(owed)
                        && let Some(witness) = from_witness.as_deref()
                        && failed_before_move(source, &kept, witness)
                    {
                        let _ = owe(&kept, Some((source, witness)), cause, false);
                    }
                    return Err(error);
                }
            }
        }
        // Again, now that no other Save can replace it before the other name is gone. A share can also say
        // that the name is taken of the file that it has just moved.
        if same(&kept, source).unwrap_or(false) {
            drill::point("kept-proved")?;
            fsio::remove_on_drive(source)?;
            return Ok(finish(notice, kept));
        }
        if pending.is_some() {
            return Err(replace::changed());
        }
        if let Some(witness) = from_witness.as_deref() {
            let source_stayed = witness::path_fact(source)
                .ok()
                .flatten()
                .is_some_and(|now| witness::same(Some(&now), Some(witness)));
            if !source_stayed {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
        }
        if let Some(notice) = &notice {
            kept_notices::take_back(notice);
        }
        if let Some((owe, cause)) = owe.as_mut().zip(owed)
            && let Some(witness) = from_witness.as_deref()
        {
            owe(&kept, Some((source, witness)), cause, false)?;
        }
        get_lost(io::ErrorKind::AlreadyExists.into())?;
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
    owe: Option<Owe<'_>>,
) -> io::Result<Option<KeptOriginal>> {
    let displaced = displaced_path(destination);
    // Without a Save that has just installed its bytes, it is one that failed or never finished.
    let cause = match installed {
        Some(_) => KeptCause::OtherProgram,
        None => KeptCause::FailedSave,
    };
    // The Save is done, so the version may stay where it is. The record of the Save names it then.
    let is_done = installed.is_some();
    let keep_beside =
        || keep_beside(&displaced, destination, Some(cause), owe, is_done, None).map(Some);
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
            Err(_) if fsio::is_proved_same_file(destination, &displaced).unwrap_or(false) => {
                fsio::remove_on_drive(&displaced)?;
                fsio::sync_parent(destination);
                return Ok(None);
            }
            // Another file appeared at the destination meanwhile: never overwrite it.
            Err(_) => return keep_beside(),
        }
    }
    // In doubt it is another file: its bytes decide below, or it is kept.
    if fsio::is_proved_same_file(destination, &displaced).unwrap_or(false) {
        fsio::remove_on_drive(&displaced)?;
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
        let removed =
            staging.filter(|staging| fsio::rename_to_missing(&displaced, staging).is_ok());
        drill::point("s5-set-aside")?;
        fsio::remove_on_drive(removed.unwrap_or(&displaced))?;
        fsio::sync_parent(destination);
        return Ok(None);
    }
    keep_beside()
}

/// Puts back or keeps beside the destination what a Save that failed or never finished moved aside.
fn keep_displaced(destination: &Path, owe: Option<Owe<'_>>) -> io::Result<Option<KeptOriginal>> {
    settle_displaced(destination, None, None, None, None, None, owe)
}

/// Whether the staging name holds nothing of anyone else's: missing, or the staged copy by `is_staged`, which
/// gets the metadata fact of the file there.
fn holds_only_staged(temp: &Path, is_staged: impl FnOnce(&str) -> bool) -> bool {
    match witness::path_fact(temp) {
        Ok(None) => true,
        Ok(Some(found)) => is_staged(&found),
        Err(_) => false,
    }
}

fn sibling_name<'a>(destination: &Path, path: &'a Path) -> Option<&'a str> {
    (destination.parent().is_some()
        && destination.file_name().is_some()
        && path.parent() == destination.parent()
        && path != destination)
        .then(|| path.file_name().and_then(|name| name.to_str()))
        .flatten()
}

fn is_kept_name(destination: &Path, name: &str) -> bool {
    let dest = destination
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let Some(stem) = name.strip_suffix(file_extension(&dest)) else {
        return false;
    };
    let suffix = if stem.ends_with(" (original)") {
        " (original)"
    } else if let Some(idx) = stem.rfind(" (original ")
        && let Some(num) = stem[idx..]
            .strip_prefix(" (original ")
            .and_then(|rest| rest.strip_suffix(')'))
        && !num.starts_with('0')
        && num.bytes().all(|b| b.is_ascii_digit())
        && num.parse::<u32>().is_ok_and(|n| n >= 2)
    {
        &stem[idx..]
    } else {
        return false;
    };
    [MAX_PATH_COMPONENT_BYTES, dest.len()]
        .into_iter()
        .any(|limit| name_within(limit, &dest, suffix).is_ok_and(|kept| kept == name))
}

/// Whether `path` is a hidden source belonging to `record`: a sibling staging name or, for an
/// installed record, either displaced-original name of its destination, never the destination itself.
pub(super) fn owns_source(record: &PendingPublish, path: &Path) -> bool {
    let destination = Path::new(&record.destination);
    sibling_name(destination, path).is_some_and(|name| {
        replace::is_sibling_temp_name(name)
            || (record.is_installed()
                && (name == displaced_name(destination, false)
                    || name == displaced_name(destination, true)))
    })
}

/// Whether `record.temp` at `path` belongs to `record`: a hidden source (`owns_source`), or a visible
/// kept name of `record.destination` on an owed receipt carrying `kept_from`.
pub(super) fn owns_temp(record: &PendingPublish, path: &Path) -> bool {
    let destination = Path::new(&record.destination);
    owns_source(record, path)
        || (record.is_installed()
            && record.is_owed()
            && record.kept_from().is_some()
            && sibling_name(destination, path).is_some_and(|name| is_kept_name(destination, name)))
}

/// Owned recovery files (`temp` and `kept_from`) of an owed record, for drive-silence checks.
pub(super) fn owed_files(record: &PendingPublish) -> [Option<&Path>; 2] {
    if !record.is_owed() {
        return [None, None];
    }
    let temp = record.temp.as_deref().map(Path::new);
    let from = record.kept_from().map(|(from, _)| Path::new(from));
    [
        temp.filter(|path| owns_temp(record, path)),
        from.filter(|path| owns_source(record, path)),
    ]
}

/// Result of settling an interrupted publish (`settleInterruptedPublish`).
#[derive(Debug)]
pub struct Settled {
    pub sync_error: Option<io::Error>,
    pub witness: Option<String>,
    pub kept_originals: Vec<KeptOriginal>,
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
    if let Some(temp) = record.temp.as_deref().map(Path::new)
        && !owns_temp(record, temp)
    {
        return Err(fsio::invalid(
            "staging file does not belong to this publication",
        ));
    }
    if let Some((from, _)) = record.kept_from()
        && !owns_source(record, Path::new(from))
    {
        return Err(fsio::invalid(
            "kept version source does not belong to this publication",
        ));
    }
    let destination = Path::new(&record.destination);
    let _lock = lease::lock_destination(destination)?;
    replace::recover(destination)?;
    let published = record.witness.as_deref();
    let folder = || match destination.parent() {
        // Windows also reports an unreachable share or drive as "not found". While the folder is away, a
        // missing file says nothing, and a staged save may have moved the original aside.
        Some(folder)
            if !folder.as_os_str().is_empty()
                && (published.is_some() || record.is_owed() || record.is_installed()) =>
        {
            fs::metadata(folder).map(drop)
        }
        _ => Ok(()),
    };
    folder()?;
    let mut kept_originals = Vec::new();
    let mut staging_removed = Ok(());
    if let Some(temp) = record.temp.as_deref().map(Path::new) {
        if record.is_installed() {
            // A link that took the destination's place can lead to the staging name: nothing moves then.
            fsio::assert_no_symlink(destination)?;
            // One that has its name for good is only owed to the list.
            let is_named = !owns_source(record, temp);
            // The only name of these bytes, if another file took the destination's place since.
            let is_same = !is_named
                && match fsio::is_proved_same_file(temp, destination) {
                    // It would stay so at every start.
                    Err(error) if error.kind() == io::ErrorKind::Unsupported => false,
                    same => same?,
                };
            if is_same {
                staging_removed = fsio::remove_on_drive(temp);
            } else {
                drill::point("settle-apart")?;
                // A recorded name that this volume refuses may still exist on the original drive.
                let regular_file = |path: &Path| {
                    fsio::assert_no_symlink(path)?;
                    match fsio::entry(path) {
                        Ok(entry) if entry.is_file() => Ok(true),
                        Ok(_) => Err(replace::changed()),
                        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
                        Err(error) => Err(error),
                    }
                };
                if is_named {
                    if let Some((from_path, from_witness)) = record.kept_from() {
                        let from = Path::new(from_path);
                        let cause = record.kept_cause();
                        let expected_content = witness::content_fact(from_witness);
                        let holds_once =
                            |path: &Path, expected: &str| -> io::Result<Option<bool>> {
                                Ok(witness::read_once(path, |file, length| {
                                    Ok(expected.starts_with(&format!("content-v2:{length}:"))
                                        && witness::content_of_file(file, length)? == expected)
                                })?
                                .map(|(same, _)| same))
                            };
                        let same_as_temp = || match fsio::is_proved_same_file(temp, from) {
                            Err(error) if error.kind() == io::ErrorKind::Unsupported => Ok(false),
                            same => same,
                        };
                        let finish_linked =
                            |kept_originals: &mut Vec<KeptOriginal>| -> io::Result<()> {
                                if let Some(expected) = expected_content
                                    && !witness::holds(from, expected)?
                                {
                                    return Err(replace::changed());
                                }
                                if !fsio::is_proved_same_file(temp, from).unwrap_or(false) {
                                    return Err(replace::changed());
                                }
                                let (notice, written) =
                                    kept_notices::expect(None, destination, temp, temp, cause);
                                written?;
                                if !fsio::is_proved_same_file(temp, from).unwrap_or(false) {
                                    kept_notices::take_back(&notice);
                                    return Err(replace::changed());
                                }
                                fsio::remove_on_drive(from)?;
                                kept_originals.push(notice);
                                Ok(())
                            };
                        let _kept_lock = lease::beside(temp)?;
                        let temp_is_file = regular_file(temp)?;
                        let temp_match = match expected_content {
                            Some(expected) if temp_is_file => holds_once(temp, expected)?,
                            _ => Some(false),
                        };
                        if temp_match == Some(true) {
                            if same_as_temp()? {
                                finish_linked(&mut kept_originals)?;
                            } else {
                                let (notice, written) =
                                    kept_notices::expect(None, destination, temp, temp, cause);
                                written?;
                                kept_originals.push(notice);
                            }
                        } else if regular_file(from)? {
                            let source_proved = match expected_content {
                                Some(expected) => holds_once(from, expected)? == Some(true),
                                None => witness::same(
                                    witness::path_fact(from)?.as_deref(),
                                    Some(from_witness),
                                ),
                            };
                            if !source_proved {
                                return Err(replace::changed());
                            }
                            if same_as_temp()? {
                                finish_linked(&mut kept_originals)?;
                            } else {
                                regular_file(destination)?;
                                let kept = keep_original_beside(from, destination, Some(cause))?;
                                kept_originals.push(kept);
                            }
                        } else if temp_match.is_none()
                            || (expected_content.is_none() && temp_is_file)
                        {
                            return Err(replace::changed());
                        }
                    }
                } else if regular_file(temp)? {
                    let cause = record.kept_cause();
                    // An absent destination is safe too. A directory or other special entry is not.
                    regular_file(destination)?;
                    let kept = keep_original_beside(temp, destination, Some(cause))?;
                    kept_originals.push(kept);
                }
            }
        } else {
            // Its content decides where that is known: it can have changed with its size and time as they were.
            let is_staged = |found: &str| match &mut expected {
                _ if published.is_none() => true,
                None => witness::same(Some(found), published),
                Some(expected) => {
                    witness::same_version(Some(found), published)
                        && expected()
                            .and_then(|known| witness::holds(temp, &known))
                            .unwrap_or(false)
                }
            };
            if holds_only_staged(temp, is_staged) {
                // Another program may still hold it: that must not keep the original under its hidden name.
                staging_removed = fsio::remove_on_drive(temp);
            } else {
                // An exchange left the version it displaced at the staging name: keep it, never delete it.
                match fsio::move_to_missing(temp, &displaced_path(destination), false) {
                    Ok(()) => {}
                    Err(error) if error.kind() != io::ErrorKind::AlreadyExists => {
                        return Err(error);
                    }
                    Err(_)
                        if fsio::is_proved_same_file(&displaced_path(destination), temp)
                            .unwrap_or(false) =>
                    {
                        fsio::remove_on_drive(temp)?;
                    }
                    Err(_) => {
                        let cause = KeptCause::FailedSave;
                        let kept = keep_original_beside(temp, destination, Some(cause))?;
                        kept_originals.push(kept);
                    }
                }
            }
        }
    }
    let after = witness::path_fact(destination)?;
    // Only a possible installation needs confirmation. A flush can take long enough for
    // another writer to replace the file, so take the content proof after it.
    let mut sync_error = if !record.is_installed()
        && (witness::same(after.as_deref(), published)
            || (expected.is_some() && witness::same_length(after.as_deref(), published)))
    {
        fsio::sync_install(destination).err()
    } else {
        None
    };
    let mut installed_content = None;
    if let (Some(found), Some(expected)) = (&after, expected)
        && witness::same_length(Some(found), published)
        && let Some((content, approval)) =
            witness::read_approved(destination, witness::content_of_file)?
        && witness::approved_fact(&approval) == Some(found)
        && let Ok(expected) = expected()
    {
        if expected == content {
            installed_content = Some(content);
        } else {
            sync_error = None;
        }
    }
    // A name that is only owed says nothing of a file moved aside, and the reader may have chosen the
    // destination because it is free.
    if !record.is_owed() {
        kept_originals.extend(keep_displaced(destination, None)?);
    }
    let last = witness::path_fact(destination)?;
    folder()?;
    staging_removed?;
    let witness = match installed_content {
        Some(content) if last == after => last.map(|fact| format!("{fact} {content}")),
        _ => last,
    };
    Ok(Settled {
        sync_error,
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

/// Publishes `source` after checking the destination state approved by the caller. `original` is what the
/// document knows of the bytes there; without it the content in `expected` counts. `kept_originals` gets the
/// versions an interrupted or failed Save replaced, which stay beside the file whatever comes next.
pub fn publish(
    destination: &Path,
    source: Source<'_>,
    expected: &Expected,
    original: Option<&Original>,
    journal: Journal<'_>,
    kept_originals: &mut Vec<KeptOriginal>,
) -> Result<Outcome, StoreError> {
    let is_fresh = matches!(expected, Expected::Fresh(_));
    let _lock = (!is_fresh)
        .then(|| lease::lock_destination(destination))
        .transpose()?;
    let approved = Original::of_version(expected.version());
    let known = original.or(approved.as_ref());
    // Another document may have left it, or a Save reported as failed: it is not this Save's to remove.
    let displaced = displaced_path(destination);
    if matches!(expected, Expected::Missing)
        && replace::inspect(destination) == PathState::Missing
        && replace::inspect(&displaced) == PathState::File
    {
        // The reader chose a free name: an old version put back there would refuse this Save.
        kept_originals.push(keep_beside(
            &displaced,
            destination,
            Some(KeptCause::FailedSave),
            Some(&mut *journal.owe),
            false,
            None,
        )?);
    }
    if !is_fresh {
        kept_originals.extend(keep_displaced(destination, Some(&mut *journal.owe))?);
    }
    fsio::assert_no_symlink(destination)?;
    let existing = witness::path_fact(destination)?;
    // Defer a possible content match to the last check, so a touched file is judged only once.
    let can_compare =
        known.is_some() && witness::same_length(existing.as_deref(), expected.version());
    if !can_compare && !expected.matches(existing.as_deref()) {
        return Ok(Outcome::Conflict {
            missing: existing.is_none(),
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
            Expected::New => Target::New,
            Expected::Fresh(_) => Target::Fresh,
            Expected::Version(_) | Expected::Stamped(..) => {
                backup = displaced_path(destination);
                Target::BackUp(&backup, &|| Ok(()))
            }
        };
        let mut sha256 = None;
        let mut verified = match expected {
            Expected::Stamped(_, approval) => Some(approval.clone()),
            _ => None,
        };
        let replaced = replace::atomic_replace(&temp, destination, target, &mut || {
            sha256 = Some(check_staged(&source, &temp, &fact)?);
            if matches!(expected, Expected::Any) {
                return assert_writable(destination);
            }
            if !expected.is_at(destination, original, &mut verified)? {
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
                    missing: false,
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
            verified: None,
        };
        let kept_original = if is_fresh {
            None
        } else {
            let is_other = original.is_none()
                && matches!(expected, Expected::Stamped(..))
                && !expected.matches(witness::path_fact(&displaced)?.as_deref());
            settle_displaced(
                destination,
                expected.version(),
                Some(&mut installed),
                known.filter(|_| !is_other),
                kept.as_ref(),
                Some(&temp),
                None,
            )?
        };
        Ok(if let Some(after) = installed.witness() {
            report_replacement(destination, existing.as_deref(), &after);
            Outcome::Published {
                installed,
                sha256,
                kept_original,
                lost_rights,
            }
        } else {
            Outcome::Conflict {
                missing: false,
                kept_original,
            }
        })
    })();
    // The caller hears that this Save failed, so the version it moved aside gets a name of its own now. What
    // cannot be moved stays for `settle`.
    if result.is_err() && !is_fresh {
        match keep_displaced(destination, Some(&mut *journal.owe)) {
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
    let is_staged =
        |found: &str| {
            staged.as_deref().is_none_or(|staged| {
                found == staged
                    && witness::read_unchanged(&temp, |file, length| {
                        Ok(length == source.length
                            && witness::same_as_file(source.path, file, length)?)
                    })
                    .is_ok_and(|same| same == Some(true))
            })
        };
    if holds_only_staged(&temp, is_staged) {
        let _ = drill::point("staged-removal").and_then(|()| fsio::remove_on_drive(&temp));
    }
    result
}
