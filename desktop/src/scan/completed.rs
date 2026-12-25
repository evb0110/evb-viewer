//! Scan cleanup results the old app finished and never opened: its journal
//! `<profile>/scan-cleanup/output/.evb-scan-cleanup-completed-outputs.json` (`generatedOutputs.ts`).
//! Each becomes an unsaved document of the store, which the start-up claim then restores as any other
//! work without a window. This app never writes an entry, because its results go to the store at once.
use crate::{
    pilot_edit::PilotEdit,
    store::{Store, fsio},
};
use serde_json::Value;
use std::{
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

/// The result an entry names: a PDF in a folder of its own under `root`, as the old app makes them.
/// A journal is only a file, so no other path is opened for it.
fn output(entry: &Value, root: &Path) -> Option<PathBuf> {
    if entry["version"] != 1 {
        return None;
    }
    let path = Path::new(entry["outputPdfPath"].as_str()?);
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let path = path.canonicalize().ok()?;
    let inside = path.strip_prefix(root.canonicalize().ok()?).ok()?;
    let folder = inside.parent()?.to_str()?;
    let pdf = path.extension()?.eq_ignore_ascii_case("pdf");
    (is_uuid(folder) && pdf).then_some(path)
}

fn save(journal: &Path, entries: &[Value]) -> io::Result<()> {
    if entries.is_empty() {
        return fsio::remove(journal);
    }
    fsio::write_atomic(journal, &serde_json::to_vec(entries)?)
}

/// Runs before the claim. An entry goes only once the store holds its document, so a crash in between
/// can offer one result twice and lose none. Whatever cannot be brought in stays for the next start.
pub fn bring_in(profile: &Path, store: &Store) {
    if let Err(error) = try_bring_in(profile, store) {
        stderr_line!("evb-viewer-next: finished scan cleanup results cannot be read: {error}");
    }
}

fn try_bring_in(profile: &Path, store: &Store) -> io::Result<()> {
    let root = profile.join("scan-cleanup").join("output");
    let journal = root.join(JOURNAL);
    let mut entries: Vec<Value> = match fs::read(&journal) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(error) if fsio::is_missing(&error) => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut index = 0;
    while index < entries.len() {
        let Some(path) = output(&entries[index], &root) else {
            index += 1;
            continue;
        };
        let name = PathBuf::from(path.file_name().unwrap_or_default());
        match PilotEdit::generated_in(store, name, &path) {
            Ok(_) => {
                entries.remove(index);
                save(&journal, &entries)?;
            }
            Err(error) => {
                stderr_line!(
                    "evb-viewer-next: a finished scan cleanup result stays for the next start: [{}] {}",
                    error.code,
                    error.message
                );
                index += 1;
            }
        }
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
            bring_in(&profile, &store);
            assert_eq!(documents(&store), 1);
            let left: Value =
                serde_json::from_slice(&fs::read(journal(&profile)).unwrap()).unwrap();
            assert_eq!(left, json!(others));
        }
        assert!(Path::new(good["outputPdfPath"].as_str().unwrap()).exists());
        fs::write(journal(&profile), json!([good]).to_string()).unwrap();
        bring_in(&profile, &store);
        assert_eq!(documents(&store), 2);
        assert!(!journal(&profile).exists());
    }

    #[test]
    fn a_damaged_journal_is_not_touched() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("store")).unwrap();
        bring_in(dir.path(), &store);
        finished(dir.path(), ID, "Book.pdf", b"%PDF-1.4\n");
        fs::write(journal(dir.path()), b"[{").unwrap();
        bring_in(dir.path(), &store);
        assert_eq!(fs::read(journal(dir.path())).unwrap(), b"[{");
        assert_eq!(documents(&store), 0);
    }
}
