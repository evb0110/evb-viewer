//! Changes another program makes around a Save without changing the size, the time or the file id, and the
//! attributes a reader gives a file.

use super::super::publication::{Destination, Expected};
use super::*;

/// Changes `path` in place and puts its time back. No metadata the store compares tells.
fn change_in_place(path: &Path) -> io::Result<Vec<u8>> {
    use std::io::Write;
    let fact = witness::path_fact(path)?;
    let mut bytes = fs::read(path)?;
    bytes[10] ^= 1;
    let mut file = fs::OpenOptions::new().write(true).open(path)?;
    let modified = file.metadata()?.modified()?;
    file.write_all(&bytes)?;
    file.set_modified(modified)?;
    drop(file);
    assert_eq!(witness::path_fact(path)?, fact);
    Ok(bytes)
}

fn changed(bytes: &[u8]) -> Vec<u8> {
    let mut bytes = bytes.to_vec();
    bytes[10] ^= 1;
    bytes
}

pub(super) fn change_at(point: &str, path: &Path) {
    let path = path.to_owned();
    hooks::on(point, move || {
        change_in_place(&path)?;
        drill::point("foreign-written")
    });
}

fn rewrite(doc: &mut DocumentDirectory, bytes: &[u8]) {
    let expected = doc.state().current.map(|current| current.id);
    let result = doc.mutate(
        expected,
        Mutation::new(Change::Rewrite {
            source: Source::Bytes(bytes),
            imported: false,
            open_only: false,
            destination: None,
        }),
    );
    assert!(matches!(result, Ok(MutationResult::Committed(_))));
}

pub(super) fn no_exchange() {
    hooks::on("s4-exchange", || Err(io::Error::other(drill::Forced)));
}

fn assert_kept(result: &SaveResult, name: &str, bytes: &[u8]) {
    let SaveResult::Saved {
        kept_original: Some(kept),
        ..
    } = result
    else {
        panic!("the other program's bytes were not kept: {result:?}");
    };
    assert_eq!(kept.kept.file_name().unwrap(), name);
    assert_eq!(fs::read(&kept.kept).unwrap(), bytes);
}

#[test]
fn a_save_keeps_a_change_no_metadata_shows() {
    for exchange in [true, false] {
        for point in [None, Some("s3-staged"), Some("s4-checked")] {
            let fixture = Fixture::new("unseen-change");
            let book = fixture.file("Book.pdf", ORIGINAL);
            let mut doc = fixture.open_from(&book);
            append(&mut doc, EDIT_A);
            match point {
                None => drop(change_in_place(&book).unwrap()),
                Some(point) => change_at(point, &book),
            }
            if !exchange {
                no_exchange();
            }
            let result = save(&mut doc);
            hooks::clear();
            // Only a write after the final comparison can be displaced.
            if point != Some("s4-checked") {
                assert!(matches!(result, SaveResult::Conflict { .. }), "{result:?}");
                assert_eq!(fs::read(&book).unwrap(), changed(ORIGINAL));
                assert_eq!(fixture.beside(), ["Book.pdf"]);
                assert!(doc.state().dirty);
                continue;
            }
            assert_kept(&result, "Book (original).pdf", &changed(ORIGINAL));
            assert_eq!(fs::read(&book).unwrap(), concat(&[ORIGINAL, EDIT_A]));
            assert_eq!(fixture.beside(), ["Book (original).pdf", "Book.pdf"]);
            assert!(!doc.state().dirty);
        }
    }
}

/// The version to compare with is then the last saved one, however many changes followed it.
/// A baseline from the predecessor names its content. Save compares the file with it before replacing, so
/// another version stays in its place, even under the same size, time and file number.
#[test]
fn a_save_never_replaces_other_bytes_than_a_baseline_names() {
    for (case, other, same_numbers) in [
        ("unchanged", false, true),
        ("same numbers", true, true),
        ("other time", true, false),
    ] {
        let fixture = Fixture::new("foreign-named-content");
        let path = fixture.file("a.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&path);
        let named = witness::file_witness(&path, true).unwrap().unwrap();
        doc.rebaseline(named).unwrap();
        if other {
            change_in_place(&path).unwrap();
        }
        if !same_numbers {
            let file = fs::File::options().write(true).open(&path).unwrap();
            let later = file.metadata().unwrap().modified().unwrap() + Duration::from_secs(60);
            file.set_modified(later).unwrap();
        }
        let present = fs::read(&path).unwrap();
        assert_eq!(present != ORIGINAL, other, "{case}");
        // The app commits a whole new version, which does not read the destination.
        rewrite(&mut doc, EXTERNAL);
        if !other {
            assert_saved(&save(&mut doc));
            assert_eq!(fs::read(&path).unwrap(), EXTERNAL, "{case}");
            continue;
        }
        for _ in 0..2 {
            let refused = save(&mut doc);
            assert!(
                matches!(
                    refused,
                    SaveResult::Conflict {
                        kept_original: None,
                        ..
                    }
                ),
                "{case}: {refused:?}"
            );
            assert_eq!(fs::read(&path).unwrap(), present, "{case}");
            assert_eq!(fixture.beside(), ["a.pdf"], "{case}");
            assert_eq!(current_bytes(&doc), EXTERNAL, "{case}: the edit stays");
        }
        // Save As gives the document a file of its own, and Save works again.
        let copy = fixture.files.join("b.pdf");
        assert_saved(&save_as(&mut doc, &copy).unwrap());
        append(&mut doc, EDIT_A);
        assert_saved(&save(&mut doc));
        assert_eq!(fs::read(&copy).unwrap(), concat(&[EXTERNAL, EDIT_A]));
        assert_eq!(fs::read(&path).unwrap(), present, "{case}");
    }
}

/// The baselines of this app name no content, but the directory describes the opened version beside them.
/// That proof decides also where size, time and file number are the same.
#[test]
fn a_described_version_is_judged_by_its_bytes() {
    let fixture = Fixture::new("foreign-described");
    let path = fixture.file("a.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&path);
    let baseline = doc.snapshot().baseline.clone().unwrap();
    assert_eq!(witness::content_fact(&baseline), None);
    let content = witness::content_of_path(&path, ORIGINAL.len() as u64).unwrap();
    doc.describe_opened(&content, None, None).unwrap();
    assert_eq!(
        doc.judge_destination().unwrap(),
        Destination::Same(baseline)
    );
    let other = change_in_place(&path).unwrap();
    assert_eq!(doc.judge_destination().unwrap(), Destination::Other);
    // Nor does a Save take those bytes for the opened version and put them under the edits.
    let result = doc
        .save(SaveOptions {
            commit: Some(Mutation::new(Change::Append(EDIT_A))),
            ..SaveOptions::default()
        })
        .unwrap();
    assert!(matches!(result, SaveResult::Conflict { .. }), "{result:?}");
    assert_eq!(fs::read(&path).unwrap(), other);
}

#[test]
fn a_later_save_compares_with_the_last_saved_version() {
    for foreign in [true, false] {
        let fixture = Fixture::new("unseen-later");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&book);
        rewrite(&mut doc, EDIT_A);
        assert_saved(&save(&mut doc));
        rewrite(&mut doc, EDIT_B);
        rewrite(&mut doc, EXTERNAL);
        doc.retain(&[]).unwrap();
        if foreign {
            change_in_place(&book).unwrap();
        }
        drop(doc);
        let mut doc = fixture.reopen();
        let result = save(&mut doc);
        if foreign {
            // The saved revision still proves the previous content.
            assert!(matches!(result, SaveResult::Conflict { .. }), "{result:?}");
            assert_eq!(fs::read(&book).unwrap(), changed(EDIT_A));
            fs::write(&book, EDIT_A).unwrap();
            assert_saved(&save(&mut doc));
        } else {
            assert_saved(&result);
            assert_eq!(fixture.beside(), ["Book.pdf"]);
        }
        assert_eq!(fs::read(&book).unwrap(), EXTERNAL);
        // The version that was replaced needs no copy any more.
        rewrite(&mut doc, EDIT_A);
        doc.retain(&[]).unwrap();
        assert_eq!(store_files(&fixture).len(), 2);
    }
}

/// Another program can write the same bytes again under a new file id: nothing of its work is lost.
#[test]
fn a_replaced_file_with_the_known_bytes_leaves_no_copy() {
    let fixture = Fixture::new("same-bytes");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);
    let racing = book.clone();
    hooks::on("s4-checked", move || {
        let next = racing.with_extension("next");
        fs::write(&next, ORIGINAL)?;
        fs::rename(next, &racing)
    });
    let result = save(&mut doc);
    hooks::clear();
    assert_saved(&result);
    assert_eq!(fixture.beside(), ["Book.pdf"]);
}

/// The file changes just after the publish checks it, then the process is killed at each later step.
#[test]
fn a_crash_around_the_swap_keeps_a_change_no_metadata_shows() {
    let mut cases = vec![
        ("save-foreign", "foreign-written", false),
        ("save-foreign", "s4-replaced", true),
        ("save-foreign", "s5-before-acknowledge", true),
        ("save-foreign-sequence", "s4-displaced", false),
        ("save-foreign-sequence", "s4-replaced", true),
    ];
    if exchange_supported() {
        cases.push(("save-foreign", "s4-exchanged", true));
    }
    let edited = concat(&[ORIGINAL, EDIT_A]);
    for (scenario, point, swapped) in cases {
        let (fixture, book) = drill("unseen-crash", scenario, point);
        let kept = fixture.files.join("Book (original).pdf");
        let mut doc = fixture.reopen();
        if !swapped {
            assert_eq!(fs::read(&book).unwrap(), changed(ORIGINAL), "{point}");
            assert!(!kept.exists() && doc.state().dirty, "{point}");
            // The retry can see the outside change before it swaps.
            assert!(matches!(save(&mut doc), SaveResult::Conflict { .. }));
            assert_eq!(fs::read(&book).unwrap(), changed(ORIGINAL));
            assert!(!kept.exists() && doc.state().dirty);
            continue;
        }
        assert_eq!(fs::read(&book).unwrap(), edited, "{scenario} {point}");
        assert_eq!(fs::read(&kept).unwrap(), changed(ORIGINAL), "{point}");
        assert!(!doc.state().dirty, "{scenario} {point}");
        assert_eq!(
            fixture.beside(),
            [
                ".0123456789abcdef.tmp",
                "Book (original).pdf",
                "Book.pdf",
                "Other.pdf"
            ],
            "{scenario} {point}"
        );
    }
}

