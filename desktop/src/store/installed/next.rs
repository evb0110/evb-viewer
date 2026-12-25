//! Takes over the work of EVB Viewer Next when EVB Viewer starts beside it.
//!
//! Everything is copied and checked beside this profile's own store first. Renaming Next's
//! profile aside is the one commit point: before it Next still owns its work and the import
//! starts over, after it the staged copies only have to be put in place. The renamed profile
//! stays for thirty days, and for good when anything in it was not taken over.
use super::{inspection, private, resolve, space};
use crate::{
    stable_import,
    store::{
        drill, fsio, guard, kept_notices, lease,
        manifest::{self, DOCUMENTS_DIR},
        replace, signed, witness,
    },
    whiteboard::WHITEBOARD_DIRECTORY_NAME,
    workspace::checkpoint::WORKSPACES_DIR,
};
use evb_desktop::updates::HANDOVER_FILE;
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const LOCK: &str = "native-instance.lock";
/// How long a Next that has just started EVB Viewer gets to quit.
const HANDOVER_WAIT: Duration = Duration::from_secs(30);
/// Names the import in Next's profile. While it is there, that import was not committed.
const TOKEN: &str = "moved-to-evb-viewer";
const STAGING: &str = "next-import";
const CHOICES: &str = "profile";
const KEEP: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// Longer than the start that moved the work: only a later one removes the Next app.
const SETTLED: Duration = Duration::from_secs(10 * 60);
/// What a copy must leave free on the disk.
const RESERVE: u64 = 64 << 20;
const JOURNAL: &str = ".evb-atomic-replace.json";
const DISPLACED: &str = ".evb-replaced";

/// What the user is told, at most once per start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Notice {
    Moved,
    /// Nothing is lost. The next start tries again.
    Later,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    schema: u8,
    id: String,
    /// Seconds since 1970.
    moved_at: u64,
    documents: usize,
    windows: usize,
    /// The name of each file in Next's Whiteboards and its name here.
    files: Vec<(String, String)>,
    choices: bool,
    /// What only the renamed profile holds. It is never deleted while this names anything.
    left: Vec<String>,
    placed: bool,
    /// The renamed profile is gone.
    cleared: bool,
    /// The Next app was removed, or was not there or not ours to remove. Another
    /// installation later is the user's own wish.
    app_removed: bool,
}

impl Receipt {
    fn path(&self, profile: &Path) -> PathBuf {
        profile
            .join("native-migration")
            .join(format!("next-{}.json", self.id))
    }

    fn write(&self, profile: &Path) -> io::Result<()> {
        fsio::write_atomic(&self.path(profile), &serde_json::to_vec(self)?)
    }

    fn moved_anything(&self) -> bool {
        self.documents + self.windows + self.files.len() > 0 || self.choices
    }
}

/// Text that changes its meaning on the way: paths, document ids and file facts.
pub(super) type Names = HashMap<Vec<u8>, Vec<u8>>;

/// Runs under this profile's instance claim, before anything reads its settings or store.
pub(crate) fn run(profile: &Path) -> Option<Notice> {
    let next = profile.with_file_name(crate::version::NEXT_NAME);
    let moved = guard::installed_state(&guard::Environment::current())
        .ok_or_else(|| fsio::invalid("no local application state folder"))
        .and_then(|state| run_in(&next, profile, &state, space::available));
    match moved {
        Ok(moved) => moved.then_some(Notice::Moved),
        Err(error) => {
            log::warn!("taking over EVB Viewer Next waits for the next start: {error}");
            Some(Notice::Later)
        }
    }
}

