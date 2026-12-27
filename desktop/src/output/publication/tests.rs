use super::*;
use crate::store::drill::testing;
use std::collections::BTreeMap;
#[cfg(unix)]
use std::{cell::Cell, rc::Rc};
use tempfile::TempDir;

struct Batch {
    dir: TempDir,
    store: PathBuf,
    output: PathBuf,
}
impl Batch {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let output = dir.path().join("spool");
        fs::write(&output, b"firstsecond").unwrap();
        Self { dir, store, output }
    }
    fn path(&self, name: &str) -> PathBuf {
        fsio::resolve_destination(&self.dir.path().join(name)).unwrap()
    }
    fn select(&self, name: &str) -> Destination {
        Destination::select(&self.path(name), &[&self.output], &self.store).unwrap()
    }
    fn publish(&self, check: &dyn Fn() -> io::Result<()>) -> Result<Vec<PathBuf>, Failure> {
        self.select("out.png").publish(
            &self.store,
            &self.output,
            &[
                Part {
                    suffix: "-001".into(),
                    offset: 0,
                    length: 5,
                },
                Part {
                    suffix: "-002".into(),
                    offset: 5,
                    length: 6,
                },
            ],
            check,
        )
    }
    fn prepare(&self) -> (OwnedScratch, Vec<Entry>) {
        let journal = OwnedScratch::create(&self.store.join("export-recovery")).unwrap();
        let mut files = Vec::new();
        let mut input = File::open(&self.output).unwrap();
        for (name, size) in [("one.png", 5), ("two.png", 6)] {
            fs::write(self.path(name), format!("old {name}")).unwrap();
            let mut entry = Entry::reserve(self.select(name)).unwrap();
            entry
                .stage(&mut input, size, &mut [0; 3], &|| Ok(()))
                .unwrap();
            files.push(entry);
        }
        record(journal.path(), &files).unwrap();
        (journal, files)
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        testing::clear();
    }
}

/// The originals kept while every record under `store` was settled.
fn settled(store: &Path) -> Vec<Kept> {
    let recovered = recover([store]);
    assert!(recovered.problems.is_empty(), "{:?}", recovered.problems);
    recovered
        .kept
        .into_iter()
        .chain(recovered.stopped.into_iter().flat_map(|export| export.kept))
        .collect()
}

fn fail_second() {
    let mut seen = 0;
    testing::on("export-promote", move || {
        seen += 1;
        if seen == 2 {
            return Err(io::Error::other("second promotion"));
        }
        Ok(())
    });
}

#[test]
fn a_stream_cannot_overwrite_a_later_writer_or_leave_an_incomplete_package() {
    for existing in [true, false] {
        let b = Batch::new();
        let path = b.path("book.DOCX");
        if existing {
            fs::write(&path, b"approved").unwrap();
        }
        let result = b.select("book.DOCX").write(&b.store, &|| Ok(()), |out| {
            out.write_all(b"first batch")?;
            fs::write(&path, b"independent writer")?;
            out.write_all(b"second batch")
        });
        assert!(matches!(result, Err(Failure::Failed(e)) if replace::is_changed(&e)));
        assert_eq!(fs::read(&path).unwrap(), b"independent writer");
        let failed = b.select("book.DOCX").write(&b.store, &|| Ok(()), |out| {
            out.write_all(b"partial")?;
            Err(io::ErrorKind::StorageFull.into())
        });
        assert!(
            matches!(failed, Err(Failure::Failed(e)) if e.kind() == io::ErrorKind::StorageFull)
        );
        assert_eq!(fs::read(&path).unwrap(), b"independent writer");
        assert_eq!(fs::read_dir(b.dir.path()).unwrap().count(), 3);
    }
}

#[test]
fn a_stream_accepts_cancel_only_before_replacement_starts() {
    for (point, saved) in [
        ("export-promote", false),
        ("s4-checked", true),
        ("export-installed", true),
        ("export-committed", true),
    ] {
        let b = Batch::new();
        let path = b.path("report.docx");
        fs::write(&path, b"before").unwrap();
        let stop = crate::jobs::Stop::default();
        let cancel = stop.clone();
        testing::on(point, move || {
            cancel.stop();
            Ok(())
        });
        let result = b.select("report.docx").write(
            &b.store,
            &|| crate::output::snapshot::check(&stop),
            |out| out.write_all(b"complete"),
        );
        assert!(stop.stopped(), "missed {point}");
        assert_eq!(result.is_ok(), saved, "{point}");
        if !saved {
            assert!(
                matches!(result, Err(Failure::Failed(e)) if e.kind() == io::ErrorKind::Interrupted)
            );
        }
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            if saved { "complete" } else { "before" }
        );
        assert_eq!(fs::read_dir(b.dir.path()).unwrap().count(), 3);
    }
}

#[test]
fn skip_taken_names_and_keep_page_suffixes_even_on_long_unicode_stems() {
    let b = Batch::new();
    fs::write(b.path("out-001.png"), b"mine").unwrap();
    let outputs = b.publish(&|| Ok(())).unwrap();
    assert_eq!(outputs, [b.path("out-001-1.png"), b.path("out-002.png")]);
    assert_eq!(fs::read(&outputs[0]).unwrap(), b"first");
    assert_eq!(fs::read(&outputs[1]).unwrap(), b"second");
    assert_eq!(fs::read(b.path("out-001.png")).unwrap(), b"mine");
    let dest = b.select(&format!("{}.tif", "ט".repeat(125)));
    let mut reserved = BTreeSet::new();
    for suffix in ["-part-001", "-part-002"] {
        let first = dest.resolve(suffix, &mut reserved).unwrap();
        let next = dest.resolve(suffix, &mut reserved).unwrap();
        assert!(
            first
                .path
                .to_str()
                .unwrap()
                .ends_with(&format!("{suffix}.tif"))
        );
        assert!(
            next.path
                .to_str()
                .unwrap()
                .ends_with(&format!("{suffix}-1.tif"))
        );
        assert!(next.path.file_name().unwrap().to_str().unwrap().len() <= 255);
    }
}

#[test]
fn later_failure_and_cancellation_leave_no_new_file() {
    let b = Batch::new();
    fail_second();
    let Err(Failure::Failed(error)) = b.publish(&|| Ok(())) else {
        panic!("unexpected export result")
    };
    assert_eq!(error.to_string(), "second promotion");
    testing::clear();
    let first = b.path("out-001.png");
    let cancel = || {
        if first.exists() {
            Err(io::ErrorKind::Interrupted.into())
        } else {
            Ok(())
        }
    };
    assert!(
        matches!(b.publish(&cancel),Err(Failure::Failed(e)) if e.kind()==io::ErrorKind::Interrupted)
    );
    assert!(!first.exists() && !b.path("out-002.png").exists());
    assert_eq!(fs::read_dir(b.dir.path()).unwrap().count(), 2);
}

#[test]
fn cancellation_after_the_last_promotion_before_commit_removes_both_files() {
    let b = Batch::new();
    let last = b.path("out-002.png");
    let result = b.publish(&|| {
        if last.exists() {
            Err(io::ErrorKind::Interrupted.into())
        } else {
            Ok(())
        }
    });
    assert!(matches!(result,Err(Failure::Failed(e)) if e.kind()==io::ErrorKind::Interrupted));
    assert!(!last.exists() && !b.path("out-001.png").exists());
}

#[test]
fn cancellation_on_either_side_of_commit_reports_the_bytes_left_on_disk() {
    for (point, committed) in [("export-installed", false), ("export-committed", true)] {
        let b = Batch::new();
        let path = b.path("replace.tiff");
        fs::write(&path, b"original").unwrap();
        let target = b.select("replace.tiff");
        let stop = crate::jobs::Stop::default();
        let request = stop.clone();
        testing::on(point, move || {
            request.stop();
            Ok(())
        });
        let result = target.publish(
            &b.store,
            &b.output,
            &[Part {
                suffix: String::new(),
                offset: 0,
                length: 11,
            }],
            &|| crate::output::snapshot::check(&stop),
        );
        assert!(stop.stopped(), "missed {point}");
        if committed {
            assert_eq!(result.unwrap(), std::slice::from_ref(&path));
            assert_eq!(fs::read(&path).unwrap(), b"firstsecond");
        } else {
            assert!(
                matches!(result, Err(Failure::Failed(e)) if e.kind() == io::ErrorKind::Interrupted)
            );
            assert_eq!(fs::read(&path).unwrap(), b"original");
        }
        assert_eq!(fs::read_dir(b.dir.path()).unwrap().count(), 3);
        assert_eq!(
            fs::read_dir(b.store.join("export-recovery"))
                .unwrap()
                .count(),
            0
        );
    }
}

#[test]
fn destinations_exclude_the_application_profile_even_with_a_custom_store() {
    let b = Batch::new();
    let profile = crate::application::profile_root().unwrap();
    let name = profile.join("nested").join("output.png");
    assert!(Destination::select(&name, &[], &b.store).is_err());
    assert!(Destination::select(&b.dir.path().join("output.png"), &[], &b.store).is_ok());
}

#[test]
fn what_is_made_of_a_whiteboard_may_lie_beside_it_and_nowhere_else_in_the_profile() {
    let b = Batch::new();
    let profile = crate::application::profile_root().unwrap();
    let boards = profile.join(crate::whiteboard::WHITEBOARD_DIRECTORY_NAME);
    let allowed = |path: PathBuf| Destination::select(&path, &[], &b.store).is_ok();
    assert!(allowed(boards.join("drawing.png")));
    assert!(!allowed(boards.clone()));
    assert!(!allowed(boards.join("nested").join("drawing.png")));
    assert!(!allowed(boards.join("..").join("settings.png")));
    assert!(!allowed(profile.join("settings.png")));
    let store_in_boards = Destination::select(&boards.join("a.png"), &[], &boards);
    assert!(store_in_boards.is_err());
}

/// Board A can be open with strokes that are not saved. An export of board B onto it destroyed them.
#[test]
fn an_export_never_takes_the_place_of_a_whiteboard() {
    let b = Batch::new();
    let boards = crate::application::profile_root()
        .unwrap()
        .join(crate::whiteboard::WHITEBOARD_DIRECTORY_NAME);
    fs::create_dir_all(&boards).unwrap();
    let board = boards.join("Whiteboard 1999-01-02 03.04.pdf");
    fs::write(&board, b"%PDF-1.7 open with strokes").unwrap();
    let source = boards.join("Whiteboard 1999-01-02 03.05.pdf");
    let select = |path: &Path| Destination::select(path, &[&source], &b.store);
    let refused = |path: &Path| match select(path) {
        Ok(_) => false,
        Err(error) => {
            assert!(guard::is_whiteboard_refusal(&error), "{path:?}: {error}");
            let strings = crate::shell::catalog::Strings::default();
            assert!(
                Failure::Failed(error)
                    .notice(&strings)
                    .contains("whiteboard")
            );
            true
        }
    };
    assert!(refused(&board));
    assert!(refused(&boards.join("whiteboard 1999-01-02 03.04.PDF")));
    assert!(
        refused(&boards.join("Whiteboard 1999-01-02 03.04 (2).pdf")),
        "a free name"
    );
    // The same file under a name that is not the pattern's.
    let alias = boards.join("evb-test-alias.pdf");
    let _ = fs::remove_file(&alias);
    fs::hard_link(&board, &alias).unwrap();
    assert!(refused(&alias));
    fs::remove_file(&alias).unwrap();
    // What is made of a drawing keeps its place beside it, also a second time.
    fs::write(&alias, b"%PDF-1.7 exported before").unwrap();
    for name in [
        "evb-test-alias.pdf",
        "Whiteboard 1999-01-02 03.04.png",
        "Whiteboard 1999-01-02 03.04 copy.pdf",
    ] {
        assert!(select(&boards.join(name)).is_ok(), "{name}");
    }
    assert_eq!(fs::read(&board).unwrap(), b"%PDF-1.7 open with strokes");
    fs::remove_file(alias).unwrap();
    fs::remove_file(board).unwrap();
}

#[test]
fn an_interrupted_export_names_a_renumbered_partial_file_without_removing_it() {
    let b = Batch::new();
    let folder = b.store.join("export-recovery/evb-job-abandoned");
    fs::create_dir_all(&folder).unwrap();
    File::create_new(folder.join(scratch::OWNER_FILE)).unwrap();
    let mut entry = Entry::reserve(b.select("new.png")).unwrap();
    fs::write(&entry.temp, b"partial or unrelated").unwrap();
    // The plan was written for an empty file. FAT may renumber it on first write.
    entry.inode = witness::path_stat(&entry.temp)
        .unwrap()
        .unwrap()
        .ino
        .wrapping_add(1);
    record(&folder, std::slice::from_ref(&entry)).unwrap();
    let recovered = recover([b.store.as_path()]);
    let notices = recovered.notices(&crate::shell::catalog::Strings::default());
    assert_eq!(fs::read(&entry.temp).unwrap(), b"partial or unrelated");
    assert!(!entry.target.exists());
    let hidden = entry.temp.file_name().unwrap().to_string_lossy();
    assert!(
        notices
            .iter()
            .any(|notice| notice.contains(hidden.as_ref())),
        "{notices:?}"
    );
}

