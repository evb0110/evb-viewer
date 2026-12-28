//! Persisted kept-original notices (`electron/file-access/keptOriginalNotices.ts`, ED-24).
//!
//! `<profile>/kept-original-notices.json` maps the key of the original PDF, as 0.1.637 writes it, to the
//! path of the `(original)` copy that an interrupted, failed or conflicted save kept beside it. Notices reappear each
//! time that PDF opens until the reader dismisses them or the kept copy is removed.
//!
//! 0.1.637 knows one copy of a PDF, under the plain key: the PDF's path. The first copy has it here too,
//! and a record with its cause: the PDF's path, a name of `RECORDS` and the copy's path, one to a line.
//! Every further copy has a key of its own: the PDF's path, the cause and the copy's path. The old app
//! keeps such entries when it writes the file, but it may dismiss the plain entry or write another copy
//! over it, and the list does not say which. The record stays then, and the copy is told as an earlier
//! version until it is dismissed here. So a copy dismissed in the old app can be told here once more.
//!
//! A Save writes a copy down before the file gets that name (`expect`), so the reader hears of it also when the
//! app ends in between. The list only tells: nothing here moves a file. The `Record` of a copy says which one it
//! is, by a receipt, and where its file was before. While that file is still there the notice names it. A copy that
//! is not there now is not told, but it stays on the list, because its drive can come back. It leaves when a notice
//! with its receipt is dismissed, or when it was not seen for `KEPT`.
//!
//! Where the list takes nothing, the publish keeps its obligation (`is_owed`) until it does.
//!
//! A key of an earlier build of this app is in lower case on macOS and Windows. It is found too, and the
//! copy's name says which of two PDFs that differ only in case it is about. Where that does not help, both
//! show the copy, until it is dismissed at one of them, and say that it can be of the other.
use super::{drill, fsio, reach, witness};
use crate::shell::catalog::Strings;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const FILE_NAME: &str = "kept-original-notices.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeptCause {
    OtherProgram,
    /// A Save replaced the file and then failed, or never finished.
    FailedSave,
    /// The old app no longer lists it, so the reader may know of it already.
    Earlier,
    /// It is a copy of `original` or of a PDF whose name differs from that only in case.
    Unclear,
    /// A file is at the expected recovery place, but the app could not check that it is the kept version.
    Unverified,
}

/// Whether pre-move `expect` wrote this notice's receipt to an active profile list or failed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Listed {
    #[default]
    None,
    In(PathBuf),
    Owed,
}

/// The earlier version of `original` that a Save kept beside it.
#[derive(Clone, Debug, Eq)]
pub struct KeptOriginal {
    pub original: PathBuf,
    pub kept: PathBuf,
    pub cause: KeptCause,
    /// Which copy it is, as another one can get the same name later. None for one that is on the list without one,
    /// from 0.1.637 or an earlier build.
    receipt: Option<String>,
    /// Lookup/dismissal generation observed before `find` read the list; `None` for newly created notices.
    found_at: Option<u64>,
    /// Pre-move version fact carried from `expect`, so deferred notes keep their evidence without drive I/O.
    version: Option<String>,
    /// Listing state established by `expect` under the sibling lock.
    listed: Listed,
}

impl PartialEq for KeptOriginal {
    /// What the reader sees of it in tests, or its full identity in production.
    fn eq(&self, other: &Self) -> bool {
        #[cfg(test)]
        {
            (&self.original, &self.kept, self.cause) == (&other.original, &other.kept, other.cause)
        }
        #[cfg(not(test))]
        {
            (&self.original, &self.kept, self.cause, &self.receipt)
                == (&other.original, &other.kept, other.cause, &other.receipt)
        }
    }
}

impl KeptOriginal {
    pub fn new(original: &Path, kept: PathBuf, cause: KeptCause) -> Self {
        Self {
            original: original.to_owned(),
            kept,
            cause,
            receipt: Some(fsio::random_hex(8)),
            found_at: None,
            version: None,
            listed: Listed::None,
        }
    }

    pub(super) fn is_owed(&self) -> bool {
        self.listed == Listed::Owed
    }

    pub(super) fn at(mut self, kept: PathBuf) -> Self {
        self.kept = kept;
        self
    }

    /// Whether `self` should replace an already-shown notice for the same `(original, kept)` pair.
    pub(crate) fn replaces(&self, shown: &Self) -> bool {
        let Some(incoming_at) = self.found_at else {
            return true;
        };
        let Some(shown_at) = shown.found_at else {
            return false;
        };
        if self.receipt == shown.receipt {
            return shown.cause == KeptCause::Unverified && self.cause != KeptCause::Unverified;
        }
        incoming_at > shown_at
    }

    /// Whether both notices refer to the same persisted receipt (or both are receipt-less).
    pub(crate) fn same_receipt(&self, other: &Self) -> bool {
        self.receipt == other.receipt
    }

    pub(crate) fn receipt_id(&self) -> Option<&str> {
        self.receipt.as_deref()
    }
}

/// The names in the keys of copies beside the plain one.
const CAUSES: [(&str, KeptCause); 2] = [
    ("other-program", KeptCause::OtherProgram),
    ("failed-save", KeptCause::FailedSave),
];
/// The names in the keys that record the copy under the plain key.
const RECORDS: [(&str, KeptCause); 2] = [
    ("plain-other-program", KeptCause::OtherProgram),
    ("plain-failed-save", KeptCause::FailedSave),
];

/// A copy that nobody has seen for this long leaves the list.
const KEPT: Duration = Duration::from_secs(180 * 24 * 60 * 60);
/// How old the date of a copy that is told may get.
const SEEN: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// What this app knows of a copy, as one line of its key. Earlier builds wrote a name of `CAUSES` or `RECORDS`.
#[derive(Clone, Deserialize, Serialize)]
struct Record {
    cause: String,
    receipt: String,
    /// When it was written or told, in milliseconds since 1970.
    seen: u64,
    /// The copy got the plain key too.
    plain: bool,
    /// Where the file was before it got its name, and its metadata fact, which a move leaves as it is.
    from: Option<(String, String)>,
    /// The file's metadata fact once it has the name `kept`, where known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    /// It came from the list of another profile, which can be taken over again (`merge`).
    #[serde(default)]
    taken: bool,
}

/// The cause in the record of a copy of another list that was dismissed here. Such a line tells of no copy, and
/// earlier builds pass over it.
const DISMISSED: &str = "dismissed";

fn any_record(name: &str) -> Option<Record> {
    serde_json::from_str(name).ok()
}

fn record(name: &str) -> Option<Record> {
    any_record(name).filter(|record| record.cause != DISMISSED)
}

/// The receipt of a copy that another list has without one, bound to both paths and its verified version.
/// It is the same each time that list is taken over while the kept copy holds that version.
fn receipt_of(pdf: &str, kept: &str, version: &str) -> String {
    use sha2::{Digest as _, Sha256};
    let hash = Sha256::digest(format!("{pdf}\n{kept}\n{version}"));
    hash[..8].iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The verified content witness of a legacy kept copy on disk, bounded in time so a silent drive never
/// holds up startup. `None` when the file is missing, unreadable, changing, or does not answer in time.
fn legacy_version(kept: &Path) -> Option<String> {
    if reach::is_known_silent(kept) {
        return None;
    }
    let path = kept.to_path_buf();
    reach::within(kept, reach::BRIEF, move || {
        if !fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file()) {
            return None;
        }
        witness::read_once(&path, witness::content_of_file)
            .ok()
            .flatten()
            .map(|(content, _)| content)
    })
    .flatten()
}

fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap_or_default().as_millis() as u64
}

fn is_older(seen: u64, than: Duration) -> bool {
    u128::from(now().saturating_sub(seen)) > than.as_millis()
}

static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Process-local receipt dismissal state: owns admission/dismissal ordering across asynchronous note,
/// dismissal, and lookup workers without asking any drive.
#[derive(Default)]
struct DismissedLocal {
    /// Receipts dismissed in this process (including ones whose initial `note` has not run yet).
    receipts: HashSet<(PathBuf, String)>,
    /// Legacy receipt-less entries dismissed in this process: `(profile, original, kept) -> (generation, in_flight)`.
    legacy: HashMap<(PathBuf, PathBuf, PathBuf), (u64, usize)>,
    generation: u64,
}

static DISMISSED_LOCAL: LazyLock<Mutex<DismissedLocal>> =
    LazyLock::new(|| Mutex::new(DismissedLocal::default()));

fn next_generation() -> u64 {
    let mut state = DISMISSED_LOCAL
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    state.generation = state.generation.saturating_add(1);
    state.generation
}

fn record_dismissal(profile: &Path, notice: &KeptOriginal) -> Option<(PathBuf, PathBuf, PathBuf)> {
    let mut state = DISMISSED_LOCAL
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    state.generation = state.generation.saturating_add(1);
    let generation = state.generation;
    if let Some(receipt) = &notice.receipt {
        state.receipts.insert((profile.to_owned(), receipt.clone()));
        None
    } else {
        let key = (
            profile.to_owned(),
            notice.original.clone(),
            notice.kept.clone(),
        );
        let entry = state.legacy.entry(key.clone()).or_insert((0, 0));
        entry.0 = generation;
        entry.1 += 1;
        Some(key)
    }
}

fn finish_legacy_dismissal(key: &(PathBuf, PathBuf, PathBuf)) {
    let mut state = DISMISSED_LOCAL
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    state.generation = state.generation.saturating_add(1);
    let generation = state.generation;
    if let Some(entry) = state.legacy.get_mut(key) {
        entry.0 = generation;
        entry.1 = entry.1.saturating_sub(1);
    }
}

