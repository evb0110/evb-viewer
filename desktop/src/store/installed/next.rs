//! Takes over the work of EVB Viewer Next when EVB Viewer starts beside it.
//!
//! Everything is copied and checked beside this profile's own store first. Renaming Next's
//! profile aside is the one commit point: before it Next still owns its work and the import
//! starts over, after it the staged copies only have to be put in place. The renamed profile
//! stays for thirty days, and for good when anything in it was not taken over.
use super::{inspection, private, resolve, space};
use crate::{
    assistant::secrets,
    ocr::registry,
    stable_import,
    store::{
        drill, fsio, guard, kept_notices, lease,
        manifest::{self, DOCUMENTS_DIR},
        replace, signed, witness,
    },
    whiteboard::WHITEBOARD_DIRECTORY_NAME,
    workspace::{checkpoint::WORKSPACES_DIR, recent},
};
use evb_desktop::updates::HANDOVER_FILE;
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap, HashSet},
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
/// What Next keeps for itself: locks, marks of one run and caches. Whatever is at the top of its
/// profile and neither here nor carried over may be the user's, so it is left and named.
pub(super) const OWN: [&str; 13] = [
    LOCK,
    "native-instance",
    HANDOVER_FILE,
    TOKEN,
    stable_import::MARKER_FILE,
    evb_updater::health::LEGACY_MARKER_FILE,
    evb_updater::health::CANDIDATE_RECORD_FILE,
    ".last-panic",
    ".graphics-start",
    "preview-cache",
    // EVB Viewer has its own address and token, and writes its own extension for Pi.
    "agent-mcp/bearer-token",
    "assistant/pi/evb-pi-mcp-extension.mjs",
    ".DS_Store",
];

/// What the user is told, at most once per start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Notice {
    /// With the folders that keep what could not be taken over. Comes back at every start until
    /// `acknowledge`.
    Moved(Vec<PathBuf>),
    /// Nothing is lost. The next start tries again.
    Later,
    /// This path leads to a folder of both apps. Nothing moves until the user separates them.
    Shared(PathBuf),
    /// Next's profile is this link, which cannot be set aside. The user has to replace it.
    Linked(PathBuf),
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
    files: Vec<Carried>,
    choices: bool,
    /// What only the renamed profile holds. It is never deleted while this names anything.
    left: Vec<String>,
    placed: bool,
    /// The renamed profile is gone.
    cleared: bool,
    /// The Next app is gone, or was not there or not ours to remove. Another
    /// installation later is the user's own wish.
    app_removed: bool,
}

/// A file of Next's Whiteboards, with its names below that folder and below this profile's.
#[derive(Serialize, Deserialize)]
pub(super) struct Carried {
    from: String,
    to: String,
    /// Identity and content of Next's file, once this profile was proven to hold it as well.
    #[serde(default)]
    witness: Option<String>,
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

    fn is_worth_telling(&self) -> bool {
        self.documents + self.windows + self.files.len() > 0
            || self.choices
            || !self.left.is_empty()
    }

    /// Says that the user saw the notice. A file of its own, because `tidy` writes the receipt at
    /// the same time.
    fn told(&self, profile: &Path) -> PathBuf {
        self.path(profile).with_extension("told")
    }
}

/// What arrived and the user has not seen yet, from this start or from one that ended too soon.
fn untold(next: &Path, profile: &Path) -> io::Result<Option<Notice>> {
    let mut kept: Option<Vec<PathBuf>> = None;
    for receipt in receipts(profile)? {
        if receipt.placed && receipt.is_worth_telling() && !receipt.told(profile).try_exists()? {
            let folders = kept.get_or_insert_default();
            if !receipt.left.is_empty() {
                folders.push(aside(next, &receipt.id));
            }
        }
    }
    Ok(kept.map(Notice::Moved))
}