#[test]
fn a_recovery_record_cannot_adopt_an_unrelated_staging_file_as_the_original() {
    let b = Batch::new();
    let (journal, files) = b.prepare();
    let replacement = b.path("other");
    fs::write(&replacement, b"unrelated bytes").unwrap();
    fs::rename(&replacement, &files[0].temp).unwrap();
    let mut kept = Vec::new();
    assert!(
        files[0]
            .settle(&Looks::default(), Reached::Cut, &mut kept, None)
            .is_err()
    );
    assert!(kept.is_empty());
    assert_eq!(fs::read(&files[0].temp).unwrap(), b"unrelated bytes");
    assert_eq!(fs::read(&files[0].target).unwrap(), b"old one.png");
    assert!(!files[0].backup.exists());
    drop(journal);
}

#[test]
fn a_change_after_chooser_acceptance_or_an_alias_of_the_source_is_never_overwritten() {
    let b = Batch::new();
    let single = [Part {
        suffix: String::new(),
        offset: 0,
        length: 11,
    }];
    let path = b.path("photo.png");
    let chosen = b.select("photo.png");
    fs::write(&path, b"appeared").unwrap();
    let publish = |chosen: Destination| chosen.publish(&b.store, &b.output, &single, &|| Ok(()));
    assert!(publish(chosen).is_err());
    let approved = b.select("photo.png");
    fs::write(&path, b"external update").unwrap();
    assert!(publish(approved).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"external update");
    assert_eq!(
        publish(b.select("photo.png")).unwrap(),
        std::slice::from_ref(&path)
    );
    assert_eq!(fs::read(&path).unwrap(), b"firstsecond");
    fs::hard_link(&b.output, b.path("alias.png")).unwrap();
    let refuses_any = |inputs: &[&Path], target: &str| {
        let chosen = Destination::select(&b.path(target), inputs, &b.store);
        chosen.is_err_and(|error| error.to_string() == "The output cannot replace its source")
    };
    let refuses = |input: &Path, target: &str| refuses_any(&[input], target);
    // `photo.png` has the bytes of the source now, and they alone decide without file ids.
    fs::write(&path, b"other bytes").unwrap();
    for has_ids in [true, false] {
        if !has_ids {
            testing::no_file_ids();
        }
        assert!(refuses(&b.output, "alias.png"));
        assert!(refuses(&path, "photo.png"));
        assert!(!refuses(&b.output, "photo.png") && !refuses(&b.output, "free.png"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            let link = b.dir.path().join("link");
            let _ = fs::remove_file(&link);
            symlink(b.path("photo.png"), &link).unwrap();
            assert!(refuses(&link, "photo.png") && !refuses(&link, "alias.png"));
            let closed = b.path("closed.png");
            fs::write(&closed, b"other bytes").unwrap();
            fs::set_permissions(&closed, PermissionsExt::from_mode(0o000)).unwrap();
            if File::open(&closed).is_err() {
                assert!(Destination::select(&closed, &[&b.output], &b.store).is_err());
                // The original cannot be read any more, and the export is made from the working copy.
                let inputs = [closed.as_path(), &b.output];
                assert!(!refuses_any(&inputs, "free.png"));
                assert!(refuses_any(&inputs, "photo.png"));
            }
        }
        let _ = fs::remove_file(b.path("closed.png"));
    }
    testing::clear();
    assert!(Destination::select(&b.store.join("r1.pdf"), &[], &b.store).is_err());
}

/// The source comes to the chosen name right after the look at it.
#[test]
fn a_file_that_appears_while_the_name_is_chosen_is_not_approved() {
    let b = Batch::new();
    let source = fs::read(&b.output).unwrap();
    let path = b.path("photo.png");
    for was_there in [false, true] {
        if was_there {
            fs::write(&path, b"other bytes").unwrap();
        }
        let (from, to) = (b.output.clone(), path.clone());
        testing::on("export-chosen", move || {
            let _ = fs::remove_file(&to);
            fs::hard_link(&from, &to)
        });
        let chosen = Destination::select(&path, &[&b.output], &b.store);
        testing::clear();
        assert_eq!(chosen.is_err(), was_there);
        if let Ok(chosen) = chosen {
            assert!(!chosen.existed());
            let single = [Part {
                suffix: String::new(),
                offset: 0,
                length: 11,
            }];
            let published = chosen.publish(&b.store, &b.output, &single, &|| Ok(()));
            assert!(published.is_err());
        }
        assert_eq!(fs::read(&path).unwrap(), source);
        assert_eq!(fs::read(&b.output).unwrap(), source);
        fs::remove_file(&path).unwrap();
    }
}

#[test]
fn external_writer_gets_the_name_and_original_gets_a_visible_copy() {
    for (has_ids, bytes) in [
        (true, b"third party".as_slice()),
        (true, b"first"),
        (false, b"first"),
    ] {
        let b = Batch::new();
        if !has_ids {
            testing::no_file_ids();
        }
        let (journal, files) = b.prepare();
        fail_second();
        let target = files[0].target.clone();
        let replacement = target.with_extension("other");
        fs::write(&replacement, bytes).unwrap();
        let writer = witness::path_fact(&replacement).unwrap();
        testing::on("export-installed", move || {
            fs::rename(&replacement, &target)
        });
        let result = promote(
            &files,
            journal.path(),
            CancelUntil::CommitRecord,
            &|| Ok(()),
        );
        let Err(Failure::Kept(error, kept)) = finish(&files, journal.path(), result) else {
            panic!("expected kept original")
        };
        assert_eq!(error.to_string(), "second promotion");
        assert_eq!(
            kept,
            [Kept {
                target: b.path("one.png"),
                copy: b.path("one (original).png"),
                exported: false,
            }]
        );
        assert_eq!(fs::read(&kept[0].copy).unwrap(), b"old one.png");
        assert_eq!(fs::read(b.path("one.png")).unwrap(), bytes);
        assert_eq!(witness::path_fact(&b.path("one.png")).unwrap(), writer);
        assert_eq!(fs::read(b.path("two.png")).unwrap(), b"old two.png");
    }
}

#[test]
fn an_export_on_a_volume_without_file_ids_leaves_only_its_files() {
    let b = Batch::new();
    testing::no_file_ids();
    let (journal, files) = b.prepare();
    let result = promote(
        &files,
        journal.path(),
        CancelUntil::CommitRecord,
        &|| Ok(()),
    );
    assert!(finish(&files, journal.path(), result).is_ok());
    let mut names = fsio::list(b.dir.path()).unwrap();
    names.sort();
    assert_eq!(names, ["one.png", "spool", "store", "two.png"]);
    assert_eq!(fs::read(b.path("one.png")).unwrap(), b"first");
}

#[test]
fn a_failed_restore_keeps_the_old_bytes_until_the_next_owner_can_recover() {
    let b = Batch::new();
    let (journal, files) = b.prepare();
    fail_second();
    testing::on("export-restore", || {
        Err(io::Error::other("restore refused"))
    });
    let result = promote(
        &files,
        journal.path(),
        CancelUntil::CommitRecord,
        &|| Ok(()),
    );
    let Err(Failure::Recovery(error, pending)) = finish(&files, journal.path(), result) else {
        panic!("expected next start")
    };
    assert_eq!(error.to_string(), "second promotion");
    assert_eq!(pending, [b.path("one.png")]);
    assert_eq!(fs::read(&files[0].backup).unwrap(), b"old one.png");
    testing::clear();
    assert!(settled(&b.store).is_empty());
    assert!(
        files[0].backup.exists(),
        "a live owner's batch is untouched"
    );
    // Recreate a dead owner's directory without retaining this process's owner lock.
    let abandoned = journal.path().with_file_name("evb-job-abandoned");
    fs::create_dir(&abandoned).unwrap();
    File::create_new(abandoned.join(scratch::OWNER_FILE)).unwrap();
    fs::copy(journal.path().join(PLAN), abandoned.join(PLAN)).unwrap();
    drop(journal);
    assert!(settled(&b.store).is_empty());
    assert_eq!(fs::read(b.path("one.png")).unwrap(), b"old one.png");
    assert!(!files[0].backup.exists() && !abandoned.exists());
}

/// A batch whose owner died after it installed its first file.
fn abandoned() -> (Batch, Vec<Entry>, PathBuf) {
    let batch = Batch::new();
    let (journal, files) = batch.prepare();
    files[0].install().unwrap();
    assert_eq!(fs::read(batch.path("one.png")).unwrap(), b"first");
    let folder = journal.path().with_file_name("evb-job-abandoned");
    fs::create_dir(&folder).unwrap();
    File::create_new(folder.join(scratch::OWNER_FILE)).unwrap();
    fs::copy(journal.path().join(PLAN), folder.join(PLAN)).unwrap();
    (batch, files, folder)
}

/// Frozen decoder from v0.2.0, before recovery stopped rolling back visible exports.
#[test]
fn old_plans_are_readable_but_an_older_app_refuses_new_plans() {
    #[derive(Debug, Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    struct OldEntry {
        target: PathBuf,
        temp: PathBuf,
        backup: PathBuf,
        before: Option<String>,
        device: u64,
        inode: u64,
        staged: Option<String>,
        /// The content of the staged file. `None` in the record of an older version too, which knows neither this nor
        /// `approved`.
        exported: Option<String>,
        /// The content of the file the export may replace. `None` where it could not be read as approved.
        approved: Option<String>,
    }

    let (batch, _, folder) = abandoned();
    let bytes = fs::read(folder.join(PLAN)).unwrap();
    let error = serde_json::from_slice::<Vec<OldEntry>>(&bytes).unwrap_err();
    assert!(
        error.to_string().contains("unknown field `recovery`"),
        "{error}"
    );
    let mut plan = serde_json::from_slice::<Vec<serde_json::Value>>(&bytes).unwrap();
    for file in &mut plan {
        file.as_object_mut().unwrap().remove("recovery");
    }
    let old: Vec<OldEntry> = serde_json::from_value(serde_json::json!(plan)).unwrap();
    fs::write(folder.join(PLAN), serde_json::to_vec(&old).unwrap()).unwrap();
    settled(&batch.store);
    assert_original_beside(&batch);
}

#[cfg(unix)]
#[test]
fn an_exchange_of_identical_bytes_keeps_the_original_after_another_writer() {
    let b = Batch::new();
    let target = b.path("one.png");
    fs::write(&target, b"same").unwrap();
    let original = witness::path_fact(&target).unwrap();
    let mut file = Entry::reserve(b.select("one.png")).unwrap();
    file.write(|out| out.write_all(b"same")).unwrap();
    let folder = b.store.join("export-recovery/evb-job-abandoned");
    fs::create_dir_all(&folder).unwrap();
    File::create_new(folder.join(scratch::OWNER_FILE)).unwrap();
    record(&folder, std::slice::from_ref(&file)).unwrap();
    assert!(matches!(
        replace::exchange(&file.temp, &target),
        replace::Exchange::Swapped
    ));
    assert_eq!(witness::path_fact(&file.temp).unwrap(), original);
    let later = b.path("later");
    fs::write(&later, b"later").unwrap();
    fs::rename(later, &target).unwrap();
    let writer = witness::path_fact(&target).unwrap();
    for _ in 0..2 {
        settled(&b.store);
        assert_eq!(witness::path_fact(&target).unwrap(), writer);
        let copy = b.path("one (original).png");
        assert_eq!(witness::path_fact(&copy).unwrap(), original);
        assert_eq!(fs::read(copy).unwrap(), b"same");
    }
}

#[test]
fn equal_bytes_without_file_ids_do_not_prove_a_link_to_the_original() {
    let b = Batch::new();
    let target = b.path("one.png");
    let original = b.path("old.tmp");
    fs::write(&original, b"same").unwrap();
    fs::write(&target, b"same").unwrap();
    let before = witness::path_fact(&original).unwrap();
    let mut kept = Vec::new();
    testing::no_file_ids();
    restore(&original, &target, true, &mut kept, None).unwrap();
    testing::clear();
    assert_eq!(fs::read(&target).unwrap(), b"same");
    assert_eq!(witness::path_fact(&kept[0].copy).unwrap(), before);
}

#[test]
fn a_reservation_alone_cannot_discard_bytes_written_into_it() {
    let b = Batch::new();
    let file = Entry::reserve(b.select("one.png")).unwrap();
    fs::write(&file.temp, b"other").unwrap();
    file.settle(&Looks::default(), Reached::Cut, &mut Vec::new(), None)
        .unwrap();
    assert_eq!(fs::read(file.temp).unwrap(), b"other");
}

/// After `abandoned` is settled: what is at the visible name stays, and what it replaced is beside it.
fn assert_original_beside(batch: &Batch) {
    assert_eq!(fs::read(batch.path("one.png")).unwrap(), b"first");
    let copy = batch.path("one (original).png");
    assert_eq!(fs::read(copy).unwrap(), b"old one.png");
}

#[test]
fn a_stopped_export_names_the_folder_and_counts_only_the_finished_files() {
    let strings = crate::shell::catalog::Strings::default();
    let (batch, files, _) = abandoned();
    let recovery = recover([batch.store.as_path()]);
    let notices = recovery.stopped_notices(&strings);
    let [(text, folder)] = &notices[..] else {
        panic!("{notices:?}")
    };
    assert_eq!(Some(folder.as_path()), files[0].target.parent());
    assert!(text.contains(&folder.display().to_string()));
    assert!(text.contains("Finished files: 1 of 2."), "{text}");
    assert!(text.contains("The new one.png is in place"));
    assert!(text.contains("one (original).png"));
    assert!(!text.contains("two.png"));
    assert!(recovery.notices(&strings).is_empty());
    recovery.told();
    assert!(recover([batch.store.as_path()]).stopped.is_empty());
}