fn is_receipt_dismissed(profile: &Path, receipt: &str) -> bool {
    let state = DISMISSED_LOCAL
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    state
        .receipts
        .contains(&(profile.to_owned(), receipt.to_owned()))
}

/// Whether `notice` has already been dismissed in this process (either by its exact receipt or by a
/// newer dismissal generation for a legacy entry). Asks no drive.
pub(crate) fn is_dismissed(profile: &Path, notice: &KeptOriginal) -> bool {
    let state = DISMISSED_LOCAL
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if let Some(receipt) = &notice.receipt {
        state
            .receipts
            .contains(&(profile.to_owned(), receipt.clone()))
    } else {
        state
            .legacy
            .get(&(
                profile.to_owned(),
                notice.original.clone(),
                notice.kept.clone(),
            ))
            .is_some_and(|&(dismissed_at, in_flight)| {
                in_flight > 0 || notice.found_at.unwrap_or(0) < dismissed_at
            })
    }
}

struct LegacyDismissGuard(Option<(PathBuf, PathBuf, PathBuf)>);

impl Drop for LegacyDismissGuard {
    fn drop(&mut self) {
        if let Some(key) = self.0.take() {
            finish_legacy_dismissal(&key);
        }
    }
}

/// Synchronously marks `notice` dismissed for this process with no drive I/O and returns the
/// background persistence task that removes it from the profile's list file.
pub(crate) fn begin_forget(
    profile: PathBuf,
    notice: KeptOriginal,
) -> impl FnOnce() -> io::Result<()> + Send + 'static {
    let legacy = LegacyDismissGuard(record_dismissal(&profile, &notice));
    move || {
        let _legacy = legacy;
        forget(&profile, &notice)
    }
}

pub fn path(profile: &Path) -> PathBuf {
    profile.join(FILE_NAME)
}

/// The key of `path` as 0.1.637 writes it (`normalizePathForLookup`): the real path in its own spelling, or
/// that of the nearest folder there is and the rest as given. On Windows without the `\\?\` prefix, and the
/// name in lower case where the folder ignores case.
pub fn normalize_key(path: &Path) -> String {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let (folder, rest) = absolute
        .ancestors()
        .find_map(|there| {
            let real = fs::canonicalize(there).ok()?;
            Some((real, absolute.strip_prefix(there).ok()?.to_path_buf()))
        })
        .unwrap_or_else(|| (absolute.clone(), PathBuf::new()));
    #[cfg(windows)]
    {
        windows_key(folder, rest)
    }
    #[cfg(not(windows))]
    {
        let whole = if rest.as_os_str().is_empty() {
            folder
        } else {
            folder.join(rest)
        };
        whole.to_string_lossy().into_owned()
    }
}

/// The key of `rest`, which is missing, in the real `folder`, or of `folder` itself.
#[cfg(windows)]
fn windows_key(folder: PathBuf, rest: PathBuf) -> String {
    let (folder, rest) = match (folder.parent(), folder.file_name()) {
        (Some(parent), Some(name)) if rest.as_os_str().is_empty() && !folder.is_dir() => {
            (parent.to_path_buf(), PathBuf::from(name))
        }
        _ => (folder, rest),
    };
    let mut key = plain(&folder.to_string_lossy());
    if key.starts_with(r"\\") {
        // The computer and its share.
        let end = key.match_indices('\\').nth(3).map(|(at, _)| at);
        let end = end.unwrap_or(key.len());
        key[..end].make_ascii_lowercase();
    } else if let Some(drive) = key.get_mut(..1) {
        drive.make_ascii_uppercase();
    }
    if rest.as_os_str().is_empty() {
        return key;
    }
    let rest = rest.to_string_lossy();
    if !key.ends_with('\\') {
        key.push('\\');
    }
    if rest.bytes().any(|b| b.is_ascii_uppercase()) && ignores_case(&folder, &rest) {
        key + &rest.to_ascii_lowercase()
    } else {
        key + &rest
    }
}

/// Whether `folder` finds an entry under its name in the other case. `first` is asked before the others.
#[cfg(windows)]
fn ignores_case(folder: &Path, first: &str) -> bool {
    let others = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| !kind.is_symlink()))
        .take(64)
        .map(|entry| entry.file_name().to_string_lossy().into_owned());
    std::iter::once(first.to_owned())
        .chain(others)
        .find_map(|name| {
            let turned: String = name
                .chars()
                .map(|c| match c.is_ascii_lowercase() {
                    true => c.to_ascii_uppercase(),
                    false => c.to_ascii_lowercase(),
                })
                .collect();
            if turned == name {
                return None;
            }
            let real = fs::canonicalize(folder.join(&name)).ok()?;
            match fs::canonicalize(folder.join(&turned)) {
                Ok(other) => Some(other == real),
                Err(error) => fsio::is_missing(&error).then_some(false),
            }
        })
        .unwrap_or(false)
}

/// `text` without the `\\?\` that `canonicalize` adds on Windows.
fn plain(text: &str) -> String {
    let Some(rest) = text.strip_prefix(r"\\?\").filter(|_| cfg!(windows)) else {
        return text.to_owned();
    };
    match rest.get(..4) {
        Some(unc) if unc.eq_ignore_ascii_case(r"UNC\") => format!(r"\\{}", &rest[4..]),
        _ => rest.to_owned(),
    }
}

/// `text` in lower case where the system usually ignores case.
fn folded(text: &str) -> String {
    if cfg!(any(windows, target_os = "macos")) {
        text.to_lowercase()
    } else {
        text.to_owned()
    }
}

/// The key earlier builds of this app wrote: all of it in lower case where the system usually ignores
/// case, and on Windows with the prefix of `canonicalize`.
pub(super) fn earlier_key(path: &Path) -> String {
    let resolved = fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf());
    folded(&resolved.to_string_lossy())
}

/// Whether an earlier build can have written `pdf`, from a key, without its case.
fn is_lower(pdf: &str) -> bool {
    cfg!(any(windows, target_os = "macos")) && folded(pdf) == pdf
}

/// The file that a key is about which names `folder` and `name`, both in whatever case, and has the copy
/// `kept`. `None` where it can be one of several, or one that is gone.
fn owner(folder: &Path, name: &str, kept: &str) -> Option<PathBuf> {
    // A save keeps the copy beside its PDF, so the copy's folder has the case the key lacks.
    let beside = fs::canonicalize(Path::new(kept).parent()?).ok()?;
    let real = fs::canonicalize(folder).unwrap_or_else(|_| folder.to_owned());
    let spelling = |folder: &Path| folded(&plain(&folder.to_string_lossy()));
    if spelling(&beside) != spelling(&real) {
        return None;
    }
    let (folder, is_same) = (&beside, beside == real);
    let is_named = |other: &str| folded(other) == folded(name);
    // A save names the copy after its PDF.
    let copied = Path::new(kept)
        .file_name()
        .and_then(|kept| copied_from(kept.to_str()?))
        .filter(|copied| is_named(copied));
    if let Some(found) = copied
        .as_ref()
        .and_then(|copied| fs::canonicalize(folder.join(copied)).ok())
    {
        return Some(found);
    }
    let mut there: BTreeSet<PathBuf> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| is_named(&entry.file_name().to_string_lossy()))
        .filter_map(|entry| fs::canonicalize(entry.path()).ok())
        .collect();
    match (there.pop_first(), there.is_empty()) {
        (None, _) => is_same.then(|| folder.join(name)),
        (one, true) if copied.is_none() => one,
        _ => None,
    }
}

/// Whether an entry is about a PDF.
#[derive(Clone, Copy, PartialEq)]
enum Claim {
    Sure,
    /// It can be about another whose name differs only in case.
    Unclear,
    No,
}

/// A PDF whose notices are looked for.
struct Wanted {
    /// Its real path, while it is there.
    real: Option<PathBuf>,
    folder: PathBuf,
    name: String,
    key: String,
    /// The spellings its keys can have, folded.
    folded: [String; 2],
}

impl Wanted {
    fn new(path: &Path) -> Self {
        let key = normalize_key(path);
        let real = fs::canonicalize(path).ok();
        let whole = real.as_deref().unwrap_or(path);
        let name = whole.file_name().unwrap_or_default();
        Self {
            folder: whole.parent().unwrap_or(whole).to_owned(),
            name: name.to_string_lossy().into_owned(),
            folded: [folded(&key), plain(&earlier_key(path))],
            real,
            key,
        }
    }

    /// Whether `pdf`, from a key, is this PDF, of which `kept` is a copy.
    fn claim(&self, pdf: &str, kept: &str) -> Claim {
        if !self.folded.contains(&folded(&plain(pdf))) {
            return Claim::No;
        }
        // A key with its case is exact. One without can be of an earlier build.
        if !is_lower(pdf) {
            if pdf == self.key {
                return Claim::Sure;
            }
            if fs::canonicalize(pdf).is_ok_and(|real| Some(real) != self.real)
                && normalize_key(Path::new(pdf)) == pdf
            {
                return Claim::No;
            }
        }
        match owner(&self.folder, &self.name, kept) {
            Some(owner) if fs::canonicalize(&owner).ok() == self.real => Claim::Sure,
            Some(_) => Claim::No,
            None => Claim::Unclear,
        }
    }

