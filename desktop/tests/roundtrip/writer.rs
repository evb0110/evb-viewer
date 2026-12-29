//! Drive the same edits as legacyWriter.ts. The parent supplies the bytes and
//! terminates this process at a real transaction boundary, before cleanup.
use super::{Sandbox, emit, work};
use crate::store::{
    StoreError,
    directory::{
        Change, DocumentDirectory, DraftGuard, DraftResult, DraftsAfter, Init, Mutation,
        MutationResult, Name, RestoreResult, SaveOptions, SaveResult, Source,
    },
    drill::{self, testing as hooks},
    manifest::DOCUMENTS_DIR,
    publication, replace,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Inputs {
    original: String,
    edited: String,
    edited_again: String,
    append_a: String,
    append_b: String,
    partial_tail: String,
    draft: Value,
    saved: Value,
    records: Map<String, Value>,
    read: work::Parts,
    work: Option<work::Work>,
}

fn crash(name: &str) -> ! {
    emit(json!({"writer":"native", "scenario":name, "end":"crash"}));
    std::thread::sleep(Duration::from_secs(35));
    std::process::exit(1)
}

fn interrupt(name: &str, point: &str) {
    let name = name.to_owned();
    hooks::on(point, move || crash(&name));
}

fn edit(doc: &mut DocumentDirectory, change: Change<'_>) -> u64 {
    let expected = doc.snapshot().current.as_ref().map(|revision| revision.id);
    let MutationResult::Committed(revision) = doc.mutate(expected, Mutation::new(change)).unwrap()
    else {
        panic!("mutation refused");
    };
    revision.id
}

pub(super) fn rewrite(doc: &mut DocumentDirectory, bytes: &str) -> u64 {
    edit(
        doc,
        Change::Rewrite {
            source: Source::Bytes(bytes.as_bytes()),
            imported: false,
            open_only: false,
            destination: None,
        },
    )
}

fn save(doc: &mut DocumentDirectory, save_as: Option<&Path>) {
    let expected = doc.snapshot().current.as_ref().unwrap().id;
    let result = doc
        .save(SaveOptions {
            expected: Some(expected),
            save_as,
            ..Default::default()
        })
        .unwrap();
    assert!(
        matches!(
            result,
            SaveResult::Saved {
                acknowledgment_error: None,
                kept_original: None,
                pending_publish: None,
                ..
            }
        ),
        "save refused or left pending"
    );
}

/// Records the draft on the current bytes, as revision 1 while the document has none of its own.
fn draft(doc: &mut DocumentDirectory, payload: Value) -> Result<(), StoreError> {
    let revision = doc.snapshot().current.as_ref().map(|current| current.id);
    let drafts = json!({"annotationRecovery":{
        "artifactId":"draft-1", "documentInstanceId":"instance-1",
        "workingCopyRef":doc.path("document.pdf"),
        "workingByteRevision":revision.unwrap_or(1).to_string(),
        "annotationMutationGeneration":4, "payload":payload
    }});
    let result = doc.set_drafts(revision, Some(drafts), DraftGuard::default())?;
    assert!(matches!(result, DraftResult::Stored(_)));
    Ok(())
}

/// A plain Save that must not claim the file holds the changes.
fn refused_save(doc: &mut DocumentDirectory) {
    let expected = doc.snapshot().current.as_ref().map(|current| current.id);
    let result = doc.save(SaveOptions {
        expected,
        ..Default::default()
    });
    assert!(!matches!(result, Ok(SaveResult::Saved { .. })));
}

/// Every manifest, draft and record needs room for its new file before it replaces the old one.
fn full_disk(doc: &mut DocumentDirectory, bytes: &str) {
    hooks::on("manifest-temp-written", || {
        Err(io::ErrorKind::StorageFull.into())
    });
    let expected = doc.snapshot().current.as_ref().map(|current| current.id);
    let change = Change::Rewrite {
        source: Source::Bytes(bytes.as_bytes()),
        imported: false,
        open_only: false,
        destination: None,
    };
    assert!(doc.mutate(expected, Mutation::new(change)).is_err());
    assert!(draft(doc, json!({"entities":[]})).is_err());
    refused_save(doc);
}

fn earlier(doc: &mut DocumentDirectory, original: &Path, later: &Path) {
    // Interrupt after the store recorded the staging witness. Park the stage
    // during ordinary error cleanup, then put it back under its recorded name.
    let directory = original.parent().unwrap().to_path_buf();
    let parked = directory.join("parked");
    let keep = parked.clone();
    hooks::on("s3-staged", move || {
        let stage = fs::read_dir(&directory)?
            .filter_map(Result::ok)
            .find(|file| replace::is_sibling_temp_name(&file.file_name().to_string_lossy()))
            .unwrap();
        fs::rename(stage.path(), &keep)?;
        Err(io::Error::other(drill::Forced))
    });
    let expected = doc.snapshot().current.as_ref().unwrap().id;
    assert!(
        doc.save(SaveOptions {
            expected: Some(expected),
            ..Default::default()
        })
        .is_err()
    );
    hooks::clear();
    let pending = doc.snapshot().pending_publish.as_ref().unwrap();
    let temp = Path::new(pending.temp.as_ref().unwrap());
    assert_eq!(temp.parent(), original.parent());
    fs::rename(parked, temp).unwrap();
    fs::rename(original, publication::displaced_path(original)).unwrap();
    // Block settlement of the old name during Save As. Only the next process
    // can inspect that destination again and restore its displaced original.
    let journal = replace::journal_path(original);
    fs::create_dir(&journal).unwrap();
    save(doc, Some(later));
    fs::remove_dir(journal).unwrap();
    assert_eq!(doc.snapshot().unsettled.as_ref().unwrap().len(), 1);
}

fn put(path: &Path, data: Value) {
    fs::write(path, serde_json::to_vec(&data).unwrap()).unwrap();
}

/// The workspace record that names the document of one open tab.
fn name_document(sandbox: &Sandbox, id: &str) -> PathBuf {
    let workspaces = sandbox.store.root().join("workspaces");
    fs::create_dir_all(&workspaces).unwrap();
    let checkpoint = workspaces.join("webcontents-7.json");
    put(
        &checkpoint,
        json!({"version":1, "tabs":{(id):{"directory":id, "view":null}}, "layout":null}),
    );
    checkpoint
}

fn recent(sandbox: &Sandbox, paths: &[&Path]) {
    let files = paths
        .iter()
        .enumerate()
        .map(|(index, path)| {
            json!({"originalPath":path, "backend":"electron", "fileName":"report.pdf",
            "timestamp":10 - index, "fileSize":fs::metadata(path).unwrap().len()})
        })
        .collect::<Vec<_>>();
    put(
        &sandbox.user.join("recentFiles.json"),
        json!({"version":1, "files":files}),
    );
}

pub(super) fn write(sandbox: &Sandbox, name: &str) {
    let inputs: Inputs = serde_json::from_str(&std::env::var("RT_INPUTS").unwrap()).unwrap();
    let settings = sandbox.user.join("settings.json");
    if name == "newer-unknown-settings-key" {
        put(
            &settings,
            json!({"version":2, "authorName":"Round Trip", "nativeRoundTripPreference":{"version":1,"enabled":true}}),
        );
    } else {
        let original = sandbox.external.join("report.pdf");
        let later = sandbox.external.join("later/report.pdf");
        assert_eq!(fs::read(&original).unwrap(), inputs.original.as_bytes());
        if let Some(work) = &inputs.work {
            let read = work::Read::new(inputs.saved, &inputs.read);
            let (id, protected) = work::record(sandbox, &original, work, &read, &inputs.edited);
            work::show(sandbox, &id, &original, protected);
            crash(name);
        }
        let mut doc = DocumentDirectory::create(
            &sandbox.store,
            Name::File("report.pdf"),
            None,
            Init::Destination(&original),
        )
        .unwrap();
        let id = doc.id().to_owned();
        let checkpoint = name_document(sandbox, &id);
        if name == "unreachable-file-crash" {
            draft(&mut doc, inputs.draft).unwrap();
            let kept = doc.drafts().unwrap();
            assert!(kept.is_some() && doc.snapshot().current.is_none());
            let away = sandbox.root.join("away.pdf");
            fs::rename(&original, &away).unwrap();
            // A Save with work first writes it behind the bytes of the file. Without work it has
            // nothing to refuse.
            let saved = doc.save(SaveOptions {
                commit: Some(Mutation::new(Change::Append(inputs.append_a.as_bytes()))),
                ..Default::default()
            });
            assert!(!matches!(saved, Ok(SaveResult::Saved { .. })));
            assert!(!original.try_exists().unwrap());
            assert!(doc.snapshot().current.is_none());
            assert_eq!(doc.drafts().unwrap(), kept);
            fs::rename(away, &original).unwrap();
            assert_eq!(fs::read(&original).unwrap(), inputs.original.as_bytes());
            crash(name);
        }
        if matches!(name, "partial-append-crash" | "redo-prefix-crash") {
            let first = edit(&mut doc, Change::Append(inputs.append_a.as_bytes()));
            if name == "partial-append-crash" {
                interrupt(name, "s2-appended");
                edit(&mut doc, Change::Append(inputs.partial_tail.as_bytes()));
            } else {
                doc.retain(&[first]).unwrap();
                let second = edit(&mut doc, Change::Append(inputs.append_b.as_bytes()));
                doc.retain(&[first, second]).unwrap();
                assert!(matches!(
                    doc.restore(Some(second), first, DraftsAfter::Clear, None)
                        .unwrap(),
                    RestoreResult::Committed(_)
                ));
                // A new append while a longer redo revision shares the file writes
                // a separate revision file first. Stop before manifest commit so
                // recovery sees the uncommitted copy and keeps both revisions intact.
                interrupt(name, "commit");
                edit(&mut doc, Change::Append(inputs.append_b.as_bytes()));
            }
            panic!("missed append interruption");
        }
        let revision = rewrite(&mut doc, &inputs.edited);
        match name {
            "graceful-quit" => {
                save(&mut doc, None);
                assert!(!doc.state().dirty);
                recent(sandbox, &[&original]);
                put(
                    &settings,
                    json!({"version":2, "authorName":"Round Trip", "updateChannel":"nightly"}),
                );
                drop(doc);
                fs::remove_file(checkpoint).unwrap();
                fs::remove_dir_all(sandbox.store.root().join(DOCUMENTS_DIR).join(id)).unwrap();
            }
            "saved-then-crash" => {
                save(&mut doc, None);
                crash(name);
            }
            "forward-edits-crash" | "unsaved-drafts-crash" => {
                if name == "forward-edits-crash" {
                    save(&mut doc, Some(&later));
                    recent(sandbox, &[&later, &original]);
                    doc.retain(&[revision]).unwrap();
                    rewrite(&mut doc, &inputs.edited_again);
                }
                draft(&mut doc, inputs.draft).unwrap();
                crash(name);
            }
            "stale-record-crash" => {
                draft(&mut doc, inputs.draft).unwrap();
                for (window, record) in inputs.records {
                    put(&checkpoint.with_file_name(format!("{window}.json")), record);
                }
                crash(name);
            }
            "full-disk-crash" => {
                draft(&mut doc, inputs.draft).unwrap();
                full_disk(&mut doc, &inputs.edited_again);
                crash(name);
            }
            "unreachable-folder-crash" => {
                save(&mut doc, Some(&later));
                let folder = later.parent().unwrap();
                let away = sandbox.root.join("away");
                fs::rename(folder, &away).unwrap();
                rewrite(&mut doc, &inputs.edited_again);
                draft(&mut doc, inputs.draft).unwrap();
                refused_save(&mut doc);
                assert!(!folder.try_exists().unwrap());
                fs::rename(away, folder).unwrap();
                crash(name);
            }
            "earlier-unsettled-crash" => {
                earlier(&mut doc, &original, &later);
                crash(name);
            }
            "uncommitted-rewrite-crash" => {
                interrupt(name, "s2-revision-written");
                rewrite(&mut doc, &inputs.edited_again);
                panic!("missed rewrite interruption");
            }
            "publish-intent-crash" | "publish-ack-lost-crash" => {
                interrupt(
                    name,
                    if name == "publish-intent-crash" {
                        "s3-staged"
                    } else {
                        "s5-before-acknowledge"
                    },
                );
                save(&mut doc, None);
                panic!("missed publication interruption");
            }
            _ => panic!("unsupported fixture"),
        }
    }
    emit(json!({"writer":"native", "scenario":name, "end":"exit"}));
}
