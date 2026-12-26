//! Takes over the work of EVB Viewer Next when EVB Viewer starts beside it.
//!
//! Everything is copied and checked beside this profile's own store first. Renaming Next's
//! profile aside is the one commit point: before it Next still owns its work and the import
//! starts over, after it the staged copies only have to be put in place. This app never
//! deletes the renamed profile: a backup can bring that folder and this record back without the
//! store that took the work in. Only its page previews go, which can show protected PDFs.
use super::{Chosen, inspection, left_out, space};
use crate::{
    assistant::secrets,
    jobs::scratch,
    ocr::registry,
    output::{Recovered, recover},
    preview_cache, stable_import,
    store::{
        drill, fsio, kept_notices, lease,
        manifest::{self, DOCUMENTS_DIR},
        replace, signed, witness,
    },
    whiteboard::WHITEBOARD_DIRECTORY_NAME,
    workspace::{checkpoint::WORKSPACES_DIR, recent},
};
use evb_desktop::updates::HANDOVER_FILE;
use evb_updater::successor::NextApp;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap},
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
/// Longer than the start that moved the work: only a later one removes the Next app.
const SETTLED: Duration = Duration::from_secs(10 * 60);
/// In the store, so that it comes and goes with the work: what each import brought.
const ADOPTED: &str = "next-imports";
/// A whiteboard on its way. Always this name, so that the next import removes what a cut one left.
const PART: &str = ".evb-next-import.tmp";
/// Where both the store and the profile record their unfinished exports.
const EXPORTS: &str = "export-recovery";
/// What a copy must leave free on the disk.
const RESERVE: u64 = 64 << 20;
const JOURNAL: &str = ".evb-atomic-replace.json";
const DISPLACED: &str = ".evb-replaced";
const PREVIEWS: &str = "preview-cache";
/// What Next keeps for itself: locks, marks of one run and caches. Whatever is at the top of its
/// profile and neither here nor carried over may be the user's, so it is left and named.
pub(super) const OWN: [&str; 17] = [
    LOCK,
    "native-instance",
    HANDOVER_FILE,
    TOKEN,
    stable_import::MARKER_FILE,
    evb_updater::health::LEGACY_MARKER_FILE,
    evb_updater::health::CANDIDATE_RECORD_FILE,
    evb_updater::health::FEED_SILENCE_FILE,
    ".last-panic",
    ".graphics-start",
    // How many files a Combine from the file manager missed.
    "native-combine-missed",
    "native-combine-missed.lock",
    PREVIEWS,
    crate::crash_report::DIR,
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
    /// As `Later`, but the user has to free disk space first.
    Full,
    /// This path leads to a folder of both apps. Nothing moves until the user separates them.
    Shared(PathBuf),
    /// Next's profile is this link, which cannot be set aside. The user has to replace it.
    Linked(PathBuf),
    /// The Next app stays, because its folder also holds something no release installed.
    AppKept(PathBuf),
    /// Not all of the work arrived, and only this folder can hold the rest.
    Unfinished(PathBuf),
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    schema: u8,
    id: String,
    /// The work that moved, as in `Adopted`.
    #[serde(default)]
    work: String,
    /// Seconds since 1970.
    moved_at: u64,
    documents: usize,
    windows: usize,
    /// The name of each file in Next's Whiteboards and its name here.
    files: Vec<(String, String)>,
    choices: bool,
    /// What only the renamed profile holds. The notice names its folder then.
    left: Vec<String>,
    placed: bool,
    /// The OCR models were taken over. A model the user deletes later does not come back.
    models: bool,
    /// The Next app is gone, or was not there or not ours to remove. Another
    /// installation later is the user's own wish.
    #[serde(default)]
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

    fn is_worth_telling(&self) -> bool {
        self.documents + self.windows + self.files.len() > 0
            || self.choices
            || !self.left.is_empty()
    }

    /// Says that the user saw the notice. A file of its own, because `take_models` writes the
    /// receipt at the same time.
    fn told(&self, profile: &Path) -> PathBuf {
        self.path(profile).with_extension("told")
    }
}

/// What one import brought into the store: each name in Next's profile and the one here.
#[derive(Serialize, Deserialize)]
struct Adopted {
    /// The import, as in `Receipt`.
    id: String,
    /// `work` of the profile it came from.
    work: String,
    /// As in `Receipt`, with what an earlier import of the same work had brought.
    files: BTreeMap<String, String>,
    /// Only those with a manifest: without one nothing tells a whole document from half of it.
    documents: BTreeMap<String, String>,
    windows: BTreeMap<String, String>,
    /// Each file fact a whiteboard had in Next, and its name there. A backup restores the bytes of
    /// the file but not its fact, and the drafts on it name that one.
    facts: BTreeMap<String, String>,
    /// Every file this import puts into the store, by its path there, and its length.
    contents: BTreeMap<String, u64>,
    /// The same for this profile's Whiteboards. They are not staged: they get their place first.
    boards: BTreeMap<String, u64>,
}

fn record_path(root: &Path, id: &str) -> PathBuf {
    root.join(ADOPTED).join(format!("{id}.json"))
}

/// The record that import `id` left in `root`. One that is damaged or of another import is none.
fn adopted(root: &Path, id: &str) -> io::Result<Option<Adopted>> {
    let path = record_path(root, id);
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Ok(None),
        Err(error) if fsio::is_missing(&error) => return Ok(None),
        Err(error) => return Err(error),
    }
    let record = serde_json::from_slice::<Adopted>(&fs::read(&path)?).ok();
    let record = record.filter(|record| record.id == id);
    if record.is_none() {
        log::warn!("{} is not the record of its import", path.display());
    }
    Ok(record)
}

/// The records of the imports into this store. One that cannot be read counts as none: work that
/// comes twice is better than work that does not come.
fn records(root: &Path) -> io::Result<Vec<Adopted>> {
    let dir = root.join(ADOPTED);
    let mut records = Vec::new();
    for name in fsio::list(&dir)? {
        if !name.ends_with(".json") {
            continue;
        }
        match fs::read(dir.join(&name)).and_then(|bytes| Ok(serde_json::from_slice(&bytes)?)) {
            Ok(record) => records.push(record),
            Err(error) => {
                log::warn!("the record {name} of an earlier import is unreadable: {error}")
            }
        }
    }
    Ok(records)
}

/// What became of a document or window that left the store. Only this record says it: one that is
/// just not there is missing.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Gone {
    /// The windows that hold it now. Without any, the user let go of it.
    continued_as: BTreeSet<String>,
    /// A start removed this document, because its file held everything. The user did not let go of
    /// it, and that file can come back from a backup too.
    cleaned: bool,
    /// The file that a cleaned up document belongs to, if it had one.
    file: Option<String>,
}