pub(super) fn run_in(
    next: &Path,
    profile: &Path,
    state: &Path,
    free: fn(&Path) -> io::Result<u64>,
) -> io::Result<bool> {
    let pending: Vec<_> = receipts(profile)?
        .into_iter()
        .filter(|receipt| !receipt.placed)
        .collect();
    let present = next.symlink_metadata().is_ok_and(|meta| meta.is_dir());
    if pending.is_empty() && !present {
        return Ok(false);
    }
    let root = resolve(profile, state)?;
    let namespace = root.parent().expect("namespace contains document-store");
    let staging = namespace.join(STAGING);
    let mut moved = false;
    for receipt in pending {
        if token(next).as_deref() == Some(receipt.id.as_str()) {
            fsio::remove(&receipt.path(profile))?;
        } else {
            moved |= receipt.moved_anything();
            finish(receipt, profile, &staging, &root)?;
        }
    }
    // Whatever is left here was never committed.
    fsio::remove(&staging)?;
    if !present {
        return Ok(moved);
    }
    let Some(lock) = claim(next)? else {
        return Ok(moved);
    };
    // Next's work must not enter a store that this start could not open.
    inspection::inspect(&root)?;
    private(namespace)?;
    let id = fsio::random_hex(8);
    let receipt = prepare(next, profile, &root, &staging.join(&id), id.clone(), free)
        .and_then(|receipt| commit(next, &id, lock).map(|()| receipt))
        .inspect_err(|_| discard(next, profile, &staging, &id))?;
    drill::point("next-committed")?;
    moved |= receipt.moved_anything();
    finish(receipt, profile, &staging, &root)?;
    Ok(moved)
}

fn receipts(profile: &Path) -> io::Result<Vec<Receipt>> {
    let dir = profile.join("native-migration");
    let mut found = Vec::new();
    for name in fsio::list(&dir)? {
        let Some(id) = name
            .strip_prefix("next-")
            .and_then(|name| name.strip_suffix(".json"))
        else {
            continue;
        };
        let receipt: Receipt = serde_json::from_slice(&fs::read(dir.join(&name))?)?;
        if receipt.schema != 1 || receipt.id != id || !manifest::is_store_id(id) {
            return Err(fsio::invalid("incompatible record of EVB Viewer Next"));
        }
        found.push(receipt);
    }
    Ok(found)
}

fn token(dir: &Path) -> Option<String> {
    fs::read_to_string(dir.join(TOKEN)).ok()
}

fn aside(next: &Path, id: &str) -> PathBuf {
    next.with_file_name(format!("{} moved {id}", crate::version::NEXT_NAME))
}

/// Next holds this lock while it runs. A Next that is just handing over gets time to quit.
fn claim(next: &Path) -> io::Result<Option<File>> {
    let path = next.join(LOCK);
    fsio::assert_no_symlink(&path)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)?;
    let handing_over = fs::metadata(next.join(HANDOVER_FILE))
        .and_then(|meta| meta.modified())
        .is_ok_and(|at| at.elapsed().is_ok_and(|age| age < Duration::from_secs(120)));
    let start = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(Some(lock)),
            Err(fs::TryLockError::WouldBlock)
                if handing_over && start.elapsed() < HANDOVER_WAIT =>
            {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(fs::TryLockError::WouldBlock) => return Ok(None),
            Err(fs::TryLockError::Error(error)) => return Err(error),
        }
    }
}

/// Copies everything, checks it and records it. Next's profile only gains the token.
fn prepare(
    next: &Path,
    profile: &Path,
    root: &Path,
    staged: &Path,
    id: String,
    free: fn(&Path) -> io::Result<u64>,
) -> io::Result<Receipt> {
    let mut names = Names::new();
    let mut left = Vec::new();
    let files = carry_files(next, profile, &mut names, free, &mut left)?;
    drill::point("next-files")?;
    copy_store(
        &next.join("document-store"),
        root,
        staged,
        &mut names,
        free,
        &mut left,
    )?;
    let checked = inspection::inspect(staged)?;
    left.extend(
        checked
            .refused
            .iter()
            .map(|id| format!("{DOCUMENTS_DIR}/{id}")),
    );
    if !checked.unread_windows.is_empty() {
        left.push(WORKSPACES_DIR.to_owned());
    }
    drill::point("next-staged")?;

    let choices = staged.join(CHOICES);
    for name in stable_import::PROFILE_FILES
        .iter()
        .chain([&kept_notices::FILE_NAME])
    {
        let source = next.join(name);
        if source.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
            fsio::write_atomic(&choices.join(name), &rewritten(&fs::read(source)?, &names))?;
        }
    }
    let merged = stable_import::merge_profile(&choices, profile)?;
    if let Err(error) = kept_notices::merge(&choices, profile) {
        log::warn!("kept-original notices stay with EVB Viewer Next: {error}");
        left.push(kept_notices::FILE_NAME.to_owned());
    }
    drill::point("next-merged")?;

    fsio::write_atomic(&next.join(TOKEN), id.as_bytes())?;
    drill::point("next-token")?;
    let receipt = Receipt {
        schema: 1,
        id,
        moved_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
        documents: checked.documents,
        windows: checked.checkpoints,
        files,
        choices: merged,
        left,
        placed: false,
        cleared: false,
        app_removed: false,
    };
    receipt.write(profile)?;
    drill::point("next-receipt")?;
    Ok(receipt)
}

