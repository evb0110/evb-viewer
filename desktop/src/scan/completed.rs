//! Scan cleanup results of the old app (0.1.637) that nobody saved. It writes each to
//! `scan-cleanup/output/<uuid>/<name>.pdf` in its own folders, opens it by that path as an unsaved
//! document and deletes the file after some days. The reader never chose that place, so here each such
//! result becomes a document of the store without a destination, before the claim: from the tabs and
//! copies that name one, and from the journal `.evb-scan-cleanup-completed-outputs.json` of results the
//! old app finished and never opened (`generatedOutputs.ts`). The files themselves stay.
//! The old app's other generated documents are in the store without a destination already, and so are
//! all results of this app.
use crate::{
    store::{
        Store, StoreError,
        directory::{DocumentDirectory, Init, Name},
        fsio,
        kept_notices::KeptOriginal,
        manifest::{self, DOCUMENTS_DIR, Manifest},
        meanwhile, reach,
    },
    workspace::checkpoint::{Checkpoints, Stored, holds_unsaved_work},
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

const JOURNAL: &str = ".evb-scan-cleanup-completed-outputs.json";

fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// `path` without links, also when the file and its folder are gone: the profile can be a link itself.
fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| {
        let gone = |dir: &Path| Some(dir.canonicalize().ok()?.join(path.strip_prefix(dir).ok()?));
        let found = path.ancestors().skip(1).find_map(gone);
        found.unwrap_or_else(|| path.to_path_buf())
    })
}

/// The result `path` names: a PDF in a folder of its own under one of `roots`, as the old app makes them.
/// The file can be gone already.
fn result(path: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    let path = real_of_result(path)?;
    let inside = |root: &Path| {
        let folder = path.strip_prefix(root).ok().and_then(Path::parent);
        folder.and_then(Path::to_str).is_some_and(is_uuid)
    };
    let found = roots.iter().any(|root| inside(&real(root)));
    found.then_some(path)
}

/// `real` of a path that is spelled like one of a result. No other file is asked for, because its drive
/// may never answer.
fn real_of_result(path: &Path) -> Option<PathBuf> {
    let folder = path.parent().and_then(Path::file_name);
    if !path.extension()?.eq_ignore_ascii_case("pdf")
        || !folder.and_then(|name| name.to_str()).is_some_and(is_uuid)
    {
        return None;
    }
    let path = path.to_owned();
    let asked = path.clone();
    reach::work(&[path], move || real(&asked))
}

/// The result an entry names. A journal is only a file, so no other path is opened for it.
fn output(entry: &Value, root: &Path) -> Option<PathBuf> {
    if entry["version"] != 1 {
        return None;
    }
    let path = Path::new(entry["outputPdfPath"].as_str()?);
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    result(path, &[root.to_path_buf()])
}

fn save(journal: &Path, entries: &[Value]) -> io::Result<()> {
    if entries.is_empty() {
        return fsio::remove(journal);
    }
    fsio::write_atomic(journal, &serde_json::to_vec(entries)?)
}

fn manifest_of(store: &Store, id: &str) -> Option<Manifest> {
    meanwhile::read_manifest(&store.root().join(DOCUMENTS_DIR).join(id)).ok()
}

fn stays(what: &str, error: &dyn std::fmt::Display) {
    stderr_line!("evb-viewer-next: {what} stays for the next start: {error}");
}

/// The results a tab shows that could not be brought in, for example on a full disk. The claim keeps them
/// unsaved in the folder of the old app, so each checkpoint names them again and the next start tries again.
#[derive(Default)]
pub struct Waiting {
    /// Each result, with the document that holds it where only the checkpoint could not be written.
    pub results: BTreeMap<PathBuf, Option<String>>,
    /// The copies of the store that still name the result as the file they save to. The store itself sees
    /// no change in one, though it can hold the only bytes.
    pub copies: BTreeSet<String>,
    /// Documents without the bytes of the result their tab shows.
    pub broken: BTreeSet<String>,
}

impl Waiting {
    /// Whether the document `id` holds work that nothing else holds. This alone decides what a start keeps.
    pub fn unsaved(&self, root: &Path, id: &str) -> bool {
        self.copies.contains(id) || holds_unsaved_work(root, id)
    }