    /// The copies `notices` surely tells of this PDF.
    fn copies(&self, notices: &Notices) -> Vec<Copy> {
        let mut copies = copies(notices);
        copies.retain(|copy| self.claim(&copy.pdf, &copy.kept) == Claim::Sure);
        copies
    }

    /// Takes out what `notices` tells of `kept` without saying of which PDF.
    fn settle(&self, notices: &mut Notices, kept: &str) {
        notices.retain(|key, copy| {
            dismissed(key, copy).is_some()
                || copy != kept
                || self.claim(parts(key, copy).0, copy) != Claim::Unclear
        });
    }
}

/// The name of the PDF of which a save named the copy `kept`, unless it had to cut the name.
fn copied_from(kept: &str) -> Option<String> {
    let (stem, ending) = match kept.rfind('.') {
        Some(dot) if dot > 0 => kept.split_at(dot),
        _ => (kept, ""),
    };
    let (pdf, number) = stem.strip_suffix(')')?.rsplit_once(" (original")?;
    let number = number.strip_prefix(' ').unwrap_or(number);
    number
        .bytes()
        .all(|digit| digit.is_ascii_digit())
        .then(|| format!("{pdf}{ending}"))
}

/// Sets a damaged file aside, so that the start can name its place (`Untold::with_lists`).
pub(crate) fn check(profile: &Path) -> io::Result<()> {
    let _held = WRITE_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    read_to_change(&path(profile)).map(drop)
}

/// Whether `name` is a damaged file of notices that was set aside.
pub(super) fn is_aside(name: &str) -> bool {
    name.strip_prefix(FILE_NAME)
        .is_some_and(|rest| rest.starts_with('.') && rest.ends_with(".corrupt"))
}

/// Reads the notice map to change it. A damaged file is set aside and starts empty, as the old app
/// starts over; one that cannot be read fails, so an update never overwrites its notices.
fn read_to_change(file: &Path) -> io::Result<Notices> {
    match read_map(file) {
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            let aside = crate::shell::settings::quarantine_corrupt_file(file)?;
            log::warn!(
                "The list of kept originals is damaged and set aside as {}: {error}",
                aside.display()
            );
            Ok(BTreeMap::new())
        }
        read => read,
    }
}

/// Reads the notice map. Only a missing file is empty, and a damaged one is `InvalidData`.
fn read_map(file: &Path) -> io::Result<Notices> {
    let Some(bytes) = super::replace::read_recovered(file, || fs::read(file))? else {
        return Ok(BTreeMap::new());
    };
    let parsed: Value = crate::bounded_json::places_from_slice(&bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let Some(object) = parsed.as_object() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "kept-original notices must be a JSON object",
        ));
    };
    Ok(object
        .iter()
        .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
        .collect())
}

fn write_map(file: &Path, notices: &Notices) -> io::Result<()> {
    let mut bytes = serde_json::to_vec_pretty(notices)?;
    bytes.push(b'\n');
    fsio::write_atomic(file, &bytes)
}

/// The PDF an entry is about, and the cause its key names. A plain key names none.
fn parts<'a>(key: &'a str, kept: &str) -> (&'a str, Option<&'a str>) {
    key.strip_suffix(kept)
        .and_then(|key| key.strip_suffix('\n'))
        .and_then(|key| key.rsplit_once('\n'))
        .map_or((key, None), |(pdf, cause)| (pdf, Some(cause)))
}

fn key_of(pdf: &str, name: &str, kept: &str) -> String {
    format!("{pdf}\n{name}\n{kept}")
}

type Notices = BTreeMap<String, String>;

/// How the list holds a copy.
#[derive(Clone, Copy, PartialEq)]
enum Held {
    /// Under the plain key alone, as the old app writes it.
    Plain,
    /// By an entry of this app.
    Own,
    /// By a record whose plain entry is gone or names another copy.
    Left,
}

/// A copy the list tells of. `pdf` is its PDF as the key has it.
#[derive(Clone)]
struct Copy {
    pdf: String,
    kept: String,
    /// As it was recorded.
    cause: KeptCause,
    held: Held,
    receipt: Option<String>,
    seen: u64,
    from: Option<(String, String)>,
    version: Option<String>,
    taken: bool,
}

/// What a bounded look at `path` learned about the file there.
enum FileState {
    /// Proven absent (`NotFound` or a name the volume cannot hold).
    Absent,
    /// Present with this metadata fact.
    Fact(String),
    /// Present on disk, though its metadata fact could not be read.
    Present,
    /// Could not be reached in time or answered with an error that proves neither presence nor absence.
    Unknown,
}

impl FileState {
    fn of(path: &Path) -> Self {
        if reach::is_known_silent(path) {
            return Self::Unknown;
        }
        let target = path.to_path_buf();
        let limit = reach::patience_for(path).min(reach::BRIEF);
        reach::within(path, limit, move || match witness::path_fact(&target) {
            Ok(Some(fact)) => Self::Fact(fact),
            Ok(None) => Self::Absent,
            Err(_) => match fs::metadata(&target) {
                Ok(_) => Self::Present,
                Err(error) if fsio::is_missing(&error) => Self::Absent,
                Err(_) => Self::Unknown,
            },
        })
        .unwrap_or(Self::Unknown)
    }

    fn fact(&self) -> Option<&str> {
        match self {
            Self::Fact(fact) => Some(fact),
            Self::Absent | Self::Present | Self::Unknown => None,
        }
    }

    fn is_present(&self) -> bool {
        matches!(self, Self::Fact(_) | Self::Present)
    }
}

impl Copy {
    /// The file's metadata fact, whether already at `kept` or recorded from before its move.
    fn version(&self) -> Option<&str> {
        self.version
            .as_deref()
            .or_else(|| self.from.as_ref().map(|(_, fact)| fact.as_str()))
    }

    /// Whether `fact` proves that a file on disk is this copy's recorded version.
    fn matches_fact(&self, fact: Option<&str>) -> bool {
        matches!(
            (self.version(), fact),
            (Some(version), Some(now)) if witness::is_version(now, version)
        )
    }

    /// Whether this copy's hidden pre-move file is proven absent or replaced by another version.
    /// An unreadable or unreachable hidden path counts as present so its receipt is not retired.
    fn hidden_is_gone(&self) -> bool {
        let Some((from, fact)) = self.from.as_ref().filter(|(from, _)| from != &self.kept) else {
            return true;
        };
        match FileState::of(Path::new(from)) {
            FileState::Absent => true,
            FileState::Fact(now) => !witness::is_version(&now, fact),
            FileState::Present | FileState::Unknown => false,
        }
    }
}

/// Whether an entry with a cause records `kept` as the copy under the plain key `pdf`.
fn is_recorded(notices: &Notices, pdf: &str, kept: &str) -> bool {
    let named = |name: &str| RECORDS.iter().any(|(known, _)| *known == name);
    notices.iter().any(|(key, its)| {
        let (its_pdf, name) = parts(key, its);
        (its_pdf, its.as_str()) == (pdf, kept)
            && name.is_some_and(|name| named(name) || record(name).is_some_and(|r| r.plain))
    })
}

/// Drops the copies that nobody has seen for long.
fn expire(notices: &mut Notices) {
    for copy in copies(notices) {
        if copy.receipt.is_some() && is_older(copy.seen, KEPT) {
            remove(notices, &copy);
        }
    }
    notices
        .retain(|key, kept| dismissed(key, kept).is_none_or(|record| !is_older(record.seen, KEPT)));
}

/// The record of a copy that was dismissed.
fn dismissed(key: &str, kept: &str) -> Option<Record> {
    let record = parts(key, kept).1.and_then(any_record)?;
    (record.cause == DISMISSED).then_some(record)
}

/// Whether positive version evidence proves `winner` holds `kept` and `other`'s bytes are gone.
fn supersedes(winner: &Copy, other: &Copy, kept: &str, current_fact: Option<&str>) -> bool {
    other.kept == kept
        && winner.matches_fact(current_fact)
        && other.version().is_some()
        && !other.matches_fact(current_fact)
        && other.hidden_is_gone()
}

/// Keeps recorded publication evidence intact unless disk metadata proves the same version; only adopts
/// an unrecorded disk fact when no other receipt shares the kept path.
fn resolved_version(
    recorded: Option<String>,
    current: Option<&str>,
    has_other: bool,
) -> Option<String> {
    match (recorded, current.filter(|_| !has_other)) {
        (Some(before), Some(now)) if witness::is_version(now, &before) => Some(now.to_owned()),
        (Some(before), _) => Some(before),
        (None, Some(now)) => Some(now.to_owned()),
        (None, None) => None,
    }
}

/// Whether two stored PDF keys can belong to the same PDF (exact, case-folded, or same filename via symlink),
/// checked purely on path strings without touching any drive.
fn same_pdf_key(a: &str, b: &str) -> bool {
    if a == b || folded(&plain(a)) == folded(&plain(b)) {
        return true;
    }
    match (Path::new(a).file_name(), Path::new(b).file_name()) {
        (Some(a), Some(b)) => folded(&a.to_string_lossy()) == folded(&b.to_string_lossy()),
        _ => false,
    }
}

/// Writes down that the reader has dismissed `copy`, if the list it came from can bring it again.
fn dismiss(notices: &mut Notices, copy: &Copy) {
    let Some(receipt) = copy.receipt.clone().filter(|_| copy.taken) else {
        return;
    };
    let record = Record {
        cause: DISMISSED.into(),
        receipt,
        seen: now(),
        plain: false,
        from: None,
        version: None,
        taken: true,
    };
    let name = serde_json::to_string(&record).expect("a record is plain JSON");
    notices.insert(key_of(&copy.pdf, &name, &copy.kept), copy.kept.clone());
}