/// Save As over an existing file replaces the version the reader approved, not a later one.
#[test]
fn save_as_keeps_a_change_no_metadata_shows() {
    let fixture = Fixture::new("unseen-as");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let target = fixture.file("Copy.pdf", EXTERNAL);
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);
    change_at("s3-staged", &target);
    let expected = Expected::Version(witness::path_fact(&target).unwrap().unwrap());
    let result = doc.save(SaveOptions {
        expected: doc.state().current.map(|current| current.id),
        save_as: Some(&target),
        save_as_expected: expected,
        ..SaveOptions::default()
    });
    hooks::clear();
    // The picker proof no longer matches at the final check.
    assert!(matches!(result.unwrap(), SaveResult::Conflict { .. }));
    assert_eq!(fs::read(&target).unwrap(), changed(EXTERNAL));
    assert_eq!(fixture.beside(), ["Book.pdf", "Copy.pdf"]);

    for (foreign, scenario) in [(true, "save-as-foreign"), (false, "save-as-approved")] {
        for point in ["s4-replaced", "s5-before-acknowledge"] {
            let (fixture, _) = drill("unseen-as-crash", scenario, point);
            let doc = fixture.reopen();
            let other = fixture.files.join("Other.pdf");
            assert_eq!(fs::read(&other).unwrap(), concat(&[ORIGINAL, EDIT_A]));
            assert_eq!(doc.state().destination, Some(resolved(&other)));
            let kept = fixture.files.join("Other (original).pdf");
            let done = point == "s5-before-acknowledge";
            assert_eq!(kept.exists(), foreign || !done, "{scenario} {point}");
            if kept.exists() {
                let bytes = if foreign {
                    changed(EXTERNAL)
                } else {
                    EXTERNAL.to_vec()
                };
                assert_eq!(fs::read(&kept).unwrap(), bytes, "{scenario} {point}");
            }
        }
    }
}

/// The reader approves the file as the dialog found it. A change before the Save reads its bytes moves the
/// time of the last change, which no program can put back: the Save asks again and replaces nothing.
#[test]
fn save_as_refuses_a_file_changed_right_after_the_dialog() {
    for foreign in [true, false] {
        let fixture = Fixture::new("unseen-approval");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let target = fixture.file("Copy.pdf", EXTERNAL);
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        let approved = witness::approval(&target).unwrap();
        // Systems stamp the change with a clock that ticks every few milliseconds.
        std::thread::sleep(Duration::from_millis(50));
        if foreign {
            change_in_place(&target).unwrap();
        }
        let result = doc.save(SaveOptions {
            expected: doc.state().current.map(|current| current.id),
            save_as: Some(&target),
            save_as_expected: Expected::Version(approved.clone().unwrap()),
            ..SaveOptions::default()
        });
        assert_ne!(witness::approval(&target).unwrap(), approved);
        if foreign {
            assert!(matches!(
                result,
                Ok(SaveResult::Conflict {
                    kept_original: None,
                    ..
                })
            ));
            assert_eq!(fs::read(&target).unwrap(), changed(EXTERNAL));
        } else {
            assert_saved(&result.unwrap());
            assert_eq!(fs::read(&target).unwrap(), concat(&[ORIGINAL, EDIT_A]));
        }
        assert_eq!(fixture.beside(), ["Book.pdf", "Copy.pdf"]);
        assert_eq!(fs::read(&book).unwrap(), ORIGINAL);
    }
}

/// Changes `path` without a trace in size, time or id. The change time moves in steps of some milliseconds.
fn change_later(point: &str, path: &Path) {
    let path = path.to_owned();
    hooks::on(point, move || {
        std::thread::sleep(Duration::from_millis(50));
        change_in_place(&path).map(drop)
    });
}

/// Another program writes into the replaced version while its bytes are compared, before it would be removed.
/// Also in the same step of the clock as the rename, where no time tells.
#[test]
fn a_replaced_version_written_during_its_comparison_is_kept() {
    for case in 0..80 {
        let [save_as, longer, clock_stands] = [1, 2, 4].map(|bit| case & bit != 0);
        let case = format!("{case}: {save_as}, {longer}, {clock_stands}");
        let fixture = Fixture::new("written-while-compared");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let other = fixture.file("Other.pdf", EXTERNAL);
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        let (target, old) = if save_as {
            (&other, EXTERNAL)
        } else {
            (&book, ORIGINAL)
        };
        if clock_stands {
            hooks::stop_clock();
        }
        let chosen = witness::choice(target).unwrap().unwrap().0;
        let displaced = publication::displaced_path(target);
        let mut is_written = false;
        hooks::on("content-read", move || {
            if is_written || !displaced.exists() {
                return Ok(());
            }
            is_written = true;
            if longer {
                fs::write(&displaced, concat(&[old, EDIT_B]))
            } else {
                change_in_place(&displaced).map(drop)
            }
        });
        let result = doc.save(SaveOptions {
            expected: doc.state().current.map(|current| current.id),
            save_as: save_as.then_some(target.as_path()),
            save_as_expected: if save_as {
                Expected::Version(chosen)
            } else {
                Expected::Any
            },
            ..SaveOptions::default()
        });
        hooks::clear();
        let Ok(SaveResult::Saved { kept_original, .. }) = result else {
            panic!("{case}: {result:?}");
        };
        assert_eq!(fs::read(target).unwrap(), concat(&[ORIGINAL, EDIT_A]));
        let expected = if longer {
            concat(&[old, EDIT_B])
        } else {
            changed(old)
        };
        let kept = kept_original.map(|kept| fs::read(&kept.kept).unwrap());
        assert_eq!(kept, Some(expected), "{case}");
    }
}

/// Another program writes the new file before the Save is written down as done. These bytes are not the
/// document's: it stays unsaved, and the version before the Save stays while it is still there.
#[test]
fn a_change_between_the_replacement_and_the_acknowledgement_is_no_save() {
    for (point, exchange, has_change_time) in [
        ("s4-replaced", true, true),
        ("s4-replaced", false, true),
        ("s4-replaced", true, false),
        ("s5-before-acknowledge", true, true),
        ("s5-before-acknowledge", true, false),
    ] {
        let case = format!("{point}, {exchange}, {has_change_time}");
        let fixture = Fixture::new("unseen-after");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        change_later(point, &book);
        if !exchange {
            no_exchange();
        }
        if !has_change_time {
            hooks::on("change-time", || Err(io::Error::other(drill::Forced)));
        }
        let result = save(&mut doc);
        hooks::clear();
        let SaveResult::Conflict { kept_original, .. } = result else {
            panic!("{case}: {result:?}");
        };
        assert!(doc.state().dirty, "{case}");
        assert_eq!(
            fs::read(&book).unwrap(),
            changed(&concat(&[ORIGINAL, EDIT_A])),
            "{case}"
        );
        // Right before the acknowledgement the version the document knows byte for byte is gone.
        let kept = kept_original.map(|kept| fs::read(&kept.kept).unwrap());
        let expected = (point == "s4-replaced").then(|| ORIGINAL.to_vec());
        assert_eq!(kept, expected, "{case}");
        assert_eq!(current_bytes(&doc), concat(&[ORIGINAL, EDIT_A]), "{case}");
    }
}

/// A sync program marks the new file, or the volume tells no change time: the bytes are still the document's.
#[test]
fn a_new_file_with_the_documents_bytes_is_saved() {
    for has_change_time in [true, false] {
        for point in ["s4-replaced", "s5-before-acknowledge"] {
            let fixture = Fixture::new("marked-after");
            let book = fixture.file("Book.pdf", ORIGINAL);
            let mut doc = fixture.open_from(&book);
            append(&mut doc, EDIT_A);
            if has_change_time {
                let book = book.clone();
                hooks::on(point, move || touch(&book));
            } else {
                hooks::on("change-time", || Err(io::Error::other(drill::Forced)));
            }
            let result = save(&mut doc);
            hooks::clear();
            assert_saved(&result);
            assert!(!doc.state().dirty);
            assert_eq!(fixture.beside(), ["Book.pdf"]);
        }
    }
}

fn touch(path: &Path) -> io::Result<()> {
    std::thread::sleep(Duration::from_millis(50));
    let file = fs::OpenOptions::new().write(true).open(path)?;
    file.set_modified(file.metadata()?.modified()?)
}

/// Moves the time of the file, as FAT on macOS 15 does by itself some seconds after a rename, and with
/// `writes` also changes its bytes, not its length.
fn show_another_time(path: &Path, writes: bool) -> io::Result<()> {
    if writes {
        change_in_place(path)?;
    }
    let file = fs::OpenOptions::new().write(true).open(path)?;
    file.set_modified(file.metadata()?.modified()? + Duration::from_secs(6))
}

/// The volume shows another time after the replacement: at once, while the new file is read, or later. Its bytes
/// decide, before the replaced version is removed.
#[test]
fn a_new_file_under_another_time_is_judged_by_its_bytes() {
    for has_change_time in [true, false] {
        for exchange in [true, false] {
            for point in ["s4-replaced", "installed-compared", "s5-before-acknowledge"] {
                for writes in [false, true] {
                    let case = format!("{has_change_time} {exchange} {point} {writes}");
                    let fixture = Fixture::new("late-time");
                    let book = fixture.file("Book.pdf", ORIGINAL);
                    let mut doc = fixture.open_from(&book);
                    append(&mut doc, EDIT_A);
                    if !exchange {
                        no_exchange();
                    }
                    if !has_change_time {
                        hooks::on("change-time", || Err(io::Error::other(drill::Forced)));
                    }
                    if point == "installed-compared" {
                        let moved = book.clone();
                        hooks::on("s4-replaced", move || show_another_time(&moved, false));
                    }
                    let shown = book.clone();
                    let mut first = true;
                    hooks::on(point, move || {
                        if std::mem::take(&mut first) {
                            show_another_time(&shown, writes)?;
                        }
                        Ok(())
                    });
                    let result = save(&mut doc);
                    hooks::clear();
                    if writes {
                        let SaveResult::Conflict { kept_original, .. } = result else {
                            panic!("{case}: {result:?}");
                        };
                        let kept = kept_original.map(|kept| fs::read(&kept.kept).unwrap());
                        let expected =
                            (point != "s5-before-acknowledge").then(|| ORIGINAL.to_vec());
                        assert_eq!(kept, expected, "{case}");
                        assert!(doc.state().dirty, "{case}");
                        continue;
                    }
                    assert_saved(&result);
                    assert!(!doc.state().dirty, "{case}");
                    assert_eq!(
                        doc.state().baseline,
                        witness::path_fact(&book).unwrap(),
                        "{case}"
                    );
                    append(&mut doc, EDIT_B);
                    assert_saved(&save(&mut doc));
                    assert_eq!(
                        fs::read(&book).unwrap(),
                        concat(&[ORIGINAL, EDIT_A, EDIT_B])
                    );
                    assert_eq!(fixture.beside(), ["Book.pdf"], "{case}");
                }
            }
        }
    }
}