    /// The key in `results` of the file a tab names.
    pub fn result(&self, source: Option<&str>) -> Option<PathBuf> {
        let path = real_of_result(Path::new(source?))?;
        self.results.contains_key(&path).then_some(path)
    }
}

#[derive(Default)]
pub struct Brought {
    /// What settling an interrupted Save kept.
    pub kept: Vec<KeptOriginal>,
    pub waiting: Waiting,
}

/// Runs before the claim, which then restores each result as any other unsaved document.
pub fn bring_in(profile: &Path, checkpoints: &Checkpoints) -> Brought {
    bring_in_from(
        profile,
        // Where the old app wrote its results before they had a place in the profile.
        &std::env::temp_dir().join("evb-viewer"),
        checkpoints,
    )
}

pub(crate) fn bring_in_from(profile: &Path, temp: &Path, checkpoints: &Checkpoints) -> Brought {
    let mut takeover = Takeover {
        store: &checkpoints.store,
        roots: [profile, temp].map(|base| base.join("scan-cleanup").join("output")),
        copies: BTreeMap::new(),
        brought: BTreeSet::new(),
        done: Brought::default(),
    };
    takeover.run(checkpoints);
    takeover.done
}

/// What a document of the store is to a result.
#[derive(PartialEq)]
enum Held {
    /// It has no destination, and its own bytes were read and are the result's.
    Taken,
    /// It still has a destination.
    Placed,
    /// It cannot be opened, or its bytes are missing or not the result's.
    Broken,
}

struct Takeover<'a> {
    store: &'a Store,
    roots: [PathBuf; 2],
    /// The copies the old app opened of a result, and that open.
    copies: BTreeMap<PathBuf, Vec<String>>,
    /// The results whose bytes a document of the store was seen to hold. Only for these does the record of
    /// the old app go.
    brought: BTreeSet<PathBuf>,
    done: Brought,
}

