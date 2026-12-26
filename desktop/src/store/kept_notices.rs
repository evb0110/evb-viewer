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
//! app ends in between. The list only tells: nothing here moves a file. While the copy is not there, the
//! version can still be under its hidden name, and the notice says so.
//!
//! A key of an earlier build of this app is in lower case on macOS and Windows. It is found too, and the
//! copy's name says which of two PDFs that differ only in case it is about. Where that does not help, both
//! show the copy, until it is dismissed at one of them, and say that it can be of the other.
use super::{drill, fsio, lease, publication, reach};
use crate::shell::catalog::Strings;
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs, io,
    path::{Path, PathBuf},
    sync::Mutex,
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
}

/// The earlier version of `original` that a Save kept beside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptOriginal {
    pub original: PathBuf,
    pub kept: PathBuf,
    pub cause: KeptCause,
}

impl KeptOriginal {
    pub fn new(original: &Path, kept: PathBuf, cause: KeptCause) -> Self {
        Self {
            original: original.to_owned(),
            kept,
            cause,
        }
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

static WRITE_LOCK: Mutex<()> = Mutex::new(());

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
            copy != kept || self.claim(parts(key, copy).0, copy) != Claim::Unclear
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
    let object: Map<String, Value> = notices
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    let mut bytes = serde_json::to_vec_pretty(&Value::Object(object))?;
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
struct Copy {
    pdf: String,
    kept: String,
    /// As it was recorded.
    cause: KeptCause,
    held: Held,
}

/// Every copy the list tells of, each once.
fn copies(notices: &Notices) -> Vec<Copy> {
    let find = |names: &[(&str, KeptCause)], name| {
        let found = names.iter().find(|(known, _)| *known == name);
        found.map(|(_, cause)| *cause)
    };
    notices
        .iter()
        .filter_map(|(key, kept)| {
            let (pdf, name) = parts(key, kept);
            let (cause, held) = match name {
                None => {
                    let recorded =
                        |(name, _): &(&str, _)| notices.contains_key(&key_of(pdf, name, kept));
                    if RECORDS.iter().any(recorded) {
                        return None;
                    }
                    (KeptCause::OtherProgram, Held::Plain)
                }
                Some(name) => match find(&RECORDS, name) {
                    Some(cause) if notices.get(pdf) == Some(kept) => (cause, Held::Own),
                    Some(cause) => (cause, Held::Left),
                    None => (find(&CAUSES, name)?, Held::Own),
                },
            };
            Some(Copy {
                pdf: pdf.to_owned(),
                kept: kept.clone(),
                cause,
                held,
            })
        })
        .collect()
}

/// Adds `copy`, under the plain key while that is free.
fn add(notices: &mut Notices, copy: Copy) {
    let Copy {
        pdf,
        kept,
        cause,
        held,
    } = copy;
    let is_free = !notices.contains_key(&pdf);
    let names = if is_free || held == Held::Left {
        RECORDS
    } else {
        CAUSES
    };
    if !is_free || held != Held::Plain {
        let name = names.iter().find(|(_, known)| *known == cause);
        let name = name.map_or(names[0].0, |(name, _)| name);
        notices.insert(key_of(&pdf, name, &kept), kept.clone());
    }
    if is_free {
        notices.insert(pdf, kept);
    }
}

/// Makes `told` the copies the list tells of `wanted`. The plain key keeps its copy. A free one gets the
/// first that is there, so that the old app tells it, and before others one it has not listed yet.
fn tell(notices: &mut Notices, wanted: &Wanted, mut told: Vec<Copy>) {
    let plain = notices.get(&wanted.key).cloned();
    told.sort_by_key(|copy| {
        (
            plain.as_ref() != Some(&copy.kept),
            fs::metadata(&copy.kept).is_err(),
            copy.held == Held::Left,
        )
    });
    notices.retain(|key, kept| {
        let (pdf, name) = parts(key, kept);
        let mut known = CAUSES.iter().chain(&RECORDS);
        name.is_some_and(|name| !known.any(|(known, _)| *known == name))
            || wanted.claim(pdf, kept) != Claim::Sure
    });
    for copy in told {
        let pdf = wanted.key.clone();
        add(notices, Copy { pdf, ..copy });
    }
}

/// The list of this process, and each copy on it that was written down before its move, with its key.
struct Expected {
    profile: PathBuf,
    keys: HashMap<PathBuf, String>,
}

#[cfg(not(test))]
static EXPECTED: Mutex<Option<Expected>> = Mutex::new(None);

#[cfg(not(test))]
fn expected<T>(work: impl FnOnce(&mut Option<Expected>) -> T) -> T {
    work(&mut EXPECTED.lock().unwrap_or_else(|poison| poison.into_inner()))
}

// Many tests stand for as many apps, each on its own thread.
#[cfg(test)]
thread_local! {
    static EXPECTED: std::cell::RefCell<Option<Expected>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn expected<T>(work: impl FnOnce(&mut Option<Expected>) -> T) -> T {
    EXPECTED.with_borrow_mut(work)
}

/// Every copy that a Save keeps from now on gets on the list of `profile` before its file moves.
pub(crate) fn begin(profile: &Path) {
    let begun = Expected {
        profile: profile.to_owned(),
        keys: HashMap::new(),
    };
    expected(|expected| *expected = Some(begun));
}

/// Writes down that a version of `original` is about to get the name `kept`. The Save goes on where that
/// fails: then the window writes it down afterwards.
pub(super) fn expect(original: &Path, kept: &Path, cause: KeptCause) {
    let profile = expected(|expected| expected.as_ref().map(|it| it.profile.clone()));
    let Some(profile) = profile.filter(|_| reach::still_wanted().is_ok()) else {
        return;
    };
    let written = write(
        &profile,
        &KeptOriginal::new(original, kept.to_owned(), cause),
    );
    expected(|expected| {
        let Some(expected) = expected else { return };
        match written {
            Ok(key) => {
                expected.keys.insert(kept.to_owned(), key);
            }
            Err(error) => {
                expected.keys.remove(kept);
                log::warn!("a kept version is not written down before its move: {error}");
            }
        }
    });
}

/// Another file took the name `kept` first.
pub(super) fn take_back(kept: &Path) {
    let found = expected(|expected| {
        let expected = expected.as_mut()?;
        let key = expected.keys.remove(kept)?;
        Some((expected.profile.clone(), key))
    });
    if let Some((profile, key)) = found
        && let Err(error) = change(&profile, |notices| {
            notices.remove(&key);
        })
    {
        log::warn!("the list of kept versions names a file that is none: {error}");
    }
}

/// The key of a copy on the list.
pub struct Noted(String);

/// Makes sure that a copy a save kept is on the list, as `path` is spelled, and asks no drive. `remember_noted`
/// puts it in its right place. One that `expect` wrote down is not written again: the reader can have dismissed
/// it since.
pub fn note(profile: &Path, notice: &KeptOriginal) -> io::Result<Noted> {
    let known = expected(|expected| {
        let expected = expected.as_ref().filter(|it| it.profile == profile)?;
        expected.keys.get(&notice.kept).cloned()
    });
    known.map_or_else(|| write(profile, notice), Ok).map(Noted)
}

/// Answers the key once it is on the disk for good.
fn write(profile: &Path, notice: &KeptOriginal) -> io::Result<String> {
    let absolute = std::path::absolute(&notice.original);
    let absolute = absolute.unwrap_or_else(|_| notice.original.clone());
    let kept = notice.kept.to_string_lossy().into_owned();
    let name = CAUSES.iter().find(|(_, cause)| *cause == notice.cause);
    let name = name.map_or(CAUSES[0].0, |(name, _)| name);
    let key = key_of(&plain(&absolute.to_string_lossy()), name, &kept);
    let _held = WRITE_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let file = path(profile);
    let mut notices = read_to_change(&file)?;
    if notices.insert(key.clone(), kept).is_none() {
        write_map(&file, &notices)?;
    }
    drill::point("kept-synced")?;
    // The replacement of the list, also one that an earlier try made.
    fsio::where_able(fsio::sync_dir(profile))?;
    Ok(key)
}

/// Remembers a copy a save kept, beside those remembered before and instead of what `note` wrote of it.
pub fn remember_noted(profile: &Path, notice: &KeptOriginal, noted: &Noted) -> io::Result<()> {
    remember_instead(profile, notice, Some(&noted.0))
}

/// Remembers a copy a save kept, beside those remembered before.
pub fn remember(profile: &Path, notice: &KeptOriginal) -> io::Result<()> {
    remember_instead(profile, notice, None)
}

fn remember_instead(profile: &Path, notice: &KeptOriginal, noted: Option<&str>) -> io::Result<()> {
    let wanted = Wanted::new(&notice.original);
    let kept = notice.kept.to_string_lossy().into_owned();
    change(profile, |notices| {
        // Gone means that the reader has dismissed it.
        if noted.is_some_and(|noted| notices.remove(noted).is_none()) {
            return;
        }
        wanted.settle(notices, &kept);
        let mut told = wanted.copies(notices);
        if !told.iter().any(|copy| copy.kept == kept) {
            told.push(Copy {
                pdf: wanted.key.clone(),
                kept: kept.clone(),
                cause: notice.cause,
                held: Held::Own,
            });
        }
        tell(notices, &wanted, told);
    })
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
        edit(&mut notices);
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

/// Adds the notices in `from` to those of `profile`. `rename` gives a path its name here.
pub(super) fn merge(
    from: &Path,
    profile: &Path,
    rename: impl Fn(&str) -> String,
) -> io::Result<()> {
    let found = copies(&read_map(&path(from))?);
    let added = found.into_iter().map(|mut copy| {
        // The list is one of this app, also where an earlier build wrote no record.
        if copy.held == Held::Plain {
            copy.held = Held::Own;
        }
        let mut pdf = rename(&copy.pdf);
        let kept = rename(&copy.kept);
        if Path::new(&pdf).is_absolute() {
            pdf = key_here(&pdf, is_lower(&copy.pdf), &kept);
        }
        (pdf, kept, copy.cause, copy.held)
    });
    let added: Vec<_> = added.collect();
    change(profile, |notices| {
        for (pdf, kept, cause, held) in &added {
            let known = copies(notices);
            if !known
                .iter()
                .any(|known| known.pdf == *pdf && known.kept == *kept)
            {
                let copy = Copy {
                    pdf: pdf.clone(),
                    kept: kept.clone(),
                    cause: *cause,
                    held: *held,
                };
                add(notices, copy);
            }
        }
    })
}

/// The copies of `original` on the list. For one that is not there the notice names the hidden file, if that
/// is. With neither, the copy is gone: moved or deleted, or it never came to be. It leaves the list then, so
/// that another file of that name is not told as one. A copy that cannot be asked for stays and is not told now.
pub fn find(profile: &Path, original: &Path) -> Vec<KeptOriginal> {
    let Ok(notices) = read_map(&path(profile)) else {
        return Vec::new();
    };
    let wanted = Wanted::new(original);
    let listed = copies(&notices).into_iter().filter_map(|copy| {
        let cause = match (wanted.claim(&copy.pdf, &copy.kept), copy.held) {
            (Claim::No, _) => return None,
            (Claim::Unclear, _) => KeptCause::Unclear,
            (Claim::Sure, Held::Left) => KeptCause::Earlier,
            (Claim::Sure, Held::Plain | Held::Own) => copy.cause,
        };
        Some(KeptOriginal::new(original, copy.kept.into(), cause))
    });
    let (mut found, mut missing) = (Vec::new(), Vec::new());
    for notice in listed {
        match fs::metadata(&notice.kept) {
            Ok(_) => found.push(notice),
            Err(error) if fsio::is_missing(&error) => missing.push(notice),
            Err(_) => {}
        }
    }
    // While the PDF is not there either, its folder can be away. And a Save that works on it now moves both.
    if missing.is_empty() || fs::metadata(original).is_err() {
        return found;
    }
    let Ok(_lock) = lease::lock_destination(original) else {
        return found;
    };
    missing.retain(|notice| fs::metadata(&notice.kept).is_err_and(|it| fsio::is_missing(&it)));
    let hidden = publication::displaced_path(original);
    match fsio::entry(&hidden) {
        Ok(meta) if meta.is_file() => {
            let notice = missing.pop();
            found.extend(notice.map(|notice| KeptOriginal::new(original, hidden, notice.cause)));
        }
        Err(error) if fsio::is_missing(&error) => {
            if let Err(error) = change(profile, |notices| drop_all(notices, &wanted, &missing)) {
                log::warn!("a kept version that is gone stays on the list: {error}");
            }
        }
        _ => {}
    }
    found
}

fn drop_all(notices: &mut Notices, wanted: &Wanted, gone: &[KeptOriginal]) {
    notices.retain(|key, kept| {
        !gone.iter().any(|gone| gone.kept == Path::new(kept))
            || wanted.claim(parts(key, kept).0, kept) != Claim::Sure
    });
}

/// Forgets one kept copy once the user dismisses its notice. With one that is still hidden goes every copy
/// that is not there.
pub fn forget(profile: &Path, notice: &KeptOriginal) -> io::Result<()> {
    let wanted = Wanted::new(&notice.original);
    let kept = notice.kept.to_string_lossy();
    let is_hidden = notice.kept == publication::displaced_path(&notice.original);
    change(profile, |notices| {
        wanted.settle(notices, &kept);
        let mut told = wanted.copies(notices);
        told.retain(|copy| copy.kept != kept && !(is_hidden && fs::metadata(&copy.kept).is_err()));
        tell(notices, &wanted, told);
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

        // Without the kept file it goes, and another file of that name is not told as one.
        fs::rename(&kept, &away).unwrap();
        assert!(find(&profile, &original).is_empty());
        fs::rename(&away, &kept).unwrap();
        assert!(find(&profile, &original).is_empty());

        remember(&profile, &notice).unwrap();
        forget(&profile, &notice).unwrap();
        assert!(find(&profile, &original).is_empty());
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
        let mut stored = Map::new();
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
        remember(&dir, &notice).unwrap();
        let expected = read_map(&path(&dir)).unwrap();
        fs::remove_file(path(&dir)).unwrap();

        let noted = note(&dir, &notice).unwrap();
        assert_eq!(read_map(&path(&dir)).unwrap().len(), 1);
        remember_noted(&dir, &notice, &noted).unwrap();
        assert_eq!(read_map(&path(&dir)).unwrap(), expected);
        // Noted once more, it adds nothing that stays.
        let again = note(&dir, &notice).unwrap();
        remember_noted(&dir, &notice, &again).unwrap();
        assert_eq!(read_map(&path(&dir)).unwrap(), expected);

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