#[test]
fn several_kept_originals_have_one_notice_without_a_list() {
    let (batch, files, _) = abandoned();
    files[1].install().unwrap();
    let strings = crate::shell::catalog::Strings::default();
    let recovery = recover([batch.store.as_path()]);
    assert!(recovery.notices(&strings).is_empty());
    let [export] = &recovery.stopped[..] else {
        panic!("{recovery:?}")
    };
    let text = export.notice(&strings);
    assert!(
        text.contains("2 of 2") && text.contains("(original)"),
        "{text}"
    );
    assert!(!text.contains(".png"));
    assert_original_beside(&batch);
    assert_eq!(
        fs::read(batch.path("two (original).png")).unwrap(),
        b"old two.png"
    );
}

#[test]
fn a_batch_of_new_files_still_reports_progress_and_a_late_drive_failure_loses_no_file() {
    let batch = Batch::new();
    let folder = batch.store.join("export-recovery/evb-job-abandoned");
    fs::create_dir_all(&folder).unwrap();
    File::create_new(folder.join(scratch::OWNER_FILE)).unwrap();
    const FINISHED: usize = 24;
    let mut files = Vec::new();
    for i in 0..=FINISHED {
        let mut entry = Entry::reserve(batch.select(&format!("{i}.png"))).unwrap();
        entry.write(|out| out.write_all(b"new")).unwrap();
        files.push(entry);
    }
    record(&folder, &files).unwrap();
    for file in &files[..FINISHED] {
        file.install().unwrap();
    }
    // Recovery starts at the last entry. Its failure keeps the plan for all 25 files.
    let mut last = true;
    testing::on("export-settle", move || {
        if std::mem::take(&mut last) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(())
    });
    let waiting = recover([batch.store.as_path()]);
    testing::clear();
    assert_eq!(waiting.problems.len(), 1);
    assert!(waiting.stopped.is_empty() && folder.join(PLAN).exists());
    assert_eq!(fs::read(&files[FINISHED].temp).unwrap(), b"new");
    let recovered = recover([batch.store.as_path()]);
    assert!(recovered.problems.is_empty());
    assert_eq!(recovered.stopped.len(), 1);
    let text = recovered.stopped[0].notice(&crate::shell::catalog::Strings::default());
    assert!(
        text.contains(&format!("{FINISHED} of {}", FINISHED + 1)),
        "{text}"
    );
    assert!(!files[FINISHED].target.exists());
    for file in &files[..FINISHED] {
        assert_eq!(fs::read(&file.target).unwrap(), b"new");
    }
}

/// What the reader is told when a new export to `path` is refused, or `None` when it is not.
fn refusal(batch: &Batch, path: &Path) -> Option<String> {
    let strings = crate::shell::catalog::Strings::default();
    let refused = Destination::select(path, &[&batch.output], &batch.store).err()?;
    assert!(is_unsettled(&refused), "{refused}");
    Some(Failure::from(refused).report(&strings).line)
}

#[test]
fn a_drive_that_does_not_answer_keeps_its_record_and_its_place_for_the_next_start() {
    let (silent, files, record) = abandoned();
    let (good, _, settled_record) = abandoned();
    let target = &files[0].target;
    let drive = reach::drills::Dead::new(target);
    let recovered = recover([silent.store.as_path(), good.store.as_path()]);
    // The record on the other drive is settled all the same.
    assert_original_beside(&good);
    assert!(!settled_record.exists());
    let [problem] = &recovered.problems[..] else {
        panic!("{:?}", recovered.problems)
    };
    assert_eq!(problem.error.kind(), io::ErrorKind::TimedOut);
    assert_eq!(problem.record.as_deref(), Some(record.as_path()));
    let strings = crate::shell::catalog::Strings::default();
    let waits = strings.text("errors.export.restoredOnNextStart");
    // The other one tells of the file it kept.
    assert_eq!(recovered.stopped[0].kept.len(), 1);
    assert_eq!(recovered.notices(&strings), [waits]);
    recovered.told();

    drive.answer();
    assert_eq!(fs::read(target).unwrap(), b"first");
    assert!(files[0].backup.exists() && record.exists());
    let sentence = strings.text("errors.export.unsettled");
    assert_eq!(refusal(&silent, target).as_deref(), Some(sentence));
    assert_eq!(refusal(&silent, &silent.path("three.png")), None);
    assert_eq!(refusal(&good, &good.path("one.png")), None);

    reach::drills::next_start(target);
    let recovered = recover([silent.store.as_path()]);
    assert!(recovered.problems.is_empty());
    assert_eq!(recovered.stopped[0].kept.len(), 1);
    assert_original_beside(&silent);
    assert!(!record.exists());
    assert_eq!(refusal(&silent, target), None);
}

