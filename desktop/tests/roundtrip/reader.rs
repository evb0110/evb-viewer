//! Inspect unmodified bytes first. Only the recover pass may open a document for writing.
use super::{Sandbox, json_file, work};
use crate::store::{
    directory::DocumentDirectory,
    fsio,
    manifest::{self, DOCUMENTS_DIR, MANIFEST_NAME, Revision},
};
use crate::workspace::checkpoint::{Checkpoints, WORKSPACES_DIR};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;

fn digest(bytes: &[u8]) -> String {
    crate::store::witness::hex(&Sha256::digest(bytes))
}

fn prefix(dir: &Path, revision: &Revision) -> String {
    let bytes = fs::read(dir.join(&revision.file)).unwrap();
    digest(&bytes[..usize::try_from(revision.length).unwrap()])
}

/// What a pass does with a document, as `readerModeSchema` in `contract.ts` describes it.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Mode {
    Inspect,
    Recover,
    Claim,
    Cancel,
}

/// `encrypted`: its tab says the file has a password, as a document the released app decrypted does.
fn document(sandbox: &Sandbox, id: &str, encrypted: bool, mode: Mode) -> Value {
    assert!(manifest::is_store_id(id));
    let dir = sandbox.store.root().join(DOCUMENTS_DIR).join(id);
    let raw = manifest::decode_bytes(&fs::read(dir.join(MANIFEST_NAME)).unwrap()).unwrap();
    // Recovery can settle an earlier save even when the current destination differs.
    sandbox.path(raw.destination.as_deref().unwrap());
    for record in raw
        .pending_publish
        .iter()
        .chain(raw.unsettled.iter().flatten())
    {
        sandbox.path(&record.destination);
        if let Some(temp) = &record.temp {
            sandbox.path(temp);
        }
    }
    let doc = (mode != Mode::Inspect).then(|| DocumentDirectory::open(&sandbox.store, id).unwrap());
    let manifest = doc
        .as_ref()
        .map(DocumentDirectory::snapshot)
        .unwrap_or(&raw);
    let destination = manifest.destination.as_deref().unwrap();
    let relative = sandbox.path(destination);
    // Until a document has bytes of its own, its file is revision 1.
    let revision = manifest.current.as_ref().map_or(1, |current| current.id);
    let saved = match fs::read(destination) {
        Ok(bytes) => Some(digest(&bytes)),
        Err(error) if fsio::is_missing(&error) => None,
        Err(error) => panic!("the destination cannot be read: {error}"),
    };
    let committed = match &manifest.current {
        Some(current) => Some(prefix(&dir, current)),
        None => saved.clone(),
    };
    let state = doc.as_ref().map(DocumentDirectory::state);
    if let Some(open) = &doc {
        assert!(!state.as_ref().unwrap().damaged);
        if let Some(current) = &manifest.current {
            let bytes = open.read(0, current.length).unwrap();
            assert_eq!(Some(digest(&bytes)), committed);
        }
    }
    let drafts = manifest.drafts.as_ref().map(|name| {
        let data = match &doc {
            Some(doc) => doc.drafts().unwrap().unwrap(),
            None => json_file(&dir.join(name)),
        };
        let draft = &data["annotationRecovery"];
        assert_eq!(draft["workingByteRevision"], revision.to_string());
        if draft["workingCopyRef"].is_null() {
            assert_eq!(draft["documentInstanceId"], id);
        } else {
            assert_eq!(draft["workingCopyRef"], json!(dir.join("document.pdf")));
        }
        let mut payload = draft["payload"].clone();
        assert!(payload.is_object());
        payload.sort_all_objects();
        digest(&serde_json::to_vec(&payload).unwrap())
    });
    let history = manifest
        .history
        .iter()
        .filter_map(|item| item.as_file())
        .map(|revision| json!({"id":revision.id, "digest":prefix(&dir, revision)}))
        .collect::<Vec<_>>();
    let mut observed = json!({
        "id":id, "destination":relative, "destinationDigest":saved,
        "current":committed, "revision":revision, "history":history, "drafts":drafts, "work":null,
        "dirty":state.map_or_else(|| manifest.is_dirty(), |state| state.dirty),
        "pendingPublish":manifest.pending_publish.is_some(),
        "unsettled":manifest.unsettled.as_ref().map_or(0, Vec::len),
        "protected":manifest.opened_decrypted() || encrypted,
    });
    if let Some(doc) = doc.filter(work::recorded) {
        observed["work"] = work::replay(sandbox, doc, mode);
    }
    observed
}