/// Takes `copy` out, and the plain entry that belonged to it if no other record owns that plain key.
fn remove(notices: &mut Notices, copy: &Copy) {
    let was_recorded = is_recorded(notices, &copy.pdf, &copy.kept);
    notices.retain(|key, kept| {
        let (pdf, name) = parts(key, kept);
        let Some(name) = name else {
            return true;
        };
        if (pdf, &*kept) != (&*copy.pdf, &copy.kept) {
            return true;
        }
        match &copy.receipt {
            Some(receipt) => record(name).is_none_or(|found| &found.receipt != receipt),
            None => !CAUSES
                .iter()
                .chain(&RECORDS)
                .any(|(known, _)| *known == name),
        }
    });
    if (copy.held == Held::Plain || was_recorded)
        && notices.get(&copy.pdf) == Some(&copy.kept)
        && !is_recorded(notices, &copy.pdf, &copy.kept)
    {
        notices.remove(&copy.pdf);
    }
}

/// Every copy the list tells of, each once.
fn copies(notices: &Notices) -> Vec<Copy> {
    let find = |names: &[(&str, KeptCause)], name: &str| {
        let found = names.iter().find(|(known, _)| *known == name);
        found.map(|(_, cause)| *cause)
    };
    notices
        .iter()
        .filter_map(|(key, kept)| {
            let (pdf, name) = parts(key, kept);
            let record = name.and_then(record);
            let is_plain = notices.get(pdf) == Some(kept);
            let (cause, held) = match name {
                None if is_recorded(notices, pdf, kept) => return None,
                None => (KeptCause::OtherProgram, Held::Plain),
                Some(_) if let Some(record) = &record => {
                    let is_left = record.plain && !is_plain;
                    let cause = find(&CAUSES, &record.cause)?;
                    (cause, if is_left { Held::Left } else { Held::Own })
                }
                Some(name) => match find(&RECORDS, name) {
                    Some(cause) if is_plain => (cause, Held::Own),
                    Some(cause) => (cause, Held::Left),
                    None => (find(&CAUSES, name)?, Held::Own),
                },
            };
            Some(Copy {
                pdf: pdf.to_owned(),
                kept: kept.clone(),
                cause,
                held,
                seen: record.as_ref().map_or(0, |record| record.seen),
                from: record.as_ref().and_then(|record| record.from.clone()),
                version: record.as_ref().and_then(|record| record.version.clone()),
                taken: record.as_ref().is_some_and(|record| record.taken),
                receipt: record.map(|record| record.receipt),
            })
        })
        .collect()
}

fn name_of(cause: KeptCause) -> &'static str {
    let name = CAUSES.iter().find(|(_, known)| *known == cause);
    name.map_or(CAUSES[0].0, |(name, _)| name)
}

/// Adds `copy`, under the plain key while that is free.
fn add(notices: &mut Notices, copy: Copy) {
    let is_free = !notices.contains_key(&copy.pdf);
    if !is_free || copy.held != Held::Plain {
        let name = if let Some(receipt) = copy.receipt {
            let record = Record {
                cause: name_of(copy.cause).into(),
                receipt,
                seen: if copy.seen == 0 { now() } else { copy.seen },
                plain: is_free || copy.held == Held::Left,
                from: copy.from,
                version: copy.version,
                taken: copy.taken,
            };
            serde_json::to_string(&record).expect("a record is plain JSON")
        } else {
            let names = if is_free || copy.held == Held::Left {
                &RECORDS
            } else {
                &CAUSES
            };
            names
                .iter()
                .find(|(_, known)| *known == copy.cause)
                .map_or(names[0].0, |(name, _)| *name)
                .into()
        };
        notices.insert(key_of(&copy.pdf, &name, &copy.kept), copy.kept.clone());
    }
    if is_free {
        notices.insert(copy.pdf, copy.kept);
    }
}

/// Makes `told` the copies the list tells of `wanted`. The plain key keeps its copy. A free one gets the
/// first that is there, so that the old app tells it, and before others one it has not listed yet.
fn tell(notices: &mut Notices, wanted: &Wanted, mut told: Vec<Copy>) {
    if told.len() > 1 {
        let plain = notices.get(&wanted.key).cloned();
        told.sort_by_key(|copy| {
            (
                plain.as_ref() != Some(&copy.kept),
                !FileState::of(Path::new(&copy.kept)).is_present(),
                copy.held == Held::Left,
            )
        });
    }
    notices.retain(|key, kept| {
        let (pdf, name) = parts(key, kept);
        let mut known = CAUSES.iter().chain(&RECORDS);
        name.is_some_and(|name| !known.any(|(known, _)| *known == name) && record(name).is_none())
            || wanted.claim(pdf, kept) != Claim::Sure
    });
    for copy in told {
        let pdf = wanted.key.clone();
        add(notices, Copy { pdf, ..copy });
    }
}

#[cfg(not(test))]
static PROFILE: Mutex<Option<PathBuf>> = Mutex::new(None);

#[cfg(not(test))]
fn active_profile() -> Option<PathBuf> {
    PROFILE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone()
}