fn commit(next: &Path, id: &str, lock: File) -> io::Result<()> {
    // Windows does not rename a folder with an open file in it, so Next's own open files
    // guard this moment there. Elsewhere the lock is held across the rename.
    let held = if cfg!(windows) {
        drop(lock);
        None
    } else {
        Some(lock)
    };
    drill::point("next-rename")?;
    fsio::retry_windows(|| fs::rename(next, aside(next, id)))?;
    fsio::sync_parent(next);
    drop(held);
    Ok(())
}

/// Undoes a preparation that was not committed. The token goes last: while it is there, a
/// receipt that stayed behind cannot count as committed.
fn discard(next: &Path, profile: &Path, staging: &Path, id: &str) {
    let receipt = profile
        .join("native-migration")
        .join(format!("next-{id}.json"));
    let undone = fsio::remove(&receipt)
        .and_then(|()| fsio::remove(staging))
        .and_then(|()| fsio::remove(&next.join(TOKEN)));
    if let Err(error) = undone {
        log::warn!("an unfinished import is removed at the next start: {error}");
    }
}

/// Puts what was committed into the store. Windows go first: one that names a document still
/// on its way only waits for it, but a document no window names is offered as recovered.
fn finish(mut receipt: Receipt, profile: &Path, staging: &Path, root: &Path) -> io::Result<()> {
    let staged = staging.join(&receipt.id);
    for dir in [WORKSPACES_DIR, signed::DIR, DOCUMENTS_DIR] {
        let (from, to) = (staged.join(dir), root.join(dir));
        fsio::ensure_dir(&to)?;
        let mut names = fsio::list(&from)?;
        names.sort();
        for name in names {
            let target = to.join(&name);
            if target.symlink_metadata().is_ok() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} is already in the store", target.display()),
                ));
            }
            fsio::retry_windows(|| fs::rename(from.join(&name), &target))?;
            drill::point("next-placed")?;
        }
        fsio::sync_dir(&to)?;
    }
    fsio::remove(&staged)?;
    let _ = fs::remove_dir(staging);
    receipt.placed = true;
    receipt.write(profile)?;
    drill::point("next-finished")
}

/// After the start: takes the OCR models over, removes the Next app and drops a renamed
/// profile after its time.
pub(crate) fn tidy(profile: &Path) {
    let next = profile.with_file_name(crate::version::NEXT_NAME);
    if let Err(error) = tidy_at(&next, profile, SystemTime::now(), remove_app) {
        log::warn!("cleaning up after EVB Viewer Next waits for the next start: {error}");
    }
}

fn remove_app() -> io::Result<()> {
    if evb_updater::successor::remove_next().map_err(io::Error::other)? {
        log::info!("removing the EVB Viewer Next app");
    }
    if let Some(caches) = evb_desktop::updates::user_caches() {
        for name in evb_updater::successor::NEXT_CACHES {
            fsio::remove(&caches.join(name))?;
        }
    }
    Ok(())
}

pub(super) fn tidy_at(
    next: &Path,
    profile: &Path,
    now: SystemTime,
    remove_app: impl Fn() -> io::Result<()>,
) -> io::Result<()> {
    for mut receipt in receipts(profile)? {
        if !receipt.placed || (receipt.cleared && receipt.app_removed) {
            continue;
        }
        let moved = UNIX_EPOCH + Duration::from_secs(receipt.moved_at);
        let after = |wait| now.duration_since(moved).is_ok_and(|age| age >= wait);
        let aside = aside(next, &receipt.id);
        if !receipt.cleared && aside.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
            stable_import::move_ocr_models(&aside, profile)?;
            if after(KEEP) && receipt.left.is_empty() {
                fsio::remove(&aside)?;
                receipt.cleared = true;
                receipt.write(profile)?;
            }
        } else if !receipt.cleared {
            receipt.cleared = true;
            receipt.write(profile)?;
        }
        // A Next that has a profile again was used again. Its work moves first.
        if !receipt.app_removed && after(SETTLED) && next.symlink_metadata().is_err() {
            remove_app()?;
            receipt.app_removed = true;
            receipt.write(profile)?;
        }
    }
    Ok(())
}

// ---- Files of the user in Next's profile.