/// The drive answers the first questions and stops while the files are put back. The start goes on, and the thread
/// that stays behind keeps the record and its files to itself for as long as it waits.
#[test]
fn a_drive_that_stops_while_its_record_is_settled_keeps_it_from_everyone_until_it_answers() {
    let (batch, files, record) = abandoned();
    let target = &files[0].target;
    let drive = reach::drills::Dead::in_copies(target);
    let recovered = recover([batch.store.as_path()]);
    let [problem] = &recovered.problems[..] else {
        panic!("{:?}", recovered.problems)
    };
    assert_eq!(problem.error.kind(), io::ErrorKind::TimedOut);
    let strings = crate::shell::catalog::Strings::default();
    assert_eq!(recovered.notices(&strings).len(), 1);
    assert!(scratch::lock_owner(&record).unwrap().is_none());
    for file in &files {
        assert!(lease::is_left_locked(&file.target));
    }
    assert!(refusal(&batch, target).is_some());

    drive.answer();
    let end = Instant::now() + std::time::Duration::from_secs(20);
    while lease::is_left_locked(target) || scratch::lock_owner(&record).unwrap().is_none() {
        assert!(Instant::now() < end, "the thread never let go");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // Nobody waits for it any more, so it has changed nothing.
    assert_eq!(fs::read(target).unwrap(), b"first");
    assert!(files[0].backup.exists() && record.join(PLAN).exists());

    reach::drills::next_start(target);
    settled(&batch.store);
    assert_original_beside(&batch);
    assert!(!record.exists());
}

/// An earlier process has ended for its user, but a call of its Save can still hit one of these files.
#[test]
fn a_record_waits_while_an_earlier_process_can_still_change_one_of_its_files() {
    use crate::store::name_locks;
    let (batch, files, record) = abandoned();
    let state = batch.dir.path().join("state");
    name_locks::begin(&state);
    let earlier = name_locks::testing::left(&state, &files[1].target);
    let recovered = recover([batch.store.as_path()]);
    let [problem] = &recovered.problems[..] else {
        panic!("{:?}", recovered.problems)
    };
    assert_eq!(problem.error.kind(), io::ErrorKind::TimedOut);
    assert_eq!(fs::read(&files[0].target).unwrap(), b"first");
    assert!(files[0].backup.exists() && files[1].temp.exists());
    assert!(record.join(PLAN).exists());
    // Nor does an export of this process go there.
    assert!(refusal(&batch, &files[0].target).is_some());

    drop(earlier);
    settled(&batch.store);
    assert_original_beside(&batch);
    assert!(!record.exists());
    assert_eq!(refusal(&batch, &files[0].target), None);
}

#[test]
fn recovery_skips_a_free_copy_name_held_by_another_profile() {
    use crate::store::name_locks;
    let (batch, _, _) = abandoned();
    let state = batch.dir.path().join("state");
    name_locks::begin(&state);
    let copy = batch.path("one (original).png");
    let _other = name_locks::testing::left(&state, &copy);
    let kept = settled(&batch.store);
    assert!(!copy.exists());
    assert_eq!(kept[0].copy, batch.path("one (original 2).png"));
    assert_eq!(fs::read(&kept[0].copy).unwrap(), b"old one.png");
}

#[test]
fn recovery_retains_the_plan_if_the_common_lock_is_unavailable() {
    use crate::store::name_locks;
    let (batch, files, folder) = abandoned();
    let state = batch.dir.path().join("state");
    fs::create_dir_all(state.join(name_locks::COMMON)).unwrap();
    name_locks::begin(&state);
    let recovered = recover([batch.store.as_path()]);
    assert_eq!(recovered.problems.len(), 1);
    assert_eq!(
        name_locks::unknown(&recovered.problems[0].error),
        Some(state.as_path())
    );
    assert!(folder.join(PLAN).exists() && files[1].temp.exists());
    assert_eq!(fs::read(&files[0].backup).unwrap(), b"old one.png");
    assert!(refusal(&batch, &files[0].target).is_some());
}

/// Another profile exported the same bytes to the same name after the cut, and was told that they are there. The
/// record of the first one proves nothing about that file.
#[test]
fn a_later_export_of_the_same_bytes_survives_the_recovery_of_an_earlier_one() {
    let (batch, files, record) = abandoned();
    let target = &files[0].target;
    let other = batch.dir.path().join("other-store");
    let earlier = witness::path_fact(target).unwrap();
    Destination::select(target, &[&batch.output], &other)
        .unwrap()
        .write(&other, &|| Ok(()), |file| file.write_all(b"first"))
        .unwrap();
    let later = witness::path_fact(target).unwrap();
    assert_ne!(
        witness::file_id(&earlier.unwrap()),
        witness::file_id(later.as_ref().unwrap())
    );

    // The record stays as long as the replaced file has no visible name.
    testing::on("export-restore", || Err(io::Error::other(drill::Forced)));
    assert_eq!(recover([batch.store.as_path()]).problems.len(), 1);
    testing::clear();
    assert!(files[0].backup.exists() && record.join(PLAN).exists());
    assert_eq!(witness::path_fact(target).unwrap(), later);

    let kept = settled(&batch.store);
    assert_eq!(witness::path_fact(target).unwrap(), later);
    assert_original_beside(&batch);
    let strings = crate::shell::catalog::Strings::default();
    let [kept] = &kept[..] else {
        panic!("{kept:?}")
    };
    assert!(kept.notice(&strings).contains("one (original).png"));
    assert!(!record.exists());
}

#[test]
fn nothing_new_goes_where_a_record_still_has_to_put_a_file_back() {
    let (batch, files, _) = abandoned();
    let chosen = batch.select("one.png");
    let part = || Part {
        suffix: String::new(),
        offset: 0,
        length: 11,
    };
    let left = left([batch.store.as_path()]);
    assert!(refusal(&batch, &files[0].target).is_some());
    // One that was chosen before is refused before it touches anything.
    let result = chosen.publish(&batch.store, &batch.output, &[part()], &|| Ok(()));
    assert!(matches!(result, Err(Failure::Failed(error)) if is_unsettled(&error)));
    assert_eq!(fs::read(&files[0].target).unwrap(), b"first");
    let mut problems = 0;
    left.settle(|recovered| problems += recovered.problems.len());
    assert_eq!(problems, 0);
    assert_original_beside(&batch);
    batch
        .select("one.png")
        .publish(&batch.store, &batch.output, &[part()], &|| Ok(()))
        .unwrap();
    assert_eq!(fs::read(&files[0].target).unwrap(), b"firstsecond");
}

#[test]
fn a_busy_owner_or_failed_restore_reserves_the_name_until_recovery_succeeds() {
    let (batch, files, record) = abandoned();
    let target = &files[0].target;
    fs::remove_file(target).unwrap();
    let chosen = batch.select("one.png");
    let owner = scratch::lock_owner(&record).unwrap().unwrap();
    recover([batch.store.as_path()]);
    scratch::release(owner);
    assert!(refusal(&batch, target).is_some());
    testing::on("export-restore", || Err(io::ErrorKind::StorageFull.into()));
    let failed = recover([batch.store.as_path()]);
    testing::clear();
    assert_eq!(failed.problems.len(), 1);
    let strings = crate::shell::catalog::Strings::default();
    assert_eq!(
        refusal(&batch, target).as_deref(),
        Some(strings.text("errors.export.unsettled"))
    );
    assert!(refusal(&batch, &batch.path("ONE.png")).is_some());
    assert!(refusal(&batch, &batch.path("other.png")).is_none());
    let attempt = chosen.write(&batch.store, &|| Ok(()), |out| out.write_all(b"later"));
    assert!(matches!(attempt, Err(Failure::Failed(error)) if is_unsettled(&error)));
    assert!(!target.exists() && files[0].backup.exists());
    settled(&batch.store);
    assert_eq!(fs::read(target).unwrap(), b"old one.png");
    assert!(refusal(&batch, target).is_none());
}

#[test]
fn cleanup_leaves_foreign_files_in_a_record_without_a_plan() {
    let (batch, _, folder) = abandoned();
    fs::remove_file(folder.join(PLAN)).unwrap();
    let other = folder.join("other");
    fs::write(&other, b"reader").unwrap();
    settled(&batch.store);
    assert_eq!(fs::read(other).unwrap(), b"reader");
}

#[test]
fn a_failed_flush_of_the_output_directory_keeps_the_record() {
    let (batch, files, folder) = abandoned();
    testing::on("export-directory-sync", || {
        Err(io::ErrorKind::StorageFull.into())
    });
    assert_eq!(recover([batch.store.as_path()]).problems.len(), 1);
    testing::clear();
    assert!(folder.join(PLAN).exists());
    assert!(refusal(&batch, &files[0].target).is_some());
    assert_original_beside(&batch);
    settled(&batch.store);
    assert!(!folder.exists());
    assert_original_beside(&batch);
}

#[test]
fn recovery_never_falls_back_to_plain_rename_at_either_visible_name() {
    for beside in [false, true] {
        let (batch, files, folder) = abandoned();
        let target = &files[0].target;
        let candidate = if beside {
            batch.path("one (original).png")
        } else {
            fs::remove_file(target).unwrap();
            target.clone()
        };
        let competing = candidate.clone();
        let mut target_taken = beside;
        testing::on("move-exclusive-rename", move || {
            if std::mem::take(&mut target_taken) {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            if !competing.exists() {
                fs::write(&competing, b"another writer")?;
            }
            Err(io::ErrorKind::Unsupported.into())
        });
        testing::on("move-hard-link", || Err(io::ErrorKind::Unsupported.into()));
        let failed = recover([batch.store.as_path()]);
        testing::clear();
        assert_eq!(failed.problems.len(), 1);
        assert!(folder.join(PLAN).exists());
        assert_eq!(fs::read(&files[0].backup).unwrap(), b"old one.png");
        assert_eq!(fs::read(&candidate).unwrap(), b"another writer");
        let kept = settled(&batch.store);
        assert_eq!(fs::read(&kept[0].copy).unwrap(), b"old one.png");
        assert_eq!(fs::read(&candidate).unwrap(), b"another writer");
    }
}

/// A child that another thread forks shares the open files until its exec, and with them the lock.
#[cfg(target_os = "linux")]
#[test]
fn a_record_that_waits_is_free_while_a_forked_child_shares_its_lock() {
    use std::{
        cell::RefCell,
        os::fd::{BorrowedFd, OwnedFd},
        rc::Rc,
    };
    let (batch, _files, folder) = abandoned();
    let shared = Rc::new(RefCell::new(Vec::<OwnedFd>::new()));
    let (owner, child) = (folder.join(scratch::OWNER_FILE), shared.clone());
    testing::on("export-settle", move || {
        for entry in fs::read_dir("/proc/self/fd")? {
            let entry = entry?.path();
            if fs::read_link(&entry).is_ok_and(|path| path == owner) {
                let fd = entry.file_name().unwrap().to_str().unwrap();
                // SAFETY: the recovery that runs this hook keeps the file open.
                let fd = unsafe { BorrowedFd::borrow_raw(fd.parse().unwrap()) };
                child.borrow_mut().push(fd.try_clone_to_owned()?);
            }
        }
        Err(io::Error::other(drill::Forced))
    });
    assert_eq!(recover([batch.store.as_path()]).problems.len(), 1);
    testing::clear();
    assert!(!shared.borrow().is_empty());
    settled(&batch.store);
    assert!(!folder.exists());
}

/// Makes the record one of 0.1.638, which knew no contents.
fn forget_contents(path: &Path) {
    let mut files: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    for file in files.as_array_mut().unwrap() {
        let file = file.as_object_mut().unwrap();
        assert!(file.remove("exported").is_some());
        assert!(file.remove("approved").is_some());
        assert_eq!(
            file.remove("recovery"),
            Some(serde_json::json!("KeepVisible"))
        );
        let names: Vec<_> = file.keys().map(String::as_str).collect();
        assert_eq!(
            names.into_iter().collect::<BTreeSet<_>>(),
            BTreeSet::from([
                "target", "temp", "backup", "before", "device", "inode", "staged"
            ])
        );
    }
    fs::write(path, serde_json::to_vec(&files).unwrap()).unwrap();
}

/// An interrupted write under `root`, for the tests of start-up. Settling it gives the old bytes to `target`,
/// or to a copy beside it while something is there, and removes `record`.
pub(crate) struct Interrupted {
    pub root: PathBuf,
    pub target: PathBuf,
    pub record: PathBuf,
    _batch: Batch,
}

impl Interrupted {
    pub fn new() -> Self {
        let (batch, files, record) = abandoned();
        Self {
            root: batch.store.clone(),
            target: files[0].target.clone(),
            record,
            _batch: batch,
        }
    }

    pub fn settled(&self) -> bool {
        let beside = self.target.with_file_name("one (original).png");
        assert_eq!(fs::read(&self.target).unwrap(), b"first");
        if self.record.exists() {
            assert!(!beside.exists());
            return false;
        }
        assert_eq!(fs::read(beside).unwrap(), b"old one.png");
        true
    }
}

/// An export of `new` over the PDF at `target` whose process was killed once the file was there. Its record is
/// under `store`.
pub(crate) fn cut_over(target: &Path, new: &[u8], store: &Path) {
    let spool = store.with_extension("spool");
    fs::write(&spool, new).unwrap();
    let journal = OwnedScratch::create(&store.join("export-recovery")).unwrap();
    let mut entry = Entry::reserve(Destination::select(target, &[&spool], store).unwrap()).unwrap();
    let mut input = File::open(&spool).unwrap();
    entry
        .stage(&mut input, new.len() as u64, &mut [0; 64], &|| Ok(()))
        .unwrap();
    record(journal.path(), std::slice::from_ref(&entry)).unwrap();
    entry.install().unwrap();
    assert_eq!(fs::read(target).unwrap(), new);
    let folder = journal.path().with_file_name("evb-job-abandoned");
    fs::create_dir(&folder).unwrap();
    File::create_new(folder.join(scratch::OWNER_FILE)).unwrap();
    fs::copy(journal.path().join(PLAN), folder.join(PLAN)).unwrap();
}

/// A root whose records cannot be read.
fn unreadable() -> Batch {
    let batch = Batch::new();
    fs::create_dir_all(&batch.store).unwrap();
    fs::write(batch.store.join("export-recovery"), b"not a folder").unwrap();
    batch
}

/// A log saved without the store records its write in the profile. The original comes back at the
/// next start, whether the store opens then or not, and although the store's own records fail.
#[test]
fn a_record_outside_the_store_is_settled_whatever_the_store_does() {
    for (store, problems) in [(None, 0), (Some(Batch::new()), 0), (Some(unreadable()), 1)] {
        let (profile, files, folder) = abandoned();
        let store = store.as_ref().map(|batch| batch.store.as_path());
        let recovered = recover(store.into_iter().chain([profile.store.as_path()]));
        assert_eq!(recovered.problems.len(), problems);
        assert_eq!(recovered.stopped[0].kept.len(), 1);
        assert_original_beside(&profile);
        assert!(!files[0].backup.exists() && !folder.exists());
    }
}

/// The record of a kept original is gone after this start. So the reader is told where it is now,
/// also when another root or another record under the same root fails.
#[test]
fn a_kept_original_is_told_beside_a_failure_elsewhere() {
    let strings = crate::shell::catalog::Strings::default();
    for failure in ["root before", "root after", "record"] {
        let (batch, files, folder) = abandoned();
        let replacement = batch.path("other");
        fs::write(&replacement, b"third party").unwrap();
        fs::rename(replacement, &files[0].target).unwrap();
        let broken = unreadable();
        let (good, bad) = (batch.store.as_path(), broken.store.as_path());
        let recovered = match failure {
            "root before" => recover([bad, good]),
            "root after" => recover([good, bad]),
            _ => {
                let damaged = folder.with_file_name("evb-job-damaged");
                fs::create_dir(&damaged).unwrap();
                File::create_new(damaged.join(scratch::OWNER_FILE)).unwrap();
                fs::write(damaged.join(PLAN), b"damaged").unwrap();
                recover([good])
            }
        };
        assert!(!folder.exists(), "{failure}");
        let copy = batch.path("one (original).png");
        assert_eq!(fs::read(&copy).unwrap(), b"old one.png");
        let notices = recovered.notices(&strings);
        assert_eq!(notices.len(), 2, "{failure}: {notices:?}");
        assert!(notices[0].contains(&copy.display().to_string()));
        assert!(notices[0].contains("changed during the export"));
        let stopped = recovered.stopped[0].notice(&strings);
        assert!(stopped.contains("may be incomplete"));
        assert!(!stopped.contains("Finished files") && !stopped.contains("is in place"));
        assert_eq!(
            notices[1],
            strings.text("errors.export.restoredOnNextStart")
        );
    }
}

#[test]
fn recovery_finishes_only_committed_batches_and_refuses_a_foreign_temp() {
    for committed in [false, true] {
        let b = Batch::new();
        let (journal, files) = b.prepare();
        if committed {
            promote(
                &files,
                journal.path(),
                CancelUntil::CommitRecord,
                &|| Ok(()),
            )
            .unwrap();
        } else {
            files[0].install().unwrap();
        }
        let abandoned = journal.path().with_file_name("evb-job-abandoned");
        fs::create_dir(&abandoned).unwrap();
        File::create_new(abandoned.join(scratch::OWNER_FILE)).unwrap();
        if committed {
            fs::write(abandoned.join(COMMIT), b"1").unwrap();
        }
        let mut bad = serde_json::to_value(&files).unwrap();
        bad[1]["temp"] = serde_json::json!(b.output);
        fs::write(abandoned.join(PLAN), serde_json::to_vec(&bad).unwrap()).unwrap();
        assert_eq!(recover([b.store.as_path()]).problems.len(), 1);
        assert_eq!(fs::read(b.path("one.png")).unwrap(), b"first");
        assert_eq!(fs::read(&b.output).unwrap(), b"firstsecond");
        fs::copy(journal.path().join(PLAN), abandoned.join(PLAN)).unwrap();
        drop(journal);
        settled(&b.store);
        settled(&b.store);
        assert_eq!(fs::read(b.path("one.png")).unwrap(), b"first");
        assert_eq!(b.path("one (original).png").exists(), !committed);
        assert_eq!(
            fs::read(b.path("two.png")).unwrap(),
            if committed { "second" } else { "old two.png" }.as_bytes()
        );
        assert!(!abandoned.exists());
    }
}

#[test]
fn a_plan_that_cannot_be_removed_keeps_its_commit_mark() {
    let b = Batch::new();
    let (journal, _files) = b.prepare();
    let folder = journal.path().to_owned();
    fs::write(folder.join(COMMIT), b"1").unwrap();
    // Stands in for a plan that another program holds: a folder cannot be removed as a file.
    fs::remove_file(folder.join(PLAN)).unwrap();
    fs::create_dir(folder.join(PLAN)).unwrap();
    close(journal);
    assert!(folder.join(COMMIT).is_file() && folder.join(scratch::OWNER_FILE).is_file());

    let (journal, _files) = b.prepare();
    let folder = journal.path().to_owned();
    close(journal);
    assert!(!folder.exists());
}

/// A power cut can lose what was not brought to the disk, in any order.
#[cfg(unix)]
#[test]
fn the_commit_mark_goes_only_after_the_disk_has_lost_the_plan() {
    let b = Batch::new();
    let close_with = |answer: fn() -> io::Result<()>| {
        let (journal, _files) = b.prepare();
        let folder = journal.path().to_owned();
        fs::write(folder.join(COMMIT), b"1").unwrap();
        let synced = Rc::new(Cell::new(false));
        let (at, seen) = (folder.clone(), synced.clone());
        testing::on("full-sync", move || {
            seen.set(!at.join(PLAN).exists() && at.join(COMMIT).is_file());
            answer()
        });
        close(journal);
        testing::clear();
        assert!(synced.get(), "the folder is synced between the two");
        folder
    };
    assert!(!close_with(|| Ok(())).exists());
    let folder = close_with(|| Err(io::Error::from_raw_os_error(testing::EIO)));
    assert!(folder.join(COMMIT).is_file() && folder.join(scratch::OWNER_FILE).is_file());
}

/// The same for a record that the next start settles.
#[cfg(unix)]
#[test]
fn recovery_removes_the_commit_mark_only_after_the_disk_has_lost_the_plan() {
    let recover_with = |answer: fn() -> io::Result<()>| {
        let (b, files, folder) = abandoned();
        files[1].install().unwrap();
        fs::write(folder.join(COMMIT), b"1").unwrap();
        let synced = Rc::new(Cell::new(false));
        let (at, seen) = (folder.clone(), synced.clone());
        testing::on("full-sync", move || {
            if at.join(PLAN).exists() {
                return Ok(());
            }
            seen.set(at.join(COMMIT).is_file());
            answer()
        });
        let recovered = recover([b.store.as_path()]);
        testing::clear();
        assert!(recovered.problems.is_empty(), "{:?}", recovered.problems);
        assert!(synced.get(), "the folder is synced between the two");
        for file in &files {
            assert!(file.is_export(&file.target).unwrap());
        }
        (b, folder)
    };
    let (_batch, folder) = recover_with(|| Ok(()));
    assert!(!folder.exists());
    let (batch, folder) = recover_with(|| Err(io::Error::from_raw_os_error(testing::EIO)));
    assert!(folder.join(COMMIT).is_file() && folder.join(scratch::OWNER_FILE).is_file());
    assert!(settled(&batch.store).is_empty());
    assert!(!folder.exists(), "the next start removes the rest");
}

#[test]
fn a_plan_that_cannot_be_read_stays_with_the_original_it_hides() {
    // The first file is installed and nothing is committed, so the plan has to bring the old one to light.
    let (b, _files, folder) = abandoned();
    testing::on("export-plan", || Err(io::Error::other(drill::Forced)));
    let recovered = recover([b.store.as_path()]);
    testing::clear();
    assert_eq!(recovered.problems.len(), 1);
    assert!(folder.join(PLAN).is_file());
    assert_eq!(fs::read(b.path("one.png")).unwrap(), b"first");

    // The same for something else in its place.
    let aside = b.dir.path().join("plan");
    fs::rename(folder.join(PLAN), &aside).unwrap();
    fs::create_dir(folder.join(PLAN)).unwrap();
    assert_eq!(recover([b.store.as_path()]).problems.len(), 1);
    assert!(folder.join(PLAN).is_dir());
    fs::remove_dir(folder.join(PLAN)).unwrap();
    fs::rename(&aside, folder.join(PLAN)).unwrap();

    assert_eq!(settled(&b.store).len(), 1);
    assert_original_beside(&b);
    assert!(!folder.exists());
}

#[test]
fn a_commit_mark_that_cannot_be_read_undoes_nothing() {
    let b = Batch::new();
    let (journal, files) = b.prepare();
    for file in &files {
        file.install().unwrap();
    }
    fs::create_dir(journal.path().join(COMMIT)).unwrap();
    let targets: Vec<_> = files.iter().map(|file| file.target.clone()).collect();
    match finish(&files, journal.path(), Ok(())) {
        Err(Failure::Recovery(_, pending)) => assert_eq!(pending, targets),
        other => panic!("{other:?}"),
    }
    for file in &files {
        assert!(file.is_export(&file.target).unwrap());
        assert!(file.backup.exists() || file.temp.exists());
    }
}

const CHILD: &str = "EVB_TEST_EXPORT_BATCH";
const CHILD_STORE: &str = "EVB_TEST_EXPORT_STORE";
const COMPETING_TARGET: &str = "EVB_TEST_COMPETING_TARGET";
const COMPETING_STORE: &str = "EVB_TEST_COMPETING_STORE";
const COMPETING_STATE: &str = "EVB_TEST_COMPETING_STATE";

#[test]
fn competing_export_child() {
    let Some(target) = std::env::var_os(COMPETING_TARGET) else {
        return;
    };
    let store = PathBuf::from(std::env::var_os(COMPETING_STORE).unwrap());
    let state = PathBuf::from(std::env::var_os(COMPETING_STATE).unwrap());
    crate::store::name_locks::begin(&state);
    let target = PathBuf::from(target);
    let input = store.join("input.pdf");
    fs::create_dir_all(&store).unwrap();
    fs::write(&input, b"source").unwrap();
    let result = Destination::select(&target, &[&input], &store)
        .map_err(Failure::from)
        .and_then(|dest| dest.write(&store, &|| Ok(()), |file| file.write_all(b"second-process")));
    match result {
        Ok(_) => {}
        Err(Failure::Failed(error))
            if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) =>
        {
            std::process::exit(42);
        }
        Err(other) => panic!("unexpected competing export result: {other:?}"),
    }
}

/// R26-2: a second process exporting to a name displaced by a crashed export is either refused
/// while recovery holds the destination lock, or keeps its bytes while the displaced original
/// moves beside it. Recovery must never overwrite the second process's file.
#[test]
fn another_process_exporting_to_a_displaced_name_is_never_overwritten_by_recovery() {
    use crate::store::name_locks;
    use std::process::Command;

    let run_competing = |target: &Path, store: &Path, state: &Path| {
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "output::publication::tests::competing_export_child",
            ])
            .env(COMPETING_TARGET, target)
            .env(COMPETING_STORE, store)
            .env(COMPETING_STATE, state)
            .status()
            .unwrap()
    };

    // Case 1: second process races while recovery holds the destination lock during rename.
    {
        let b = Batch::new();
        let state = b.dir.path().join("state-race");
        fs::create_dir_all(&state).unwrap();
        name_locks::begin(&state);
        let out = b.path("out-race");
        let cut = Cut::new(out.clone(), &b.store, "s4-displaced");
        let target = out.join("old.tif");
        assert!(!target.exists());
        let other_store = b.dir.path().join("other-store-race");
        let (t, s, st) = (target.clone(), other_store.clone(), state.clone());
        let child_code = std::rc::Rc::new(std::cell::Cell::new(None));
        let recorded = child_code.clone();
        testing::on("move-exclusive-rename", move || {
            if recorded.get().is_none() {
                recorded.set(run_competing(&t, &s, &st).code());
            }
            Ok(())
        });
        let recovered = recover([b.store.as_path()]);
        testing::clear();
        assert!(recovered.problems.is_empty(), "{recovered:?}");
        assert_eq!(
            child_code.get(),
            Some(42),
            "competing process must be refused while recovery holds the lock"
        );
        assert_eq!(cut.files(), cut.settled());
        assert_eq!(fs::read(&target).unwrap(), b"old");
        // After recovery releases the lock, the second process can export normally.
        assert!(run_competing(&target, &other_store, &state).success());
        assert_eq!(fs::read(&target).unwrap(), b"second-process");
    }

    // Case 2: second process finishes writing to the absent name before recovery runs.
    {
        let b = Batch::new();
        let state = b.dir.path().join("state-before");
        fs::create_dir_all(&state).unwrap();
        name_locks::begin(&state);
        let out = b.path("out-before");
        let _cut = Cut::new(out.clone(), &b.store, "s4-displaced");
        let target = out.join("old.tif");
        assert!(!target.exists());
        let other_store = b.dir.path().join("other-store-before");
        assert!(run_competing(&target, &other_store, &state).success());
        assert_eq!(fs::read(&target).unwrap(), b"second-process");

        let recovered = recover([b.store.as_path()]);
        assert!(recovered.problems.is_empty(), "{recovered:?}");
        assert_eq!(fs::read(&target).unwrap(), b"second-process");
        let original = out.join("old (original).tif");
        assert_eq!(fs::read(&original).unwrap(), b"old");
        assert_eq!(recovered.kept.len(), 1);
        assert_eq!(
            recovered.kept[0].copy.file_name().unwrap(),
            "old (original).tif"
        );
        assert_eq!(Cut::record(&b.store), None);
    }
}