/// The time moves after the Save was done, up to the next replacement. The next Save reads the file then and
/// refuses other bytes before it moves anything. It refuses a file it cannot read, too.
#[test]
fn the_next_save_judges_a_file_under_another_time_by_its_bytes() {
    for point in [None, Some("s3-staged")] {
        for (writes, unreadable) in [(false, false), (true, false), (false, true)] {
            let case = format!("{point:?} {writes} {unreadable}");
            let fixture = Fixture::new("late-time-next");
            let book = fixture.file("Book.pdf", ORIGINAL);
            let mut doc = fixture.open_from(&book);
            append(&mut doc, EDIT_A);
            assert_saved(&save(&mut doc));
            append(&mut doc, EDIT_B);
            let shown = book.clone();
            let show = move || {
                show_another_time(&shown, writes)?;
                if unreadable {
                    let mut fails = true;
                    hooks::on("content-read", move || {
                        if std::mem::take(&mut fails) {
                            return Err(io::Error::from_raw_os_error(5));
                        }
                        Ok(())
                    });
                }
                Ok(())
            };
            match point {
                None => show().unwrap(),
                Some(point) => hooks::on(point, show),
            }
            let state = doc.state();
            let result = doc.save(SaveOptions {
                expected: state.current.map(|current| current.id),
                byte_revision: Some(state.byte_revision),
                ..SaveOptions::default()
            });
            hooks::clear();
            let saved = concat(&[ORIGINAL, EDIT_A]);
            let edited = concat(&[ORIGINAL, EDIT_A, EDIT_B]);
            assert_eq!(fixture.beside(), ["Book.pdf"], "{case}");
            assert_eq!(current_bytes(&doc), edited, "{case}");
            let found = fs::read(&book).unwrap();
            if writes {
                assert!(
                    matches!(
                        result,
                        Ok(SaveResult::Conflict {
                            kept_original: None,
                            ..
                        })
                    ),
                    "{case}: {result:?}"
                );
                assert_eq!(found, changed(&saved), "{case}");
            } else if unreadable {
                assert!(result.is_err(), "{case}: {result:?}");
                assert_eq!(found, saved, "{case}");
                assert_saved(&save(&mut doc));
            } else {
                assert_saved(&result.unwrap());
                assert_eq!(found, edited, "{case}");
            }
        }
    }
}

/// The app ended before it wrote the Save down, and the volume showed another time since.
#[test]
fn a_start_judges_a_save_under_another_time_by_its_bytes() {
    for writes in [false, true] {
        let fixture = Fixture::new("late-time-start");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        hooks::on("s5-before-acknowledge", || {
            Err(io::Error::from_raw_os_error(28))
        });
        save(&mut doc);
        hooks::clear();
        assert!(doc.snapshot().pending_publish.is_some());
        drop(doc);
        show_another_time(&book, writes).unwrap();
        let doc = fixture.reopen();
        assert_eq!(doc.state().dirty, writes);
        assert_eq!(fixture.beside(), ["Book.pdf"]);
    }
}

/// The change time moved, so the new file is read once more. What happens to it meanwhile counts too.
#[test]
fn a_change_while_the_new_file_is_compared_is_no_save() {
    // A write; a mark on the first reading only; a mark on every reading.
    for (writes, marks) in [(true, 0), (false, 1), (false, 9)] {
        let fixture = Fixture::new("changed-in-comparison");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        let marked = book.clone();
        hooks::on("s4-replaced", move || touch(&marked));
        let read = book.clone();
        let mut readings = 0;
        hooks::on("installed-compared", move || {
            readings += 1;
            if writes && readings == 1 {
                std::thread::sleep(Duration::from_millis(50));
                change_in_place(&read)?;
            } else if readings <= marks {
                touch(&read)?;
            }
            Ok(())
        });
        let result = save(&mut doc);
        hooks::clear();
        if marks == 1 {
            assert_saved(&result);
            assert_eq!(fixture.beside(), ["Book.pdf"]);
            continue;
        }
        let SaveResult::Conflict {
            kept_original: Some(kept),
            ..
        } = result
        else {
            panic!("{writes}, {marks}: {result:?}");
        };
        assert_eq!(fs::read(&kept.kept).unwrap(), ORIGINAL);
        assert!(doc.state().dirty);
        let edited = concat(&[ORIGINAL, EDIT_A]);
        let expected = if writes { changed(&edited) } else { edited };
        assert_eq!(fs::read(&book).unwrap(), expected);
    }
}

/// Another program writes the new file while its bytes are compared, and the volume tells no change time. Before
/// the replaced version is removed, and once more before the document counts as saved.
#[test]
fn a_change_no_metadata_shows_while_the_new_file_is_compared_is_no_save() {
    for (reading, clock_stands) in [(1, false), (3, false), (1, true)] {
        let fixture = Fixture::new("unseen-in-comparison");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        if clock_stands {
            hooks::stop_clock();
            // Another time on the volume makes the Save read the file.
            let shown = book.clone();
            hooks::on("s4-replaced", move || show_another_time(&shown, false));
        } else {
            hooks::on("change-time", || Err(io::Error::other(drill::Forced)));
        }
        let written = book.clone();
        let mut readings = 0;
        hooks::on("installed-compared", move || {
            readings += 1;
            if readings == reading {
                change_in_place(&written)?;
            }
            Ok(())
        });
        let result = save(&mut doc);
        hooks::clear();
        let SaveResult::Conflict { kept_original, .. } = result else {
            panic!("{reading}: {result:?}");
        };
        let kept = kept_original.map(|kept| fs::read(&kept.kept).unwrap());
        assert_eq!(kept, (reading == 1).then(|| ORIGINAL.to_vec()), "{reading}");
        assert!(doc.state().dirty, "{reading}");
        let edited = concat(&[ORIGINAL, EDIT_A]);
        assert_eq!(fs::read(&book).unwrap(), changed(&edited), "{reading}");
        assert_eq!(current_bytes(&doc), edited, "{reading}");
    }
}

/// The app ended before it wrote the Save down. At the next start another program writes the file while it is read.
#[test]
fn a_change_while_a_start_reads_the_new_file_is_no_save() {
    for clock in ["moves", "stands", "is not told"] {
        let fixture = Fixture::new("changed-at-start");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        hooks::on("s5-before-acknowledge", || {
            Err(io::Error::from_raw_os_error(28))
        });
        save(&mut doc);
        hooks::clear();
        assert!(doc.snapshot().pending_publish.is_some());
        drop(doc);
        match clock {
            "stands" => hooks::stop_clock(),
            "is not told" => hooks::on("change-time", || Err(io::Error::other(drill::Forced))),
            _ => {}
        }
        let written = book.clone();
        let mut is_written = false;
        hooks::on("content-read", move || {
            if !std::mem::replace(&mut is_written, true) {
                change_in_place(&written)?;
            }
            Ok(())
        });
        let doc = fixture.reopen();
        hooks::clear();
        let edited = concat(&[ORIGINAL, EDIT_A]);
        assert_eq!(fs::read(&book).unwrap(), changed(&edited));
        assert!(doc.state().dirty, "{clock}");
        assert_eq!(current_bytes(&doc), edited);
        assert_eq!(fixture.beside(), ["Book.pdf"]);
    }
}

/// An outside write in the same clock tick as our swap shares its stamp even much later.
#[test]
fn a_second_save_refuses_an_outside_write_in_the_tick_of_the_first_swap() {
    let fixture = Fixture::new("same-tick");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);
    hooks::on("s4-checked", || {
        hooks::stop_clock();
        Ok(())
    });
    assert_saved(&save(&mut doc));
    let other = change_in_place(&book).unwrap();
    hooks::let_time_pass();
    append(&mut doc, EDIT_B);
    let result = save(&mut doc);
    hooks::clear();
    assert!(matches!(result, SaveResult::Conflict { .. }), "{result:?}");
    assert_eq!(fs::read(&book).unwrap(), other);
    assert_eq!(fixture.beside(), ["Book.pdf"]);
}

#[test]
fn a_save_nothing_disturbs_does_not_read_the_new_file() {
    for exchange in [true, false] {
        hooks::let_time_pass();
        let fixture = Fixture::new("no-extra-read");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&book);
        let local = doc.snapshot().baseline_approval().is_some();
        for edit in [EDIT_A, EDIT_B] {
            let previous = doc.state().current.map_or(0, |revision| revision.length);
            let length = append(&mut doc, edit).length;
            if !exchange {
                no_exchange();
            }
            if local {
                hooks::on("s3-staged", || {
                    eprintln!("Before check: {}", hooks::take_read());
                    Ok(())
                });
                hooks::on("s4-checked", move || {
                    // Opening proof covers the first Save. The next compares the previous revision once.
                    let read = hooks::take_read();
                    eprintln!("Save compared {read} bytes for {length} staged bytes");
                    assert_eq!(read, length + previous);
                    Ok(())
                });
            }
            hooks::on("installed-compare", || panic!("the new file is read"));
            hooks::take_read();
            assert_saved(&save(&mut doc));
            eprintln!("After check: {}", hooks::take_read());
        }
        hooks::clear();
    }
}

/// Where no change time is told, the reader's choice is known by its bytes.
#[test]
fn save_as_keeps_a_change_where_no_change_time_is_told() {
    for (foreign, moves) in [(true, false), (false, false), (true, true), (false, true)] {
        let fixture = Fixture::new("untold-approval");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let target = fixture.file("Copy.pdf", EXTERNAL);
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        hooks::on("change-time", || Err(io::Error::other(drill::Forced)));
        let unknown = witness::approval(&target).unwrap();
        assert!(!witness::is_approved(&target, unknown.as_deref()).unwrap());
        let chosen = witness::choice(&target).unwrap().unwrap().0;
        if moves {
            // A sync client keeps touching the file after the reader confirmed its bytes.
            hooks::clear();
            hooks::sync_file(witness::path_stat(&target).unwrap().unwrap());
        }
        if foreign {
            change_in_place(&target).unwrap();
        }
        let result = doc.save(SaveOptions {
            expected: doc.state().current.map(|current| current.id),
            save_as: Some(&target),
            save_as_expected: Expected::Version(chosen),
            ..SaveOptions::default()
        });
        hooks::clear();
        let result = result.unwrap();
        if foreign {
            // Without change time the picker's digest decides.
            assert!(matches!(result, SaveResult::Conflict { .. }));
            assert_eq!(fs::read(&target).unwrap(), changed(EXTERNAL));
        } else {
            assert_eq!(fs::read(&target).unwrap(), concat(&[ORIGINAL, EDIT_A]));
            if moves
                && matches!(
                    &result,
                    SaveResult::Saved {
                        kept_original: Some(_),
                        acknowledgment_error: None,
                        ..
                    }
                )
            {
                assert_kept(&result, "Copy (original).pdf", EXTERNAL);
                assert_eq!(
                    fixture.beside(),
                    ["Book.pdf", "Copy (original).pdf", "Copy.pdf"]
                );
                continue;
            }
            assert_saved(&result);
        }
        assert_eq!(fixture.beside(), ["Book.pdf", "Copy.pdf"]);
    }
}