/// The entries of `dir` by name. A name this app could never have written is left.
fn entries(dir: &Path, left: &mut Vec<String>) -> io::Result<BTreeMap<String, fs::FileType>> {
    let listing = match fs::read_dir(dir) {
        Ok(listing) => listing,
        Err(error) if fsio::is_missing(&error) => return Ok(BTreeMap::new()),
        Err(error) => return Err(error),
    };
    let mut found = BTreeMap::new();
    for entry in listing {
        let entry = entry?;
        match entry.file_name().into_string() {
            Ok(name) => {
                found.insert(name, entry.file_type()?);
            }
            Err(name) => left.push(dir.join(name).to_string_lossy().into_owned()),
        }
    }
    Ok(found)
}

/// The file whose save an interruption left `name` beside, or `name` itself.
fn subject(name: &str) -> &str {
    if let Some(name) = name.strip_suffix(JOURNAL) {
        return name;
    }
    if let Some(name) = name
        .strip_prefix('.')
        .and_then(|name| name.strip_suffix(DISPLACED))
    {
        return name;
    }
    match name.rsplit_once(".bak-") {
        Some((name, hex)) if hex.len() == 16 && hex.bytes().all(|b| b.is_ascii_hexdigit()) => name,
        _ => name,
    }
}

/// `name`, then `name (2)` and so on, counting on from a number the name already has.
pub(super) fn numbered(name: &str, step: usize) -> String {
    if step == 0 {
        return name.to_owned();
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, Some(ext)),
        _ => (name, None),
    };
    let (base, first) = stem
        .strip_suffix(')')
        .and_then(|stem| stem.rsplit_once(" ("))
        .and_then(|(base, number)| Some((base, number.parse::<usize>().ok()?)))
        .unwrap_or((stem, 1));
    let number = first.saturating_add(step);
    match ext {
        Some(ext) => format!("{base} ({number}).{ext}"),
        None => format!("{base} ({number})"),
    }
}

fn quoted(text: &str) -> Vec<u8> {
    let quoted = serde_json::to_vec(text).expect("a string is JSON");
    quoted[1..quoted.len() - 1].to_vec()
}

/// Every spelling of a path that a record can hold.
fn spellings(from: &Path, to: &Path, names: &mut Names) -> io::Result<()> {
    let text = |path: &Path| path.to_string_lossy().into_owned();
    let (real_from, real_to) = (
        fsio::resolve_destination(from)?,
        fsio::resolve_destination(to)?,
    );
    for (from, to) in [
        (text(from), text(to)),
        (text(&real_from), text(&real_to)),
        (lease::lookup_key(from), lease::lookup_key(to)),
        (lease::lookup_key(&real_from), lease::lookup_key(&real_to)),
        (
            kept_notices::normalize_key(from),
            kept_notices::normalize_key(to),
        ),
    ] {
        names.entry(quoted(&from)).or_insert_with(|| quoted(&to));
    }
    Ok(())
}

/// Replaces whole JSON strings and keeps every other byte: a record written by a later version
/// must come through with the fields this one does not know.
pub(super) fn rewritten<'a>(bytes: &'a [u8], names: &Names) -> Cow<'a, [u8]> {
    if names.is_empty() {
        return Cow::Borrowed(bytes);
    }
    let mut out = Vec::new();
    let (mut kept, mut at) = (0, 0);
    while let Some(open) = bytes[at..].iter().position(|byte| *byte == b'"') {
        let start = at + open + 1;
        let mut end = start;
        while let Some(byte) = bytes.get(end) {
            match byte {
                b'"' => break,
                b'\\' => end += 2,
                _ => end += 1,
            }
        }
        if end >= bytes.len() {
            break;
        }
        // A witness is one string: the file's fact, then perhaps its content's.
        let text = &bytes[start..end];
        let word = if text.starts_with(b"file-v2:") {
            text.iter().position(|b| *b == b' ').unwrap_or(text.len())
        } else {
            text.len()
        };
        if let Some(name) = names.get(&text[..word]) {
            out.extend_from_slice(&bytes[kept..start]);
            out.extend_from_slice(name);
            kept = start + word;
        }
        at = end + 1;
    }
    if kept == 0 {
        return Cow::Borrowed(bytes);
    }
    out.extend_from_slice(&bytes[kept..]);
    Cow::Owned(out)
}