// Until the workspace owner is wired in, check the fixture's versioned envelope and
// references independently. This does not claim startup collection or UI restoration.
pub(super) fn observe(sandbox: &Sandbox, name: &str) -> Value {
    let mode = match name {
        "inspect" => Mode::Inspect,
        "recover" => Mode::Recover,
        "claim" => Mode::Claim,
        "cancel" => Mode::Cancel,
        _ => panic!("unknown reader mode"),
    };
    let user = &sandbox.user;
    let settings_path = user.join("settings.json");
    let present = settings_path.try_exists().unwrap();
    let settings = if present {
        let settings = json_file(&settings_path);
        assert_eq!(settings["version"], 2);
        settings
    } else {
        Value::Null
    };
    let recent_path = user.join("recentFiles.json");
    let mut recent = Vec::new();
    if recent_path.try_exists().unwrap() {
        let data = json_file(&recent_path);
        assert_eq!(data["version"], 1);
        for entry in data["files"].as_array().unwrap() {
            recent.push(sandbox.path(entry["originalPath"].as_str().unwrap()));
        }
    }
    let workspaces = sandbox.store.root().join(WORKSPACES_DIR);
    let checkpoints = Checkpoints::new(sandbox.store.clone());
    let mut names = Vec::new();
    let mut encrypted = Vec::new();
    let mut unreadable = 0;
    for (window, found) in checkpoints.read_all().unwrap() {
        let Ok(stored) = found else {
            unreadable += 1;
            continue;
        };
        if let Some(stored) = stored {
            for tab in &stored.workspace.tabs {
                if tab.was_encrypted == Some(true) {
                    encrypted.push(stored.directories[&tab.tab_id].clone());
                }
            }
        }
        let checkpoint = json_file(&workspaces.join(format!("{window}.json")));
        assert_eq!(checkpoint["version"], 1);
        for tab in checkpoint["tabs"].as_object().unwrap().values() {
            names.push(tab["directory"].as_str().unwrap().to_owned());
        }
    }
    names.sort();
    let stored = || {
        let mut ids = fsio::list(&sandbox.store.root().join(DOCUMENTS_DIR)).unwrap();
        ids.sort();
        ids
    };
    let found = stored().len();
    // The cleanup of a start must keep the work of a window whose record it cannot read.
    if mode != Mode::Inspect && unreadable > 0 {
        checkpoints.remove_leftovers();
    }
    let ids = stored();
    let (references, dangling): (Vec<_>, Vec<_>) =
        names.into_iter().partition(|id| ids.contains(id));
    assert_eq!(references, ids, "unclaimed or missing document");
    let documents = ids
        .iter()
        .map(|id| document(sandbox, id, encrypted.contains(id), mode))
        .collect::<Vec<_>>();
    json!({
        "version":1, "reader":"native", "mode":name, "documents":documents,
        "checkpoints":references, "removedDocuments":found - ids.len(),
        "strays":{"unreadable":unreadable, "dangling":dangling.len()}, "recentFiles":recent,
        "settings":{
            "present":present, "author":settings["authorName"] == "Round Trip",
            "nightly":settings["updateChannel"] == "nightly", "recovery":null,
            "extension":settings["nativeRoundTripPreference"] == json!({"version":1, "enabled":true}),
        },
    })
}