fn gone_path(root: &Path, dir: &str, name: &str) -> PathBuf {
    root.join(ADOPTED).join("gone").join(dir).join(name)
}

/// One that cannot be read says nothing.
fn read_gone(root: &Path, dir: &str, name: &str) -> Option<Gone> {
    serde_json::from_slice(&fs::read(gone_path(root, dir, name)).ok()?).ok()
}

/// The store is about to remove a document or a window, because the user closed or discarded it.
/// If it came from Next, a backup of Next must not bring it back.
pub(crate) fn let_go(root: &Path, dir: &str, name: &str) {
    record_gone(root, dir, name, &[], false);
}

/// A start is about to remove a document that holds nothing its file lacks.
pub(crate) fn clean_up(root: &Path, id: &str) {
    record_gone(root, DOCUMENTS_DIR, id, &[], true);
}

/// The store is about to remove a window whose tabs are in the windows `heirs` now.
pub(crate) fn hand_over(root: &Path, window: &str, heirs: &[String]) {
    record_gone(root, WORKSPACES_DIR, window, heirs, false);
}

fn record_gone(root: &Path, dir: &str, name: &str, heirs: &[String], cleaned: bool) {
    if let Err(error) = try_record_gone(root, dir, name, heirs, cleaned) {
        log::warn!("a backup of EVB Viewer Next may bring {dir}/{name} back: {error}");
    }
}

fn try_record_gone(
    root: &Path,
    dir: &str,
    name: &str,
    heirs: &[String],
    cleaned: bool,
) -> io::Result<()> {
    let write = |name: &str, gone: &Gone| -> io::Result<()> {
        fsio::write_atomic(&gone_path(root, dir, name), &serde_json::to_vec(gone)?)
    };
    let heirs = || heirs.iter().cloned();
    let came = records(root)?.iter().any(|record| {
        let names = if dir == DOCUMENTS_DIR {
            &record.documents
        } else {
            &record.windows
        };
        names.values().any(|here| here == name)
    });
    if came {
        let gone = Gone {
            continued_as: heirs().collect(),
            cleaned,
            file: cleaned.then(|| file_of(root, name)).flatten(),
        };
        write(name, &gone)?;
    }
    // Every start gives a window a new name, so what went on as this one goes on as its heirs.
    for earlier in fsio::list(&root.join(ADOPTED).join("gone").join(dir))? {
        if let Some(mut gone) = read_gone(root, dir, &earlier)
            && gone.continued_as.remove(name)
        {
            gone.continued_as.extend(heirs());
            write(&earlier, &gone)?;
        }
    }
    Ok(())
}

/// Whether the store holds this document or window, or the user closed it here, or the windows
/// that go on with it are there.
fn is_accounted(root: &Path, dir: &str, name: &str) -> bool {
    is_present(root, dir, name)
        || read_gone(root, dir, name).is_some_and(|gone| {
            let mut heirs = gone.continued_as.iter();
            !gone.cleaned && heirs.all(|heir| is_present(root, dir, heir))
        })
}

/// Whether a start removed this document because its file held everything, and that file is still
/// there. Without the file nothing here holds the work.
fn is_cleaned(root: &Path, dir: &str, name: &str) -> bool {
    read_gone(root, dir, name)
        .filter(|gone| gone.cleaned)
        .and_then(|gone| gone.file)
        .is_some_and(|file| Path::new(&file).is_file())
}

/// The file that this document of the store saves to.
fn file_of(root: &Path, id: &str) -> Option<String> {
    let dir = root.join(DOCUMENTS_DIR).join(id);
    let bytes = fs::read(dir.join(manifest::MANIFEST_NAME)).ok()?;
    manifest::decode_bytes(&bytes).ok()?.destination
}

/// Whether the store holds this very document or window in a state that opens.
fn is_present(root: &Path, dir: &str, name: &str) -> bool {
    let path = root.join(dir).join(name);
    if dir == DOCUMENTS_DIR {
        manifest::is_in(&path).unwrap_or(false) && matches!(inspection::document(&path), Ok(true))
    } else {
        inspection::window(&path).is_ok()
    }
}

/// Whether there is a regular file. Neither a folder nor a link is one.
fn is_file(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|meta| meta.is_file())
}

fn has_length(path: &Path, length: u64) -> bool {
    path.symlink_metadata()
        .is_ok_and(|meta| meta.is_file() && meta.len() == length)
}

/// Whether a whiteboard, or what an interrupted save left beside one, is in its place. When that
/// save is settled, only the whiteboard itself stays.
fn is_board_here(path: &Path) -> bool {
    is_file(path) || is_file(&board_of(path))
}

/// The whiteboard that `path` belongs to, or `path` itself.
fn board_of(path: &Path) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    path.with_file_name(subject(&name))
}

/// Whether the store and the profile hold every document, window and whiteboard of this work,
/// apart from what the user closed here and what a start cleaned up because its file held it all.
/// Anything in doubt counts as missing.
fn holds_all(root: &Path, profile: &Path, work: &str) -> io::Result<bool> {
    let boards = fsio::resolve_linked_directory(profile.join(WHITEBOARD_DIRECTORY_NAME))?;
    let earlier = Earlier::new(root, profile, work)?;
    let mut places = earlier.files.values().map(|place| below(&boards, place));
    Ok(earlier.is_known && earlier.is_settled() && places.all(|place| is_board_here(&place)))
}

/// Where earlier imports of the very same work put it. A backup can bring Next's old profile back
/// while the store still holds what moved, or only a part of it.
#[derive(Default)]
pub(super) struct Earlier {
    /// The store has a record of this work, though there may have been nothing in it.
    is_known: bool,
    files: BTreeMap<String, String>,
    documents: BTreeMap<String, String>,
    windows: BTreeMap<String, String>,
    facts: BTreeMap<String, String>,
    /// The documents and windows, as `<folder>/<name in Next>`, that the store holds or that the
    /// user let go of. Any other one is imported again.
    held: BTreeSet<String>,
    /// Those that a start removed because their file held everything, with no other copy lost. They
    /// arrived, but an import brings them again: that file can come from a backup too.
    cleaned: BTreeSet<String>,
}