/// An export of two files whose process was killed. `old.tif` was there before, `new.tif` was not.
pub(crate) struct Cut {
    folder: PathBuf,
    at: &'static str,
}

impl Cut {
    pub const POINTS: [&str; 4] = [
        "s4-displaced",
        "export-installed",
        "export-installed#2",
        "export-committed",
    ];

    /// Exports to `folder` and kills the export at `at`. Its record stays under `store`.
    pub fn new(folder: PathBuf, store: &Path, at: &'static str) -> Self {
        use std::{
            process::Command,
            time::{Duration, Instant},
        };
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("old.tif"), b"old").unwrap();
        fs::write(folder.join("spool"), b"firstsecond").unwrap();
        fs::write(folder.join(".0123456789abcdef.tmp"), b"unrelated").unwrap();
        let marker = folder.join("paused");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "output::publication::tests::interrupted_batch"])
            .env(CHILD, folder.canonicalize().unwrap())
            .env(CHILD_STORE, store)
            .env(testing::PAUSE_ENV, at)
            .env(testing::MARKER_ENV, &marker)
            .spawn()
            .unwrap();
        let end = Instant::now() + Duration::from_secs(30);
        while !marker.exists() && Instant::now() < end {
            assert!(
                child.try_wait().unwrap().is_none(),
                "child exited before {at}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(marker.exists(), "did not reach {at}");
        fs::remove_file(marker).unwrap();
        let cut = Self { folder, at };
        assert_ne!(cut.files(), cut.settled(), "{at}");
        cut
    }

    /// Disconnects the drive of `folder`.
    pub fn unplug(&self) {
        fs::rename(&self.folder, self.folder.with_extension("away")).unwrap();
    }

    /// The drive is back.
    pub fn plug(&self) {
        fs::rename(self.folder.with_extension("away"), &self.folder).unwrap();
    }

    /// The drive of `folder` has another number now than the record under `store` knows.
    pub fn renumber(&self, store: &Path) {
        let path = Self::record(store).unwrap();
        let mut files: Vec<Entry> = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        for file in &mut files {
            let own = format!(":{}:", file.device);
            file.device += 1;
            let other = format!(":{}:", file.device);
            for fact in [&mut file.staged, &mut file.before] {
                *fact = fact.as_ref().map(|fact| fact.replace(&own, &other));
            }
        }
        fs::write(path, serde_json::to_vec(&files).unwrap()).unwrap();
    }

    /// Makes the record one of 0.1.638, which knew no contents.
    pub fn forget_contents(&self, store: &Path) {
        forget_contents(&Self::record(store).unwrap());
    }

    /// `settled` for such a record: nothing proves that the replaced file is the approved one.
    pub fn settled_without_contents(&self) -> BTreeMap<String, String> {
        let mut files = self.settled();
        if self.at == "export-committed" {
            files.insert("old (original).tif".into(), "old".into());
        }
        files
    }

    /// How many replaced files are beside an export once the record is settled.
    pub fn kept(&self) -> usize {
        usize::from(self.settled().contains_key("old (original).tif"))
    }

    /// The record of the only unsettled export under `store`.
    pub fn record(store: &Path) -> Option<PathBuf> {
        let mut folders = fs::read_dir(store.join("export-recovery")).unwrap();
        let folder = folders.next()?.unwrap().path();
        assert!(folders.next().is_none());
        Some(folder.join(PLAN))
    }

    pub fn files(&self) -> BTreeMap<String, String> {
        fs::read_dir(&self.folder)
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| entry.file_type().unwrap().is_file())
            .map(|entry| {
                let text = fs::read_to_string(entry.path()).unwrap();
                (entry.file_name().into_string().unwrap(), text)
            })
            .collect()
    }

    /// The text of the file that the only notice in `notices` names beside its folder and its name.
    pub fn named(&self, notices: &[String]) -> String {
        let [notice] = notices else {
            panic!("{notices:?}")
        };
        assert!(notice.contains("old.tif → .") && !notice.contains("new.tif"));
        let folder = self.folder.canonicalize().unwrap();
        let folder = fsio::resolve_destination(&folder.join("old.tif")).unwrap();
        let folder = folder.parent().unwrap().display().to_string();
        assert!(notice.contains(&folder), "{notice}");
        let files = self.files();
        let mut named = files
            .iter()
            .filter(|(name, _)| name.ends_with(".tmp") && notice.contains(name.as_str()));
        let text = named.next().unwrap().1.clone();
        assert!(named.next().is_none());
        text
    }

    /// FAT keeps every second second, and in local time: with another time zone all times move by hours.
    pub fn round_times(&self, hours: i64) {
        use std::time::{Duration, UNIX_EPOCH};
        for name in self.files().keys() {
            let file = OpenOptions::new()
                .write(true)
                .open(self.folder.join(name))
                .unwrap();
            let modified = file.metadata().unwrap().modified().unwrap();
            let seconds = modified.duration_since(UNIX_EPOCH).unwrap().as_secs();
            let seconds = (seconds / 2 * 2).checked_add_signed(hours * 3600).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
                .unwrap();
        }
    }

    /// The files once the record is settled. An export that has its name keeps it. The file it replaced is gone
    /// after the commit, and before that it is beside it.
    pub fn settled(&self) -> BTreeMap<String, String> {
        let is_installed = self.at != "s4-displaced";
        let has_both = matches!(self.at, "export-installed#2" | "export-committed");
        let is_beside = is_installed && self.at != "export-committed";
        let old = if is_installed { "first" } else { "old" };
        let mut files = vec![
            ("old.tif", old),
            ("spool", "firstsecond"),
            (".0123456789abcdef.tmp", "unrelated"),
        ];
        files.extend(has_both.then_some(("new.tif", "second")));
        files.extend(is_beside.then_some(("old (original).tif", "old")));
        files
            .into_iter()
            .map(|(name, text)| (name.to_owned(), text.to_owned()))
            .collect()
    }
}

// The same admission and journal as a real batch. The test parent terminates the
// process while it owns the journal lock, with no Rust destructors running.
#[test]
fn interrupted_batch() {
    use std::env;
    if let Some(folder) = env::var_os(CHILD).map(PathBuf::from) {
        let store = PathBuf::from(env::var_os(CHILD_STORE).unwrap());
        let target = folder.join("old.tif");
        let input = folder.join("spool");
        let old = Destination::select(&target, &[&input], &store).unwrap();
        let mut files = [
            Entry::reserve(old).unwrap(),
            Entry::reserve(
                Destination::select(&folder.join("new.tif"), &[&input], &store).unwrap(),
            )
            .unwrap(),
        ];
        let journal = OwnedScratch::create(&store.join("export-recovery")).unwrap();
        record(journal.path(), &files).unwrap();
        let mut input = File::open(input).unwrap();
        for (entry, len) in files.iter_mut().zip([5, 6]) {
            entry
                .stage(&mut input, len, &mut [0; 10], &|| Ok(()))
                .unwrap();
        }
        record(journal.path(), &files).unwrap();
        testing::on("s4-exchange", || Err(io::Error::other(drill::Forced)));
        promote(
            &files,
            journal.path(),
            CancelUntil::CommitRecord,
            &|| Ok(()),
        )
        .unwrap();
        panic!("missed export interruption");
    }
    for at in Cut::POINTS {
        let b = Batch::new();
        let cut = Cut::new(b.dir.path().to_owned(), &b.store, at);
        for kept in [cut.kept(), 0] {
            assert_eq!(settled(&b.store).len(), kept, "{at}");
            assert_eq!(cut.files(), cut.settled(), "{at}");
            assert_eq!(Cut::record(&b.store), None);
        }
    }
}

/// The folder of an export is on a drive that is not connected at this start.
#[test]
fn a_record_waits_for_the_drive_of_its_files() {
    for at in Cut::POINTS {
        let b = Batch::new();
        let cut = Cut::new(b.path("out"), &b.store, at);
        cut.unplug();
        // Some systems leave the empty folder in which the drive is connected.
        for is_mount_point_there in [false, true] {
            if is_mount_point_there {
                fs::create_dir(b.path("out")).unwrap();
            }
            let recovered = recover([b.store.as_path()]);
            assert_eq!(recovered.problems.len(), 1, "{at}");
            assert!(recovered.kept.is_empty());
            assert!(Cut::record(&b.store).unwrap().is_file(), "{at}");
        }
        fs::remove_dir(b.path("out")).unwrap();
        cut.plug();
        assert_eq!(settled(&b.store).len(), cut.kept(), "{at}");
        assert_eq!(cut.files(), cut.settled(), "{at}");
        assert_eq!(Cut::record(&b.store), None);
    }
}