// Many tests stand for as many apps, each on its own thread.
#[cfg(test)]
thread_local! {
    static PROFILE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

#[cfg(test)]
fn active_profile() -> Option<PathBuf> {
    PROFILE.with_borrow(Clone::clone)
}

/// Every copy that a Save keeps from now on gets on the list of `profile` before its file moves.
pub(crate) fn begin(profile: &Path) {
    #[cfg(not(test))]
    {
        *PROFILE.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(profile.to_owned());
    }
    #[cfg(test)]
    PROFILE.with_borrow_mut(|slot| *slot = Some(profile.to_owned()));
}

/// Writes down that the version of `original` at `source` is about to get the name `kept`, or has it already.
/// Returns the notice bound to this operation's receipt and pre-move version evidence alongside the write result;
/// an error leaves `notice.is_owed()` true.
pub(super) fn expect(
    folder: Option<&Path>,
    original: &Path,
    source: &Path,
    kept: &Path,
    cause: KeptCause,
) -> (KeptOriginal, io::Result<()>) {
    let Some(profile) = folder.map(Path::to_owned).or_else(active_profile) else {
        return (KeptOriginal::new(original, kept.to_owned(), cause), Ok(()));
    };
    if let Err(error) = reach::still_wanted() {
        let mut notice = KeptOriginal::new(original, kept.to_owned(), cause);
        notice.listed = Listed::Owed;
        return (notice, Err(error));
    }
    let (wanted, receipt) = (Wanted::new(original), fsio::random_hex(8));
    let fact = FileState::of(source).fact().map(str::to_owned);
    if folder.is_some() && fact.is_none() {
        return (
            KeptOriginal::new(original, kept.to_owned(), cause),
            Err(super::replace::changed()),
        );
    }
    let [from, name] = [source, kept].map(|path| path.to_string_lossy().into_owned());
    let place = fact.as_ref().map(|fact| (from.clone(), fact.clone()));
    let listed = RefCell::new(None);
    let written = change(&profile, |notices| {
        wanted.settle(notices, &name);
        let told = wanted.copies(notices);
        // It stays where the same version was listed already.
        *listed.borrow_mut() = told
            .iter()
            .find(|copy| {
                from == name
                    && copy.kept == name
                    && copy.receipt.is_some()
                    && copy.cause == cause
                    && fact
                        .as_deref()
                        .is_none_or(|now| copy.matches_fact(Some(now)))
            })
            .and_then(|copy| copy.receipt.clone());
        if listed.borrow().is_some() {
            return;
        }
        let own = Copy {
            pdf: wanted.key.clone(),
            kept: name.clone(),
            cause,
            held: Held::Own,
            receipt: Some(receipt.clone()),
            seen: 0,
            from: if from == name { None } else { place.clone() },
            version: (from == name).then(|| fact.clone()).flatten(),
            taken: false,
        };
        // Retire only duplicate pre-move entries, a hidden-path notice for this same file, or entries
        // superseded by positive version evidence.
        let (mut told, retired): (Vec<_>, Vec<_>) = told.into_iter().partition(|copy| {
            (place.is_none() || copy.from != place)
                && !(from != name && copy.kept == from && copy.matches_fact(fact.as_deref()))
                && !supersedes(&own, copy, &from, fact.as_deref())
        });
        told.push(own);
        tell(notices, &wanted, told);
        retired.iter().for_each(|copy| dismiss(notices, copy));
    });
    // The replacement of the list, also one that an earlier try made.
    let written = written
        .and_then(|()| drill::point("kept-synced"))
        .and_then(|()| fsio::where_able(fsio::sync_dir(&profile)));
    if let Err(error) = &written {
        log::warn!("a kept version is not written down before its move: {error}");
    }
    let receipt = listed.into_inner().unwrap_or(receipt);
    let notice = KeptOriginal {
        original: original.to_owned(),
        kept: kept.to_owned(),
        cause,
        receipt: Some(receipt),
        found_at: None,
        version: fact,
        listed: if written.is_ok() {
            Listed::In(profile)
        } else {
            Listed::Owed
        },
    };
    (notice, written)
}

/// Records that the copy `expect` wrote down now holds `notice.kept` on disk, updates its version fact,
/// and retires any entries for `notice.kept` that positive version evidence proves were superseded.
pub(super) fn established(notice: &KeptOriginal) {
    let Listed::In(profile) = &notice.listed else {
        return;
    };
    let Some(receipt) = notice.receipt.as_deref() else {
        return;
    };
    if is_receipt_dismissed(profile, receipt) {
        return;
    }
    let wanted = Wanted::new(&notice.original);
    let name = notice.kept.to_string_lossy().into_owned();
    let changed = change(profile, |notices| {
        let mut told = wanted.copies(notices);
        let Some(index) = told
            .iter()
            .position(|copy| copy.receipt.as_deref() == Some(receipt))
        else {
            // Already dismissed by the reader before we got here.
            return;
        };
        let has_other = told
            .iter()
            .enumerate()
            .any(|(i, copy)| i != index && copy.kept == name);
        let current = FileState::of(&notice.kept);
        let current_fact = current.fact();
        let own = &mut told[index];
        let fallback = own.from.take().map(|(_, fact)| fact);
        own.version = resolved_version(fallback, current_fact, has_other);
        let own_snapshot = told[index].clone();
        let (kept_copies, retired): (Vec<_>, Vec<_>) = told.into_iter().partition(|copy| {
            copy.receipt.as_deref() == Some(receipt)
                || !supersedes(&own_snapshot, copy, &name, current_fact)
        });
        tell(notices, &wanted, kept_copies);
        retired.iter().for_each(|copy| dismiss(notices, copy));
    });
    if let Err(error) = changed {
        log::warn!("the list of kept versions could not retire an earlier entry: {error}");
    }
}

/// Another file took the name `notice.kept` first.
pub(super) fn take_back(notice: &KeptOriginal) {
    let Listed::In(profile) = &notice.listed else {
        return;
    };
    let Some(receipt) = notice.receipt.as_deref() else {
        return;
    };
    let wanted = Wanted::new(&notice.original);
    let removed = change(profile, |notices| {
        let mut told = wanted.copies(notices);
        told.retain(|copy| copy.receipt.as_deref() != Some(receipt));
        tell(notices, &wanted, told);
    });
    if let Err(error) = removed {
        log::warn!("the list of kept versions names a file that is none: {error}");
    }
}

/// The receipt of a copy on the list.
pub struct Noted(String);

/// Makes sure that a copy a save kept is on the list for good, as `path` is spelled, and asks no drive.
/// `remember_noted` puts it in its right place. One that `expect` wrote down is not written again: the reader can
/// have dismissed it since.
pub fn note(profile: &Path, notice: &KeptOriginal) -> io::Result<Noted> {
    if let Some(receipt) = &notice.receipt
        && (is_receipt_dismissed(profile, receipt) || is_listed(profile, notice))
    {
        return Ok(Noted(receipt.clone()));
    }
    let absolute = std::path::absolute(&notice.original);
    let absolute = absolute.unwrap_or_else(|_| notice.original.clone());
    let kept = notice.kept.to_string_lossy().into_owned();
    let _held = WRITE_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let receipt = (notice.receipt.clone()).unwrap_or_else(|| fsio::random_hex(8));
    if is_receipt_dismissed(profile, &receipt) {
        return Ok(Noted(receipt));
    }
    let file = path(profile);
    let mut notices = read_to_change(&file)?;
    let is_known = notices.iter().any(|(key, its)| {
        let record = parts(key, its).1.and_then(any_record);
        record.is_some_and(|record| record.receipt == receipt)
    });
    if !is_known {
        let record = Record {
            cause: name_of(notice.cause).into(),
            receipt: receipt.clone(),
            seen: now(),
            plain: false,
            from: None,
            version: notice.version.clone(),
            taken: false,
        };
        let name = serde_json::to_string(&record).expect("a record is plain JSON");
        let key = key_of(&plain(&absolute.to_string_lossy()), &name, &kept);
        notices.insert(key, kept);
        write_map(&file, &notices)?;
    }
    drill::point("kept-synced")?;
    // The replacement of the list, also one that an earlier try made.
    fsio::where_able(fsio::sync_dir(profile))?;
    Ok(Noted(receipt))
}

fn is_listed(profile: &Path, notice: &KeptOriginal) -> bool {
    matches!(&notice.listed, Listed::In(listed) if listed == profile)
}

/// Puts what `note` wrote of a copy in its place, beside those remembered before.
pub fn remember_noted(profile: &Path, notice: &KeptOriginal, noted: &Noted) -> io::Result<()> {
    if is_receipt_dismissed(profile, &noted.0) {
        return Ok(());
    }
    let wanted = Wanted::new(&notice.original);
    let kept = notice.kept.to_string_lossy().into_owned();
    let is_it = |copy: &Copy| copy.receipt.as_ref() == Some(&noted.0);
    change(profile, |notices| {
        if is_receipt_dismissed(profile, &noted.0) {
            return;
        }
        // Gone means that the reader has dismissed it.
        let Some(mut own) = copies(notices).into_iter().find(is_it) else {
            return;
        };
        remove(notices, &own);
        wanted.settle(notices, &kept);
        let existing = wanted.copies(notices);
        let has_other = existing.iter().any(|copy| copy.kept == kept);
        let current = if own.version.is_none() && has_other {
            FileState::Unknown
        } else {
            FileState::of(&notice.kept)
        };
        let current_fact = current.fact();
        own.version = resolved_version(own.version.take(), current_fact, has_other);
        let (mut told, retired): (Vec<_>, Vec<_>) = existing
            .into_iter()
            .partition(|copy| !supersedes(&own, copy, &kept, current_fact));
        told.push(own);
        tell(notices, &wanted, told);
        retired.iter().for_each(|copy| dismiss(notices, copy));
    })
}

/// Remembers a copy a save kept, beside those remembered before.
#[cfg(test)]
pub fn remember(profile: &Path, notice: &KeptOriginal) -> io::Result<()> {
    if is_listed(profile, notice) {
        return Ok(());
    }
    let noted = note(profile, notice)?;
    remember_noted(profile, notice, &noted)
}

/// Writes the list as `edit` makes it. `edit` asks the drives of the files, which may never answer, so it
/// holds no lock, and runs again when the list has changed meanwhile.
fn change(profile: &Path, edit: impl Fn(&mut Notices)) -> io::Result<()> {
    let file = path(profile);
    let lock = || {
        WRITE_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    };
    let mut held = lock();
    let mut before = read_to_change(&file)?;
    loop {
        drop(held);
        let mut notices = before.clone();
        if !export_list(profile) {
            expire(&mut notices);
        }
        edit(&mut notices);
        let _ = drill::point("kept-list-edited");
        held = lock();
        let now = read_to_change(&file)?;
        if now != before {
            before = now;
        } else if notices == before {
            return Ok(());
        } else {
            return write_map(&file, &notices);
        }
    }
}

/// The key of `pdf`, from another list, here. A `lower` one can be about a file whose name has capitals, and
/// stays lower where nobody can tell.
fn key_here(pdf: &str, lower: bool, kept: &str) -> String {
    let path = Path::new(pdf);
    let place = path.parent().zip(path.file_name());
    match place.filter(|_| lower) {
        Some((folder, name)) => owner(folder, &name.to_string_lossy(), kept)
            .map_or_else(|| folded(pdf), |owner| normalize_key(&owner)),
        None => normalize_key(path),
    }
}

/// Adds the notices in `from` to those of `profile`. `rename` gives a path its name here. A takeover that is cut
/// short adds them again: one that is here already, or was dismissed here since, is not added twice.
pub(super) fn merge(
    from: &Path,
    profile: &Path,
    rename: impl Fn(&str) -> String,
) -> io::Result<()> {
    let mut found = copies(&read_map(&path(from))?);
    found.sort_by_key(|copy| copy.seen);
    let added = found.into_iter().map(|mut copy| {
        // The list is one of this app, also where an earlier build wrote no record.
        if copy.held == Held::Plain {
            copy.held = Held::Own;
        }
        let orig_pdf = copy.pdf.clone();
        let orig_kept = copy.kept.clone();
        let mut pdf = rename(&copy.pdf);
        copy.kept = rename(&copy.kept);
        if let Some((from, fact)) = &mut copy.from {
            let renamed = rename(from);
            if renamed != *from {
                *from = renamed;
                if let Some(now) = FileState::of(Path::new(&*from)).fact() {
                    *fact = now.to_owned();
                }
            }
        }
        if copy.kept != orig_kept && copy.version.is_some() {
            copy.version = FileState::of(Path::new(&copy.kept))
                .fact()
                .map(str::to_owned);
        }
        if copy.receipt.is_some() {
            copy.taken = true;
        } else if let Some(version) = legacy_version(Path::new(&copy.kept)) {
            copy.taken = true;
            copy.receipt = Some(receipt_of(&orig_pdf, &orig_kept, &version));
            copy.version = FileState::of(Path::new(&copy.kept))
                .fact()
                .map(str::to_owned);
        } else {
            // Without a verified version, never suppress a possibly newer copy under the same name.
            copy.taken = false;
        }
        let wanted = if Path::new(&pdf).is_absolute() {
            pdf = key_here(&pdf, is_lower(&orig_pdf), &copy.kept);
            Some(Wanted::new(Path::new(&pdf)))
        } else {
            None
        };
        (Copy { pdf, ..copy }, wanted)
    });
    let added: Vec<_> = added.collect();
    change(profile, |notices| {
        for (copy, wanted) in &added {
            let same_pdf = |known: &Copy| {
                known.pdf == copy.pdf
                    || wanted
                        .as_ref()
                        .is_some_and(|wanted| wanted.claim(&known.pdf, &known.kept) == Claim::Sure)
            };
            if copy.receipt.is_some() {
                let is_known = notices.iter().any(|(key, kept)| {
                    let record = parts(key, kept).1.and_then(any_record);
                    record.is_some_and(|record| Some(record.receipt) == copy.receipt)
                });
                if is_known {
                    continue;
                }
                // The same one without a receipt gets the record, so that its end is known too.
                for known in copies(notices) {
                    if known.receipt.is_none() && known.kept == copy.kept && same_pdf(&known) {
                        remove(notices, &known);
                    }
                }
            } else if copies(notices)
                .iter()
                .any(|known| known.kept == copy.kept && same_pdf(known))
            {
                continue;
            }
            add(notices, copy.clone());
        }
    })
}

/// The copies of `original` on the list. For one whose file did not get its name the notice names the place where it
/// still is. A copy that is not there now, or cannot be asked for, stays and is not told.
pub fn find(profile: &Path, original: &Path) -> Vec<KeptOriginal> {
    try_find(profile, Some(original)).unwrap_or_default()
}

fn export_list(folder: &Path) -> bool {
    let parent = folder.parent().unwrap_or(folder);
    parent.ends_with("export-recovery")
}

// Export-only entries use the existing three-part key. They name paths for
// display, never files to probe or remove. A real original has a nonempty path.
const OUTCOMES: [&str; 3] = ["missing", "complete", "unfinished"];
const BATCH_RECEIPT: &str = "batch-receipt";
const EXPORT_DISMISSED: &str = "dismissed-export-";

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ExportBatch {
    pub paths: [Vec<String>; 3],
    pub receipt: String,
}

pub(crate) fn batch(folder: &Path) -> io::Result<ExportBatch> {
    Ok(read_batch(&read_map(&path(folder))?))
}

fn read_batch(list: &Notices) -> ExportBatch {
    let mut batch = ExportBatch::default();
    for (key, file) in list {
        if let ("", Some(name)) = parts(key, file) {
            if name == BATCH_RECEIPT {
                batch.receipt = file.clone();
            } else if let Some(index) = OUTCOMES.iter().position(|&kind| kind == name) {
                batch.paths[index].push(file.clone());
            }
        }
    }
    // A legacy outcome has a stable identity until it is superseded by a new receipt.
    if batch.receipt.is_empty() && batch.paths.iter().any(|paths| !paths.is_empty()) {
        let id = receipt_of("", "batch", &format!("{:?}", batch.paths));
        batch.receipt = format!("batch-legacy-{id}");
    }
    batch
}

fn clear_batch(list: &mut Notices) {
    list.retain(|key, path| {
        !matches!(parts(key, path), ("", Some(name))
            if name == BATCH_RECEIPT || OUTCOMES.contains(&name))
    });
}

pub(crate) fn record_batch(folder: &Path, batch: &mut ExportBatch) -> io::Result<bool> {
    let file = path(folder);
    let mut list = read_map(&file)?;
    clear_batch(&mut list);
    batch.receipt.clear();
    if batch.paths.iter().any(|p| !p.is_empty()) {
        batch.receipt = format!("batch-{}", fsio::random_hex(8));
        list.insert(
            key_of("", BATCH_RECEIPT, &batch.receipt),
            batch.receipt.clone(),
        );
    }
    for (kind, paths) in OUTCOMES.into_iter().zip(&batch.paths) {
        for path in paths {
            list.insert(key_of("", kind, path), path.clone());
        }
    }
    write_map(&file, &list)?;
    Ok(list.is_empty())
}

fn dismissal_path(folder: &Path, receipt: &str) -> PathBuf {
    use sha2::{Digest as _, Sha256};
    folder.join(format!(
        "{EXPORT_DISMISSED}{}",
        witness::hex(&Sha256::digest(receipt.as_bytes()))
    ))
}

pub(crate) fn export_dismissed(folder: &Path, receipt: &str) -> bool {
    fs::symlink_metadata(dismissal_path(folder, receipt))
        .is_ok_and(|meta| meta.is_file() && meta.len() == 0)
}

/// Only local journal markers are written here: the owner may still need the copy as proof.
pub(crate) fn dismiss_export(
    folder: &Path,
    batch: Option<&str>,
    shown: &[KeptOriginal],
) -> io::Result<()> {
    let _write = super::gate::write()?;
    for id in batch
        .into_iter()
        .chain(shown.iter().filter_map(|n| n.receipt.as_deref()))
    {
        match fs::File::create_new(dismissal_path(folder, id)) {
            Ok(file) => fsio::sync_file(&file)?,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    fsio::sync_dir(folder)
}

/// Apply exact dismissals only once the plan is retired, while holding its owner lock.
pub(crate) fn acknowledge(folder: &Path) -> io::Result<bool> {
    let file = path(folder);
    let mut list = read_map(&file)?;
    let before = list.len();
    let id = read_batch(&list).receipt;
    if !id.is_empty() && export_dismissed(folder, &id) {
        clear_batch(&mut list);
    }
    for copy in copies(&list) {
        if copy
            .receipt
            .as_deref()
            .is_some_and(|id| export_dismissed(folder, id))
        {
            remove(&mut list, &copy);
        }
    }
    if list.len() != before {
        write_map(&file, &list)?;
    }
    Ok(list.is_empty())
}

pub(crate) fn clear_export_dismissals(folder: &Path) -> io::Result<()> {
    for name in fsio::list(folder)? {
        if name
            .strip_prefix(EXPORT_DISMISSED)
            .is_some_and(|id| id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            fsio::remove_on_drive(&folder.join(name))?;
        }
    }
    Ok(())
}

/// A pre-move receipt names a possible second link. Its presence proves no ownership.
pub(crate) fn pending_link(folder: &Path, source: &Path) -> io::Result<Option<PathBuf>> {
    for copy in copies(&read_map(&path(folder))?) {
        if let Some((from, fact)) = copy.from
            && Path::new(&from) == source
        {
            let kept = PathBuf::from(copy.kept);
            if kept != source && kept.parent() == source.parent() && kept.try_exists()? {
                // Another writer won this name before the move. The next expect replaces
                // the proposal for this exact source and version in the same list write.
                if let Some(id) = witness::file_id(&fact)
                    && witness::path_fact(source)?.as_ref() == Some(&fact)
                    && witness::path_fact(&kept)?
                        .as_deref()
                        .and_then(witness::file_id)
                        .is_some_and(|other| other != id)
                {
                    continue;
                }
                return Ok(Some(kept));
            }
        }
    }
    Ok(None)
}

/// With no plan left, read all visible copies in this export's own list.
pub(crate) fn try_find(profile: &Path, original: Option<&Path>) -> io::Result<Vec<KeptOriginal>> {
    let found_at = next_generation();
    let notices = read_map(&path(profile))?;
    let wanted = original.map(Wanted::new);
    let mut told: BTreeMap<PathBuf, ((bool, u64), KeptOriginal)> = BTreeMap::new();
    let mut is_dated = true;
    for copy in copies(&notices) {
        if copy
            .receipt
            .as_deref()
            .is_some_and(|receipt| is_receipt_dismissed(profile, receipt))
        {
            continue;
        }
        let claim = wanted
            .as_ref()
            .map_or(Claim::Sure, |w| w.claim(&copy.pdf, &copy.kept));
        let mut cause = match (claim, copy.held) {
            (Claim::No, _) => continue,
            (Claim::Unclear, _) => KeptCause::Unclear,
            (Claim::Sure, Held::Left) => KeptCause::Earlier,
            (Claim::Sure, Held::Plain | Held::Own) => copy.cause,
        };
        let source = original.and(copy.from.as_ref());
        let hidden = source.filter(|(from, _)| from != &copy.kept);
        let visible = PathBuf::from(&copy.kept);
        let (kept, proven, unreadable) =
            match hidden.map(|(from, fact)| (from, fact, FileState::of(Path::new(from)))) {
                Some((from, fact, FileState::Fact(now))) if witness::is_version(&now, fact) => {
                    (PathBuf::from(from), true, false)
                }
                Some((from, _, FileState::Present)) => (PathBuf::from(from), false, true),
                Some((_, _, FileState::Unknown)) if !export_list(profile) => continue,
                _ => match FileState::of(&visible) {
                    FileState::Fact(now) => (visible, copy.matches_fact(Some(&now)), false),
                    FileState::Absent => continue,
                    FileState::Unknown if !export_list(profile) => continue,
                    FileState::Present | FileState::Unknown => (visible, false, true),
                },
            };
        if unreadable || (!proven && copy.receipt.is_some()) {
            cause = KeptCause::Unverified;
        }
        is_dated &= copy.receipt.is_none() || !is_older(copy.seen, SEEN);
        let rank = (proven, copy.seen);
        let notice = KeptOriginal {
            original: original.map_or_else(|| PathBuf::from(copy.pdf), Path::to_owned),
            kept: kept.clone(),
            cause,
            receipt: copy.receipt,
            found_at: Some(found_at),
            version: None,
            listed: Listed::None,
        };
        // Of two with one name, a version-verified entry wins over an unverified one.
        if (told.get(&kept)).is_none_or(|(best, _)| *best <= rank) {
            told.insert(kept, (rank, notice));
        }
    }
    let mut found: Vec<_> = told.into_values().map(|(_, notice)| notice).collect();
    found.retain(|notice| !is_dismissed(profile, notice));
    if !is_dated && let Err(error) = change(profile, |notices| date(notices, &found)) {
        log::warn!("the list of kept versions keeps an old date: {error}");
    }
    Ok(found)
}

/// Writes that `found` were seen now.
fn date(notices: &mut Notices, found: &[KeptOriginal]) {
    for mut copy in copies(notices) {
        let Some(mut record) = copy.receipt.take().and_then(|receipt| {
            let is_found = found.iter().any(|it| it.receipt.as_ref() == Some(&receipt));
            let names = notices.iter().filter_map(|(key, its)| parts(key, its).1);
            let mut records = names.filter_map(record);
            is_found.then(|| records.find(|it| it.receipt == receipt))?
        }) else {
            continue;
        };
        let name = |record: &Record| serde_json::to_string(record).expect("a record is plain JSON");
        notices.remove(&key_of(&copy.pdf, &name(&record), &copy.kept));
        record.seen = now();
        notices.insert(key_of(&copy.pdf, &name(&record), &copy.kept), copy.kept);
    }
}

/// Forgets one kept copy once the user dismisses its notice, and no other that has the same name. A notice without
/// a receipt is about an entry without one.
pub fn forget(profile: &Path, notice: &KeptOriginal) -> io::Result<()> {
    let _legacy = LegacyDismissGuard(record_dismissal(profile, notice));
    let kept = notice.kept.to_string_lossy();
    if let Some(receipt) = notice.receipt.as_deref() {
        return change(profile, |notices| {
            let all = copies(notices);
            let is_it = |copy: &Copy| copy.receipt.as_deref() == Some(receipt);
            let exact: Vec<_> = all.iter().filter(|copy| is_it(copy)).collect();
            if exact.is_empty() {
                return;
            }
            let dismissed: Vec<_> = exact
                .iter()
                .copied()
                .filter(|copy| copy.kept == kept && copy.version().is_some())
                .collect();
            let has_candidate = !dismissed.is_empty()
                && all.iter().any(|copy| {
                    !is_it(copy)
                        && copy.kept == kept
                        && copy.version().is_some()
                        && dismissed.iter().any(|it| same_pdf_key(&copy.pdf, &it.pdf))
                });
            let current = if has_candidate {
                FileState::of(&notice.kept)
            } else {
                FileState::Unknown
            };
            let current_fact = current.fact();
            let is_superseded = |copy: &Copy| {
                has_candidate
                    && !is_it(copy)
                    && dismissed.iter().any(|it| {
                        same_pdf_key(&copy.pdf, &it.pdf)
                            && supersedes(it, copy, &kept, current_fact)
                    })
            };
            let gone: Vec<_> = all
                .iter()
                .filter(|copy| is_it(copy) || is_superseded(copy))
                .cloned()
                .collect();
            let mut freed_pdfs = BTreeSet::new();
            for copy in &gone {
                remove(notices, copy);
                dismiss(notices, copy);
                freed_pdfs.insert(copy.pdf.clone());
            }
            // If removing `gone` freed the plain key of a PDF that still has other copies,
            // give the plain key to the best remaining copy so 0.1.637 still sees it.
            for pdf in freed_pdfs {
                if notices.contains_key(&pdf) {
                    continue;
                }
                let mut remaining: Vec<_> = copies(notices)
                    .into_iter()
                    .filter(|copy| copy.pdf == pdf)
                    .collect();
                if remaining.is_empty() {
                    continue;
                }
                if remaining.len() > 1 {
                    remaining.sort_by_key(|copy| {
                        (
                            !FileState::of(Path::new(&copy.kept)).is_present(),
                            copy.held == Held::Left,
                        )
                    });
                }
                let promote = remaining.remove(0);
                remove(notices, &promote);
                add(notices, promote);
            }
        });
    }
    let wanted = Wanted::new(&notice.original);
    let is_it = |copy: &Copy| copy.receipt.is_none() && copy.kept == kept;
    change(profile, |notices| {
        let own = wanted.copies(notices);
        let (gone, told): (Vec<_>, Vec<_>) = own.into_iter().partition(is_it);
        for copy in copies(notices) {
            if is_it(&copy) && wanted.claim(&copy.pdf, &copy.kept) == Claim::Unclear {
                remove(notices, &copy);
                dismiss(notices, &copy);
            }
        }
        tell(notices, &wanted, told);
        gone.iter().for_each(|copy| dismiss(notices, copy));
    })
}

/// Formats the localized kept-original notice with bidi isolation around the kept file path.
pub fn format_notice(notice: &KeptOriginal, strings: &Strings) -> String {
    let display = format!("\u{2068}{}\u{2069}", notice.kept.display());
    strings
        .text(match notice.cause {
            KeptCause::OtherProgram => "errors.file.recoveryKeptOriginal",
            KeptCause::FailedSave => "errors.file.failedSaveKeptOriginal",
            KeptCause::Earlier => "errors.file.earlierVersionKept",
            KeptCause::Unclear => "errors.file.unclearVersionKept",
            KeptCause::Unverified => "errors.file.unverifiedVersionKept",
        })
        .replace("{path}", &display)
}

#[cfg(test)]
mod stable_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remember_find_and_forget_round_trip_and_require_kept_file_on_disk() {
        let dir = crate::store::testing::scratch("kept-notices");
        let profile = dir.join("profile");
        fs::create_dir_all(&profile).unwrap();
        let original = dir.join("book.pdf");
        let kept = dir.join("book (original).pdf");
        fs::write(&original, b"%PDF-1.4\n").unwrap();
        fs::write(&kept, b"%PDF-1.4 old\n").unwrap();

        let notice = KeptOriginal::new(&original, kept.clone(), KeptCause::OtherProgram);
        remember(&profile, &notice).unwrap();
        assert_eq!(find(&profile, &original), std::slice::from_ref(&notice));

        // While nobody can tell where the kept file is, the notice waits.
        let away = dir.join("away");
        for name in [&original, &kept] {
            fs::rename(name, name.with_extension("away")).unwrap();
        }
        assert!(find(&profile, &original).is_empty());
        for name in [&original, &kept] {
            fs::rename(name.with_extension("away"), name).unwrap();
        }
        assert_eq!(find(&profile, &original), std::slice::from_ref(&notice));

        // Without the kept file it is not told, but it can come back.
        fs::rename(&kept, &away).unwrap();
        assert!(find(&profile, &original).is_empty());
        fs::rename(&away, &kept).unwrap();
        assert_eq!(find(&profile, &original), std::slice::from_ref(&notice));

        forget(&profile, &notice).unwrap();
        assert!(find(&profile, &original).is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Each start that cannot give it its name writes it down again.
    #[test]
    fn a_version_that_is_still_hidden_can_be_dismissed_after_it_was_listed_twice() {
        let dir = crate::store::testing::scratch("kept-notices-hidden");
        let [original, hidden] = ["book.pdf", ".book.pdf.evb-replaced"].map(|name| {
            fs::write(dir.join(name), b"%PDF-1.4\n").unwrap();
            dir.join(name)
        });
        let mut notice = None;
        for _ in 0..2 {
            begin(&dir);
            let (expected, written) =
                expect(None, &original, &hidden, &hidden, KeptCause::FailedSave);
            written.unwrap();
            notice = Some(expected);
        }
        let notice = notice.unwrap();
        assert_eq!(find(&dir, &original), std::slice::from_ref(&notice));
        forget(&dir, &notice).unwrap();
        assert!(find(&dir, &original).is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Nobody has seen it for half a year, or somebody has.
    #[test]
    fn a_copy_leaves_the_list_only_after_a_long_time_out_of_sight() {
        let dir = crate::store::testing::scratch("kept-notices-old");
        let write = |name: &str| {
            fs::write(dir.join(name), b"%PDF-1.4\n").unwrap();
            dir.join(name)
        };
        let [seen, away] = [write("seen.pdf"), write("away.pdf")];
        let [seen_copy, away_copy] = ["seen (original).pdf", "away (original).pdf"].map(write);
        for (pdf, kept) in [(&seen, &seen_copy), (&away, &away_copy)] {
            let notice = KeptOriginal::new(pdf, kept.clone(), KeptCause::FailedSave);
            remember(&dir, &notice).unwrap();
        }
        let theirs = write("theirs (original).pdf");
        let plain = normalize_key(&dir.join("theirs.pdf"));
        let age = |days: u64| {
            let mut notices = Notices::new();
            let mut dated = copies(&read_map(&path(&dir)).unwrap());
            dated.retain(|copy| copy.receipt.is_some());
            for mut copy in dated {
                copy.seen -= days * 24 * 60 * 60 * 1000;
                add(&mut notices, copy);
            }
            notices.insert(plain.clone(), theirs.to_string_lossy().into_owned());
            write_map(&path(&dir), &notices).unwrap();
        };
        fs::rename(&away_copy, dir.join("elsewhere.pdf")).unwrap();
        for days in [100, 100] {
            age(days);
            assert_eq!(find(&dir, &seen).len(), 1);
            assert!(find(&dir, &away).is_empty());
        }
        let notices = read_map(&path(&dir)).unwrap();
        let left: Vec<_> = copies(&notices).into_iter().map(|copy| copy.kept).collect();
        assert!(left.iter().any(|kept| Path::new(kept) == seen_copy));
        assert!(left.iter().any(|kept| Path::new(kept) == theirs));
        assert_eq!(left.len(), 2, "{left:?}");
        assert!(!notices.contains_key(&normalize_key(&away)));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Every kept copy of one PDF stays listed with its cause until that one is dismissed, and another PDF's
    /// notices are its own.
    #[test]
    fn each_kept_copy_is_remembered_until_it_is_dismissed() {
        let dir = crate::store::testing::scratch("kept-notices-several");
        let profile = dir.join("profile");
        fs::create_dir_all(&profile).unwrap();
        let notice = |pdf: &str, copy: &str, cause| {
            for name in [pdf, copy] {
                fs::write(dir.join(name), b"%PDF-1.4\n").unwrap();
            }
            KeptOriginal::new(&dir.join(pdf), dir.join(copy), cause)
        };
        let of_book = [
            notice("book.pdf", "book (original).pdf", KeptCause::FailedSave),
            notice("book.pdf", "book (original 2).pdf", KeptCause::FailedSave),
            notice("book.pdf", "book (original 3).pdf", KeptCause::OtherProgram),
            notice("book.pdf", "book (original 4).pdf", KeptCause::OtherProgram),
        ];
        let other = notice("other.pdf", "other (original).pdf", KeptCause::FailedSave);
        for notice in of_book.iter().chain([&other, &of_book[0]]) {
            remember(&profile, notice).unwrap();
        }
        let found = find(&profile, &dir.join("book.pdf"));
        assert_eq!(found.len(), of_book.len());
        assert!(of_book.iter().all(|notice| found.contains(notice)));

        forget(&profile, &of_book[1]).unwrap();
        let found = find(&profile, &dir.join("book.pdf"));
        assert_eq!(found.len(), 3);
        assert!(!found.contains(&of_book[1]));
        assert_eq!(find(&profile, &dir.join("other.pdf")), [other]);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// 0.1.637 takes a file it cannot parse for an empty one. Here its bytes stay beside the new file.
    #[test]
    fn a_damaged_notice_file_is_set_aside_and_new_notices_are_kept() {
        let dir = crate::store::testing::scratch("kept-notices-damaged");
        let profile = dir.join("profile");
        fs::create_dir_all(&profile).unwrap();
        let (original, kept) = (dir.join("book.pdf"), dir.join("book (original).pdf"));
        fs::write(&kept, b"%PDF-1.4 old\n").unwrap();
        let notice = KeptOriginal::new(&original, kept, KeptCause::OtherProgram);
        for (round, damaged) in ["{ not valid json", "[]", "null"].into_iter().enumerate() {
            fs::write(path(&profile), damaged).unwrap();
            let remembered = remember(&profile, &notice);
            assert!(remembered.is_ok(), "{damaged}: {remembered:?}");
            assert_eq!(find(&profile, &original), std::slice::from_ref(&notice));
            let aside: Vec<_> = fs::read_dir(&profile)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.extension().is_some_and(|e| e == "corrupt"))
                .map(|path| fs::read_to_string(path).unwrap())
                .collect();
            assert_eq!(aside.len(), round + 1);
            assert!(aside.iter().any(|text| text == damaged));
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_notice_file_that_cannot_be_read_stays() {
        let dir = crate::store::testing::scratch("kept-notices-err");
        let file = path(&dir);
        fs::create_dir(&file).unwrap();
        let notice = KeptOriginal::new(
            &dir.join("book.pdf"),
            dir.join("book (original).pdf"),
            KeptCause::OtherProgram,
        );
        assert!(remember(&dir, &notice).is_err());
        assert!(file.is_dir());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// 0.1.637 skips a value that is not a path, and its own file reads as it is.
    #[test]
    fn a_notice_of_stable_stays_beside_an_odd_one() {
        let dir = crate::store::testing::scratch("kept-notices-stable");
        let written: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/stable-0.1.637/kept-original-notices.json.fixture"
        ))
        .unwrap();
        let (_, kept) = written.as_object().unwrap().iter().next().unwrap();
        let name = Path::new(kept.as_str().unwrap()).file_name().unwrap();
        let (original, kept) = (dir.join("first.pdf"), dir.join(name));
        fs::write(&kept, b"%PDF-1.4 old\n").unwrap();
        let mut stored = serde_json::Map::new();
        stored.insert(normalize_key(&original), kept.to_str().unwrap().into());
        stored.insert("/odd.pdf".into(), Value::Null);
        fs::write(path(&dir), Value::Object(stored).to_string()).unwrap();
        let notice = KeptOriginal::new(&original, kept, KeptCause::OtherProgram);
        assert_eq!(find(&dir, &original), [notice]);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// The Save of a file behind a linked folder writes the notice down before it asks the drive.
    #[cfg(unix)]
    #[test]
    fn a_noted_copy_gets_its_place_and_stays_dismissed() {
        let dir = crate::store::testing::scratch("kept-notices-noted");
        let folder = dir.join("real");
        fs::create_dir(&folder).unwrap();
        std::os::unix::fs::symlink(&folder, dir.join("link")).unwrap();
        fs::write(folder.join("book.pdf"), b"%PDF-1.4\n").unwrap();
        let kept = folder.join("book (original).pdf");
        fs::write(&kept, b"%PDF-1.4\n").unwrap();
        let original = dir.join("link/book.pdf");
        let notice = KeptOriginal::new(&original, kept, KeptCause::FailedSave);
        // Each round has a receipt of its own.
        let listed = || {
            let copies = copies(&read_map(&path(&dir)).unwrap());
            let shown = copies.into_iter();
            let shown = shown.map(|it| (it.pdf, it.kept, it.cause, it.held == Held::Own));
            shown.collect::<Vec<_>>()
        };
        remember(&dir, &notice).unwrap();
        let expected = listed();
        assert_eq!(expected.len(), 1);
        fs::remove_file(path(&dir)).unwrap();

        let noted = note(&dir, &notice).unwrap();
        assert_eq!(read_map(&path(&dir)).unwrap().len(), 1);
        remember_noted(&dir, &notice, &noted).unwrap();
        assert_eq!(listed(), expected);
        // Noted once more, it adds nothing that stays.
        let again = note(&dir, &notice).unwrap();
        remember_noted(&dir, &notice, &again).unwrap();
        assert_eq!(listed(), expected);

        fs::remove_file(path(&dir)).unwrap();
        let noted = note(&dir, &notice).unwrap();
        fs::write(path(&dir), "{}").unwrap();
        remember_noted(&dir, &notice, &noted).unwrap();
        assert!(read_map(&path(&dir)).unwrap().is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn half_a_character_in_a_path_does_not_name_its_neighbour() {
        let dir = crate::store::testing::scratch("kept-notices-half");
        let write = |name: &str| {
            fs::write(dir.join(name), b"%PDF-1.4\n").unwrap();
            dir.join(name)
        };
        let neighbour = write("half \u{fffd}.pdf");
        let kept = write("half \u{fffd} (original).pdf");
        let whole = write("whole.pdf");
        let of = |pdf: &Path| KeptOriginal::new(pdf, kept.clone(), KeptCause::OtherProgram);
        remember(&dir, &of(&neighbour)).unwrap();
        remember(&dir, &of(&whole)).unwrap();
        let text = fs::read_to_string(path(&dir)).unwrap();
        fs::write(path(&dir), text.replace('\u{fffd}', r"\ud83d")).unwrap();
        assert_eq!(find(&dir, &neighbour), []);
        assert_eq!(find(&dir, &whole), []);
        // What it says stays beside a new notice.
        let copy = write("whole (original).pdf");
        let new = KeptOriginal::new(&whole, copy, KeptCause::FailedSave);
        remember(&dir, &new).unwrap();
        assert_eq!(find(&dir, &whole), [new]);
        let listed = copies(&read_map(&path(&dir)).unwrap());
        assert_eq!(listed.len(), 3);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cut_01637_replace_recovers_kept_notices_and_refuses_unsettleable_journal() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("book.pdf");
        let kept = dir.path().join("book (original).pdf");
        fs::write(&original, b"%PDF-1.4\n").unwrap();
        fs::write(&kept, b"%PDF-1.4 old\n").unwrap();

        // 1. No journal -> empty.
        let empty = tempfile::tempdir().unwrap();
        assert!(find(empty.path(), &original).is_empty());

        // 2. Cut 0.1.637 replace -> kept notice restored and journal gone.
        let recovered = tempfile::tempdir().unwrap();
        let file = path(recovered.path());
        let old = serde_json::json!({
            normalize_key(&original): kept.to_string_lossy()
        })
        .to_string();
        let (backup, journal) =
            super::super::replace::write_cut_01637_replace(&file, old.as_bytes(), b"{}");
        assert_eq!(
            find(recovered.path(), &original),
            [KeptOriginal::new(
                &original,
                kept.clone(),
                KeptCause::OtherProgram
            )]
        );
        assert_eq!(fs::read(&file).unwrap(), old.as_bytes());
        assert!(!journal.exists());
        assert!(!backup.exists());

        // 3. Unsettleable journal (malformed JSON) -> remember refuses without quarantining or writing.
        let blocked = tempfile::tempdir().unwrap();
        let blocked_file = path(blocked.path());
        let (backup, journal) =
            super::super::replace::write_cut_01637_replace(&blocked_file, old.as_bytes(), b"{}");
        fs::write(&journal, b"{broken").unwrap();
        let notice = KeptOriginal::new(&original, kept, KeptCause::FailedSave);
        assert!(remember(blocked.path(), &notice).is_err());
        assert!(!blocked_file.exists());
        assert_eq!(fs::read(&journal).unwrap(), b"{broken");
        assert!(backup.exists());
    }
}