impl Takeover<'_> {
    fn run(&mut self, checkpoints: &Checkpoints) {
        for id in fsio::list(&self.store.root().join(DOCUMENTS_DIR)).unwrap_or_default() {
            let destination = manifest_of(self.store, &id).and_then(|found| found.destination);
            if let Some(path) = destination.and_then(|path| result(Path::new(&path), &self.roots))
                && self.held(&id, &path) == Held::Placed
            {
                self.copies.entry(path).or_default().push(id);
            }
        }
        for (window, stored) in checkpoints.read_all().unwrap_or_default() {
            let Ok(Some(stored)) = stored else { continue };
            if let Err(error) = self.name_results(&window, stored, checkpoints) {
                stays("a tab with a scan cleanup result", &error);
            }
        }
        // The checkpoints name their directories now: only then may a copy forget which file it was of.
        for (path, ids) in self.copies.clone() {
            for id in ids {
                // A tab whose checkpoint could not be written finds its copy only by the file.
                if !self.done.waiting.results.contains_key(&path) {
                    match self.leave(&id, &path) {
                        Ok(true) => {
                            self.brought.insert(path.clone());
                        }
                        Ok(false) => {}
                        Err(error) => stays("an open scan cleanup result", &error),
                    }
                }
                let Some(copy) = manifest_of(self.store, &id) else {
                    continue;
                };
                let place = copy.destination.as_deref().map(Path::new);
                if place.is_some_and(|place| result(place, &self.roots).is_some()) {
                    self.wait(&path, None);
                    // Without the old file, an open that kept no bytes and no edits holds nothing.
                    if copy.current.is_some()
                        || copy.is_dirty()
                        || path.is_file()
                        || holds_unsaved_work(self.store.root(), &id)
                    {
                        self.done.waiting.copies.insert(id);
                    }
                }
            }
        }
        if let Err(error) = self.take_journal() {
            stderr_line!("evb-viewer-next: finished scan cleanup results cannot be read: {error}");
        }
    }

    fn open(&self, id: &str) -> Result<DocumentDirectory, StoreError> {
        let name = id.to_owned();
        self.store
            .on_drive(id, move |store| DocumentDirectory::open(store, &name))
            .unwrap_or_else(|| Err(StoreError::Io(std::io::ErrorKind::TimedOut.into())))
    }

    /// Without the old file there is nothing to wait for.
    fn wait(&mut self, path: &Path, holder: Option<String>) {
        if path.is_file() {
            let results = &mut self.done.waiting.results;
            let known = results.entry(path.to_path_buf()).or_default();
            *known = known.take().or(holder);
        }
    }

    fn held(&mut self, id: &str, path: &Path) -> Held {
        let Ok(mut document) = self.open(id) else {
            return Held::Broken;
        };
        self.done.kept.extend(document.take_kept_originals());
        if document.state().damaged {
            Held::Broken
        } else if document.snapshot().destination.is_some() {
            Held::Placed
        } else if document.holds_bytes_of(path).unwrap_or_default() {
            Held::Taken
        } else {
            Held::Broken
        }
    }

    /// Whether the copy `id` holds the result's bytes on its own now.
    fn leave(&mut self, id: &str, path: &Path) -> Result<bool, StoreError> {
        let mut document = self.open(id)?;
        self.done.kept.extend(document.take_kept_originals());
        // Settling a Save As can have given the document a place of its own.
        let place = document.snapshot().destination.clone();
        if place.is_some_and(|place| result(Path::new(&place), &self.roots).is_some()) {
            document.leave_destination()?;
        }
        Ok(document.holds_bytes_of(path)?)
    }

    /// The directory of a document made of the result at `path`. Its name comes from the result's folder,
    /// so a start that ended before it recorded the document finds it again. One whose bytes are not
    /// the result's stays as it is, and the document is made anew under the next name.
    fn create(&mut self, path: &Path) -> Result<String, StoreError> {
        let text = |part: Option<&std::ffi::OsStr>| {
            part.unwrap_or_default().to_string_lossy().into_owned()
        };
        let file = text(path.file_name());
        let first = format!(
            "scan-cleanup-{}",
            text(path.parent().and_then(Path::file_name))
        );
        let documents = self.store.root().join(DOCUMENTS_DIR);
        let mut id = first.clone();
        for next in 2.. {
            if !documents.join(&id).exists() {
                break;
            }
            if self.held(&id, path) == Held::Taken {
                return Ok(id);
            }
            id = format!("{first}-{next}");
        }
        // It starts as a copy the old app opened of the file, so a start that ends anywhere in between
        // leaves what the next one takes over in the same way.
        let made = DocumentDirectory::create(
            self.store,
            Name::File(&file),
            Some(id.clone()),
            Init::Destination(path),
        )
        .and_then(|mut document| document.leave_destination());
        if let Err(error) = made {
            if holds_unsaved_work(self.store.root(), &id) {
                // Its bytes are here already, and the old file can be gone by the next start. From now on it is
                // like a copy the old app had open.
                self.copies.entry(path.to_path_buf()).or_default().push(id);
            } else if path.is_file() {
                let _ = DocumentDirectory::remove_leftover(self.store, &id);
            }
            return Err(error);
        }
        if self.held(&id, path) == Held::Taken {
            Ok(id)
        } else {
            Err(StoreError::Invalid(
                "its copy does not hold the same bytes".into(),
            ))
        }
    }

    /// The document that shows the result at `path`. The views of one result are tabs of one document:
    /// another window's come here by its name.
    fn directory(&mut self, path: &Path) -> Result<String, StoreError> {
        if let Some(id) = self.copies.get(path).and_then(|ids| ids.first()) {
            // It counts once it has left its destination.
            return Ok(id.clone());
        }
        match self.create(path) {
            Ok(id) => {
                self.brought.insert(path.to_path_buf());
                Ok(id)
            }
            Err(error) => {
                let kept = self.copies.get(path).and_then(|ids| ids.first());
                kept.cloned().ok_or(error)
            }
        }
    }

    /// Gives every tab that shows a result without a sound copy of its own a document of the store. After a
    /// normal quit the old app leaves only tabs without one.
    fn name_results(
        &mut self,
        window: &str,
        mut stored: Stored,
        checkpoints: &Checkpoints,
    ) -> io::Result<()> {
        let mut given = BTreeMap::new();
        for tab in &stored.workspace.tabs {
            let Some(path) = self.named(&tab.source_ref) else {
                continue;
            };
            let own = stored.directories.get(&tab.tab_id).filter(|id| {
                manifest::is_in(&self.store.root().join(DOCUMENTS_DIR).join(id)).unwrap_or(true)
            });
            if let Some(id) = own {
                let held = self.held(id, &path);
                if held == Held::Taken {
                    self.brought.insert(path.clone());
                }
                // Without the old file a broken copy is all there is.
                if held != Held::Broken || !path.is_file() {
                    continue;
                }
                self.done.waiting.broken.insert(id.clone());
            }
            match self.directory(&path) {
                Ok(id) => {
                    stored.directories.insert(tab.tab_id.clone(), id.clone());
                    given.insert(path, id);
                }
                Err(error) => {
                    self.wait(&path, None);
                    stays("a scan cleanup result", &error);
                }
            }
        }
        if let Some(entries) = &mut stored.workspace.not_reopened {
            // Its document comes back in a tab of its own.
            entries.retain(|entry| {
                let Some(path) = self.named(&entry.source_ref) else {
                    return true;
                };
                match self.directory(&path) {
                    Ok(id) => {
                        given.insert(path, id);
                        false
                    }
                    Err(error) => {
                        self.wait(&path, None);
                        stays("a scan cleanup result", &error);
                        true
                    }
                }
            });
        }
        if given.is_empty() {
            return Ok(());
        }
        checkpoints.write(window, &stored).inspect_err(|_| {
            for (path, id) in given {
                self.wait(&path, Some(id));
            }
        })
    }

    fn named(&self, source: &Option<String>) -> Option<PathBuf> {
        result(Path::new(source.as_ref()?), &self.roots)
    }

    /// An entry goes only once a document of the store was seen to hold its bytes.
    fn take_journal(&mut self) -> io::Result<()> {
        let root = self.roots[0].clone();
        let journal = root.join(JOURNAL);
        let Some(bytes) = crate::store::replace::read_recovered(&journal, || fs::read(&journal))?
        else {
            return Ok(());
        };
        let mut entries: Vec<Value> = crate::bounded_json::from_slice(&bytes)?;
        let mut index = 0;
        while index < entries.len() {
            let Some(path) = output(&entries[index], &root) else {
                index += 1;
                continue;
            };
            // An open copy that could not be taken over yet stands for it.
            if !self.brought.contains(&path) && self.copies.contains_key(&path) {
                index += 1;
                continue;
            }
            if !self.brought.contains(&path)
                && let Err(error) = self.create(&path)
            {
                stays("a finished scan cleanup result", &error);
                index += 1;
                continue;
            }
            entries.remove(index);
            save(&journal, &entries)?;
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// A finished result named `name`, with the journal entry the old app writes for it.
    pub(crate) fn finished(profile: &Path, uuid: &str, name: &str, bytes: &[u8]) -> Value {
        let path = profile.join("scan-cleanup/output").join(uuid).join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        serde_json::json!({"version": 1, "outputPdfPath": path, "completedAtMs": 1})
    }

    pub(crate) fn journal(profile: &Path) -> PathBuf {
        // Spelled as the app spells it: a replacement record names exactly this path, on Windows with a backslash.
        let output = profile.join("scan-cleanup").join("output");
        output.join(JOURNAL)
    }
}

#[cfg(test)]
mod tests {
    use super::{testing::*, *};
    use serde_json::json;

    const ID: &str = "0b7c2d1e-1111-4222-8333-444455556666";

    fn documents(store: &Store) -> usize {
        fsio::list(&store.root().join("documents")).unwrap().len()
    }

    #[test]
    fn each_result_comes_in_once_and_what_does_not_belong_stays() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("store")).unwrap();
        let checkpoints = Checkpoints::new(store.clone());
        let profile = dir.path().join("profile");
        let bytes = crate::whiteboard::build_blank_pdf(1);
        let good = finished(&profile, ID, "Book-clean.pdf", &bytes);
        let outside = dir.path().join("private.pdf");
        fs::write(&outside, &bytes).unwrap();
        let others = [
            json!({"version": 1, "outputPdfPath": outside, "completedAtMs": 1}),
            json!({"version": 2, "outputPdfPath": good["outputPdfPath"], "completedAtMs": 1}),
            finished(&profile, "not-a-uuid", "Book.pdf", &bytes),
            finished(&profile, ID, "Book.txt", &bytes),
            json!({"version": 1, "outputPdfPath": profile.join("gone.pdf"), "completedAtMs": 1}),
        ];
        let mut entries = others.to_vec();
        entries.insert(1, good.clone());
        fs::write(journal(&profile), json!(entries).to_string()).unwrap();
        for _ in 0..2 {
            bring_in(&profile, &checkpoints);
            assert_eq!(documents(&store), 1);
            let left: Value =
                serde_json::from_slice(&fs::read(journal(&profile)).unwrap()).unwrap();
            assert_eq!(left, json!(others));
        }
        assert!(Path::new(good["outputPdfPath"].as_str().unwrap()).exists());
        fs::write(journal(&profile), json!([good]).to_string()).unwrap();
        bring_in(&profile, &checkpoints);
        // The same result named again, as after a start that ended early, is the same document.
        assert_eq!(documents(&store), 1);
        assert!(!journal(&profile).exists());
    }

    /// The drive of an ordinary file is not asked, so a dead one costs the start nothing here.
    #[test]
    fn no_other_file_is_asked_for() {
        use crate::store::reach::{self, drills};
        let dir = tempfile::tempdir().unwrap();
        let roots = [dir.path().join("scan-cleanup/output")];
        let share = dir.path().join("share");
        let plain = share.join("report.pdf");
        let alike = share.join(ID).join("report.pdf");
        let drives = [&plain, &alike].map(|file| drills::Dead::new(file));
        assert_eq!(result(&plain, &roots), None);
        assert!(!reach::is_known_silent(&plain));
        // One that is spelled like a result is asked for, and not for long.
        assert_eq!(result(&alike, &roots), None);
        assert!(reach::is_known_silent(&alike));
        let waiting = Waiting::default();
        assert_eq!(waiting.result(plain.to_str()), None);
        assert!(!reach::is_known_silent(&plain));
        drop(drives);
        drills::next_start(&alike);
    }

    #[test]
    fn a_damaged_journal_is_not_touched() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("store")).unwrap();
        let checkpoints = Checkpoints::new(store.clone());
        bring_in(dir.path(), &checkpoints);
        finished(dir.path(), ID, "Book.pdf", b"%PDF-1.4\n");
        fs::write(journal(dir.path()), b"[{").unwrap();
        bring_in(dir.path(), &checkpoints);
        assert_eq!(fs::read(journal(dir.path())).unwrap(), b"[{");
        assert_eq!(documents(&store), 0);
    }

    #[test]
    fn cut_01637_replace_recovers_completed_outputs_and_refuses_unsettleable_journal() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("store")).unwrap();
        let checkpoints = Checkpoints::new(store.clone());
        let profile = dir.path().join("profile");
        let bytes = crate::whiteboard::build_blank_pdf(1);
        let good = finished(&profile, ID, "Book-clean.pdf", &bytes);
        let file = journal(&profile);
        let old = json!([good]).to_string();
        let (backup, replace_journal) =
            crate::store::replace::write_cut_01637_replace(&file, old.as_bytes(), b"[]");
        assert!(!file.exists());
        bring_in(&profile, &checkpoints);
        assert_eq!(documents(&store), 1);
        assert!(!replace_journal.exists());
        assert!(!backup.exists());

        // Unsettleable replacement journal leaves everything untouched.
        let blocked = dir.path().join("blocked");
        let blocked_store = Store::open(&dir.path().join("blocked-store")).unwrap();
        let blocked_checkpoints = Checkpoints::new(blocked_store.clone());
        let good2 = finished(&blocked, ID, "Book2-clean.pdf", &bytes);
        let blocked_file = journal(&blocked);
        let (backup, replace_journal) = crate::store::replace::write_cut_01637_replace(
            &blocked_file,
            json!([good2]).to_string().as_bytes(),
            b"[]",
        );
        fs::remove_file(&backup).unwrap();
        let before = fs::read(&replace_journal).unwrap();
        bring_in(&blocked, &blocked_checkpoints);
        assert_eq!(documents(&blocked_store), 0);
        assert!(!blocked_file.exists());
        assert_eq!(fs::read(&replace_journal).unwrap(), before);
    }
}