/// The user saw `Notice::Moved`.
pub(crate) fn acknowledge(profile: &Path) {
    let told = receipts(profile).and_then(|receipts| {
        receipts
            .iter()
            .filter(|receipt| receipt.placed)
            .try_for_each(|receipt| fsio::write_atomic(&receipt.told(profile), b""))
    });
    if let Err(error) = told {
        log::warn!("the next start tells again what moved from EVB Viewer Next: {error}");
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
    moved.unwrap_or_else(|error| {
        log::warn!("taking over EVB Viewer Next waits for the next start: {error}");
        Some(Notice::Later)
    })
}

pub(super) fn run_in(
    next: &Path,
    profile: &Path,
    state: &Path,
    free: fn(&Path) -> io::Result<u64>,
) -> io::Result<Option<Notice>> {
    let pending: Vec<_> = receipts(profile)?
        .into_iter()
        .filter(|receipt| !receipt.placed)
        .collect();
    let present = next.symlink_metadata().is_ok_and(|meta| meta.is_dir());
    let absent = || -> io::Result<Option<Notice>> {
        let linked = !present && next.is_dir() && !fsio::same_file(next, profile);
        Ok(untold(next, profile)?.or_else(|| linked.then(|| Notice::Linked(next.to_owned()))))
    };
    if pending.is_empty() && !present {
        return absent();
    }
    let root = resolve(profile, state)?;
    let namespace = root.parent().expect("namespace contains document-store");
    let staging = namespace.join(STAGING);
    for receipt in pending {
        if token(next).as_deref() == Some(receipt.id.as_str()) {
            fsio::remove(&receipt.path(profile))?;
        } else {
            finish(receipt, profile, &staging, &root)?;
        }
    }
    // Whatever is left here was never committed.
    fsio::remove(&staging)?;
    if !present {
        return absent();
    }
    let Some(lock) = claim(next)? else {
        log::warn!("EVB Viewer Next is open, so its work moves at a later start");
        return Ok(Some(Notice::Later));
    };
    // Next's work must not enter a store that this start could not open.
    inspection::inspect(&root)?;
    private(namespace)?;
    if let Some(path) = shared(next, profile, namespace)? {
        log::warn!("{} leads to a folder of both apps", path.display());
        return Ok(Some(Notice::Shared(path)));
    }
    let id = fsio::random_hex(8);
    let receipt = prepare(next, profile, &root, &staging.join(&id), id.clone(), free)
        .and_then(|receipt| commit(next, &id, lock).map(|()| receipt))
        .inspect_err(|_| discard(next, profile, &staging, &id))?;
    drill::point("next-committed")?;
    finish(receipt, profile, &staging, &root)?;
    untold(next, profile)
}

/// The path that makes folders of both apps the same or puts one in the other, as a linked
/// Whiteboards does. A file there would count as carried while Next's profile holds its only copy.
fn shared(next: &Path, profile: &Path, namespace: &Path) -> io::Result<Option<PathBuf>> {
    let boards = [next, profile].map(|dir| dir.join(WHITEBOARD_DIRECTORY_NAME));
    for (dir, other) in [
        (profile, next),
        (next, profile),
        (namespace, next),
        (next, namespace),
    ] {
        if let Some(path) = reaches(dir, other)? {
            return Ok(Some(path));
        }
    }
    let [theirs, ours] = boards;
    Ok(fsio::same_file(&theirs, &ours).then_some(ours))
}

/// `dir`, or the link at its top, that leads into `other`.
fn reaches(dir: &Path, other: &Path) -> io::Result<Option<PathBuf>> {
    let real = |path: &Path| match fs::canonicalize(path) {
        Ok(path) => Ok(Some(path)),
        Err(error) if fsio::is_missing(&error) => Ok(None),
        Err(error) => Err(error),
    };
    let Some(other) = real(other)? else {
        return Ok(None);
    };
    let mut paths = vec![dir.to_owned()];
    match fs::read_dir(dir) {
        Ok(listing) => {
            for entry in listing {
                let entry = entry?;
                // On Windows this also says yes to a junction.
                if entry.file_type()?.is_symlink() {
                    paths.push(entry.path());
                }
            }
        }
        Err(error) if fsio::is_missing(&error) => {}
        Err(error) => return Err(error),
    }
    for path in paths {
        if real(&path)?.is_some_and(|real| real.starts_with(&other)) {
            return Ok(Some(path));
        }
    }
    Ok(None)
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
        match source.symlink_metadata() {
            Ok(meta) if meta.is_file() => {
                let fields = match *name {
                    recent::FILE | recent::OLDER_FILE => RECENTS,
                    _ => NO_FIELDS,
                };
                let bytes = fs::read(source)?;
                fsio::write_atomic(&choices.join(name), &rewritten(&bytes, &names, fields))?;
            }
            Ok(_) => left.push((*name).to_owned()),
            Err(error) if fsio::is_missing(&error) => {}
            Err(error) => return Err(error),
        }
    }
    let merged = stable_import::merge_profile(&choices, profile)?;
    left.extend(merged.refused.iter().map(|name| (*name).to_owned()));
    let rename = |text: &str| {
        names
            .get(&quoted(text))
            .and_then(|name| serde_json::from_slice(&[&b"\""[..], name, b"\""].concat()).ok())
            .unwrap_or_else(|| text.to_owned())
    };
    if let Err(error) = kept_notices::merge(&choices, profile, rename) {
        log::warn!("kept-original notices stay with EVB Viewer Next: {error}");
        left.push(kept_notices::FILE_NAME.to_owned());
    }
    leave_unknown(next, &mut left)?;
    if !left.is_empty() {
        log::warn!("only the set-aside profile of EVB Viewer Next keeps {left:?}");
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
        choices: merged.any,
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

/// Puts what was committed into the store.
fn finish(mut receipt: Receipt, profile: &Path, staging: &Path, root: &Path) -> io::Result<()> {
    let staged = staging.join(&receipt.id);
    let mut placed = Vec::new();
    if let Err(error) = place(&staged, root, &mut placed) {
        // The start goes on without this work, so it must not show windows whose documents are
        // missing, nor offer documents whose windows are. The next start places it all.
        for (from, to) in placed.iter().rev() {
            if let Err(error) = fsio::retry_windows(|| fs::rename(to, from)) {
                log::warn!("{} is in the store already: {error}", to.display());
            }
        }
        return Err(error);
    }
    // All of it is here now. A record that cannot be written only makes the next start look again.
    receipt.placed = true;
    let recorded = fsio::remove(&staged)
        .and_then(|()| {
            // Before the record, because no later start looks here again. Another import may wait in it.
            let _ = fs::remove_dir(staging);
            receipt.write(profile)
        })
        .and_then(|()| drill::point("next-finished"));
    if let Err(error) = recorded {
        log::warn!("the finished import is recorded at the next start: {error}");
    }
    Ok(())
}

/// Windows go first: after a crash, one that names a document still on its way only waits for it,
/// but a document no window names is offered as recovered.
fn place(staged: &Path, root: &Path, placed: &mut Vec<(PathBuf, PathBuf)>) -> io::Result<()> {
    for dir in [WORKSPACES_DIR, signed::DIR, DOCUMENTS_DIR] {
        let (from, to) = (staged.join(dir), root.join(dir));
        fsio::ensure_dir(&to)?;
        let mut names = fsio::list(&from)?;
        names.sort();
        for name in names {
            let (source, target) = (from.join(&name), to.join(&name));
            if target.symlink_metadata().is_ok() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} is already in the store", target.display()),
                ));
            }
            fsio::retry_windows(|| fs::rename(&source, &target))?;
            placed.push((source, target));
            drill::point("next-placed")?;
        }
        fsio::sync_dir(&to)?;
    }
    Ok(())
}