/// A document's own file as the Save As target: the opened bytes decide, not the ones found there.
#[test]
fn save_as_over_the_open_file_keeps_a_change_no_metadata_shows() {
    let fixture = Fixture::new("unseen-as-self");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);
    change_in_place(&book).unwrap();
    let expected = Expected::Version(witness::approval(&book).unwrap().unwrap());
    let result = doc.save(SaveOptions {
        expected: doc.state().current.map(|current| current.id),
        save_as: Some(&book),
        save_as_expected: expected,
        ..SaveOptions::default()
    });
    // Choosing the same name cannot approve a change to the opened bytes.
    assert!(matches!(result.unwrap(), SaveResult::Conflict { .. }));
    assert_eq!(fs::read(&book).unwrap(), changed(ORIGINAL));
    assert_eq!(fixture.beside(), ["Book.pdf"]);
}

/// Undo of a page change: the manifest landed, only its folder did not sync. The caller must hear that the
/// revision changed, or its view stays on the old one.
#[test]
fn a_restore_committed_before_directory_sync_failed_is_reported() {
    let fixture = Fixture::new("restore-sync");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    let first = append(&mut doc, EDIT_A);
    rewrite(&mut doc, EXTERNAL);
    let second = doc.state().current.unwrap();
    hooks::on("atomic-directory-sync", || {
        Err(io::Error::other(drill::Forced))
    });
    let result = doc.restore(Some(second.id), first.id, DraftsAfter::Clear, None);
    hooks::clear();
    assert_eq!(
        result.unwrap(),
        RestoreResult::Committed(Some(first.clone()))
    );
    assert_eq!(current_bytes(&doc), concat(&[ORIGINAL, EDIT_A]));
    drop(doc);
    assert_eq!(fixture.reopen().state().current, Some(first));
}

/// A restore whose manifest did not land leaves the revision, and says so.
#[test]
fn a_restore_that_did_not_commit_fails_and_changes_nothing() {
    let fixture = Fixture::new("restore-refused");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    let first = append(&mut doc, EDIT_A);
    rewrite(&mut doc, EXTERNAL);
    let second = doc.state().current.unwrap();
    hooks::on("commit", || Err(io::Error::other(drill::Forced)));
    let result = doc.restore(Some(second.id), first.id, DraftsAfter::Clear, None);
    hooks::clear();
    assert!(result.is_err());
    assert_eq!(current_bytes(&doc), EXTERNAL);
}

/// A Save fails after it replaced the file, and a second Save with more edits fails too, before or after it
/// replaced the file. A Discard, or a crash and then a Discard, leaves the original beside the file.
#[test]
fn a_discard_after_two_failed_saves_leaves_the_original() {
    for (point, installed) in [
        ("s3-copied", concat(&[ORIGINAL, EDIT_A])),
        ("s4-replaced", concat(&[ORIGINAL, EDIT_A, EDIT_B])),
    ] {
        for crash in [false, true] {
            let fixture = Fixture::new("two-failed-saves");
            let book = fixture.file("Book.pdf", ORIGINAL);
            let mut doc = fixture.open_from(&book);
            append(&mut doc, EDIT_A);
            hooks::on("s4-replaced", || Err(io::Error::other(drill::Forced)));
            assert!(save_fails(&mut doc));
            hooks::clear();
            append(&mut doc, EDIT_B);
            hooks::on(point, || Err(io::Error::other(drill::Forced)));
            assert!(save_fails(&mut doc));
            hooks::clear();
            if crash {
                drop(doc);
                doc = fixture.reopen();
            }
            doc.remove().unwrap();
            assert_eq!(fs::read(&book).unwrap(), installed, "{point}, {crash}");
            let kept = fixture.files.join("Book (original).pdf");
            assert_eq!(
                fs::read(kept).ok().as_deref(),
                Some(ORIGINAL),
                "{point}, {crash}"
            );
        }
    }
}

/// The store cannot write down that a Save is done, after the original is gone. The Save counts as done, so
/// no Discard can want the original back, and the next start settles the record.
#[test]
fn a_save_the_store_cannot_acknowledge_is_done() {
    for (at, discard) in [
        ("s4-replaced", true),
        ("s4-replaced", false),
        ("s5-before-acknowledge", true),
    ] {
        let fixture = Fixture::new("unacknowledged");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        let refuse = || Err(io::Error::from_raw_os_error(28));
        if at == "s4-replaced" {
            hooks::on(at, move || {
                hooks::on("commit", refuse);
                Ok(())
            });
        } else {
            hooks::on(at, refuse);
        }
        let state = doc.state();
        let result = doc.save(SaveOptions {
            expected: state.current.map(|current| current.id),
            byte_revision: Some(state.byte_revision),
            ..SaveOptions::default()
        });
        hooks::clear();
        assert!(
            matches!(
                result,
                Ok(SaveResult::Saved {
                    kept_original: None,
                    acknowledgment_error: Some(_),
                    pending_publish: Some(_),
                    ..
                })
            ),
            "{at}: {result:?}"
        );
        if discard {
            doc.remove().unwrap();
        } else {
            drop(doc);
            let doc = fixture.reopen();
            assert!(!doc.state().dirty);
            assert!(doc.snapshot().pending_publish.is_none());
        }
        assert_eq!(fs::read(&book).unwrap(), concat(&[ORIGINAL, EDIT_A]));
        assert_eq!(fixture.beside(), ["Book.pdf"]);
    }
}

/// A program that holds the staged copy keeps it from being removed after a Save that changed nothing. The
/// record of its hidden name stays until it is gone.
#[test]
fn a_staged_copy_that_cannot_be_removed_stays_recorded() {
    for conflict in [false, true] {
        let fixture = Fixture::new("held-staged-copy");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        hooks::on("staged-removal", || Err(io::Error::other(drill::Forced)));
        if conflict {
            let racing = book.clone();
            hooks::on("s3-staged", move || fs::write(&racing, EXTERNAL));
        } else {
            hooks::on("s3-copied", || {
                let mut refused = false;
                hooks::on("commit", move || {
                    if std::mem::replace(&mut refused, true) {
                        return Ok(());
                    }
                    Err(io::Error::from_raw_os_error(28))
                });
                Ok(())
            });
        }
        let state = doc.state();
        let result = doc.save(SaveOptions {
            expected: state.current.map(|current| current.id),
            byte_revision: Some(state.byte_revision),
            ..SaveOptions::default()
        });
        hooks::clear();
        match result {
            Ok(SaveResult::Conflict { .. }) => assert!(conflict),
            Err(StoreError::Publication(failure)) => {
                assert!(!conflict);
                assert_eq!(failure.external_write_committed, Some(false));
            }
            other => panic!("{other:?}"),
        }
        let at_book = if conflict { EXTERNAL } else { ORIGINAL };
        assert_eq!(fixture.beside().len(), 2, "conflict: {conflict}");
        assert!(doc.snapshot().pending_publish.is_some());
        assert_eq!(current_bytes(&doc), concat(&[ORIGINAL, EDIT_A]));
        drop(doc);
        let doc = fixture.reopen();
        assert_eq!(fixture.beside(), ["Book.pdf"], "conflict: {conflict}");
        assert!(doc.snapshot().pending_publish.is_none());
        assert!(doc.state().dirty);
        assert_eq!(fs::read(&book).unwrap(), at_book);
        assert_eq!(current_bytes(&doc), concat(&[ORIGINAL, EDIT_A]));
    }
}