fn same_content(left: &Path, right: &Path) -> io::Result<bool> {
    let (one, two) = (left.symlink_metadata()?, right.symlink_metadata()?);
    Ok(one.is_file()
        && two.is_file()
        && one.len() == two.len()
        && witness::same_bytes(left, right, one.len())?)
}

/// Whether `to` is free, or already holds `from` because an earlier import was cut.
fn fits(from: &Path, to: &Path, names: &Names) -> io::Result<bool> {
    match to.symlink_metadata() {
        Err(error) if fsio::is_missing(&error) => Ok(true),
        Err(error) => Err(error),
        Ok(meta) if !meta.is_file() => Ok(false),
        Ok(_) if is_journal(from) => Ok(*fs::read(to)? == *rewritten(&fs::read(from)?, names)),
        Ok(_) => Ok(fsio::same_file(from, to) || same_content(from, to)?),
    }
}

fn is_journal(path: &Path) -> bool {
    path.to_string_lossy().ends_with(JOURNAL)
}

/// Gives the whiteboards a second name in this profile. A link keeps the file's identity, so
/// drafts still match it, and the renamed profile keeps the file as well.
fn carry_files(
    next: &Path,
    profile: &Path,
    names: &mut Names,
    free: fn(&Path) -> io::Result<u64>,
    left: &mut Vec<String>,
) -> io::Result<Vec<(String, String)>> {
    let from = next.join(WHITEBOARD_DIRECTORY_NAME);
    match from.symlink_metadata() {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            left.push(WHITEBOARD_DIRECTORY_NAME.to_owned());
            return Ok(Vec::new());
        }
        Err(error) if fsio::is_missing(&error) => return Ok(Vec::new()),
        Err(error) => return Err(error),
    }
    let mut groups = BTreeMap::<String, Vec<String>>::new();
    for (name, kind) in entries(&from, left)? {
        if name == ".DS_Store" {
            continue;
        }
        if kind.is_file() {
            groups
                .entry(subject(&name).to_owned())
                .or_default()
                .push(name);
        } else {
            left.push(format!("{WHITEBOARD_DIRECTORY_NAME}/{name}"));
        }
    }
    let mut carried = Vec::new();
    if groups.is_empty() {
        return Ok(carried);
    }
    let to = fsio::resolve_linked_directory(profile.join(WHITEBOARD_DIRECTORY_NAME))?;
    fsio::ensure_dir(&to)?;
    for (subject, members) in groups {
        let mut step = 0;
        let (group, trial) = loop {
            let name = numbered(&subject, step);
            let group: Vec<_> = members
                .iter()
                .map(|member| (member, member.replacen(&subject, &name, 1)))
                .collect();
            let mut trial = Names::new();
            for (member, target) in &group {
                spellings(&from.join(member), &to.join(target), &mut trial)?;
            }
            let mut all = true;
            for (member, target) in &group {
                all = all && fits(&from.join(member), &to.join(target), &trial)?;
            }
            if all {
                break (group, trial);
            }
            step += 1;
        };
        for (member, target) in group {
            let (source, target_path) = (from.join(member), to.join(&target));
            carry(&source, &target_path, &trial, free)?;
            drill::point("next-file")?;
            spellings(&source, &target_path, names)?;
            if !fsio::same_file(&source, &target_path)
                && let (Some(old), Some(new)) = (
                    witness::path_fact(&source)?,
                    witness::path_fact(&target_path)?,
                )
            {
                names.insert(quoted(&old), quoted(&new));
            }
            carried.push((member.clone(), target));
        }
    }
    fsio::sync_dir(&to)?;
    Ok(carried)
}

fn carry(
    from: &Path,
    to: &Path,
    names: &Names,
    free: fn(&Path) -> io::Result<u64>,
) -> io::Result<()> {
    if to.symlink_metadata().is_ok() {
        return Ok(());
    }
    if is_journal(from) {
        return fsio::write_atomic(to, &rewritten(&fs::read(from)?, names));
    }
    let linked =
        drill::point("next-link").and_then(|()| fsio::retry_windows(|| fs::hard_link(from, to)));
    if linked.is_ok() {
        return Ok(());
    }
    // A disk without links gets a copy. It takes the name only when it is complete.
    let copy = replace::sibling_temp(to);
    copy_file(from, &copy, free)
        .and_then(|()| fsio::move_to_missing(&copy, to, false))
        .inspect_err(|_| {
            let _ = fsio::remove(&copy);
        })
}