/// After the start: takes the OCR models over, removes the Next app and drops a renamed
/// profile after its time.
pub(crate) fn tidy(profile: &Path) {
    let next = profile.with_file_name(crate::version::NEXT_NAME);
    let tidied = guard::installed_state(&guard::Environment::current())
        .ok_or_else(|| fsio::invalid("no local application state folder"))
        .and_then(|state| resolve(profile, &state))
        .and_then(|root| {
            tidy_at(&next, profile, &root, SystemTime::now(), || {
                remove_app(profile)
            })
        });
    if let Err(error) = tidied {
        log::warn!("cleaning up after EVB Viewer Next waits for the next start: {error}");
    }
}

/// Whether the Next app is gone.
fn remove_app(profile: &Path) -> io::Result<bool> {
    let record = profile.join("native-migration").join("next-app-removed");
    if !evb_updater::successor::remove_next(&record).map_err(io::Error::other)? {
        log::info!("the EVB Viewer Next app is still there");
        return Ok(false);
    }
    if let Some(caches) = evb_desktop::updates::user_caches() {
        for name in evb_updater::successor::NEXT_CACHES {
            fsio::remove(&caches.join(name))?;
        }
    }
    Ok(true)
}

pub(super) fn tidy_at(
    next: &Path,
    profile: &Path,
    root: &Path,
    now: SystemTime,
    remove_app: impl Fn() -> io::Result<bool>,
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
                // Whoever linked a folder here since then uses it.
                if let Some(path) = reaches(profile, &aside)? {
                    log::warn!("{} leads into {}", path.display(), aside.display());
                } else {
                    match only_here(&aside, profile, root, &receipt.files) {
                        Ok(None) => {
                            fsio::remove(&aside)?;
                            receipt.cleared = true;
                            receipt.write(profile)?;
                        }
                        Ok(Some(path)) => {
                            log::warn!("{} may be the only copy, so it stays", path.display());
                        }
                        Err(error) => log::warn!("{} stays unread: {error}", aside.display()),
                    }
                }
            }
        } else if !receipt.cleared {
            receipt.cleared = true;
            receipt.write(profile)?;
        }
        // A Next that has a profile again was used again. Its work moves first.
        if !receipt.app_removed
            && after(SETTLED)
            && next.symlink_metadata().is_err()
            && remove_app()?
        {
            receipt.app_removed = true;
            receipt.write(profile)?;
        }
    }
    Ok(())
}