/// A full disk refuses a change. Its file goes, which gives the room back, and the next try works.
#[test]
fn a_change_a_full_disk_refused_can_be_tried_again() {
    let fixture = Fixture::new("refused-change");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);
    let before = store_files(&fixture);
    let expected = doc.state().current.map(|current| current.id);
    let mut try_rewrite = || {
        doc.mutate(
            expected,
            Mutation {
                drafts: DraftsAfter::Replace(json!({"note": "not saved"})),
                ..Mutation::new(Change::Rewrite {
                    source: Source::Bytes(EXTERNAL),
                    imported: false,
                    open_only: false,
                    destination: None,
                })
            },
        )
    };
    hooks::on("commit", || Err(io::Error::from_raw_os_error(28)));
    let refused = try_rewrite();
    hooks::clear();
    assert!(refused.is_err());
    assert_eq!(store_files(&fixture), before);
    let committed = try_rewrite();
    assert!(
        matches!(committed, Ok(MutationResult::Committed(_))),
        "{committed:?}"
    );
    assert_eq!(current_bytes(&doc), EXTERNAL);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod attributes {
    use super::super::super::attributes::sys;
    use super::*;
    use std::ffi::CString;

    #[cfg(target_os = "macos")]
    const OWNED: &[&str] = &[
        "com.apple.metadata:_kMDItemUserTags",
        "com.apple.metadata:kMDItemFinderComment",
        "com.apple.ResourceFork",
    ];
    #[cfg(target_os = "linux")]
    const OWNED: &[&str] = &["user.xdg.tags", "user.xdg.comment"];
    #[cfg(target_os = "macos")]
    const MARKS: &[&str] = &["com.apple.quarantine"];
    #[cfg(target_os = "linux")]
    const MARKS: &[&str] = &["user.DosStream.Zone.Identifier:$DATA"];

    fn set(path: &Path, name: &str, value: &[u8]) -> io::Result<()> {
        sys::set(&fs::File::open(path)?, &CString::new(name).unwrap(), value)
    }

    fn get(path: &Path, name: &str) -> Option<Vec<u8>> {
        sys::get(&fs::File::open(path).unwrap(), &CString::new(name).unwrap()).ok()
    }

    fn tagged(fixture: &Fixture) -> Option<PathBuf> {
        let book = fixture.file("Book.pdf", ORIGINAL);
        if set(&book, OWNED[0], b"red").is_err() {
            eprintln!("this volume keeps no attributes: skipped");
            return None;
        }
        Some(book)
    }

    #[test]
    fn a_save_keeps_the_readers_attributes_and_no_security_mark() {
        let fixture = Fixture::new("attributes");
        let Some(book) = tagged(&fixture) else {
            return;
        };
        for name in OWNED {
            set(&book, name, name.as_bytes()).unwrap();
        }
        #[cfg(target_os = "macos")]
        let info = {
            // The label colour of a red tag.
            let mut info = [0; 32];
            info[9] = 0x0c;
            set(&book, "com.apple.FinderInfo", &info).unwrap();
            info
        };
        for name in MARKS {
            set(&book, name, b"0081;00000000;Browser;").unwrap();
        }
        let mut doc = fixture.open_from(&book);
        // Twice: the second Save starts from the file the first one put there.
        for bytes in [EDIT_A, EXTERNAL] {
            rewrite(&mut doc, bytes);
            assert_saved(&save(&mut doc));
            assert_eq!(fs::read(&book).unwrap(), bytes);
            for name in OWNED {
                assert_eq!(get(&book, name).as_deref(), Some(name.as_bytes()));
            }
            for name in MARKS {
                assert_eq!(get(&book, name), None, "{name}");
            }
            #[cfg(target_os = "macos")]
            assert_eq!(
                get(&book, "com.apple.FinderInfo").as_deref(),
                Some(&info[..])
            );
        }
        assert_eq!(fixture.beside(), ["Book.pdf"]);
    }

    /// The store's copy of the file can carry the tags it had when it was opened.
    #[test]
    fn a_save_does_not_bring_back_a_removed_tag() {
        let fixture = Fixture::new("removed-tag");
        let Some(book) = tagged(&fixture) else {
            return;
        };
        let mut doc = fixture.open_from(&book);
        append(&mut doc, EDIT_A);
        let name = CString::new(OWNED[0]).unwrap();
        sys::remove(&fs::File::open(&book).unwrap(), &name).unwrap();
        set(&book, OWNED[1], b"new").unwrap();
        assert_saved(&save(&mut doc));
        assert_eq!(get(&book, OWNED[0]), None);
        assert_eq!(get(&book, OWNED[1]).as_deref(), Some(&b"new"[..]));
    }

    /// After the Save has read the attributes: on either way of replacing the file.
    #[test]
    fn a_tag_changed_during_a_save_is_kept() {
        for (exchange, point) in [
            (true, "s3-staged"),
            (true, "s4-checked"),
            (false, "s4-checked"),
        ] {
            let fixture = Fixture::new("racing-tag");
            let Some(book) = tagged(&fixture) else {
                return;
            };
            let mut doc = fixture.open_from(&book);
            append(&mut doc, EDIT_A);
            let racing = book.clone();
            hooks::on(point, move || {
                let name = CString::new(OWNED[0]).unwrap();
                sys::remove(&fs::File::open(&racing)?, &name)?;
                set(&racing, OWNED[1], b"new")
            });
            if !exchange {
                no_exchange();
            }
            assert_saved(&save(&mut doc));
            hooks::clear();
            assert_eq!(get(&book, OWNED[0]), None);
            assert_eq!(get(&book, OWNED[1]).as_deref(), Some(&b"new"[..]));
            // Nothing else changed: the next Save finds its own file.
            append(&mut doc, EDIT_B);
            assert_saved(&save(&mut doc));
            assert_eq!(fixture.beside(), ["Book.pdf"]);
        }
    }

    /// A tag that cannot be read for a moment is not one the reader removed, whichever reading fails.
    #[test]
    fn a_tag_that_cannot_be_read_for_a_moment_is_kept() {
        for first in [true, false] {
            for call in ["attribute-list", "attribute-read"] {
                let fixture = Fixture::new("unreadable-tag");
                let Some(book) = tagged(&fixture) else {
                    return;
                };
                let mut doc = fixture.open_from(&book);
                rewrite(&mut doc, EDIT_A);
                let fail = move || hooks::on(call, || Err(io::Error::from_raw_os_error(libc::EIO)));
                if first {
                    fail();
                    hooks::on("s3-copied", move || {
                        hooks::on(call, || Ok(()));
                        Ok(())
                    });
                } else {
                    hooks::on("s4-checked", move || {
                        fail();
                        Ok(())
                    });
                }
                assert_saved(&save(&mut doc));
                hooks::clear();
                assert_eq!(fs::read(&book).unwrap(), EDIT_A);
                let tag = get(&book, OWNED[0]);
                assert_eq!(tag.as_deref(), Some(&b"red"[..]), "first: {first}, {call}");
            }
        }
    }

    #[test]
    fn a_save_keeps_the_mode_with_the_attributes() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = Fixture::new("mode-and-tag");
        let Some(book) = tagged(&fixture) else {
            return;
        };
        fs::set_permissions(&book, fs::Permissions::from_mode(0o640)).unwrap();
        let mut doc = fixture.open_from(&book);
        rewrite(&mut doc, EDIT_A);
        assert_saved(&save(&mut doc));
        assert_eq!(get(&book, OWNED[0]).as_deref(), Some(&b"red"[..]));
        assert_eq!(
            fs::metadata(&book).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }
}

/// Times a Save of a large file, for a manual comparison of two builds.
#[test]
#[ignore = "manual measurement: EVB_SAVE_BENCH_MB, by hand"]
fn measure_a_large_save() {
    let megabytes: usize =
        std::env::var("EVB_SAVE_BENCH_MB").map_or(1024, |value| value.parse().unwrap());
    let fixture = Fixture::new("large-save");
    let book = fixture.files.join("Book.pdf");
    let block: Vec<u8> = (0..1u32 << 18)
        .flat_map(|n| n.wrapping_mul(2_654_435_761).to_le_bytes())
        .collect();
    let mut file = fs::File::create(&book).unwrap();
    for n in 0..megabytes {
        io::Write::write_all(&mut file, &n.to_le_bytes()).unwrap();
        io::Write::write_all(&mut file, &block[8..]).unwrap();
    }
    file.sync_all().unwrap();
    drop(file);
    let mut doc = fixture.open_from(&book);
    for _ in 0..5 {
        append(&mut doc, EDIT_A);
        let started = Instant::now();
        assert_saved(&save(&mut doc));
        eprintln!("save of {megabytes} MB: {:?}", started.elapsed());
    }
    // Over an approved file there is no copy to compare with, so its bytes are hashed.
    let target = fixture.files.join("Copy.pdf");
    fs::copy(&book, &target).unwrap();
    let expected = Expected::Version(witness::path_fact(&target).unwrap().unwrap());
    let started = Instant::now();
    let result = doc.save(SaveOptions {
        expected: doc.state().current.map(|current| current.id),
        save_as: Some(&target),
        save_as_expected: expected,
        ..SaveOptions::default()
    });
    assert_saved(&result.unwrap());
    eprintln!("save as of {megabytes} MB: {:?}", started.elapsed());
}

/// A Save is killed once its bytes are in place, and another program then changes them without a trace in the
/// metadata. The next start must not take that file for the Save's: a clean close would remove the only copy.
#[test]
fn a_change_after_an_interrupted_save_leaves_the_document_unsaved() {
    let edited = concat(&[ORIGINAL, EDIT_A]);
    for point in ["s4-replaced", "s5-before-acknowledge"] {
        let (fixture, book) = drill("unseen-after-crash", "save", point);
        change_in_place(&book).unwrap();
        for start in ["first", "second"] {
            let mut doc = fixture.reopen();
            assert!(doc.state().dirty, "{point}, {start} start");
            assert_eq!(current_bytes(&doc), edited, "{point}, {start} start");
            assert!(doc.snapshot().pending_publish.is_none(), "{point}");
            let result = save(&mut doc);
            assert!(
                matches!(result, SaveResult::Conflict { .. }),
                "{point}, {start} start: {result:?}"
            );
            assert_eq!(fs::read(&book).unwrap(), changed(&edited), "{point}");
        }
    }
}

/// As above, but the reader undid the edit after the Save, whose outcome the store could not write down. The
/// undone version is then in no file but the store's.
#[test]
fn a_change_after_an_undone_save_leaves_the_document_unsaved() {
    for unseen in [true, false] {
        let fixture = Fixture::new("undone-then-changed");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&book);
        let copy = doc.copy_path();
        fs::copy(&book, &copy).unwrap();
        doc.adopt_copy(&copy).unwrap();
        let opened = doc.state().current.unwrap().id;
        doc.retain(&[opened]).unwrap();
        rewrite(&mut doc, EDIT_A);
        hooks::on("s5-before-acknowledge", || {
            Err(io::Error::other(drill::Forced))
        });
        let result = save(&mut doc);
        hooks::clear();
        assert!(
            matches!(
                &result,
                SaveResult::Saved {
                    acknowledgment_error: Some(_),
                    ..
                }
            ),
            "{result:?}"
        );
        let expected = doc.state().current.map(|current| current.id);
        let undone = doc.restore(expected, opened, DraftsAfter::Clear, None);
        assert!(
            matches!(undone, Ok(RestoreResult::Committed(_))),
            "{undone:?}"
        );
        drop(doc);
        if unseen {
            change_in_place(&book).unwrap();
        } else {
            fs::write(&book, EXTERNAL).unwrap();
        }
        let found = fs::read(&book).unwrap();
        let mut doc = fixture.reopen();
        assert!(doc.state().dirty, "unseen: {unseen}");
        assert_eq!(current_bytes(&doc), ORIGINAL, "unseen: {unseen}");
        let result = save(&mut doc);
        assert!(
            matches!(result, SaveResult::Conflict { .. }),
            "unseen: {unseen}: {result:?}"
        );
        assert_eq!(fs::read(&book).unwrap(), found, "unseen: {unseen}");
    }
}

/// The Save knows the hash of what it wrote, also where something touches the file right after it.
#[test]
fn a_save_names_the_bytes_it_published() {
    let sha256 = |bytes: &[u8]| {
        use sha2::Digest;
        witness::hex(&sha2::Sha256::digest(bytes))
    };
    let fixture = Fixture::new("receipt");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);
    let published = concat(&[ORIGINAL, EDIT_A]);
    let touched = book.clone();
    hooks::on("s4-replaced", move || touch(&touched));
    let result = save(&mut doc);
    hooks::clear();
    assert_eq!(fs::read(&book).unwrap(), published);
    let SaveResult::Saved {
        sha256: Some(first),
        ..
    } = result
    else {
        panic!("{result:?}");
    };
    assert_eq!(first, sha256(&published));
    // A Save with nothing left to write answers the same.
    let again = save(&mut doc);
    assert!(
        matches!(&again, SaveResult::Saved { sha256: Some(second), .. } if *second == first),
        "{again:?}"
    );
}

