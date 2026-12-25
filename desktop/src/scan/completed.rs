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
        DocumentDirectory, Store, StoreError, fsio,
        kept_notices::KeptOriginal,
        manifest::{self, DOCUMENTS_DIR, MANIFEST_NAME, Manifest},
    },
    workspace::checkpoint::{Checkpoints, Stored},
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

/// The result `path` names: a PDF in a folder of its own under one of `roots`, as the old app makes them.
/// The file can be gone already.
fn result(path: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let pdf = path.extension()?.eq_ignore_ascii_case("pdf");
    let inside = |root: &Path| {
        let folder = path.strip_prefix(root).ok().and_then(Path::parent);
        folder.and_then(Path::to_str).is_some_and(is_uuid)
    };
    let found = roots
        .iter()
        .any(|root| inside(root) || root.canonicalize().is_ok_and(|root| inside(&root)));
    (pdf && found).then_some(path)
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
    let path = store
        .root()
        .join(DOCUMENTS_DIR)
        .join(id)
        .join(MANIFEST_NAME);
    manifest::decode_bytes(&fs::read(path).ok()?).ok()
}

/// The directory of a new document of the result at `path`. Its name comes from the result's folder, so
/// a start that ended before it recorded the document finds it again.
fn create(store: &Store, path: &Path) -> Result<String, StoreError> {
    let text = |part: Option<&std::ffi::OsStr>| part.unwrap_or_default().to_string_lossy();
    let file = text(path.file_name());
    let id = format!(
        "scan-cleanup-{}",
        text(path.parent().and_then(Path::file_name))
    );
    let id = if !store.root().join(DOCUMENTS_DIR).join(&id).exists() {
        Some(id)
    } else if manifest_of(store, &id)
        .is_some_and(|found| found.destination.is_none() && found.name.as_deref() == Some(&*file))
    {
        return Ok(id);
    } else {
        None
    };
    DocumentDirectory::generated(store, &file, id, path).map(|made| made.id().to_owned())
}

fn stays(what: &str, error: &dyn std::fmt::Display) {
    stderr_line!("evb-viewer-next: {what} stays for the next start: {error}");
}

/// Runs before the claim, which then restores each result as any other unsaved document. Whatever cannot
/// be brought in stays for the next start. Returns what settling an interrupted Save kept.
pub fn bring_in(profile: &Path, checkpoints: &Checkpoints) -> Vec<KeptOriginal> {
    bring_in_from(
        profile,
        // Where the old app wrote its results before they had a place in the profile.
        &std::env::temp_dir().join("evb-viewer"),
        checkpoints,
    )
}

pub(crate) fn bring_in_from(
    profile: &Path,
    temp: &Path,
    checkpoints: &Checkpoints,
) -> Vec<KeptOriginal> {
    let roots = [profile, temp].map(|base| base.join("scan-cleanup").join("output"));
    let store = &checkpoints.store;
    // The copies the old app opened of a result.
    let mut copies = BTreeMap::<PathBuf, Vec<String>>::new();
    for id in fsio::list(&store.root().join(DOCUMENTS_DIR)).unwrap_or_default() {
        let destination = manifest_of(store, &id).and_then(|manifest| manifest.destination);
        if let Some(path) = destination.and_then(|path| result(Path::new(&path), &roots)) {
            copies.entry(path).or_default().push(id);
        }
    }
    let mut brought = BTreeSet::new();
    for (window, stored) in checkpoints.read_all().unwrap_or_default() {
        let Ok(Some(stored)) = stored else { continue };
        if let Err(error) =
            name_results(&window, stored, &roots, &copies, &mut brought, checkpoints)
        {
            stays("a tab with a scan cleanup result", &error);
        }
    }
    // The checkpoints name their directories now: only then may a copy forget which file it was of.
    let mut kept = Vec::new();
    for (path, ids) in copies {
        for id in ids {
            let left = DocumentDirectory::open(store, &id).and_then(|mut document| {
                kept.extend(document.take_kept_originals());
                // Settling a Save As can have given the document a place of its own.
                let place = document.snapshot().destination.clone();
                if place.is_some_and(|place| result(Path::new(&place), &roots).is_some()) {
                    document.leave_destination()?;
                }
                Ok(())
            });
            match left {
                Ok(()) => {
                    brought.insert(path.clone());
                }
                Err(error) => stays("an open scan cleanup result", &error),
            }
        }
    }
    if let Err(error) = take_journal(&roots[0], store, &brought) {
        stderr_line!("evb-viewer-next: finished scan cleanup results cannot be read: {error}");
    }
    kept
}

/// Gives every tab that shows a result without a copy of its own a document of the store. After a normal
/// quit the old app leaves only such tabs. `brought` gains the results that some tab shows as a document.
fn name_results(
    window: &str,
    mut stored: Stored,
    roots: &[PathBuf],
    copies: &BTreeMap<PathBuf, Vec<String>>,
    brought: &mut BTreeSet<PathBuf>,
    checkpoints: &Checkpoints,
) -> io::Result<()> {
    let store = &checkpoints.store;
    let named = |source: &Option<String>| result(Path::new(source.as_ref()?), roots);
    // The views of one result are tabs of one document: another window's come here by its name.
    let directory = |path: &Path| match copies.get(path).and_then(|ids| ids.first()) {
        Some(id) => Ok(id.clone()),
        None => create(store, path),
    };
    let mut changed = false;
    for tab in &stored.workspace.tabs {
        let Some(path) = named(&tab.source_ref) else {
            continue;
        };
        let has_copy = stored.directories.get(&tab.tab_id).is_some_and(|id| {
            store
                .root()
                .join(DOCUMENTS_DIR)
                .join(id)
                .join(MANIFEST_NAME)
                .exists()
        });
        if !has_copy {
            match directory(&path) {
                Ok(id) => {
                    stored.directories.insert(tab.tab_id.clone(), id);
                    changed = true;
                }
                Err(error) => {
                    stays("a scan cleanup result", &error);
                    continue;
                }
            }
        }
        // A copy that still has its destination counts once it has left it.
        if !copies.contains_key(&path) {
            brought.insert(path);
        }
    }
    if let Some(entries) = &mut stored.workspace.not_reopened {
        // Its document comes back in a tab of its own.
        entries.retain(|entry| {
            let Some(path) = named(&entry.source_ref) else {
                return true;
            };
            let made = directory(&path);
            changed |= made.is_ok();
            made.inspect_err(|error| stays("a scan cleanup result", error))
                .is_err()
        });
    }
    if changed {
        checkpoints.write(window, &stored)?;
    }
    Ok(())
}

/// An entry goes only once the store holds its document. `brought`: results that came in another way.
fn take_journal(root: &Path, store: &Store, brought: &BTreeSet<PathBuf>) -> io::Result<()> {
    let journal = root.join(JOURNAL);
    let mut entries: Vec<Value> = match fs::read(&journal) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(error) if fsio::is_missing(&error) => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut index = 0;
    while index < entries.len() {
        let Some(path) = output(&entries[index], root) else {
            index += 1;
            continue;
        };
        if !brought.contains(&path)
            && let Err(error) = create(store, &path)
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
        profile.join("scan-cleanup/output").join(JOURNAL)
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
}