/// The first thing in the renamed profile that EVB Viewer may not hold a second time.
///
/// Paths do not tell this: a bind mount or a network name shows one folder in two places. So a
/// whiteboard counts only as another file with the same bytes, as a file that keeps a name
/// elsewhere, or as one whose second copy the import proved and that did not change since. Settings and documents were rewritten on the way and differ here; they only must
/// not be the very files that EVB Viewer uses.
pub(super) fn only_here(
    aside: &Path,
    profile: &Path,
    root: &Path,
    files: &[Carried],
) -> io::Result<Option<PathBuf>> {
    let theirs = aside.join(WHITEBOARD_DIRECTORY_NAME);
    let ours = fsio::resolve_linked_directory(profile.join(WHITEBOARD_DIRECTORY_NAME))?;
    let namespace = root.parent().expect("namespace contains document-store");
    let used: HashSet<_> = physical(&[profile, namespace, &ours], true)?
        .iter()
        .map(|found| identity(&found.stat))
        .collect();
    let copies: HashMap<_, _> = files
        .iter()
        .map(|file| (theirs.join(&file.from), file))
        .collect();
    let held = physical(&[aside], false)?;
    let mut names = HashMap::<_, u64>::new();
    for found in &held {
        *names.entry(identity(&found.stat)).or_default() += 1;
    }
    let mut to_compare = Vec::new();
    for Physical { path, stat, is_dir } in held {
        let id = identity(&stat);
        if !is_dir && stat.nlink > names[&id] {
            continue;
        }
        if used.contains(&id) {
            return Ok(Some(path));
        }
        let own = is_journal(&path) || path.file_name().is_some_and(|name| name == ".DS_Store");
        if !is_dir && !own && path.starts_with(&theirs) {
            to_compare.push((path, stat));
        }
    }
    for (path, stat) in to_compare {
        let Some(file) = copies.get(&path) else {
            return Ok(Some(path));
        };
        let copy = ours.join(&file.to);
        let other = witness::path_stat(&copy)?;
        let is_shared = other.is_some_and(|other| {
            names.contains_key(&identity(&other)) || !are_separate(&stat, &other)
        });
        // What the user did to a proven copy since the import is no reason to keep the old file.
        if is_shared
            || !(other.is_some() && same_content(&path, &copy)?
                || is_as_proven(&path, stat.size, file)?)
        {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

struct Physical {
    path: PathBuf,
    stat: witness::Stat,
    is_dir: bool,
}

/// The files and folders at and below `dirs`, and with `targets` also what links there lead to,
/// but nothing below that. Something that cannot be read or identified is an error.
fn physical(dirs: &[&Path], targets: bool) -> io::Result<Vec<Physical>> {
    let mut found = Vec::new();
    let mut rest: Vec<_> = dirs.iter().map(|dir| (dir.to_path_buf(), true)).collect();
    while let Some((path, is_dir)) = rest.pop() {
        // The running app removes files of its own meanwhile.
        let Some(stat) = witness::path_stat(&path)? else {
            continue;
        };
        if stat.ino == 0 || stat.nlink == 0 {
            return Err(fsio::invalid(format!("{} has no identity", path.display())));
        }
        if is_dir {
            let listing = match fs::read_dir(&path) {
                Ok(listing) => listing,
                Err(error) if fsio::is_missing(&error) => continue,
                Err(error) => return Err(error),
            };
            for entry in listing {
                let entry = entry?;
                let kind = entry.file_type()?;
                let path = entry.path();
                if kind.is_file() || kind.is_dir() {
                    rest.push((path, kind.is_dir()));
                } else if targets && kind.is_symlink() {
                    match fs::metadata(&path) {
                        Ok(meta) if meta.is_file() || meta.is_dir() => rest.push((path, false)),
                        // Opening a socket or a pipe could fail or wait.
                        Ok(_) => {}
                        Err(error) if fsio::is_missing(&error) => {}
                        Err(error) => return Err(error),
                    }
                }
            }
        }
        found.push(Physical { path, stat, is_dir });
    }
    Ok(found)
}

fn identity(stat: &witness::Stat) -> (u64, u64) {
    (stat.dev, stat.ino)
}

/// Whether these are two files for sure. The same file can have another device number under a
/// network name, but not another id and time as well.
fn are_separate(one: &witness::Stat, two: &witness::Stat) -> bool {
    one.ino != 0
        && two.ino != 0
        && one.ino != two.ino
        && (one.dev == two.dev || one.mtime_ns != two.mtime_ns)
}

/// Whether both names keep the file when one of them goes.
fn is_there_twice(from: &Path, to: &Path) -> io::Result<bool> {
    let (Some(one), Some(two)) = (witness::path_stat(from)?, witness::path_stat(to)?) else {
        return Ok(false);
    };
    Ok(if identity(&one) == identity(&two) {
        one.ino != 0 && one.nlink >= 2
    } else {
        are_separate(&one, &two)
    })
}

/// The witness of `from` once `to` holds the same bytes under another entry on the disk.
fn proof(from: &Path, to: &Path) -> io::Result<Option<String>> {
    let (Some(one), Some(two)) = (witness::path_stat(from)?, witness::path_stat(to)?) else {
        return Ok(None);
    };
    let is_proven = if identity(&one) == identity(&two) {
        // Two names in one folder that is only reached twice would go together.
        let folders = [from, to].map(|path| path.parent().expect("a file has a folder"));
        one.ino != 0 && one.nlink >= 2 && !fsio::same_file(folders[0], folders[1])
    } else {
        are_separate(&one, &two) && same_content(from, to)?
    };
    if is_proven {
        witness::file_witness(from, true)
    } else {
        Ok(None)
    }
}

/// Whether the file still has the content whose second copy the import proved.
fn is_as_proven(path: &Path, size: u64, file: &Carried) -> io::Result<bool> {
    let Some(witness) = &file.witness else {
        return Ok(false);
    };
    let content = witness::content_of_path(path, size)?;
    Ok(witness.split(' ').any(|fact| fact == content))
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

/// Names what the profile holds beyond the things this import carries and the ones only Next needs.
fn leave_unknown(next: &Path, left: &mut Vec<String>) -> io::Result<()> {
    for (name, kind) in entries(next, left)? {
        if ["document-store", WHITEBOARD_DIRECTORY_NAME].contains(&name.as_str()) {
            continue;
        }
        if kind.is_dir() && ["assistant", "agent-mcp", "tessdata"].contains(&name.as_str()) {
            leave_unknown_in(next, &name, left)?;
        } else if !is_known(next, &name) {
            left.push(name);
        }
    }
    Ok(())
}

fn leave_unknown_in(next: &Path, dir: &str, left: &mut Vec<String>) -> io::Result<()> {
    for (name, kind) in entries(&next.join(dir), left)? {
        let path = format!("{dir}/{name}");
        // The assistants work in the first and may have written a file there.
        if kind.is_dir() && ["assistant/cwd", "assistant/pi"].contains(&path.as_str()) {
            leave_unknown_in(next, &path, left)?;
        } else if !is_known(next, &path) {
            left.push(path);
        }
    }
    Ok(())
}

/// `path` is relative to Next's profile, with `/` between its parts.
fn is_known(next: &Path, path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    if let Some(model) = path.strip_prefix("tessdata/") {
        // `tidy` moves the models this version knows. A part of a download is worth nothing.
        let code = model.split_once(".traineddata").map(|(code, _)| code);
        return is_leftover(name) || code.is_some_and(|code| registry::model(code).is_some());
    }
    if path == "assistant/native-secrets.json" {
        return !secrets::holds_keys(next);
    }
    is_leftover(name)
        || OWN.contains(&path)
        || stable_import::PROFILE_FILES.contains(&path)
        || path == kept_notices::FILE_NAME
}

/// A file that an interrupted write left behind, or one the system adds.
fn is_leftover(name: &str) -> bool {
    name == ".DS_Store"
        || name.strip_suffix(".tmp").is_some_and(|name| {
            name.starts_with('.') || name.rsplit_once('.').is_some_and(|(_, id)| id.len() == 36)
        })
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

/// The strings of a record that hold a path, a document id or a file fact, each by the keys that
/// lead to it. `*` is any key or any item of a list. Everything else is text of the user or
/// unknown here, and may only look like one of them.
pub(super) type Fields = &'static [&'static str];

const NO_FIELDS: Fields = &[];
pub(super) const MANIFEST: Fields = &[
    "destination",
    "baseline",
    "current.witness",
    "history.*.witness",
    "pendingPublish.destination",
    "pendingPublish.baseline",
    "pendingPublish.witness",
    "pendingPublish.temp",
    "unsettled.*.destination",
    "unsettled.*.baseline",
    "unsettled.*.witness",
    "unsettled.*.temp",
];
pub(super) const DRAFTS: Fields = &[
    "annotationRecovery.documentInstanceId",
    "annotationRecovery.workingCopyRef",
];
const WINDOW: Fields = &[
    "tabs.*.directory",
    "layout.checkpoint.tabs.*.sourceRef",
    "layout.checkpoint.tabs.*.workingCopyRef",
    "layout.checkpoint.notReopened.*.sourceRef",
];
const SIGNED: Fields = &["rawPath", "lookupPath", "realPath"];
const RECENTS: Fields = &["files.*.originalPath", "after.*"];
const REPLACEMENT: Fields = &["sourcePath", "destinationPath", "backupPath"];

/// An open object or list of a record.
struct Level<'a> {
    object: bool,
    /// The key whose value follows. An object without one is about to name it.
    key: Option<&'a [u8]>,
}

fn is_field(patterns: &[&str], levels: &[Level<'_>]) -> bool {
    patterns.iter().any(|pattern| {
        let mut parts = pattern.split('.');
        levels.iter().all(|level| {
            parts
                .next()
                .is_some_and(|part| part == "*" || level.key == Some(part.as_bytes()))
        }) && parts.next().is_none()
    })
}

/// Replaces `fields` that hold one of `names` and keeps every other byte: a record written by a
/// later version must come through with what this one does not know.
pub(super) fn rewritten<'a>(bytes: &'a [u8], names: &Names, fields: Fields) -> Cow<'a, [u8]> {
    let mut out = Vec::new();
    let mut levels = Vec::<Level<'a>>::new();
    let (mut kept, mut at) = (0, 0);
    while let Some(byte) = bytes.get(at) {
        at += 1;
        match byte {
            b'{' | b'[' => levels.push(Level {
                object: *byte == b'{',
                key: None,
            }),
            b'}' | b']' => {
                levels.pop();
            }
            b',' => {
                if let Some(level) = levels.last_mut() {
                    level.key = None;
                }
            }
            b'"' => {
                let start = at;
                while let Some(byte) = bytes.get(at) {
                    match byte {
                        b'"' => break,
                        b'\\' => at += 2,
                        _ => at += 1,
                    }
                }
                if at >= bytes.len() {
                    break;
                }
                let text = &bytes[start..at];
                at += 1;
                if let Some(level) = levels.last_mut()
                    && level.object
                    && level.key.is_none()
                {
                    level.key = Some(text);
                    continue;
                }
                if !is_field(fields, &levels) {
                    continue;
                }
                // A witness is one string: the file's fact, then perhaps its content's.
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
            }
            _ => {}
        }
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
        Ok(_) if is_journal(from) => {
            Ok(*fs::read(to)? == *rewritten(&fs::read(from)?, names, REPLACEMENT))
        }
        Ok(_) => Ok(fsio::same_file(from, to) || same_content(from, to)?),
    }
}

fn is_journal(path: &Path) -> bool {
    path.to_string_lossy().ends_with(JOURNAL)
}

/// Gives the whiteboards a second name in this profile. A link keeps the file's identity, so
/// drafts still match it, and the renamed profile keeps the file as well.
pub(super) fn carry_files(
    next: &Path,
    profile: &Path,
    names: &mut Names,
    free: fn(&Path) -> io::Result<u64>,
    left: &mut Vec<String>,
) -> io::Result<Vec<Carried>> {
    let from = next.join(WHITEBOARD_DIRECTORY_NAME);
    let mut carried = Vec::new();
    match from.symlink_metadata() {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            left.push(WHITEBOARD_DIRECTORY_NAME.to_owned());
            return Ok(carried);
        }
        Err(error) if fsio::is_missing(&error) => return Ok(carried),
        Err(error) => return Err(error),
    }
    let to = fsio::resolve_linked_directory(profile.join(WHITEBOARD_DIRECTORY_NAME))?;
    // The folders to carry, each with its name below Next's Whiteboards and below this one's.
    let mut folders = vec![(from, to, String::new(), String::new())];
    while let Some((inside, outside, source, target)) = folders.pop() {
        let mut groups = BTreeMap::<String, Vec<String>>::new();
        let mut inner = Vec::new();
        for (name, kind) in entries(&inside, left)? {
            if name == ".DS_Store" {
                continue;
            }
            if kind.is_file() {
                groups
                    .entry(subject(&name).to_owned())
                    .or_default()
                    .push(name);
            } else if kind.is_dir() {
                inner.push(name);
            } else {
                left.push(format!("{WHITEBOARD_DIRECTORY_NAME}/{source}{name}"));
            }
        }
        if groups.is_empty() && inner.is_empty() && source.is_empty() {
            continue;
        }
        fsio::ensure_dir(&outside)?;
        for (subject, members) in groups {
            for (member, name) in carry_group(&inside, &outside, &subject, &members, names, free)? {
                // One folder under two paths: the file was there already, and it is the only one.
                let (old, new) = (inside.join(&member), outside.join(&name));
                if !is_there_twice(&old, &new)? {
                    left.push(format!("{WHITEBOARD_DIRECTORY_NAME}/{source}{member}"));
                }
                carried.push(Carried {
                    witness: proof(&old, &new)?,
                    from: format!("{source}{member}"),
                    to: format!("{target}{name}"),
                });
            }
        }
        for name in inner {
            // A folder of the same name takes the files in; anything else keeps its name.
            let free_name = (0..)
                .map(|step| numbered(&name, step))
                .find(|name| match outside.join(name).symlink_metadata() {
                    Ok(meta) => meta.is_dir(),
                    Err(_) => true,
                })
                .expect("some name is free");
            folders.push((
                inside.join(&name),
                outside.join(&free_name),
                format!("{source}{name}/"),
                format!("{target}{free_name}/"),
            ));
        }
        fsio::sync_dir(&outside)?;
    }
    Ok(carried)
}

/// Carries one file and what an interrupted save left beside it, under one new name.
fn carry_group(
    from: &Path,
    to: &Path,
    subject: &str,
    members: &[String],
    names: &mut Names,
    free: fn(&Path) -> io::Result<u64>,
) -> io::Result<Vec<(String, String)>> {
    let mut step = 0;
    let (group, trial) = loop {
        let name = numbered(subject, step);
        let group: Vec<_> = members
            .iter()
            .map(|member| (member.clone(), member.replacen(subject, &name, 1)))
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
    for (member, target) in &group {
        let (source, target) = (from.join(member), to.join(target));
        carry(&source, &target, &trial, free)?;
        drill::point("next-file")?;
        spellings(&source, &target, names)?;
        if !fsio::same_file(&source, &target)
            && let (Some(old), Some(new)) =
                (witness::path_fact(&source)?, witness::path_fact(&target)?)
        {
            names.insert(quoted(&old), quoted(&new));
        }
    }
    Ok(group)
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
        return fsio::write_atomic(to, &rewritten(&fs::read(from)?, names, REPLACEMENT));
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

    for (name, _) in entries(from, left)? {
        if ![DOCUMENTS_DIR, signed::DIR, WORKSPACES_DIR].contains(&name.as_str())
            && !is_leftover(&name)
        {
            left.push(format!("document-store/{name}"));
        }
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
        } else if !is_leftover(&id) {
            left.push(format!("{DOCUMENTS_DIR}/{id}"));
        }
    }
    for (id, target) in &documents {
        let source = from.join(DOCUMENTS_DIR).join(id);
        let target = staged.join(DOCUMENTS_DIR).join(target);
        fsio::ensure_dir(&target)?;
        for (name, kind) in entries(&source, left)? {
            let (source, target) = (source.join(&name), target.join(&name));
            let fields = match name.as_str() {
                manifest::MANIFEST_NAME => Some(MANIFEST),
                name if manifest::is_drafts_file(name) => Some(DRAFTS),
                _ => None,
            };
            if !kind.is_file() {
                left.push(format!("{DOCUMENTS_DIR}/{id}/{name}"));
            } else if let Some(fields) = fields {
                write_new(&target, &rewritten(&fs::read(source)?, names, fields))?;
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
        let Some(id) = record(&name) else {
            if !is_leftover(&name) {
                left.push(format!("{}/{name}", signed::DIR));
            }
            continue;
        };
        // A record without its document protects nothing.
        let Some(target) = documents.get(&id) else {
            continue;
        };
        let path = staged.join(signed::DIR).join(format!("{target}.json"));
        if kind.is_file() {
            let source = from.join(signed::DIR).join(&name);
            write_new(&path, &rewritten(&fs::read(source)?, names, SIGNED))?;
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
            if !is_leftover(&name) {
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
            &rewritten(&bytes, names, WINDOW),
        )?;
    }
    fsio::sync_dir(&staged.join(WORKSPACES_DIR))
}