impl Earlier {
    fn new(root: &Path, profile: &Path, work: &str) -> io::Result<Self> {
        let boards = fsio::resolve_linked_directory(profile.join(WHITEBOARD_DIRECTORY_NAME))?;
        let mut earlier = Self::default();
        let mut lost = BTreeSet::new();
        for record in records(root)? {
            if record.work != work {
                continue;
            }
            earlier.is_known = true;
            for (name, place) in record.files {
                let is_here = |place: &String| is_board_here(&below(&boards, place));
                if !earlier.files.get(&name).is_some_and(is_here) {
                    earlier.files.insert(name, place);
                }
            }
            earlier.facts.extend(record.facts);
            for (dir, names, all) in [
                (DOCUMENTS_DIR, record.documents, &mut earlier.documents),
                (WORKSPACES_DIR, record.windows, &mut earlier.windows),
            ] {
                for (name, here) in names {
                    let key = format!("{dir}/{name}");
                    if earlier.held.contains(&key) {
                        continue;
                    }
                    if is_accounted(root, dir, &here) {
                        earlier.held.insert(key);
                    } else if is_cleaned(root, dir, &here) {
                        earlier.cleaned.insert(key);
                    } else {
                        lost.insert(key);
                    }
                    all.insert(name, here);
                }
            }
        }
        earlier.cleaned.retain(|key| !lost.contains(key));
        Ok(earlier)
    }

    fn is_held(&self, dir: &str, name: &str) -> bool {
        self.held.contains(&format!("{dir}/{name}"))
    }

    /// A record that knows this whiteboard by a fact it had before a backup knows it as `to` now.
    /// The work is the same, so the bytes are too.
    fn rebind(&self, name: &str, to: &Path, names: &mut Names) -> io::Result<()> {
        for (old, _) in self.facts.iter().filter(|(_, of)| *of == name) {
            if let Some(new) = witness::path_fact(to)? {
                names.entry(quoted(old)).or_insert_with(|| quoted(&new));
            }
        }
        Ok(())
    }

    /// Whether no document or window has to come again.
    fn is_whole(&self) -> bool {
        self.held.len() == self.documents.len() + self.windows.len()
    }

    /// Whether nothing of it is missing.
    fn is_settled(&self) -> bool {
        self.held.union(&self.cleaned).count() == self.documents.len() + self.windows.len()
    }
}

/// Tells the documents, windows and whiteboards of this profile from any others, also from the
/// same ones after Next was used again. A backup does not change it, unlike an id of the import,
/// which no backup from before the move holds. It reads every byte: not every revision has a
/// record of its content, and one of the same length can differ.
fn work(next: &Path) -> io::Result<String> {
    let mut hash = Sha256::new();
    let mut add = |text: &str| {
        hash.update(text.len().to_le_bytes());
        hash.update(text);
    };
    let mut dirs = vec![
        "document-store".to_owned(),
        WHITEBOARD_DIRECTORY_NAME.to_owned(),
    ];
    while let Some(dir) = dirs.pop() {
        let real = below(next, &dir);
        match real.symlink_metadata() {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => continue,
            Err(error) if fsio::is_missing(&error) => continue,
            Err(error) => return Err(error),
        }
        let mut odd = Vec::new();
        for (name, kind) in entries(&real, &mut odd)? {
            if is_leftover(&name) {
                continue;
            }
            let file = real.join(&name);
            let path = format!("{dir}/{name}");
            add(&path);
            // A record of an export is no work of the store, and settling it takes it away.
            if name == EXPORTS && dir == "document-store" {
                continue;
            }
            if kind.is_dir() {
                dirs.push(path);
            } else if kind.is_file() {
                let length = file.symlink_metadata()?.len();
                add(&witness::content_of_path(&file, length)?);
            }
        }
        odd.sort();
        odd.iter().for_each(|name| add(name));
    }
    Ok(witness::hex(&hash.finalize()))
}