/// The reader is told once that an export waits, and again when its reason changes or it is settled.
#[test]
fn a_waiting_export_is_told_once_for_each_reason() {
    let strings = crate::shell::catalog::Strings::default();
    let b = Batch::new();
    let start = || recover([b.store.as_path()]);
    let cut = Cut::new(b.path("out"), &b.store, "s4-displaced");
    cut.unplug();
    let waits = [strings.text("errors.export.restoredOnNextStart")];
    // A start that ended before its window opened told nothing.
    for _ in 0..2 {
        assert_eq!(start().notices(&strings), waits);
    }
    start().told();
    for _ in 0..2 {
        let recovered = start();
        assert!(recovered.notices(&strings).is_empty());
        // The log names it at every start.
        assert!(recovered.problems[0].record.as_ref().unwrap().is_dir());
        recovered.told();
    }
    cut.plug();
    testing::on("export-restore", || Err(io::Error::other(drill::Forced)));
    // The replaced file is there, but only under its hidden name.
    for _ in 0..3 {
        let recovered = start();
        assert_eq!(cut.named(&recovered.notices(&strings)), "old");
        recovered.told();
    }
    testing::clear();
    let settled = start();
    assert!(settled.notices(&strings).is_empty());
    assert_eq!(settled.stopped.len(), 1);
    assert!(
        settled.stopped[0]
            .notice(&strings)
            .contains("stopped before it ended")
    );
    settled.told();
    assert_eq!(cut.files(), cut.settled());
    assert_eq!(Cut::record(&b.store), None);
    assert!(start().notices(&strings).is_empty());
}

/// The record of an older version tells an export only by size, time and number. That is enough for its hidden
/// staging file, and no proof for removing a file the reader can see.
#[test]
fn a_record_without_contents_is_settled_and_removes_no_visible_file() {
    for at in Cut::POINTS {
        let b = Batch::new();
        let cut = Cut::new(b.path("out"), &b.store, at);
        cut.forget_contents(&b.store);
        let kept = settled(&b.store);
        assert_eq!(cut.files(), cut.settled_without_contents(), "{at}");
        assert_eq!(kept.len(), usize::from(at != "s4-displaced"), "{at}");
        assert!(kept.iter().all(|kept| kept.exported));
        assert_eq!(Cut::record(&b.store), None);
        assert!(settled(&b.store).is_empty());
        assert_eq!(cut.files(), cut.settled_without_contents(), "{at}");
    }
}

/// Another program writes into an installed export and puts its size and time back.
#[test]
fn a_changed_export_of_a_record_without_contents_stays() {
    for at in ["export-installed", "export-installed#2", "export-committed"] {
        let b = Batch::new();
        let cut = Cut::new(b.path("out"), &b.store, at);
        cut.forget_contents(&b.store);
        change_unseen(&b.path("out").join("old.tif"), b"other").unwrap();
        settled(&b.store);
        let mut files = cut.settled_without_contents();
        files.insert("old.tif".into(), "other".into());
        assert_eq!(cut.files(), files, "{at}");
    }
}

/// The drive is away, and another one is connected under its name, with files of the same names. It can have
/// the number of the first one. Its files are not touched, and the record waits for the first one.
#[test]
fn a_record_waits_while_another_drive_has_the_name_of_its_own() {
    for at in Cut::POINTS {
        for (is_renumbered, is_older) in
            [(false, false), (true, false), (false, true), (true, true)]
        {
            let b = Batch::new();
            let cut = Cut::new(b.path("out"), &b.store, at);
            if is_older {
                cut.forget_contents(&b.store);
            }
            if is_renumbered {
                cut.renumber(&b.store);
            }
            let record = fs::read(Cut::record(&b.store).unwrap()).unwrap();
            cut.unplug();
            // Other files, then copies of the replaced file and of the exports.
            for (old, new) in [("other", None), ("old", None), ("first", Some("second"))] {
                fs::create_dir(b.path("out")).unwrap();
                fs::write(b.path("out").join("old.tif"), old).unwrap();
                if let Some(new) = new {
                    fs::write(b.path("out").join("new.tif"), new).unwrap();
                }
                let there = cut.files();
                for _ in 0..2 {
                    let recovered = recover([b.store.as_path()]);
                    assert_eq!(recovered.problems.len(), 1, "{at}: {old}");
                    assert!(recovered.kept.is_empty());
                    assert_eq!(cut.files(), there, "{at}");
                    let path = Cut::record(&b.store).unwrap();
                    assert_eq!(fs::read(path).unwrap(), record, "{at}");
                }
                fs::remove_dir_all(b.path("out")).unwrap();
            }
            cut.plug();
            if is_renumbered && is_older {
                continue; // The next test.
            }
            settled(&b.store);
            let expected = if is_older {
                cut.settled_without_contents()
            } else {
                cut.settled()
            };
            assert_eq!(cut.files(), expected, "{at}");
            assert_eq!(Cut::record(&b.store), None);
        }
    }
}

/// The same drive is connected again: it can have another number, FAT rounds the times, and with another time
/// zone or in summer they move by hours. The contents tell the files then. A record of an older version that
/// cannot be settled without them waits, and every start names the replaced file.
#[test]
fn a_drive_with_another_number_or_other_times_is_known_by_its_files() {
    let strings = crate::shell::catalog::Strings::default();
    for at in Cut::POINTS {
        for (is_renumbered, hours) in [
            (true, None),
            (false, Some(0)),
            (false, Some(1)),
            (true, Some(-9)),
        ] {
            for is_older in [false, true] {
                let b = Batch::new();
                let cut = Cut::new(b.path("out"), &b.store, at);
                if is_renumbered {
                    cut.renumber(&b.store);
                }
                if let Some(hours) = hours {
                    cut.round_times(hours);
                }
                if !is_older {
                    settled(&b.store);
                    assert_eq!(cut.files(), cut.settled(), "{at} {hours:?}");
                    assert_eq!(Cut::record(&b.store), None);
                    continue;
                }
                cut.forget_contents(&b.store);
                for _ in 0..3 {
                    let recovered = recover([b.store.as_path()]);
                    let notices = recovered.notices(&strings);
                    recovered.told();
                    let files = cut.files();
                    let is_visible =
                        |(name, text): (&String, &String)| !name.ends_with(".tmp") && text == "old";
                    if !files.iter().any(is_visible) {
                        assert!(Cut::record(&b.store).is_some(), "{at} {hours:?}");
                        assert_eq!(cut.named(&notices), "old", "{at} {hours:?}");
                    }
                }
            }
        }
    }
}

/// The reader takes the replaced file back by the name in the notice. Then no start names it any more.
#[test]
fn a_hidden_file_that_the_reader_took_back_is_named_no_more() {
    let strings = crate::shell::catalog::Strings::default();
    let b = Batch::new();
    let cut = Cut::new(b.path("out"), &b.store, "s4-displaced");
    cut.renumber(&b.store);
    cut.forget_contents(&b.store);
    let recovered = recover([b.store.as_path()]);
    recovered.told();
    assert_eq!(cut.named(&recovered.notices(&strings)), "old");
    let (target, hidden) = &recovered.problems[0].hidden[0];
    fs::rename(hidden, target).unwrap();
    for _ in 0..2 {
        let recovered = recover([b.store.as_path()]);
        recovered.told();
        assert!(recovered.notices(&strings).is_empty());
        assert_eq!(cut.files()["old.tif"], "old");
    }
}

/// The process ended after the swap, which leaves the replaced file under the name of the staged one. Another
/// program wrote to both files since then, so nothing proves whose they are and both stay.
#[test]
fn a_hidden_file_that_was_changed_is_named_at_every_start() {
    let strings = crate::shell::catalog::Strings::default();
    for bytes in [b"third party".as_slice(), b"another length"] {
        for is_older in [false, true] {
            let (batch, files, folder) = abandoned();
            let file = &files[0];
            fs::rename(&file.backup, &file.temp).unwrap();
            fs::write(&file.temp, bytes).unwrap();
            fs::write(&file.target, b"new work").unwrap();
            if is_older {
                forget_contents(&folder.join(PLAN));
            }
            for _ in 0..3 {
                let recovered = recover([batch.store.as_path()]);
                recovered.told();
                let notices = recovered.notices(&strings);
                let hidden = file.temp.file_name().unwrap().to_str().unwrap();
                assert_eq!(notices.len(), 1, "{is_older}");
                assert!(notices[0].contains(&format!("one.png → {hidden}")));
                assert_eq!(fs::read(&file.temp).unwrap(), bytes);
                assert_eq!(fs::read(&file.target).unwrap(), b"new work");
            }
        }
    }
}

/// The staged export is ours, also for a record without contents whose drive has another number now. It is not
/// named, whatever became of the file it was to replace.
#[test]
fn a_staged_export_is_not_named_as_a_replaced_file() {
    let b = Batch::new();
    let (_journal, mut files) = b.prepare();
    let file = &mut files[0];
    fs::write(&file.target, b"new work").unwrap();
    assert_eq!(file.hidden_original(), None);
    file.exported = None;
    assert_eq!(file.hidden_original(), None);
    let fact = file.staged.take().unwrap();
    let device = format!(":{}:", file.device);
    file.staged = Some(fact.replace(&device, &format!(":{}:", file.device + 1)));
    assert_eq!(file.hidden_original(), None);
}

/// The drive goes away after the first of its files is settled. Nothing is there for the next one, which looks
/// settled then.
#[test]
fn a_drive_that_goes_away_while_its_record_is_settled_keeps_the_record() {
    for at in Cut::POINTS {
        for is_older in [false, true] {
            let b = Batch::new();
            let cut = Cut::new(b.path("out"), &b.store, at);
            if is_older {
                cut.forget_contents(&b.store);
            }
            let (folder, away) = (b.path("out"), b.path("out").with_extension("away"));
            let mut seen = 0;
            testing::on("export-settle", move || {
                seen += 1;
                if seen == 2 {
                    fs::rename(&folder, &away)?;
                }
                Ok(())
            });
            let recovered = recover([b.store.as_path()]);
            testing::clear();
            assert_eq!(recovered.problems.len(), 1, "{at}");
            assert!(recovered.problems[0].hidden.is_empty());
            assert!(recovered.kept.is_empty());
            assert!(Cut::record(&b.store).unwrap().is_file(), "{at}");
            cut.plug();
            settled(&b.store);
            let expected = if is_older {
                cut.settled_without_contents()
            } else {
                cut.settled()
            };
            assert_eq!(cut.files(), expected, "{at}");
            assert_eq!(Cut::record(&b.store), None);
        }
    }
}

/// Nothing tells a deleted folder from a drive that is away, so the record stays and is told once.
#[test]
fn a_record_whose_folder_was_deleted_waits_in_silence() {
    let strings = crate::shell::catalog::Strings::default();
    let b = Batch::new();
    let folder = b.path("out");
    Cut::new(folder.clone(), &b.store, "export-installed");
    fs::remove_dir_all(folder).unwrap();
    for told in [1, 0, 0] {
        let recovered = recover([b.store.as_path()]);
        assert_eq!(recovered.notices(&strings).len(), told);
        recovered.told();
        assert!(Cut::record(&b.store).is_some());
    }
}

/// An export of new files only, whose files show other times: nothing proves the drive. The record waits, but
/// no earlier file does, so only the log says it. A record that cannot be read could name one.
#[test]
fn a_waiting_export_of_new_files_only_is_not_told() {
    let strings = crate::shell::catalog::Strings::default();
    let b = Batch::new();
    let journal = OwnedScratch::create(&b.store.join("export-recovery")).unwrap();
    let mut input = File::open(&b.output).unwrap();
    let mut files = Vec::new();
    for (name, size) in [("one.png", 5), ("two.png", 6)] {
        let mut entry = Entry::reserve(b.select(name)).unwrap();
        entry
            .stage(&mut input, size, &mut [0; 3], &|| Ok(()))
            .unwrap();
        entry.install().unwrap();
        files.push(entry);
    }
    record(journal.path(), &files).unwrap();
    let abandoned = journal.path().with_file_name("evb-job-abandoned");
    fs::create_dir(&abandoned).unwrap();
    File::create_new(abandoned.join(scratch::OWNER_FILE)).unwrap();
    fs::copy(journal.path().join(PLAN), abandoned.join(PLAN)).unwrap();
    drop(journal);
    for file in &files {
        let file = OpenOptions::new().write(true).open(&file.target).unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        file.set_modified(modified + std::time::Duration::from_secs(3600))
            .unwrap();
    }
    for _ in 0..2 {
        let recovered = recover([b.store.as_path()]);
        assert_eq!(recovered.problems.len(), 1);
        assert!(recovered.notices(&strings).is_empty());
        recovered.told();
        assert!(abandoned.join(PLAN).is_file() && !abandoned.join(TOLD).exists());
        assert_eq!(fs::read(b.path("one.png")).unwrap(), b"first");
        assert_eq!(fs::read(b.path("two.png")).unwrap(), b"second");
    }
    let mut unread = serde_json::to_value(&files).unwrap();
    unread[1]["later"] = serde_json::json!("a field of a later version");
    fs::write(abandoned.join(PLAN), serde_json::to_vec(&unread).unwrap()).unwrap();
    assert_eq!(
        recover([b.store.as_path()]).notices(&strings),
        [strings.text("errors.export.restoredOnNextStart")]
    );
}