/// A start after a crash goes without a read only where the look that approved the file proves that nothing
/// changed it since. A volume without file ids, a file changed just before that look, and one changed between
/// it and the commit prove nothing.
#[test]
fn a_look_that_proves_nothing_costs_a_start_one_read() {
    let mut outcomes = Vec::new();
    for case in [
        "proven",
        "no id",
        "just changed",
        "changed before the commit",
    ] {
        let fixture = Fixture::new("foreign-look");
        let path = fixture.file("a.pdf", ORIGINAL);
        let length = ORIGINAL.len() as u64;
        let content = witness::content_of_path(&path, length).unwrap();
        if case != "just changed" {
            hooks::let_time_pass();
        }
        if case == "no id" {
            hooks::no_file_ids();
        }
        if case == "changed before the commit" {
            let path = path.clone();
            let mut is_done = false;
            hooks::on("commit", move || {
                if !std::mem::replace(&mut is_done, true) {
                    // Into another step of the clock.
                    std::thread::sleep(std::time::Duration::from_millis(30));
                    change_in_place(&path)?;
                }
                Ok(())
            });
        }
        let mut doc = fixture.open_from(&path);
        doc.describe_opened(&content, None, None).unwrap();
        drop(doc);
        let doc = fixture.reopen();
        hooks::take_read();
        let (found, _, metadata_only) = doc.judge_destination_to_show().unwrap();
        assert!(!metadata_only);
        let read = hooks::take_read();
        hooks::clear();
        outcomes.push((case, read / length, matches!(found, Destination::Same(_))));
    }
    assert_eq!(
        outcomes,
        [
            ("proven", 0, true),
            ("no id", 1, true),
            ("just changed", 1, true),
            ("changed before the commit", 1, false),
        ]
    );
}

/// Drafts of a document, as the store sees them.
fn draft(text: &str) -> serde_json::Value {
    draft_on(1, text)
}

fn draft_on(revision: u64, text: &str) -> Value {
    json!({"annotationRecovery": {
        "artifactId": "document-drafts", "documentInstanceId": "doc", "workingCopyRef": null,
        "workingByteRevision": revision.to_string(), "annotationMutationGeneration": 1,
        "payload": {
            "version": 3, "annotationReadRevision": revision.to_string(),
            "annotationMutationGeneration": 1, "changedFields": {}, "entities": [], "drafts": [],
            "metadata": {"bookmarks": {"revision": 1, "dirty": true, "items": [{
                "title": text, "pageIndex": 0, "namedDest": null, "color": null,
                "bold": false, "italic": false, "items": []
            }]}}
        }
    }})
}