/// `path` has `/` between its parts on every system.
fn below(dir: &Path, path: &str) -> PathBuf {
    path.split('/')
        .fold(dir.to_owned(), |dir, part| dir.join(part))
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

/// Next's profile beside this one, which `spelled` names. That can be a link, and what is beside
/// its target is not ours.
pub(super) fn beside(spelled: &Path) -> io::Result<PathBuf> {
    let next = spelled.with_file_name(crate::version::NEXT_NAME);
    let folder = next.parent().unwrap_or(&next).to_owned();
    Ok(fsio::resolve_linked_directory(folder)?.join(crate::version::NEXT_NAME))
}

fn next_profile() -> io::Result<PathBuf> {
    beside(&crate::application::profile_spelling()?)
}

/// Runs under this profile's instance claim, before anything reads its settings or store. Also
/// answers what became of the exports that Next did not finish.
pub(crate) fn run(profile: &Path, chosen: &mut Chosen) -> (Option<Notice>, Recovered) {
    let mut exports = Recovered::default();
    let moved = next_profile()
        .and_then(|next| run_in(&next, profile, chosen, space::available, &mut exports));
    let notice = moved.unwrap_or_else(|error| {
        log::warn!("taking over EVB Viewer Next waits for the next start: {error}");
        Some(match error.kind() {
            io::ErrorKind::StorageFull => Notice::Full,
            _ => Notice::Later,
        })
    });
    (notice, exports)
}

/// Settles the exports that this profile of Next did not finish. `exports` outlives a failure of
/// the import, because the record of a kept original is gone then. A record that cannot be settled
/// yet stays, goes with the profile when that is set aside, and gets another try at every start.
fn settle_exports(next: &Path, exports: &mut Recovered) {
    let store = next.join("document-store");
    exports.extend(recover([store.as_path(), next]));
}

/// Whether this store or profile may still record an export that is not settled.
fn holds_exports(dir: &Path) -> bool {
    files_in(&dir.join(EXPORTS)).map_or(true, |records| {
        records.keys().any(|path| {
            let name = path.rsplit('/').next().unwrap_or(path);
            name != scratch::OWNER_FILE && !is_leftover(name)
        })
    })
}

pub(super) fn run_in(
    next: &Path,
    profile: &Path,
    chosen: &mut Chosen,
    free: fn(&Path) -> io::Result<u64>,
    exports: &mut Recovered,
) -> io::Result<Option<Notice>> {
    let receipts = receipts(profile)?;
    for receipt in &receipts {
        settle_exports(&aside(next, &receipt.id), exports);
    }
    let pending: Vec<_> = receipts
        .into_iter()
        .filter(|receipt| !receipt.placed)
        .collect();
    let absent = || -> io::Result<Option<Notice>> {
        let linked = next.is_dir() && !fsio::leads_to_one_file(next, profile);
        Ok(untold(next, profile)?.or_else(|| linked.then(|| Notice::Linked(next.to_owned()))))
    };
    if pending.is_empty() && !is_folder(next)? {
        return absent();
    }
    let root = chosen.root.clone();
    let namespace = root.parent().expect("namespace contains document-store");
    let staging = namespace.join(STAGING);
    // Work must not enter a store that only stands in for one an earlier start could not read, nor
    // one that this start cannot read. That includes the signed originals, which stay in place then:
    // until their folder can be read, every start answers "later".
    if let Err(error) = left_out::take_back_store(&root) {
        log::warn!("a store that was set aside stays there: {error}");
    }
    if !inspection::inspect(&root).unread_folders.is_empty() {
        log::warn!("the document store cannot be read, so the work of EVB Viewer Next waits");
        return Ok(Some(Notice::Later));
    }
    let mut unfinished = BTreeMap::new();
    for receipt in pending {
        let (id, path) = (receipt.id.clone(), receipt.path(profile));
        if token(next)?.as_deref() == Some(id.as_str()) {
            fsio::remove(&path)?;
        } else if !finish(receipt, profile, &staging, &root)? {
            let folder = aside(next, &id);
            log::warn!("import {id} did not arrive, so it starts over from its folder");
            if is_missing(next)?
                && is_folder(&folder)?
                && token(&folder)?.as_deref() == Some(id.as_str())
            {
                // With its token under the old name nothing of it counts as committed.
                fsio::retry_windows(|| fs::rename(&folder, next))?;
                fsio::sync_parent(next);
                drill::point("next-restarted")?;
                fsio::remove(&path)?;
            } else {
                unfinished.insert(id, folder);
            }
        }
    }
    // Whatever else is left here was never committed.
    for id in fsio::list(&staging)? {
        if !unfinished.contains_key(&id) {
            fsio::remove(&staging.join(id))?;
        }
    }
    let _ = fs::remove_dir(&staging);
    let unfinished = unfinished.into_values().next().map(Notice::Unfinished);
    if !is_folder(next)? {
        return match unfinished {
            Some(notice) => Ok(untold(next, profile)?.or(Some(notice))),
            None => absent(),
        };
    }
    let Some(lock) = claim(next)? else {
        log::warn!("EVB Viewer Next is open, so its work moves at a later start");
        return Ok(Some(Notice::Later));
    };
    chosen.own()?;
    if let Some(path) = shared(next, profile, namespace)? {
        log::warn!("{} leads to a folder of both apps", path.display());
        return Ok(Some(Notice::Shared(path)));
    }
    settle_exports(next, exports);
    let id = fsio::random_hex(8);
    let receipt = prepare(next, profile, &root, &staging.join(&id), id.clone(), free)
        .and_then(|receipt| commit(next, &id, lock).map(|()| receipt))
        .inspect_err(|_| discard(next, profile, &staging, &id))?;
    exports.follow(next, &aside(next, &id));
    drill::point("next-committed")?;
    if !finish(receipt, profile, &staging, &root)? {
        return Ok(Some(Notice::Unfinished(aside(next, &id))));
    }
    // What arrived is told once, what is missing at every start.
    Ok(untold(next, profile)?.or(unfinished))
}

/// Whether there is a folder and no link. An error on the way there says neither.
fn is_folder(path: &Path) -> io::Result<bool> {
    match path.symlink_metadata() {
        Ok(meta) => Ok(meta.is_dir()),
        Err(error) if fsio::is_missing(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

fn is_missing(path: &Path) -> io::Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(false),
        Err(error) if fsio::is_missing(&error) => Ok(true),
        Err(error) => Err(error),
    }
}

/// The path that makes folders of both apps the same or puts one in the other, as a linked
/// Whiteboards does. Such a folder cannot be set aside for one app and kept by the other.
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
    Ok(fsio::leads_to_one_file(&theirs, &ours).then_some(ours))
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

fn token(dir: &Path) -> io::Result<Option<String>> {
    match fs::read(dir.join(TOKEN)) {
        Ok(bytes) => Ok(String::from_utf8(bytes).ok()),
        Err(error) if fsio::is_missing(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

fn aside(next: &Path, id: &str) -> PathBuf {
    next.with_file_name(format!("{} moved {id}", crate::version::NEXT_NAME))
}

/// Whether Next can say goodbye before it creates a new profile. An import
/// receipt proves the move. Only the store itself can prove that removal is safe.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Moved {
    Interrupted,
    Uncertain,
    Recorded,
    Confirmed,
}

pub(crate) fn moved(next: &Path, stable: &Path) -> Option<Moved> {
    let state = super::guard::installed_state(&super::guard::Environment::current());
    moved_in(next, stable, state.as_deref())
}

pub(super) fn moved_in(next: &Path, stable: &Path, state: Option<&Path>) -> Option<Moved> {
    if next.symlink_metadata().err()?.kind() != io::ErrorKind::NotFound {
        return None;
    }
    let Ok(profile) = fsio::resolve_linked_directory(stable.to_owned()) else {
        return Some(Moved::Uncertain);
    };
    let Ok(records) = receipts(&profile) else {
        return Some(Moved::Uncertain);
    };
    // The rename commits a move before Stable has placed the staged documents.
    // A missing record can also belong to a second, interrupted move.
    let prefix = format!("{} moved ", crate::version::NEXT_NAME);
    let Ok(siblings) = fsio::list(next.parent()?) else {
        return Some(Moved::Uncertain);
    };
    if siblings
        .iter()
        .filter_map(|name| name.strip_prefix(&prefix))
        .any(|id| manifest::is_store_id(id) && !records.iter().any(|r| r.id == id))
    {
        return Some(Moved::Uncertain);
    }
    if let Some(pending) = records.iter().find(|r| !r.placed) {
        let folder = aside(next, &pending.id);
        return Some(
            if is_folder(&folder).unwrap_or(false)
                && token(&folder).ok().flatten().as_deref() == Some(pending.id.as_str())
            {
                Moved::Interrupted
            } else {
                Moved::Uncertain
            },
        );
    }
    if records.is_empty() {
        return None;
    }
    let safe = state
        .and_then(|state| super::choose(&profile, Some(stable.to_owned()), state).ok())
        .is_some_and(|(root, _)| confirmed(&records, next, &profile, &root).unwrap_or(false));
    Some(if safe {
        Moved::Confirmed
    } else {
        Moved::Recorded
    })
}

fn confirmed(records: &[Receipt], next: &Path, profile: &Path, root: &Path) -> io::Result<bool> {
    for receipt in records {
        if !holds_all(root, profile, &receipt.work)? {
            log::warn!(
                "not all of import {} is here, so the EVB Viewer Next app stays",
                receipt.id
            );
            return Ok(false);
        }
        // The notice named the folder with the rest, and that folder is still there.
        let is_named = receipt.left.is_empty()
            || is_file(&receipt.told(profile)) && is_folder(&aside(next, &receipt.id))?;
        if !is_named {
            log::warn!(
                "the user was not told where the rest of import {} is, so the EVB Viewer Next app stays",
                receipt.id
            );
            return Ok(false);
        }
    }
    Ok(true)
}

/// The lock of Next's profile, held while its work is copied.
struct ProfileLock(File);

impl Drop for ProfileLock {
    fn drop(&mut self) {
        // A fork in another thread can keep the file open until exec.
        let _ = self.0.unlock();
    }
}

/// Next holds this lock while it runs. A Next that is just handing over gets time to quit.
fn claim(next: &Path) -> io::Result<Option<ProfileLock>> {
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
            Ok(()) => return Ok(Some(ProfileLock(lock))),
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
    let mut made = Vec::new();
    let copied = (|| -> io::Result<_> {
        let work = work(next)?;
        let known = Earlier::new(root, profile, &work)?;
        let files = carry_files(
            next, profile, &mut names, free, &mut left, &known, &mut made,
        )?;
        drill::point("next-files")?;
        let (documents, windows) = copy_store(
            &next.join("document-store"),
            root,
            staged,
            &mut names,
            free,
            &mut left,
            &known,
        )?;
        let contents = files_in(staged)?;
        let mut all = known.files;
        all.extend(files.iter().cloned());
        let mut facts = known.facts;
        for name in all.keys() {
            let board = below(&next.join(WHITEBOARD_DIRECTORY_NAME), name);
            if let Some(fact) = witness::path_fact(&board)? {
                facts.insert(fact, name.clone());
            }
        }
        let boards = lengths_of(all.values(), profile)?;
        let record = serde_json::to_vec(&Adopted {
            id: id.clone(),
            work: work.clone(),
            files: all,
            documents,
            windows,
            facts,
            contents,
            boards,
        })?;
        fsio::write_atomic(&record_path(staged, &id), &record)?;
        let checked = inspection::inspect(staged);
        if let Some(folder) = checked.unread_folders.first() {
            let error = format!("the copy in {} cannot be read", folder.display());
            return Err(io::Error::other(error));
        }
        drill::point("next-staged")?;
        Ok((work, files, checked))
    })();
    if copied.is_err() {
        take_back(&made);
    }
    let (work, files, checked) = copied?;
    left.extend(
        checked
            .refused
            .iter()
            .chain(&checked.changed)
            .map(|id| format!("{DOCUMENTS_DIR}/{id}")),
    );
    left.extend(
        checked
            .unread_originals
            .keys()
            .map(|id| format!("{}/{id}.json", signed::DIR)),
    );
    if !checked.unread_windows.is_empty() {
        left.push(WORKSPACES_DIR.to_owned());
    }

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
        work,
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
        models: false,
        app_removed: false,
    };
    receipt.write(profile)?;
    drill::point("next-receipt")?;
    Ok(receipt)
}

fn commit(next: &Path, id: &str, lock: ProfileLock) -> io::Result<()> {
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

/// Removes the whiteboards an import has just made, unless something else changed them since.
/// Next keeps its own, so a disk that fills halfway leaves no half of them here.
fn take_back(made: &[(PathBuf, String)]) {
    for (path, fact) in made {
        let removed = witness::path_fact(path).and_then(|found| {
            if found.as_ref() == Some(fact) {
                fsio::remove(path)?;
            }
            Ok(())
        });
        if let Err(error) = removed {
            log::warn!(
                "{} stays from an unfinished import: {error}",
                path.display()
            );
        }
    }
}

/// Undoes a preparation that was not committed. The token goes last: while it is there, a
/// receipt that stayed behind cannot count as committed.
fn discard(next: &Path, profile: &Path, staging: &Path, id: &str) {
    let receipt = profile
        .join("native-migration")
        .join(format!("next-{id}.json"));
    let undone = fsio::remove(&receipt)
        .and_then(|()| fsio::remove(&staging.join(id)))
        .and_then(|()| fsio::remove(&next.join(TOKEN)));
    if let Err(error) = undone {
        log::warn!("an unfinished import is removed at the next start: {error}");
    }
    let _ = fs::remove_dir(staging);
}

/// Puts what was committed into the store. Says no unless the record of this very import, which the
/// store gets last, shows that all of it is there or still waits.
fn finish(mut receipt: Receipt, profile: &Path, staging: &Path, root: &Path) -> io::Result<bool> {
    let staged = staging.join(&receipt.id);
    let here = adopted(root, &receipt.id)?;
    let arrived = here.is_some();
    let record = match here {
        Some(record) => Some(record),
        None => adopted(&staged, &receipt.id)?,
    };
    let Some(record) = record else {
        return Ok(false);
    };
    if !is_complete(&record, arrived, &staged, root, profile)? {
        return Ok(false);
    }
    if !arrived {
        // Only a damaged one can be there, and the good one takes its place.
        fsio::remove(&record_path(root, &receipt.id))?;
    }
    let mut placed = Vec::new();
    if !arrived && let Err(error) = place(&staged, root, &mut placed) {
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
    Ok(true)
}

/// Whether everything the record names is there. Before it `arrived`, each file has its length, in
/// the staged copy or, after a start that was cut short, in the store. After that the user may have
/// gone on with it: a document or window then opens or was closed here, and a whiteboard may have
/// changed. The same holds at any time for what an earlier import had brought already.
fn is_complete(
    record: &Adopted,
    arrived: bool,
    staged: &Path,
    root: &Path,
    profile: &Path,
) -> io::Result<bool> {
    let boards = fsio::resolve_linked_directory(profile.join(WHITEBOARD_DIRECTORY_NAME))?;
    let mut whiteboards = record.boards.iter();
    let mut contents = record.contents.iter();
    let coming: BTreeSet<_> = record
        .contents
        .keys()
        .filter_map(|file| owner(file))
        .collect();
    let documents = record
        .documents
        .values()
        .map(|id| (DOCUMENTS_DIR, id.as_str()));
    let windows = record
        .windows
        .values()
        .map(|name| (WORKSPACES_DIR, name.as_str()));
    let mut held = documents
        .chain(windows)
        .filter(|entry| !coming.contains(entry));
    Ok(whiteboards.all(|(place, length)| {
        let path = below(&boards, place);
        has_length(&path, *length) || arrived && is_board_here(&path)
    }) && contents.all(|(name, length)| {
        has_length(&below(root, name), *length)
            || !arrived && has_length(&below(staged, name), *length)
            || arrived && went_on(root, name)
    }) && held.all(|(dir, name)| is_accounted(root, dir, name) || is_cleaned(root, dir, name)))
}

/// The folder of the store and the entry in it that this file belongs to.
fn owner(file: &str) -> Option<(&str, &str)> {
    let mut parts = file.split('/');
    Some((parts.next()?, parts.next()?))
}

/// Whether the store accounts for the document or window that this file of it belongs to.
fn went_on(root: &Path, file: &str) -> bool {
    let Some((dir, name)) = owner(file) else {
        return false;
    };
    if dir != signed::DIR {
        return is_accounted(root, dir, name) || is_cleaned(root, dir, name);
    }
    // The start replaces a damaged one, and it goes with its document.
    let id = name.strip_suffix(".json").unwrap_or(name);
    is_file(&below(root, file)) || read_gone(root, DOCUMENTS_DIR, id).is_some()
}

/// The length of each whiteboard in `places`. What an interrupted save left beside one can be gone:
/// that save was settled here.
fn lengths_of<'a>(
    places: impl Iterator<Item = &'a String>,
    profile: &Path,
) -> io::Result<BTreeMap<String, u64>> {
    let folder = fsio::resolve_linked_directory(profile.join(WHITEBOARD_DIRECTORY_NAME))?;
    let mut lengths = BTreeMap::new();
    for place in places {
        let path = below(&folder, place);
        match path.symlink_metadata() {
            Ok(meta) => {
                lengths.insert(place.clone(), meta.len());
            }
            Err(error) if fsio::is_missing(&error) && is_file(&board_of(&path)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(lengths)
}

/// Every file below `dir`, by its path there, and its length.
fn files_in(dir: &Path) -> io::Result<BTreeMap<String, u64>> {
    let mut found = BTreeMap::new();
    let mut inner = vec![String::new()];
    while let Some(folder) = inner.pop() {
        let folder_path = below(dir, &folder);
        for (name, kind) in entries(&folder_path, &mut Vec::new())? {
            let path = format!("{folder}{name}");
            if kind.is_dir() {
                inner.push(format!("{path}/"));
            } else {
                let length = folder_path.join(&name).symlink_metadata()?.len();
                found.insert(path, length);
            }
        }
    }
    Ok(found)
}

/// Windows go first: after a crash, one that names a document still on its way only waits for it,
/// but a document no window names is offered as recovered. The record of all of it goes last.
fn place(staged: &Path, root: &Path, placed: &mut Vec<(PathBuf, PathBuf)>) -> io::Result<()> {
    for dir in [WORKSPACES_DIR, signed::DIR, DOCUMENTS_DIR, ADOPTED] {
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

/// After the start, because it can take long: removes the page previews from the profiles that were
/// set aside, also by an earlier version. Older versions of Next stored those of protected PDFs.
pub(crate) fn remove_previews(profile: &Path) {
    let removed = next_profile().and_then(|next| remove_previews_beside(&next, profile));
    if let Err(error) = removed {
        log::warn!("page previews of EVB Viewer Next stay until the next start: {error}");
    }
}

pub(super) fn remove_previews_beside(next: &Path, profile: &Path) -> io::Result<()> {
    let mut removed = Ok(());
    for receipt in receipts(profile)? {
        let folder = aside(next, &receipt.id);
        let previews = folder.join(PREVIEWS);
        // What a link leads to is not ours.
        if is_folder(&folder)? && is_folder(&previews)? {
            removed = removed.and(preview_cache::remove_all(&previews));
        }
    }
    removed
}

/// After the start, because it can take long: moves the OCR models that are missing here.
pub(crate) fn take_models(profile: &Path) {
    let moved = next_profile().and_then(|next| take_models_from(&next, profile));
    if let Err(error) = moved {
        log::warn!("the OCR models of EVB Viewer Next wait for the next start: {error}");
    }
}

pub(super) fn take_models_from(next: &Path, profile: &Path) -> io::Result<()> {
    for mut receipt in receipts(profile)? {
        let folder = aside(next, &receipt.id);
        if receipt.placed && !receipt.models && is_folder(&folder)? {
            stable_import::move_ocr_models(&folder, profile)?;
            receipt.models = true;
            receipt.write(profile)?;
        }
    }
    Ok(())
}

fn remove_app(profile: &Path) -> io::Result<NextApp> {
    let record = profile.join("native-migration").join("next-app-removed");
    let app = evb_updater::successor::remove_next(&record).map_err(io::Error::other)?;
    if app != NextApp::Gone {
        log::info!("the EVB Viewer Next app is still there: {app:?}");
        return Ok(app);
    }
    if let Some(caches) = evb_desktop::updates::user_caches() {
        for name in evb_updater::successor::NEXT_CACHES {
            fsio::remove(&caches.join(name))?;
        }
    }
    Ok(app)
}

/// After the start and `take_models`, which writes the same record. What the user has to be told.
/// `root` is the store of this session.
pub(crate) fn retire_app(profile: &Path, root: &Path) -> Option<Notice> {
    if cfg!(target_os = "linux") {
        // The app belongs to the package manager, so nothing here knows whether it is gone.
        return None;
    }
    let kept = next_profile().and_then(|next| {
        retire_app_at(&next, profile, root, SystemTime::now(), || {
            remove_app(profile)
        })
    });
    kept.unwrap_or_else(|error| {
        log::warn!("the EVB Viewer Next app stays until the next start: {error}");
        None
    })
}

/// Removes the app only if the store this session works with holds what each import brought. An
/// error on the way there proves nothing, so the app stays.
pub(super) fn retire_app_at(
    next: &Path,
    profile: &Path,
    root: &Path,
    now: SystemTime,
    remove_app: impl Fn() -> io::Result<NextApp>,
) -> io::Result<Option<Notice>> {
    let receipts = receipts(profile)?;
    let is_settled = |receipt: &Receipt| {
        let moved = UNIX_EPOCH + Duration::from_secs(receipt.moved_at);
        now.duration_since(moved).is_ok_and(|age| age >= SETTLED)
    };
    if receipts.iter().any(|receipt| !receipt.placed) {
        return Ok(None);
    }
    let mut open: Vec<_> = receipts
        .into_iter()
        .filter(|receipt| !receipt.app_removed)
        .collect();
    if open.is_empty() || !open.iter().all(is_settled) {
        return Ok(None);
    }
    match next.symlink_metadata() {
        // A Next that has a profile again was used again. Its work moves first.
        Ok(_) => return Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    if !confirmed(&open, next, profile, root)? {
        return Ok(None);
    }
    let told = kept_app(profile);
    match remove_app()? {
        NextApp::Later => Ok(None),
        NextApp::Kept(folder) => {
            let known = match fs::read_to_string(&told) {
                Ok(known) => known == folder.to_string_lossy(),
                Err(error) if fsio::is_missing(&error) => false,
                Err(error) => return Err(error),
            };
            Ok((!known).then_some(Notice::AppKept(folder)))
        }
        NextApp::Gone => {
            for receipt in &mut open {
                receipt.app_removed = true;
                receipt.write(profile)?;
            }
            fsio::remove(&told)?;
            Ok(None)
        }
    }
}

/// Holds the folder of the Next app that `Notice::AppKept` has named, so that it comes once.
fn kept_app(profile: &Path) -> PathBuf {
    profile.join("native-migration").join("next-app-kept")
}

/// The user saw `Notice::AppKept`.
pub(crate) fn acknowledge_kept_app(profile: &Path, folder: &Path) {
    let folder = folder.to_string_lossy();
    if let Err(error) = fsio::write_atomic(&kept_app(profile), folder.as_bytes()) {
        log::warn!("the next start tells again that the EVB Viewer Next app stays: {error}");
    }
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
        if ["document-store", WHITEBOARD_DIRECTORY_NAME].contains(&name.as_str())
            || (name == EXPORTS && !holds_exports(next))
        {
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
        // `take_models` moves the models this version knows. A part of a download is worth nothing.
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
        (
            kept_notices::earlier_key(from),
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
const RECENTS: Fields = &[
    "files.*.originalPath",
    "files.*.readingView.sourceWitness",
    "after.*",
];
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

/// Whether `to` is free, or already holds a copy of `from` because an earlier import was cut.
fn fits(from: &Path, to: &Path, names: &Names) -> io::Result<bool> {
    match to.symlink_metadata() {
        Err(error) if fsio::is_missing(&error) => Ok(true),
        Err(error) => Err(error),
        Ok(meta) if !meta.is_file() => Ok(false),
        // Two names of one file are not two copies.
        Ok(_) if fsio::leads_to_one_file(from, to) => Ok(false),
        Ok(_) if is_journal(from) => {
            let journal = fs::read(from)?;
            Ok(replace::is_same_journal(
                &rewritten(&journal, names, REPLACEMENT),
                &fs::read(to)?,
            ))
        }
        Ok(_) => same_content(from, to),
    }
}

fn is_journal(path: &Path) -> bool {
    path.to_string_lossy().ends_with(JOURNAL)
}

/// Copies the whiteboards into this profile and names the copies in `made`. Never a link: a
/// program that writes into the file here must not reach the one the renamed profile keeps.
/// `known` says where an earlier import of the same work put them.
pub(super) fn carry_files(
    next: &Path,
    profile: &Path,
    names: &mut Names,
    free: fn(&Path) -> io::Result<u64>,
    left: &mut Vec<String>,
    known: &Earlier,
    made: &mut Vec<(PathBuf, String)>,
) -> io::Result<Vec<(String, String)>> {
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
    let mut folders = vec![(from, to.clone(), String::new(), String::new())];
    while let Some((inside, outside, source, target)) = folders.pop() {
        let mut groups = BTreeMap::<String, Vec<String>>::new();
        let mut inner = Vec::new();
        for (name, kind) in entries(&inside, left)? {
            if [".DS_Store", PART].contains(&name.as_str()) {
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
        if !known.is_known {
            fsio::ensure_dir(&outside)?;
        }
        for (subject, members) in groups {
            let to_places = |places: &[String]| -> Vec<_> {
                members
                    .iter()
                    .zip(places)
                    .map(|(member, place)| (inside.join(member), below(&to, place)))
                    .collect()
            };
            let earlier: Option<Vec<_>> = members
                .iter()
                .map(|member| known.files.get(&format!("{source}{member}")).cloned())
                .collect();
            if let Some(places) = &earlier {
                let group = to_places(places);
                if let Some((from, to)) = here(&group) {
                    // What the user did with it here since then counts, not what the backup says.
                    // But a document that comes again needs the bytes it was made for.
                    let same = !known.is_whole() && is_file(&from) && same_content(&from, &to)?;
                    if known.is_whole() || same {
                        for (from, to) in &group {
                            spellings(from, to, names)?;
                        }
                        if same {
                            rebind(&from, &to, names)?;
                            known.rebind(&format!("{source}{subject}"), &to, names)?;
                        }
                        continue;
                    }
                }
            }
            let vacant = |places: &Vec<String>| {
                to_places(places).iter().all(|(_, to)| {
                    to.symlink_metadata()
                        .is_err_and(|error| fsio::is_missing(&error))
                })
            };
            let places = match earlier.filter(vacant) {
                Some(places) => places,
                None => {
                    fsio::ensure_dir(&outside)?;
                    free_names(&inside, &outside, &subject, &members)?
                        .into_iter()
                        .map(|name| format!("{target}{name}"))
                        .collect()
                }
            };
            let group = to_places(&places);
            carry_group(&group, names, free, made)?;
            for (member, (_, to)) in members.iter().zip(&group) {
                known.rebind(&format!("{source}{member}"), to, names)?;
            }
            let members = members.iter().map(|member| format!("{source}{member}"));
            carried.extend(members.zip(places));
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
    }
    Ok(carried)
}

/// One new name for a file and for what an interrupted save left beside it.
fn free_names(
    from: &Path,
    to: &Path,
    subject: &str,
    members: &[String],
) -> io::Result<Vec<String>> {
    let mut step = 0;
    loop {
        let name = numbered(subject, step);
        let group: Vec<_> = members
            .iter()
            .map(|member| member.replacen(subject, &name, 1))
            .collect();
        let mut names = Names::new();
        for (member, target) in members.iter().zip(&group) {
            spellings(&from.join(member), &to.join(target), &mut names)?;
        }
        let mut all = true;
        for (member, target) in members.iter().zip(&group) {
            all = all && fits(&from.join(member), &to.join(target), &names)?;
        }
        if all {
            return Ok(group);
        }
        step += 1;
    }
}

/// The whiteboard of this group, if it is in its place. Its save may have been settled since.
fn here(group: &[(PathBuf, PathBuf)]) -> Option<(PathBuf, PathBuf)> {
    let (from, to) = group.first()?;
    let (from, to) = (board_of(from), board_of(to));
    is_file(&to).then_some((from, to))
}

/// A record that knows the file as `from` knows it as `to` from now on.
fn rebind(from: &Path, to: &Path, names: &mut Names) -> io::Result<Option<String>> {
    let (old, new) = (witness::path_fact(from)?, witness::path_fact(to)?);
    if let (Some(old), Some(new)) = (&old, &new) {
        // The file itself comes before a backup that is another name of it.
        names.entry(quoted(old)).or_insert_with(|| quoted(new));
    }
    Ok(old.and(new))
}

/// Copies what is not there yet. A journal comes after the files it describes.
fn carry_group(
    group: &[(PathBuf, PathBuf)],
    names: &mut Names,
    free: fn(&Path) -> io::Result<u64>,
    made: &mut Vec<(PathBuf, String)>,
) -> io::Result<()> {
    let Some(folder) = group.first().and_then(|(_, to)| to.parent()) else {
        return Ok(());
    };
    fsio::ensure_dir(folder)?;
    let part = folder.join(PART);
    fsio::remove(&part)?;
    let (journals, files): (Vec<_>, Vec<_>) = group.iter().partition(|(from, _)| is_journal(from));
    for (from, to) in files.into_iter().chain(journals) {
        spellings(from, to, names)?;
        let new = to.symlink_metadata().is_err();
        if is_journal(from) {
            let journal = fs::read(from)?;
            let journal = rewritten(&journal, names, REPLACEMENT);
            fsio::write_atomic(to, &replace::journal_of_copies(&journal, group)?)?;
        } else if new {
            // It takes the name only when it is complete.
            copy_file(from, &part, free)
                .and_then(|()| fsio::move_to_missing(&part, to, false))
                .inspect_err(|_| {
                    let _ = fsio::remove(&part);
                })?;
        }
        if let Some(fact) = rebind(from, to, names)?
            && new
        {
            made.push((to.clone(), fact));
        }
        drill::point("next-file")?;
    }
    fsio::sync_dir(folder)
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
    let copy = OpenOptions::new().write(true).open(to)?;
    // Not every copy keeps the date the user sorts by.
    let _ = from
        .symlink_metadata()
        .and_then(|meta| copy.set_modified(meta.modified()?));
    copy.sync_all()
}

fn write_new(to: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(to)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Copies documents, protected originals and windows, but not those that `known` holds. An id
/// this store already has gets a new one, in every record that names it. Returns each name in Next
/// and the one here, of the documents with a manifest and of the windows.
fn copy_store(
    from: &Path,
    root: &Path,
    staged: &Path,
    names: &mut Names,
    free: fn(&Path) -> io::Result<u64>,
    left: &mut Vec<String>,
    known: &Earlier,
) -> io::Result<(BTreeMap<String, String>, BTreeMap<String, String>)> {
    // What a folder that was set aside holds returns under its own names.
    let returns = fsio::list(root)?
        .iter()
        .any(|name| name.contains(left_out::UNREAD));
    let taken = |dir: &str, name: &str| {
        if returns {
            return Ok(true);
        }
        // The name of something the user let go of would say the same of what comes now.
        if is_file(&gone_path(root, dir, name)) {
            return Ok(true);
        }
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
            && (name != EXPORTS || holds_exports(from))
        {
            left.push(format!("document-store/{name}"));
        }
    }

    // Those that come now, and those that are here and only lend their id to the records.
    let (mut documents, mut held) = (BTreeMap::new(), BTreeMap::new());
    for (id, kind) in entries(&from.join(DOCUMENTS_DIR), left)? {
        if kind.is_dir() && manifest::is_store_id(&id) {
            let earlier = known.documents.get(&id).unwrap_or(&id);
            let is_held = known.is_held(DOCUMENTS_DIR, &id);
            let target = if !is_held
                && (taken(DOCUMENTS_DIR, earlier)?
                    || taken(signed::DIR, &format!("{earlier}.json"))?)
            {
                fsio::random_uuid()
            } else {
                earlier.clone()
            };
            if target != id {
                names.insert(quoted(&id), quoted(&target));
            }
            let ids = if is_held { &mut held } else { &mut documents };
            ids.insert(id, target);
        } else if !is_leftover(&id) {
            left.push(format!("{DOCUMENTS_DIR}/{id}"));
        }
    }
    for (id, target) in &documents {
        let source = from.join(DOCUMENTS_DIR).join(id);
        // No app opens it like this, so the user has to know where it is.
        if !manifest::is_in(&source)? && inspection::holds_work(&source)? {
            left.push(format!("{DOCUMENTS_DIR}/{id}"));
        }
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
        let target = documents.get(&id).or_else(|| {
            held.get(&id).filter(|target| {
                // The document is here, but nothing protects its original any more.
                is_present(root, DOCUMENTS_DIR, target)
                    && root
                        .join(signed::DIR)
                        .join(format!("{target}.json"))
                        .symlink_metadata()
                        .is_err_and(|error| fsio::is_missing(&error))
            })
        });
        let Some(target) = target else {
            continue;
        };
        let path = staged.join(signed::DIR).join(format!("{target}.json"));
        if kind.is_file() {
            let source = from.join(signed::DIR).join(&name);
            // A damaged one comes too: the start replaces it, so the original stays protected.
            write_new(&path, &rewritten(&fs::read(source)?, names, SIGNED))?;
        } else {
            left.push(format!("{}/{name}", signed::DIR));
        }
    }
    fsio::sync_dir(&staged.join(signed::DIR))?;

    let mut windows = BTreeMap::new();
    for (name, kind) in entries(&from.join(WORKSPACES_DIR), left)? {
        if record(&name).is_none() || !kind.is_file() {
            if !is_leftover(&name) {
                left.push(format!("{WORKSPACES_DIR}/{name}"));
            }
            continue;
        }
        let earlier = known.windows.get(&name).unwrap_or(&name);
        if known.is_held(WORKSPACES_DIR, &name) {
            windows.insert(name.clone(), earlier.clone());
            continue;
        }
        let target = if taken(WORKSPACES_DIR, earlier)? {
            format!("{}.json", fsio::random_uuid())
        } else {
            earlier.clone()
        };
        let bytes = fs::read(from.join(WORKSPACES_DIR).join(&name))?;
        write_new(
            &staged.join(WORKSPACES_DIR).join(&target),
            &rewritten(&bytes, names, WINDOW),
        )?;
        windows.insert(name, target);
    }
    fsio::sync_dir(&staged.join(WORKSPACES_DIR))?;
    documents.append(&mut held);
    documents.retain(|id, _| {
        is_file(
            &from
                .join(DOCUMENTS_DIR)
                .join(id)
                .join(manifest::MANIFEST_NAME),
        )
    });
    Ok((documents, windows))
}