/// The drive goes away while the export is made, and another one can have its name at once.
#[test]
fn an_export_whose_drive_goes_away_keeps_its_record() {
    // The drive that takes the name can hold another file there, or the same export from before.
    let others = [None, Some(b"other's!".as_slice()), Some(b"complete")];
    for (point, replaces) in [
        ("export-installed", true),
        ("export-installed", false),
        ("export-committed", true),
    ] {
        for other in others {
            let case = format!("{point} {replaces} {other:?}");
            let b = Batch::new();
            let (folder, away) = (b.path("out"), b.path("away"));
            fs::create_dir(&folder).unwrap();
            let path = folder.join("book.docx");
            if replaces {
                fs::write(&path, b"approved").unwrap();
            }
            let target = Destination::select(&path, &[&b.output], &b.store).unwrap();
            let is_committed = point == "export-committed";
            let (from, to) = (folder.clone(), away.clone());
            testing::on(point, move || {
                fs::rename(&from, &to)?;
                if let Some(other) = other {
                    fs::create_dir(&from)?;
                    fs::write(from.join("book.docx"), other)?;
                }
                if is_committed {
                    return Ok(());
                }
                Err(io::ErrorKind::NotFound.into())
            });
            let result = target.write(&b.store, &|| Ok(()), |out| out.write_all(b"complete"));
            testing::clear();
            // Beside another file, only the number of the volume tells of a new one. Here it is the same.
            if !replaces && other == Some(b"other's!") {
                assert!(matches!(result, Err(Failure::Failed(_))), "{case}");
                assert_eq!(fs::read(&path).unwrap(), b"other's!", "{case}");
                continue;
            }
            let Err(Failure::Recovery(_, pending)) = result else {
                panic!("the record is lost: {case}")
            };
            assert_eq!(pending, std::slice::from_ref(&path), "{case}");
            // This process holds the record until it ends. The next one finds it like this.
            let kept = Cut::record(&b.store).unwrap();
            let next = b.path("next");
            let record = next.join("export-recovery").join("evb-job-abandoned");
            fs::create_dir_all(&record).unwrap();
            File::create_new(record.join(scratch::OWNER_FILE)).unwrap();
            for name in [PLAN, COMMIT] {
                if kept.with_file_name(name).exists() {
                    fs::copy(kept.with_file_name(name), record.join(name)).unwrap();
                }
            }
            assert_eq!(record.join(COMMIT).exists(), is_committed, "{case}");
            // A start with the other drive settles nothing.
            assert_eq!(recover([next.as_path()]).problems.len(), 1, "{case}");
            assert!(record.join(PLAN).is_file(), "{case}");
            if let Some(other) = other {
                assert_eq!(fs::read(&path).unwrap(), other, "{case}");
                fs::remove_dir_all(&folder).unwrap();
            }
            // The drive is back.
            fs::rename(&away, &folder).unwrap();
            let is_beside = !is_committed && replaces;
            assert_eq!(settled(&next).len(), usize::from(is_beside), "{case}");
            assert!(!record.exists(), "{case}");
            let mut left: Vec<_> = fs::read_dir(&folder)
                .unwrap()
                .map(|entry| fs::read(entry.unwrap().path()).unwrap())
                .collect();
            left.sort();
            let expected: &[&[u8]] = if is_beside {
                &[b"approved", b"complete"]
            } else {
                &[b"complete"]
            };
            assert_eq!(left, expected, "{case}");
        }
    }
}

/// Another program changes the approved file while the export is made, and puts its size and time back.
#[test]
fn an_approved_file_changed_without_a_trace_is_kept_and_named() {
    for (crash, has_change_time) in [(false, true), (true, true), (false, false), (true, false)] {
        let b = Batch::new();
        let path = b.path("book.docx");
        fs::write(&path, b"approved").unwrap();
        if !has_change_time {
            testing::on("change-time", || Err(io::Error::other(drill::Forced)));
        }
        let chosen = b.select("book.docx");
        let change = || change_unseen(&path, b"other's!");
        let copy = b.path("book (original).docx");
        if crash {
            // The commit record is written, and the process ends before the cleanup.
            let journal = OwnedScratch::create(&b.store.join("export-recovery")).unwrap();
            let mut files = [Entry::reserve(chosen).unwrap()];
            files[0].write(|file| file.write_all(b"complete")).unwrap();
            record(journal.path(), &files).unwrap();
            change().unwrap();
            promote(&files, journal.path(), CancelUntil::Replacement, &|| Ok(())).unwrap();
            let read: Vec<Entry> =
                serde_json::from_slice(&fs::read(journal.path().join(PLAN)).unwrap()).unwrap();
            let mut kept = Vec::new();
            read[0]
                .settle(&Looks::default(), Reached::Commit, &mut kept, None)
                .unwrap();
            assert_eq!(kept[0].copy, copy);
        } else {
            let result = chosen.write(&b.store, &|| Ok(()), |out| {
                change()?;
                out.write_all(b"complete")
            });
            let Err(failure) = result else {
                panic!("the reader was not told")
            };
            assert!(matches!(&failure, Failure::Kept(_, kept) if kept[0].copy == copy));
            let line = failure
                .report(&crate::shell::catalog::Strings::default())
                .line;
            assert!(
                line.starts_with("Saved.") && line.contains("book (original).docx"),
                "{line}"
            );
        }
        testing::clear();
        assert_eq!(fs::read(&path).unwrap(), b"complete");
        assert_eq!(fs::read(&copy).unwrap(), b"other's!");
    }
}

/// Writes over the file at `path` and puts its size and time back.
fn change_unseen(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let fact = witness::path_fact(path)?;
    let mut file = OpenOptions::new().write(true).open(path)?;
    let modified = file.metadata()?.modified()?;
    file.write_all(bytes)?;
    file.set_modified(modified)?;
    drop(file);
    assert_eq!(witness::path_fact(path)?, fact);
    Ok(())
}

/// The replacement gives both files another id. With `changes`, the replaced one also gets other bytes.
fn renumber_on_replace(folder: &Path, changes: bool) {
    testing::on("s4-exchange", || Err(io::Error::other(drill::Forced)));
    let folder = folder.to_owned();
    testing::on("s4-displaced", move || {
        for entry in fs::read_dir(&folder)? {
            let hidden = entry?.path();
            if hidden.extension().is_none_or(|kind| kind != "tmp") {
                continue;
            }
            let modified = fs::metadata(&hidden)?.modified()?;
            let mut bytes = fs::read(&hidden)?;
            if changes && bytes == b"approved" {
                bytes = b"other's!".into();
            }
            let next = hidden.with_extension("next");
            fs::write(&next, bytes)?;
            let file = OpenOptions::new().write(true).open(&next)?;
            file.set_modified(modified)?;
            drop(file);
            fs::rename(next, hidden)?;
        }
        Ok(())
    });
}

/// On FAT under Windows and on some shares a move gives a file another id. The content decides then.
#[test]
fn a_move_that_gives_another_id_is_no_change_of_the_file() {
    for (has_change_time, renumbers, changes) in [
        (false, false, false),
        (false, true, false),
        (false, true, true),
        (true, true, false),
        (true, true, true),
    ] {
        let b = Batch::new();
        let path = b.path("book.docx");
        fs::write(&path, b"approved").unwrap();
        if !has_change_time {
            testing::on("change-time", || Err(io::Error::other(drill::Forced)));
        }
        if renumbers {
            renumber_on_replace(path.parent().unwrap(), changes);
        }
        let result = b
            .select("book.docx")
            .write(&b.store, &|| Ok(()), |out| out.write_all(b"complete"));
        testing::clear();
        let copy = b.path("book (original).docx");
        if changes {
            // Where the volume moves the time too, the change shows before the export is in its place.
            let other = if matches!(&result, Err(Failure::Kept(_, kept)) if kept[0].exported) {
                assert_eq!(fs::read(&path).unwrap(), b"complete");
                &copy
            } else {
                assert!(result.is_err());
                assert!(!copy.exists());
                &path
            };
            assert_eq!(fs::read(other).unwrap(), b"other's!");
        } else {
            assert_eq!(fs::read(&path).unwrap(), b"complete");
            result.unwrap();
            assert!(!copy.exists());
        }
    }
}

/// The volume shows the time of the move for both files. Their bytes decide.
#[test]
fn a_move_that_shows_another_time_is_no_change_of_the_file() {
    for changes in [None, Some("target"), Some("replaced")] {
        let b = Batch::new();
        let path = b.path("book.docx");
        fs::write(&path, b"approved").unwrap();
        let folder = path.parent().unwrap().to_owned();
        testing::on("s4-exchange", || Err(io::Error::other(drill::Forced)));
        testing::on("s4-displaced", move || {
            for entry in fs::read_dir(&folder)? {
                let hidden = entry?.path();
                if hidden.extension().is_none_or(|kind| kind != "tmp") {
                    continue;
                }
                let is_replaced = fs::read(&hidden)? == b"approved";
                let mut file = OpenOptions::new().write(true).open(&hidden)?;
                let modified = file.metadata()?.modified()?;
                if changes == Some(if is_replaced { "replaced" } else { "target" }) {
                    file.write_all(b"other's!")?;
                }
                file.set_modified(modified + std::time::Duration::from_secs(6))?;
            }
            Ok(())
        });
        let result = b
            .select("book.docx")
            .write(&b.store, &|| Ok(()), |out| out.write_all(b"complete"));
        testing::clear();
        assert_eq!(result.is_ok(), changes.is_none(), "{changes:?}");
        let beside: Vec<Vec<u8>> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.file_name() != b.output.file_name())
            .filter_map(|path| fs::read(path).ok())
            .collect();
        if changes.is_none() {
            assert_eq!(beside, [b"complete"]);
        } else {
            assert!(beside.contains(&b"other's!".to_vec()), "{changes:?}");
        }
        if changes == Some("target") {
            assert!(beside.contains(&b"approved".to_vec()));
        }
    }
}

/// The process ends at each point of an export that gave its files another id. The next start settles it.
#[test]
fn an_interrupted_export_with_another_id_is_settled_at_the_next_start() {
    for (stop, is_remounted) in [
        ("export-installed", false),
        ("export-committed", false),
        ("export-installed", true),
        ("export-committed", true),
    ] {
        let b = Batch::new();
        let path = b.path("book.docx");
        fs::write(&path, b"approved").unwrap();
        let journal = OwnedScratch::create(&b.store.join("export-recovery")).unwrap();
        let mut files = [Entry::reserve(b.select("book.docx")).unwrap()];
        files[0].write(|file| file.write_all(b"complete")).unwrap();
        record(journal.path(), &files).unwrap();
        renumber_on_replace(path.parent().unwrap(), false);
        testing::on(stop, || Err(io::Error::other("the end")));
        let until = CancelUntil::Replacement;
        assert!(promote(&files, journal.path(), until, &|| Ok(())).is_err());
        testing::clear();
        let abandoned = journal.path().with_file_name("evb-job-abandoned");
        fs::create_dir(&abandoned).unwrap();
        File::create_new(abandoned.join(scratch::OWNER_FILE)).unwrap();
        for name in [PLAN, COMMIT] {
            if journal.path().join(name).exists() {
                fs::copy(journal.path().join(name), abandoned.join(name)).unwrap();
            }
        }
        drop(journal);
        if is_remounted {
            // The volume had another number when the record was written.
            let device = files[0].device;
            let plan = fs::read_to_string(abandoned.join(PLAN)).unwrap();
            let plan = plan
                .replace(&format!(":{device}:"), ":77:")
                .replace(&format!("\"device\":{device},"), "\"device\":77,");
            assert!(plan.contains("\"device\":77,") && plan.contains(":77:"));
            fs::write(abandoned.join(PLAN), plan).unwrap();
        }
        let kept = settled(&b.store);
        assert!(!abandoned.exists());
        assert_eq!(fs::read(&path).unwrap(), b"complete", "{stop}");
        let is_beside = stop == "export-installed";
        assert_eq!(kept.len(), usize::from(is_beside), "{stop}");
        for kept in &kept {
            assert_eq!(fs::read(&kept.copy).unwrap(), b"approved");
        }
        // The file, the store and the spool.
        let count = fs::read_dir(b.dir.path()).unwrap().count();
        assert_eq!(count, 3 + kept.len(), "{stop}");
    }
}

/// Another program writes over the first export before the batch fails, and puts its size and time back.
#[test]
fn an_export_changed_without_a_trace_survives_the_rollback() {
    for has_change_time in [true, false] {
        let b = Batch::new();
        let (journal, files) = b.prepare();
        if !has_change_time {
            testing::on("change-time", || Err(io::Error::other(drill::Forced)));
        }
        fail_second();
        let target = files[0].target.clone();
        testing::on("export-installed", move || change_unseen(&target, b"other"));
        let until = CancelUntil::CommitRecord;
        let result = promote(&files, journal.path(), until, &|| Ok(()));
        let Err(Failure::Kept(_, kept)) = finish(&files, journal.path(), result) else {
            panic!("the reader was not told")
        };
        assert_eq!(fs::read(b.path("one.png")).unwrap(), b"other");
        assert_eq!(kept[0].copy, b.path("one (original).png"));
        assert_eq!(fs::read(&kept[0].copy).unwrap(), b"old one.png");
        assert_eq!(fs::read(b.path("two.png")).unwrap(), b"old two.png");
    }
}