// ---- Next's document store.

fn copy_file(from: &Path, to: &Path, free: fn(&Path) -> io::Result<u64>) -> io::Result<()> {
    if fsio::clone_new_working(from, to).is_err() {
        let length = from.symlink_metadata()?.len();
        if free(to)? < length.saturating_add(RESERVE) {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "insufficient space to take over EVB Viewer Next",
            ));
        }
        fsio::copy_new_working(from, to)?;
    }
    OpenOptions::new().write(true).open(to)?.sync_all()
}

fn write_new(to: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(to)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Copies documents, protected originals and windows. An id this store already has gets a new
/// one, in every record that names it.
fn copy_store(
    from: &Path,
    root: &Path,
    staged: &Path,
    names: &mut Names,
    free: fn(&Path) -> io::Result<u64>,
    left: &mut Vec<String>,
) -> io::Result<()> {
    let taken = |dir: &str, name: &str| {
        root.join(dir)
            .join(name)
            .symlink_metadata()
            .map(|_| true)
            .or_else(|error| {
                if fsio::is_missing(&error) {
                    Ok(false)
                } else {
                    Err(error)
                }
            })
    };
    for dir in [DOCUMENTS_DIR, signed::DIR, WORKSPACES_DIR] {
        fsio::assert_no_symlink(&from.join(dir))?;
        fsio::ensure_dir(&staged.join(dir))?;
    }

    let mut documents = BTreeMap::new();
    for (id, kind) in entries(&from.join(DOCUMENTS_DIR), left)? {
        if kind.is_dir() && manifest::is_store_id(&id) {
            let target = if taken(DOCUMENTS_DIR, &id)? || taken(signed::DIR, &format!("{id}.json"))?
            {
                let target = fsio::random_uuid();
                names.insert(quoted(&id), quoted(&target));
                target
            } else {
                id.clone()
            };
            documents.insert(id, target);
        } else if !kind.is_file() {
            left.push(format!("{DOCUMENTS_DIR}/{id}"));
        }
    }
    for (id, target) in &documents {
        let source = from.join(DOCUMENTS_DIR).join(id);
        let target = staged.join(DOCUMENTS_DIR).join(target);
        fsio::ensure_dir(&target)?;
        for (name, kind) in entries(&source, left)? {
            let (source, target) = (source.join(&name), target.join(&name));
            if !kind.is_file() {
                left.push(format!("{DOCUMENTS_DIR}/{id}/{name}"));
            } else if name.ends_with(".json") {
                write_new(&target, &rewritten(&fs::read(source)?, names))?;
            } else {
                copy_file(&source, &target, free)?;
            }
        }
        fsio::sync_dir(&target)?;
        drill::point("next-document")?;
    }

    let record = |name: &str| {
        name.strip_suffix(".json")
            .filter(|id| manifest::is_store_id(id))
            .map(str::to_owned)
    };
    for (name, kind) in entries(&from.join(signed::DIR), left)? {
        // A record without its document protects nothing.
        let Some(target) = record(&name).and_then(|id| documents.get(&id)) else {
            continue;
        };
        let path = staged.join(signed::DIR).join(format!("{target}.json"));
        if kind.is_file() {
            let source = from.join(signed::DIR).join(&name);
            write_new(&path, &rewritten(&fs::read(source)?, names))?;
            // One bad record would keep the whole store from opening.
            if signed::read(staged, target)
                .is_some_and(|protected| Path::new(&protected.raw_path).is_absolute())
            {
                continue;
            }
            fsio::remove(&path)?;
        }
        left.push(format!("{}/{name}", signed::DIR));
    }
    fsio::sync_dir(&staged.join(signed::DIR))?;

    for (name, kind) in entries(&from.join(WORKSPACES_DIR), left)? {
        if record(&name).is_none() || !kind.is_file() {
            if !kind.is_file() {
                left.push(format!("{WORKSPACES_DIR}/{name}"));
            }
            continue;
        }
        let target = if taken(WORKSPACES_DIR, &name)? {
            format!("{}.json", fsio::random_uuid())
        } else {
            name.clone()
        };
        let bytes = fs::read(from.join(WORKSPACES_DIR).join(&name))?;
        write_new(
            &staged.join(WORKSPACES_DIR).join(target),
            &rewritten(&bytes, names),
        )?;
    }
    fsio::sync_dir(&staged.join(WORKSPACES_DIR))
}