/// What was edited while a Save ran is the drafts of the next start, for the revision it finds and only until
/// later drafts replace it.
#[test]
fn work_written_during_a_save_is_adopted_once() {
    let fixture = Fixture::new("foreign-meanwhile");
    let path = fixture.file("a.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&path);
    let set = |doc: &mut DocumentDirectory, text: &str| {
        let expected = doc.state().current.map(|current| current.id);
        doc.set_drafts(expected, Some(draft(text)), DraftGuard::default())
            .unwrap();
    };
    set(&mut doc, "before");
    let (files, earlier) = doc.begin_meanwhile();
    assert!(earlier.is_none());
    let states = [
        (2, draft_on(2, "over the next revision")),
        (1, draft("typed on")),
    ];
    files.write(&states).unwrap();
    drop(doc);

    // The Save was cut before its revision.
    let mut doc = fixture.reopen();
    assert_eq!(doc.drafts().unwrap(), Some(draft("typed on")));
    assert_eq!(doc.state().current.map(|current| current.id), None);

    doc.finish_recovery().unwrap();
    // The adopted file is the drafts now, and stays while later files go.
    let (files, _) = doc.begin_meanwhile();
    files.write(&[(1, draft("typed later"))]).unwrap();
    files.remove().unwrap();
    assert_eq!(doc.drafts().unwrap(), Some(draft("typed on")));

    // A Save that ends leaves its files to the next drafts, which end them, also if they cannot be removed.
    let (files, _) = doc.begin_meanwhile();
    files.write(&[(1, draft("older"))]).unwrap();
    doc.leave_meanwhile(files.clone());
    set(&mut doc, "later");
    files.write(&[(1, draft("older"))]).unwrap();
    drop(doc);
    let doc = fixture.reopen();
    assert_eq!(doc.drafts().unwrap(), Some(draft("later")));
    let left = super::super::fsio::list(&fixture.doc_dir()).unwrap();
    assert_eq!(left.len(), 2, "the manifest and its drafts: {left:?}");
}

/// Version 0.2.0 wrote a file for each revision, and may have been cut in a Save before the update.
#[test]
fn work_that_version_0_2_0_wrote_during_a_save_is_adopted() {
    for made in [false, true] {
        let fixture = Fixture::new("foreign-meanwhile-files");
        let path = fixture.file("a.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&path);
        append(&mut doc, EDIT_A);
        let current = doc.state().current.unwrap().id;
        let next = doc.snapshot().next;
        for (number, revision, text) in [
            (1, current, "older"),
            (2, current, "before"),
            (2, next, "after"),
        ] {
            let name = format!("drafts-meanwhile-{number}-r{revision}.json");
            fs::write(doc.path(&name), draft_on(revision, text).to_string()).unwrap();
        }
        if made {
            append(&mut doc, EDIT_A);
        }
        drop(doc);
        for start in 1..=2 {
            let doc = fixture.reopen();
            let text = if made { "after" } else { "before" };
            assert_eq!(
                doc.drafts().unwrap(),
                Some(draft_on(if made { next } else { current }, text)),
                "start {start}"
            );
        }
    }
}

/// The file of a cut Save is damaged, or a profile put together from two has an old and a new file of one Save
/// that differ. The document is refused, never read as empty, and every record stays.
#[test]
fn a_damaged_or_doubtful_record_of_a_save_ends_no_other() {
    let whole = |text: &str| serde_json::json!({"1": draft(text)}).to_string();
    let damaged = |field: &str, value: Value| {
        let mut record = draft("later");
        *record["annotationRecovery"].pointer_mut(field).unwrap() = value;
        json!({"1": record}).to_string()
    };
    for (case, combined, single, opens) in [
        (
            "wrong revision",
            damaged("/workingByteRevision", json!("2")),
            None,
            false,
        ),
        (
            "wrong document",
            damaged("/documentInstanceId", json!("other")),
            None,
            false,
        ),
        (
            "wrong artifact",
            damaged("/artifactId", json!("other")),
            None,
            false,
        ),
        (
            "unknown payload version",
            damaged("/payload/version", json!(4)),
            None,
            false,
        ),
        (
            "different generations",
            damaged("/payload/annotationMutationGeneration", json!(2)),
            None,
            false,
        ),
        (
            "damaged noncurrent state",
            json!({"1": draft("later"), "2": draft("wrong revision")}).to_string(),
            None,
            false,
        ),
        ("null", "null".to_owned(), None, false),
        ("no revision", "{}".to_owned(), None, false),
        ("cut", whole("later")[..20].to_owned(), None, false),
        ("no number", r#"{"one": null}"#.to_owned(), None, false),
        ("no draft", r#"{"1": {}}"#.to_owned(), None, false),
        (
            "two spellings",
            whole("later").replacen(r#""1":"#, r#""01":"#, 1),
            None,
            false,
        ),
        (
            "three",
            r#"{"1": null, "2": null, "3": null}"#.to_owned(),
            None,
            false,
        ),
        ("a list", r#"{"1": [], "2": null}"#.to_owned(), None, false),
        ("two that differ", whole("later"), Some("older"), false),
        ("two that agree", whole("later"), Some("later"), true),
        ("whole", whole("later"), None, true),
        // The Save did not get to its revision, or the file is of another one.
        ("another revision", r#"{"2": null}"#.to_owned(), None, true),
    ] {
        let fixture = Fixture::new("foreign-meanwhile-damaged");
        let path = fixture.file("a.pdf", ORIGINAL);
        let mut doc = fixture.open_from(&path);
        doc.set_drafts(None, Some(draft("before")), DraftGuard::default())
            .unwrap();
        fs::write(doc.path("drafts-meanwhile-1.json"), combined).unwrap();
        // An unfinished append must also stay untouched. Keep the good draft on revision 1.
        if !opens && single.is_none() {
            let current = doc.materialize(false).unwrap().unwrap();
            let file = doc.path(&current.file);
            let mut bytes = fs::read(&file).unwrap();
            bytes.extend_from_slice(b"not committed");
            fs::write(&file, bytes).unwrap();
        }
        if let Some(text) = single {
            let name = doc.path("drafts-meanwhile-1-r1.json");
            fs::write(name, draft(text).to_string()).unwrap();
        }
        let id = doc.id().to_owned();
        drop(doc);
        let files = || {
            let names = super::super::fsio::list(&fixture.doc_dir()).unwrap();
            let read = |name: &String| fs::read(fixture.doc_dir().join(name)).unwrap();
            let mut files: Vec<_> = names.iter().map(|n| (n.clone(), read(n))).collect();
            files.sort();
            files
        };
        let before = files();
        let opened = DocumentDirectory::open(&fixture.store, &id);
        if !opens {
            assert_eq!(files(), before, "{case}");
        }
        assert_eq!(opened.is_ok(), opens, "{case}");
        let read = crate::store::meanwhile::read_manifest(&fixture.doc_dir());
        assert_eq!(read.is_ok(), opens, "{case}");
        if let Ok(doc) = opened {
            let text = if case == "another revision" {
                "before"
            } else {
                "later"
            };
            assert_eq!(doc.drafts().unwrap(), Some(draft(text)), "{case}");
        }
    }
}

/// The file of a Save holds the work twice, one container deeper. Drafts that a start takes alone it takes from
/// there too, and it still has a bound.
#[test]
fn a_record_of_a_save_holds_whatever_two_drafts_can() {
    let fixture = Fixture::new("foreign-meanwhile-bounds");
    let path = fixture.file("a.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&path);
    doc.set_drafts(None, Some(draft("before")), DraftGuard::default())
        .unwrap();
    let file = doc.path("drafts-meanwhile-1.json");
    let folder = doc.path("");
    let reads = |bytes: &[u8]| crate::bounded_json::from_slice::<serde_json::Value>(bytes);
    // The deepest drafts: around the list are three containers.
    let deep = |revision, lists: usize| {
        let list = format!("{}{}", "[".repeat(lists), "]".repeat(lists));
        let mut record = draft_on(revision, "deep");
        record["annotationRecovery"]["payload"]["deep"] = json!("nested");
        record.to_string().replace(r#""nested""#, &list)
    };
    let deepest = (1..2000).take_while(|n| reads(deep(1, *n).as_bytes()).is_ok());
    let deepest = deepest.last().unwrap();
    for (lists, is_read) in [(deepest, true), (deepest + 1, false)] {
        let drafts = deep(1, lists);
        fs::write(&file, format!(r#"{{"1":{drafts},"2":{}}}"#, deep(2, lists))).unwrap();
        let read = crate::store::meanwhile::read_manifest(&folder);
        assert_eq!(read.is_ok(), is_read, "{lists} lists");
    }
    fs::write(
        &file,
        format!(r#"{{"1":{},"2":{}}}"#, deep(1, deepest), deep(2, deepest)),
    )
    .unwrap();
    drop(doc);
    for start in 1..=2 {
        let mut doc = fixture.reopen();
        let read = doc.drafts().unwrap().unwrap();
        assert_eq!(read, reads(deep(1, deepest).as_bytes()).unwrap(), "{start}");
        doc.finish_recovery().unwrap();
    }

    // Empty space on the disk, which is refused before it is read.
    let next = folder.join("drafts-meanwhile-9.json");
    let large = fs::File::create(&next).unwrap();
    large
        .set_len(crate::store::meanwhile::max_states() + 1)
        .unwrap();
    let error = crate::store::meanwhile::read_manifest(&folder).unwrap_err();
    assert!(error.to_string().contains("too large"), "{error}");
}

/// Each state in the file of a Save becomes a record of its own at the next start, which must be able to read it.
#[test]
fn no_state_in_a_record_of_a_save_is_larger_than_a_record() {
    let fixture = Fixture::new("foreign-meanwhile-size");
    let path = fixture.file("a.pdf", ORIGINAL);
    let mut doc = fixture.open_from(&path);
    doc.set_drafts(None, Some(draft("before")), DraftGuard::default())
        .unwrap();
    let limit = draft(&"x".repeat(5000));
    let over = draft(&"x".repeat(5001));
    hooks::records_up_to(limit.to_string().len() as u64);
    let (files, _) = doc.begin_meanwhile();
    let folder = doc.path("");
    let is_read = || crate::store::meanwhile::read_manifest(&folder).is_ok();
    let (last, small) = (u64::MAX, draft("small"));
    let other = |text: &str| draft_on(last, text);
    let space = limit.to_string().len() - other("").to_string().len();
    let other_limit = other(&"x".repeat(space));
    let other_over = other(&"x".repeat(space + 1));
    for (own, other, fits) in [
        (&limit, &other_limit, true),
        (&over, &other("small"), false),
        (&small, &other_over, false),
    ] {
        let written = files.write(&[(1, own.clone()), (last, other.clone())]);
        assert_eq!(written.is_ok(), fits);
        // The same from somewhere else.
        let text = format!(r#"{{"1":{own},"{last}":{other}}}"#);
        fs::write(folder.join("drafts-meanwhile-1.json"), text).unwrap();
        assert_eq!(is_read(), fits);
    }
    let three = [1, 2, 3].map(|revision| (revision, small.clone()));
    assert!(files.write(&three).is_err());
    files
        .write(&[(1, limit.clone()), (last, other_limit)])
        .unwrap();
    drop(doc);
    fixture.reopen().finish_recovery().unwrap();
    assert_eq!(fixture.reopen().drafts().unwrap(), Some(limit));
    hooks::clear();
}

/// A Save fails after its writer learned the next revision, and that writer is slow. The reader corrects the
/// text and saves again, over the same revision number. What the first writer leaves there, late or because it
/// could not be removed, never replaces the corrected text.
#[test]
fn a_late_write_of_a_failed_save_does_not_replace_the_text_of_the_next_one() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Case {
        /// The first writer goes on after the second Save made its revision.
        Late,
        /// Its file is there already and cannot be removed.
        Stays,
        /// The reader types on during the second Save, which is newer than its revision.
        TypedOn,
        /// The second Save cannot make its revision either.
        FailsAgain,
        /// The second Save makes a revision without the unsaved work.
        Keeps,
    }
    for save_as in [false, true] {
        for case in [
            Case::Late,
            Case::Stays,
            Case::TypedOn,
            Case::FailsAgain,
            Case::Keeps,
        ] {
            let name = format!("{case:?}, Save As: {save_as}");
            let fixture = Fixture::new("foreign-late-writer");
            let path = fixture.file("a.pdf", ORIGINAL);
            let copy = path.with_file_name("copy.pdf");
            let mut doc = fixture.open_from(&path);
            append(&mut doc, EDIT_A);
            let current = doc.state().current.unwrap().id;
            let save = |doc: &mut DocumentDirectory, drafts: DraftsAfter| {
                doc.save(SaveOptions {
                    expected: Some(current),
                    commit: Some(Mutation {
                        drafts,
                        ..Mutation::new(Change::Append(EDIT_A))
                    }),
                    save_as: save_as.then_some(&*copy),
                    ..SaveOptions::default()
                })
                .unwrap_err()
            };
            let next = doc.snapshot().next;
            let (first, _) = doc.begin_meanwhile();
            first
                .write(&[(current, draft_on(current, "older"))])
                .unwrap();
            hooks::on("commit", || Err(io::Error::other(drill::Forced)));
            save(&mut doc, DraftsAfter::Replace(draft("older")));
            hooks::clear();
            doc.leave_meanwhile(first.clone());
            assert_eq!(
                doc.snapshot().next,
                next,
                "{name}: the number is free again"
            );

            let (second, earlier) = doc.begin_meanwhile();
            if case == Case::Stays {
                first.write(&[(next, draft_on(next, "older"))]).unwrap();
            } else {
                earlier.unwrap().remove().unwrap();
            }
            second
                .write(&[(current, draft_on(current, "corrected"))])
                .unwrap();
            // The Save is cut before the drafts that follow it.
            let point = if case == Case::FailsAgain {
                "commit"
            } else {
                "s2a-committed"
            };
            hooks::on(point, || Err(io::Error::other(drill::Forced)));
            let drafts = if case == Case::Keeps {
                DraftsAfter::Keep
            } else {
                DraftsAfter::Replace(draft_on(next, "corrected"))
            };
            save(&mut doc, drafts);
            hooks::clear();
            first.write(&[(next, draft_on(next, "older"))]).unwrap();
            if case == Case::TypedOn {
                second.write(&[(next, draft_on(next, "typed on"))]).unwrap();
            }
            drop(doc);

            let doc = fixture.reopen();
            let revision = doc.state().current.unwrap().id;
            let is_made = case != Case::FailsAgain;
            assert_eq!(revision == next, is_made, "{name}");
            let text = match case {
                Case::TypedOn => "typed on",
                // That revision says nothing of the unsaved work, so an earlier file can be its only copy.
                Case::Keeps => "older",
                _ => "corrected",
            };
            assert_eq!(
                doc.drafts().unwrap(),
                Some(draft_on(revision, text)),
                "{name}"
            );
        }
    }
}

/// A program that changes the file after its bytes were compared, and before that is written down, is seen by
/// the next start: what the system tells of the file then belongs to no version the document knows.
#[test]
fn a_change_after_the_comparison_is_not_taken_for_the_compared_file() {
    for has_look in [true, false] {
        let fixture = Fixture::new("foreign-compared");
        let path = fixture.file("a.pdf", ORIGINAL);
        let length = ORIGINAL.len() as u64;
        let content = witness::content_of_path(&path, length).unwrap();
        hooks::let_time_pass();
        let mut doc = fixture.open_from(&path);
        doc.describe_opened(&content, None, None).unwrap();
        // Another program marks the file, so its version gets a new name.
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(later).unwrap();
        drop(file);
        let look = witness::Seen::at_path(&path).unwrap().unwrap();
        let fact = look.fact().to_owned();
        let lasting = look.lasting().filter(|_| has_look);
        // Into another step of the clock.
        std::thread::sleep(std::time::Duration::from_millis(30));
        change_in_place(&path).unwrap();
        doc.rebaseline_seen(fact, lasting).unwrap();
        drop(doc);
        let doc = fixture.reopen();
        hooks::take_read();
        let (found, _, metadata_only) = doc.judge_destination_to_show().unwrap();
        assert!(!metadata_only);
        let read = hooks::take_read();
        hooks::clear();
        assert_eq!((found, read), (Destination::Other, length), "{has_look}");
    }
}

/// Save As over an existing file keeps the lasting change-time shortcut (one read before
/// replacement, same as main); when only the change time moved after choice or is unavailable,
/// it falls back to comparing bytes instead of refusing.
#[test]
fn save_as_over_existing_keeps_lasting_shortcut_and_allows_moved_change_time() {
    for (case, moved_ctime, missing_ctime) in [
        ("unmoved", false, false),
        ("moved-ctime", true, false),
        ("missing-ctime", false, true),
    ] {
        hooks::let_time_pass();
        let fixture = Fixture::new("save-as-read-count");
        let book = fixture.file("Book.pdf", ORIGINAL);
        let target = fixture.file("Copy.pdf", EXTERNAL);
        let mut doc = fixture.open_from(&book);
        let staged_len = append(&mut doc, EDIT_A).length;
        let target_len = EXTERNAL.len() as u64;
        if missing_ctime {
            hooks::on("change-time", || Err(io::Error::other(drill::Forced)));
        }
        let has_ctime = witness::approval(&target)
            .unwrap()
            .as_deref()
            .is_some_and(|v| witness::proves_unchanged(v, v));
        let has_lasting = witness::Seen::at_path(&target)
            .unwrap()
            .and_then(witness::Seen::lasting)
            .is_some();

        hooks::take_read();
        let (initial, seen) = witness::choice(&target).unwrap().unwrap();
        let steady = seen.and_then(|s| witness::steady_content(&target, &s));
        let save_as_expected = match steady {
            Some(steady) => Expected::Chosen(initial, steady),
            None => Expected::Version(initial),
        };
        if moved_ctime {
            // Moves the reported change time once away from the stamp while keeping it steady for later reads.
            hooks::stop_clock();
        }
        let result = doc.save(SaveOptions {
            expected: doc.state().current.map(|current| current.id),
            save_as: Some(&target),
            save_as_expected,
            ..SaveOptions::default()
        });
        let read = hooks::take_read();
        hooks::clear();

        if moved_ctime && has_ctime && !has_lasting {
            assert!(
                matches!(result, Ok(SaveResult::Conflict { .. })),
                "{case}: non-lasting volume with moved ctime must conflict: {result:?}"
            );
            continue;
        }
        let Ok(SaveResult::Saved {
            kept_original: None,
            ..
        }) = result
        else {
            panic!("{case}: {result:?}");
        };
        assert_eq!(fs::read(&target).unwrap(), concat(&[ORIGINAL, EDIT_A]));
        if !has_ctime {
            // Without change time (same as main): target read 5x (1x choice + 2x holds_choice + 2x settle_displaced);
            // the newly written staged file is also verified without a change-time stamp (7x staged_len).
            assert_eq!(read, 7 * staged_len + 5 * target_len, "{case}");
        } else if has_lasting && !moved_ctime {
            // 1x choice + 0x with_content + 0x is_at (Stamped shortcut) + 1x check_staged + 2x settle_displaced.
            assert_eq!(read, staged_len + 3 * target_len, "{case}");
        } else if has_lasting {
            // Shortcut missed (moved ctime): 1x choice + 2x holds_choice + 1x check_staged + 2x settle_displaced.
            assert_eq!(read, staged_len + 5 * target_len, "{case}");
        } else {
            // Non-lasting volume with ctime (same as main): steady_content skipped, with_content reads once.
            assert!(read >= staged_len + 3 * target_len, "{case}: read={read}");
        }
    }
}

/// T1: Replacing the chosen target with a separately created file (new identity) carrying the
/// exact same bytes before `approve` must still conflict and never overwrite or remove it.
#[test]
fn save_as_conflicts_when_replaced_by_different_file_with_identical_bytes() {
    hooks::let_time_pass();
    let fixture = Fixture::new("save-as-t1-identical-bytes-new-inode");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let target = fixture.file("Copy.pdf", EXTERNAL);
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);

    let has_lasting = witness::Seen::at_path(&target)
        .unwrap()
        .and_then(witness::Seen::lasting)
        .is_some();
    if !has_lasting {
        hooks::clear();
        return;
    }
    let (initial, seen) = witness::choice(&target).unwrap().unwrap();
    let steady = seen
        .and_then(|s| witness::steady_content(&target, &s))
        .expect("steady read on unchanged local file");
    let replacement = fixture.file("Copy.new.pdf", EXTERNAL);
    let new_stat = witness::path_stat(&replacement).unwrap().unwrap();
    fs::rename(&replacement, &target).unwrap();

    let result = doc.save(SaveOptions {
        expected: doc.state().current.map(|current| current.id),
        save_as: Some(&target),
        save_as_expected: Expected::Chosen(initial.clone(), steady),
        ..SaveOptions::default()
    });
    hooks::clear();

    assert!(
        matches!(result, Ok(SaveResult::Conflict { .. })),
        "expected Conflict for different file with identical bytes, got {result:?}"
    );
    assert_eq!(
        witness::path_stat(&target).unwrap().unwrap().ino,
        new_stat.ino,
        "new file identity must remain untouched"
    );
    assert_eq!(fs::read(&target).unwrap(), EXTERNAL);
    assert_eq!(fixture.beside(), ["Book.pdf", "Copy.pdf"]);
    assert!(
        !witness::is_approved(&target, Some(&initial)).unwrap(),
        "initial approval must reject the replacement so the chooser reopens"
    );
}

/// R1: Another writer rewrites a block in place during the first read at choice, preserving size
/// and restoring mtime (advancing ctime). Save As must conflict and keep the rewritten target intact.
#[test]
fn save_as_conflicts_when_block_rewritten_during_first_read_with_restored_mtime() {
    hooks::let_time_pass();
    let fixture = Fixture::new("save-as-r1-rewritten-during-choice");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let target = fixture.file("Copy.pdf", EXTERNAL);
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);

    let has_ctime = witness::approval(&target)
        .unwrap()
        .as_deref()
        .is_some_and(|v| witness::proves_unchanged(v, v));
    let rewritten = std::rc::Rc::new(std::cell::RefCell::new(None::<Vec<u8>>));
    let written_out = rewritten.clone();
    let target_hook = target.clone();
    hooks::on("whole-read", move || {
        if written_out.borrow().is_none() {
            let bytes = change_in_place(&target_hook)?;
            hooks::sync_file(witness::path_stat(&target_hook)?.unwrap());
            *written_out.borrow_mut() = Some(bytes);
        }
        Ok(())
    });
    let (initial, seen) = witness::choice(&target).unwrap().unwrap();
    let steady = seen.and_then(|s| witness::steady_content(&target, &s));
    if !has_ctime {
        hooks::clear();
        assert!(witness::content_fact(&initial).is_some());
        assert!(steady.is_none());
        return;
    }
    assert!(
        steady.is_none(),
        "disturbed first read must not bind content: {steady:?}"
    );
    let result = doc.save(SaveOptions {
        expected: doc.state().current.map(|current| current.id),
        save_as: Some(&target),
        save_as_expected: Expected::Version(initial),
        ..SaveOptions::default()
    });
    hooks::clear();

    assert!(
        matches!(result, Ok(SaveResult::Conflict { .. })),
        "expected Conflict, got {result:?}"
    );
    assert_eq!(
        fs::read(&target).unwrap(),
        rewritten.borrow().clone().unwrap()
    );
    assert_eq!(fixture.beside(), ["Book.pdf", "Copy.pdf"]);
}

/// R3: A transient read failure during choice falls back to the metadata approval, so a later good
/// read under the unchanged trustworthy stamp still completes Save As.
#[test]
fn save_as_succeeds_after_failed_first_read_when_later_read_succeeds() {
    hooks::let_time_pass();
    let fixture = Fixture::new("save-as-r3-failed-first-read");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let target = fixture.file("Copy.pdf", EXTERNAL);
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);

    let has_ctime = witness::approval(&target)
        .unwrap()
        .as_deref()
        .is_some_and(|v| witness::proves_unchanged(v, v));
    let has_lasting = witness::Seen::at_path(&target)
        .unwrap()
        .and_then(witness::Seen::lasting)
        .is_some();
    let mut failed = false;
    hooks::on("whole-read", move || {
        if !std::mem::replace(&mut failed, true) {
            return Err(io::Error::other(drill::Forced));
        }
        Ok(())
    });
    let chosen = witness::choice(&target);
    if !has_ctime {
        hooks::clear();
        assert!(chosen.is_err());
        return;
    }
    if !has_lasting {
        hooks::clear();
        return;
    }
    let (initial, seen) = chosen.unwrap().unwrap();
    let steady = seen.and_then(|s| witness::steady_content(&target, &s));
    assert!(
        steady.is_none(),
        "failed first read must fall back to approval alone: {steady:?}"
    );
    let result = doc.save(SaveOptions {
        expected: doc.state().current.map(|current| current.id),
        save_as: Some(&target),
        save_as_expected: Expected::Version(initial),
        ..SaveOptions::default()
    });
    hooks::clear();

    assert!(
        matches!(
            result,
            Ok(SaveResult::Saved {
                kept_original: None,
                ..
            })
        ),
        "expected Saved, got {result:?}"
    );
    assert_eq!(fs::read(&target).unwrap(), concat(&[ORIGINAL, EDIT_A]));
}

/// U1: When a target's change time is still in the current clock tick, a rewrite of its last block
/// during the read with restored mtime hides behind the same tick; once the change time later
/// moves, Save As must still conflict and never delete the rewritten file.
#[test]
fn save_as_conflicts_when_block_rewritten_in_current_clock_tick_then_change_time_moves() {
    let fixture = Fixture::new("save-as-u1-same-tick-rewrite");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let target = fixture.file("Copy.pdf", EXTERNAL);
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);

    let now_ns = i128::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    )
    .unwrap();
    hooks::hold_clock(now_ns);
    let has_ctime = witness::approval(&target)
        .unwrap()
        .as_deref()
        .is_some_and(|v| witness::proves_unchanged(v, v));
    if !has_ctime {
        hooks::clear();
        return;
    }

    let rewritten = std::rc::Rc::new(std::cell::RefCell::new(None::<Vec<u8>>));
    let written_out = rewritten.clone();
    let target_hook = target.clone();
    hooks::on("whole-read", move || {
        if written_out.borrow().is_none() {
            *written_out.borrow_mut() = Some(change_in_place(&target_hook)?);
        }
        Ok(())
    });
    let (initial, seen) = witness::choice(&target).unwrap().unwrap();
    let steady = seen.and_then(|s| witness::steady_content(&target, &s));
    if rewritten.borrow().is_none() {
        *rewritten.borrow_mut() = Some(change_in_place(&target).unwrap());
    }
    hooks::hold_clock(now_ns + 1);
    let save_as_expected = match steady {
        Some(steady) => Expected::Chosen(initial, steady),
        None => Expected::Version(initial),
    };
    let result = doc.save(SaveOptions {
        expected: doc.state().current.map(|current| current.id),
        save_as: Some(&target),
        save_as_expected,
        ..SaveOptions::default()
    });
    hooks::clear();

    assert!(
        matches!(result, Ok(SaveResult::Conflict { .. })),
        "U1: non-lasting tick rewrite followed by ctime move must conflict, got {result:?}"
    );
    assert_eq!(
        fs::read(&target).unwrap(),
        rewritten.borrow().clone().unwrap()
    );
    assert_eq!(fixture.beside(), ["Book.pdf", "Copy.pdf"]);
}

/// U2: On a volume without file IDs, replacing the chosen target with a separately prepared copy
/// holding identical bytes and mtime (different change time) must conflict as on main.
#[test]
fn save_as_conflicts_on_volume_without_file_ids_when_replaced_with_same_bytes() {
    hooks::let_time_pass();
    hooks::no_file_ids();
    let fixture = Fixture::new("save-as-u2-no-file-id");
    let book = fixture.file("Book.pdf", ORIGINAL);
    let target = fixture.file("Copy.pdf", EXTERNAL);
    let mut doc = fixture.open_from(&book);
    append(&mut doc, EDIT_A);

    let has_ctime = witness::approval(&target)
        .unwrap()
        .as_deref()
        .is_some_and(|v| witness::proves_unchanged(v, v));
    if !has_ctime {
        hooks::clear();
        return;
    }

    let mtime = fs::metadata(&target).unwrap().modified().unwrap();
    let (initial, seen) = witness::choice(&target).unwrap().unwrap();
    let steady = seen.and_then(|s| witness::steady_content(&target, &s));
    let save_as_expected = match steady {
        Some(steady) => Expected::Chosen(initial.clone(), steady),
        None => Expected::Version(initial.clone()),
    };

    let replacement = fixture.file("Copy.new.pdf", EXTERNAL);
    fs::OpenOptions::new()
        .write(true)
        .open(&replacement)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    fs::rename(&replacement, &target).unwrap();
    hooks::stop_clock();

    let result = doc.save(SaveOptions {
        expected: doc.state().current.map(|current| current.id),
        save_as: Some(&target),
        save_as_expected,
        ..SaveOptions::default()
    });
    hooks::clear();

    assert!(
        matches!(result, Ok(SaveResult::Conflict { .. })),
        "U2: no-file-id replacement with same bytes must conflict, got {result:?}"
    );
    assert_eq!(fs::read(&target).unwrap(), EXTERNAL);
    assert_eq!(fixture.beside(), ["Book.pdf", "Copy.pdf"]);
}