/// Another program writes into the replaced file before it is removed.
#[test]
fn a_replaced_file_changed_before_its_removal_is_kept() {
    let b = Batch::new();
    let path = b.path("book.docx");
    fs::write(&path, b"approved").unwrap();
    let folder = path.parent().unwrap().to_owned();
    testing::on("export-committed", move || {
        for entry in fs::read_dir(&folder)? {
            let hidden = entry?.path();
            if hidden.extension().is_some_and(|kind| kind == "tmp") {
                change_unseen(&hidden, b"other's!")?;
            }
        }
        Ok(())
    });
    let result = b
        .select("book.docx")
        .write(&b.store, &|| Ok(()), |out| out.write_all(b"complete"));
    assert!(matches!(&result, Err(Failure::Kept(_, kept)) if kept[0].exported));
    assert_eq!(fs::read(&path).unwrap(), b"complete");
    assert_eq!(
        fs::read(b.path("book (original).docx")).unwrap(),
        b"other's!"
    );
}

type Change = fn(&Path) -> io::Result<()>;

/// Another program writes into the replaced file while its bytes are checked, at each check of the export.
#[test]
fn a_replaced_file_written_during_its_check_is_kept() {
    let told = || {};
    let not_told = || testing::on("change-time", || Err(io::Error::other(drill::Forced)));
    // Longer, as long with another time, and as long with the old time: only the last change tells that one,
    // also where the clock is still in the step of the rename.
    let changes: [(Change, fn()); 6] = [
        (|path| fs::write(path, b"other's, longer"), told),
        (|path| fs::write(path, b"other's, longer"), not_told),
        (|path| fs::write(path, b"other's!"), told),
        (|path| fs::write(path, b"other's!"), not_told),
        (|path| change_unseen(path, b"other's!"), told),
        (|path| change_unseen(path, b"other's!"), testing::slow_clock),
    ];
    for (number, (change, change_time)) in changes.into_iter().enumerate() {
        let mut changed_at = 0;
        for at in 1..=8 {
            let b = Batch::new();
            let path = b.path("book.docx");
            fs::write(&path, b"approved").unwrap();
            let old = OpenOptions::new().write(true).open(&path).unwrap();
            let hour = std::time::Duration::from_secs(3600);
            old.set_modified(std::time::SystemTime::now() - hour)
                .unwrap();
            drop(old);
            change_time();
            let chosen = b.select("book.docx");
            std::thread::sleep(std::time::Duration::from_millis(20));
            let folder = path.parent().unwrap().to_owned();
            let bytes = std::rc::Rc::new(std::cell::RefCell::new(None));
            let (seen, mut checks) = (bytes.clone(), 0);
            testing::on("content-read", move || {
                checks += 1;
                for entry in fs::read_dir(&folder)? {
                    let hidden = entry?.path();
                    let is_hidden = hidden.extension().is_some_and(|kind| kind == "tmp");
                    if checks == at && is_hidden && fs::read(&hidden)? == b"approved" {
                        change(&hidden)?;
                        *seen.borrow_mut() = Some(fs::read(&hidden)?);
                    }
                }
                Ok(())
            });
            let result = chosen.write(&b.store, &|| Ok(()), |out| out.write_all(b"complete"));
            testing::clear();
            assert_eq!(fs::read(&path).unwrap(), b"complete");
            let Some(bytes) = bytes.take() else {
                result.unwrap();
                continue;
            };
            changed_at += 1;
            assert!(
                matches!(&result, Err(Failure::Kept(_, kept)) if kept[0].exported),
                "change {number} at check {at}: {result:?}"
            );
            assert_eq!(fs::read(b.path("book (original).docx")).unwrap(), bytes);
        }
        assert!(changed_at > 0);
    }
}

/// The files of one export wait for the clock together.
#[test]
fn an_export_of_many_files_waits_once_for_the_clock() {
    let b = Batch::new();
    let journal = OwnedScratch::create(&b.store.join("export-recovery")).unwrap();
    let mut files = Vec::new();
    for number in 0..100 {
        let name = format!("page-{number}.png");
        fs::write(b.path(&name), b"approved").unwrap();
        let mut entry = Entry::reserve(b.select(&name)).unwrap();
        entry.write(|file| file.write_all(b"complete")).unwrap();
        files.push(entry);
    }
    record(journal.path(), &files).unwrap();
    promote(
        &files,
        journal.path(),
        CancelUntil::CommitRecord,
        &|| Ok(()),
    )
    .unwrap();
    // One file is written after the first look at it. The others are not disturbed.
    let hidden = files[0].backup.clone();
    let mut reads = 0;
    let seen = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = seen.clone();
    let waits = std::rc::Rc::new(std::cell::Cell::new(0));
    let waited = waits.clone();
    testing::slow_clock();
    testing::on("clock-wait", move || {
        waited.set(waited.get() + 1);
        Ok(())
    });
    testing::on("content-read", move || {
        reads += 1;
        count.set(reads);
        if reads == 201 {
            change_unseen(&hidden, b"other's!")?;
        }
        Ok(())
    });
    let result = finish(&files, journal.path(), Ok(()));
    testing::clear();
    let Err(Failure::Kept(_, kept)) = result else {
        panic!("{result:?}");
    };
    assert_eq!(kept.len(), 1);
    assert_eq!(fs::read(&kept[0].copy).unwrap(), b"other's!");
    // The wait after the first looks, and one for the changed file.
    assert!(waits.get() <= 2, "{}", waits.get());
    // Two reads of each file, and those that the change repeats.
    assert!((400..=404).contains(&seen.get()), "{}", seen.get());
    for file in &files {
        assert_eq!(fs::read(&file.target).unwrap(), b"complete");
        assert!(!file.backup.exists());
    }
}

/// The same where the volume tells no last change, and its clock did not move: a second read finds the write.
#[test]
fn a_write_no_time_tells_during_a_check_is_found_by_the_second_read() {
    let b = Batch::new();
    let path = b.path("book.docx");
    fs::write(&path, b"approved").unwrap();
    let content = witness::content_of_path(&path, 8).unwrap();
    testing::on("change-time", || Err(io::Error::other(drill::Forced)));
    assert!(holds(&path, Some(&content)));
    let (target, mut is_written) = (path.clone(), false);
    testing::on("content-read", move || {
        if std::mem::replace(&mut is_written, true) {
            return Ok(());
        }
        change_unseen(&target, b"other's!")
    });
    assert!(!holds(&path, Some(&content)));
    testing::clear();
    assert_eq!(fs::read(&path).unwrap(), b"other's!");
}

/// Another program writes into the staged export while its bytes are checked.
#[test]
fn a_staged_export_written_during_its_check_is_not_removed() {
    let b = Batch::new();
    let (_journal, files) = b.prepare();
    let temp = files[0].temp.clone();
    testing::on("content-read", move || fs::write(&temp, b"another length"));
    assert!(
        files[0]
            .settle(&Looks::default(), Reached::Failure, &mut Vec::new(), None)
            .is_err()
    );
    testing::clear();
    assert_eq!(fs::read(&files[0].temp).unwrap(), b"another length");
    assert_eq!(fs::read(&files[0].target).unwrap(), b"old one.png");
}

/// The volume answers a swap with success, but renames over the replaced file. A batch that fails later then
/// leaves this export where it is: without it the reader has neither version.
#[cfg(unix)]
#[test]
fn an_export_whose_swap_lost_the_replaced_file_stays() {
    for fails in [false, true] {
        let b = Batch::new();
        let path = b.path("book.docx");
        fs::write(&path, b"approved").unwrap();
        testing::swap_renames_over(&path);
        if fails {
            testing::on("export-installed", || Err(io::Error::other("full")));
        }
        let result = b
            .select("book.docx")
            .write(&b.store, &|| Ok(()), |out| out.write_all(b"complete"));
        testing::clear();
        assert_eq!(result.is_err(), fails);
        assert_eq!(fs::read(&path).unwrap(), b"complete");
        // The file, the store and the spool.
        assert_eq!(fs::read_dir(b.dir.path()).unwrap().count(), 3);
    }
}

/// Another program changes the file between the reader's choice and the export, and puts its size and time back.
#[test]
fn a_chosen_file_changed_without_a_trace_before_the_export_is_kept() {
    for has_change_time in [true, false] {
        let b = Batch::new();
        let path = b.path("book.docx");
        fs::write(&path, b"approved").unwrap();
        if !has_change_time {
            testing::on("change-time", || Err(io::Error::other(drill::Forced)));
        }
        // A second write can fall in the very same step of the filesystem clock.
        testing::slow_clock();
        let chosen = b.select("book.docx");
        change_unseen(&path, b"other's!").unwrap();
        let result = chosen.write(&b.store, &|| Ok(()), |out| out.write_all(b"complete"));
        testing::clear();
        assert!(matches!(&result, Err(Failure::Kept(_, kept)) if kept[0].exported));
        assert_eq!(fs::read(&path).unwrap(), b"complete");
        assert_eq!(
            fs::read(b.path("book (original).docx")).unwrap(),
            b"other's!"
        );
    }
}

/// Another program writes to the new name before the export is done: that is no success, and its file stays.
#[test]
fn an_export_replaced_before_it_is_done_is_no_success() {
    for (point, bytes) in [
        ("export-installed", b"other's!".as_slice()),
        ("export-committed", b"other's!"),
        ("export-committed", b"another length"),
    ] {
        let b = Batch::new();
        let path = b.path("book.docx");
        let target = path.clone();
        testing::on(point, move || fs::write(&target, bytes));
        let result = b
            .select("book.docx")
            .write(&b.store, &|| Ok(()), |out| out.write_all(b"complete"));
        testing::clear();
        assert!(matches!(result, Err(Failure::Failed(error)) if replace::is_changed(&error)));
        assert_eq!(fs::read(&path).unwrap(), bytes);
        // The file, the store and the spool.
        assert_eq!(fs::read_dir(b.dir.path()).unwrap().count(), 3);
    }
}

/// A crash left the export under two names. Only the target that is the export goes with the rollback, not a file
/// of another program with the same bytes.
#[test]
fn a_file_with_the_bytes_of_the_export_that_took_its_place_stays() {
    for replaced in [false, true] {
        let b = Batch::new();
        let target = b.path("new.png");
        let mut entry = Entry::reserve(b.select("new.png")).unwrap();
        entry
            .stage(&mut File::open(&b.output).unwrap(), 5, &mut [0; 3], &|| {
                Ok(())
            })
            .unwrap();
        // The second link is still counted when the target is another file already.
        let second = if replaced {
            b.path("second")
        } else {
            target.clone()
        };
        if fs::hard_link(&entry.temp, second).is_err() {
            return;
        }
        if replaced {
            fs::write(&target, b"first").unwrap();
        }
        let found = entry
            .settle(&Looks::default(), Reached::Failure, &mut Vec::new(), None)
            .unwrap();
        assert_eq!(found == Found::Export, !replaced);
        assert!(!entry.temp.exists());
        assert_eq!(target.exists(), replaced);
    }
}

/// Another program writes into the staged export, and puts its size and time back.
#[test]
fn a_staged_export_changed_without_a_trace_is_not_removed() {
    let b = Batch::new();
    let (_journal, files) = b.prepare();
    change_unseen(&files[0].temp, b"other").unwrap();
    assert!(
        files[0]
            .settle(&Looks::default(), Reached::Failure, &mut Vec::new(), None)
            .is_err()
    );
    assert_eq!(fs::read(&files[0].temp).unwrap(), b"other");
    assert_eq!(fs::read(&files[0].target).unwrap(), b"old one.png");
}

#[cfg(unix)]
#[test]
fn a_share_without_a_full_sync_takes_an_export_and_a_disk_error_stops_it() {
    let batch = Batch::new();
    let first = batch.path("out-001.png");
    fs::write(&first, b"old").unwrap();
    testing::full_sync_answers(testing::EIO);
    assert!(batch.publish(&|| Ok(())).is_err());
    assert_eq!(fs::read(&first).unwrap(), b"old");
    assert!(!batch.path("out-002.png").exists());
    fs::remove_file(&first).unwrap();

    testing::full_sync_answers(testing::ENOTSUP);
    let written = batch.publish(&|| Ok(())).unwrap();
    assert_eq!(fs::read(&written[0]).unwrap(), b"first");
    assert_eq!(fs::read(&written[1]).unwrap(), b"second");
}

/// Without the locks of the names it takes the common one. Without that nobody can tell who else writes.
#[test]
fn an_export_needs_the_common_lock_and_not_those_of_the_names() {
    use crate::store::name_locks::{self, COMMON, FOLDER};
    let b = Batch::new();
    let state = b.dir.path().join("state");
    fs::create_dir(&state).unwrap();
    name_locks::begin(&state);
    fs::create_dir(state.join(COMMON)).unwrap();
    let Err(Failure::Failed(refused)) = b.publish(&|| Ok(())) else {
        panic!("an export went on without a lock");
    };
    assert_eq!(name_locks::unknown(&refused), Some(&*state));
    assert!(!b.path("out-001.png").exists() && !b.path("out-002.png").exists());
    fs::remove_dir(state.join(COMMON)).unwrap();

    fs::write(state.join(FOLDER), b"in the way").unwrap();
    let outputs = b.publish(&|| Ok(())).unwrap();
    assert_eq!(fs::read(&outputs[0]).unwrap(), b"first");
    assert_eq!(fs::read(&outputs[1]).unwrap(), b"second");
    assert_eq!(fs::read(state.join(FOLDER)).unwrap(), b"in the way");
}
