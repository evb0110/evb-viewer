//! Review of #3264 and #3266: orders of Save, failure, crash, Undo and foreign changes.
use super::super::publication::Expected;
use super::*;
use std::collections::BTreeSet;

fn all_beside(f: &Fixture) -> Vec<Vec<u8>> {
    f.beside()
        .iter()
        .map(|n| fs::read(f.files.join(n)).unwrap())
        .collect()
}

fn holds(f: &Fixture, bytes: &[u8]) -> bool {
    all_beside(f).iter().any(|b| b == bytes)
}

fn fail_at(point: &str) {
    hooks::on(point, || Err(io::Error::other(drill::Forced)));
}

/// One Save reported as failed after it installed its bytes, then a crash, then Discard.
#[test]
fn review_failed_save_crash_discard() {
    for point in ["s4-exchanged", "s4-displaced", "s4-replaced"] {
        for crash in [false, true] {
            let f = Fixture::new("rv-h1");
            let book = f.file("Book.pdf", ORIGINAL);
            let mut doc = f.open_from(&book);
            append(&mut doc, EDIT_A);
            fail_at(point);
            let failed = save_fails(&mut doc);
            hooks::clear();
            if crash {
                drop(doc);
                doc = f.reopen();
            }
            let dirty = doc.state().dirty;
            let kept = format!("{:?}", doc.take_kept_originals());
            doc.remove().unwrap();
            eprintln!(
                "H1 {point} crash={crash}: failed={failed} dirty_after={dirty} original_left={} kept={kept} beside={:?}",
                holds(&f, ORIGINAL),
                f.beside()
            );
        }
    }
}

/// Another program writes the same bytes to a new file with the same time.
#[test]
fn review_same_bytes_new_id() {
    let f = Fixture::new("rv-h2");
    let book = f.file("Book.pdf", ORIGINAL);
    let mut doc = f.open_from(&book);
    append(&mut doc, EDIT_A);
    let time = fs::metadata(&book).unwrap().modified().unwrap();
    let other = f.files.join("sync.tmp");
    fs::write(&other, ORIGINAL).unwrap();
    fs::OpenOptions::new().write(true).open(&other).unwrap().set_modified(time).unwrap();
    fs::rename(&other, &book).unwrap();
    eprintln!("H2 store: {:?}", save(&mut doc));
}

/// Two documents on one file: one Save failed after the swap, the other one Saves, then the first Discards.
#[test]
fn review_two_documents_one_file() {
    let f = Fixture::new("rv-h9");
    let book = f.file("Book.pdf", ORIGINAL);
    let mut a = f.open_from(&book);
    let mut b = DocumentDirectory::create(
        &f.store,
        Name::File("Book.pdf"),
        Some("other".into()),
        Init::Destination(&book),
    )
    .unwrap();
    append(&mut a, EDIT_A);
    append(&mut b, EDIT_B);
    fail_at("s4-replaced");
    let failed = save_fails(&mut a);
    hooks::clear();
    let before = holds(&f, ORIGINAL);
    let result = save(&mut b);
    let after = holds(&f, ORIGINAL);
    a.remove().unwrap();
    eprintln!("H9 failed={failed} original before={before} after B's Save={after} B={result:?} beside={:?}", f.beside());
}

/// A change that could not be committed, tried again.
#[test]
fn review_commit_failure_then_retry() {
    let f = Fixture::new("rv-h6");
    let book = f.file("Book.pdf", ORIGINAL);
    let mut doc = f.open_from(&book);
    append(&mut doc, EDIT_A);
    let rewrite = |doc: &mut DocumentDirectory, bytes: &[u8]| {
        let expected = doc.state().current.map(|c| c.id);
        doc.mutate(
            expected,
            Mutation::new(Change::Rewrite {
                source: Source::Bytes(bytes),
                imported: false,
                open_only: false,
                destination: None,
            }),
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    };
    hooks::on("commit", || Err(io::Error::from_raw_os_error(28)));
    let first = rewrite(&mut doc, EDIT_B);
    hooks::clear();
    let second = rewrite(&mut doc, EDIT_B);
    let third = rewrite(&mut doc, EDIT_B);
    eprintln!("H6 full disk={first:?} retry1={second:?} retry2={third:?}");
}

struct Rng(u64);
impl Rng {
    fn next(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }
}

const POINTS: &[&str] = &[
    "commit", "s2-revision-written", "s2a-committed", "s3-reserved", "s3-copied", "s3-staged",
    "s4-checked", "s4-exchanged", "s4-displaced", "s4-in-place", "s4-replaced",
    "s5-before-acknowledge", "staged-removal", "atomic-directory-sync",
];

/// Random orders. Every foreign version stays readable beside the file unless its own writer replaced it;
/// a Save that says so has written its bytes; a clean document's bytes are at its destination; after a
/// Discard the last version saved or opened is beside the file unless a later Save was reported as done.
#[test]
fn review_random_orders() {
    let runs: u64 = std::env::var("EVB_REVIEW_RUNS").ok().and_then(|v| v.parse().ok()).unwrap_or(3000);
    let mut bad: std::collections::BTreeMap<String, (u64, u64, Vec<String>)> = Default::default();
    for seed in 1..=runs {
        let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let f = Fixture::new("rv-fuzz");
        let book = f.file("Book.pdf", ORIGINAL);
        let mut doc = f.open_from(&book);
        let mut log: Vec<String> = vec![];
        // Versions which must stay readable beside the document.
        let mut foreign: Vec<Vec<u8>> = vec![];
        let mut good = ORIGINAL.to_vec();
        let mut revisions: BTreeSet<u64> = BTreeSet::from([1]);
        let mut n = 0u32;
        let mut report = |kind: &str, log: &Vec<String>| {
            let e = bad.entry(kind.into()).or_insert_with(|| (0, seed, log.clone()));
            e.0 += 1;
            if log.len() < e.2.len() {
                *e = (e.0, seed, log.clone());
            }
        };
        for _ in 0..3 + r.next(10) {
            n += 1;
            match r.next(10) {
                0..=2 => {
                    let bytes = format!("%PDF-1.7\n% version {n:08}\n%%EOF\n").into_bytes();
                    let expected = doc.state().current.map(|c| c.id);
                    let ok = doc.mutate(expected, Mutation::new(Change::Rewrite {
                        source: Source::Bytes(&bytes), imported: false, open_only: false, destination: None,
                    }));
                    if let Ok(MutationResult::Committed(c)) = &ok {
                        revisions.insert(c.id);
                        let _ = doc.retain(&revisions.iter().copied().collect::<Vec<_>>());
                    }
                    log.push(format!("edit {n} -> {}", ok.is_ok()));
                }
                3..=5 => {
                    let fail = r.next(2) == 0;
                    let exchange = r.next(2) == 0;
                    let point = POINTS[r.next(POINTS.len() as u64) as usize];
                    let skip = r.next(4);
                    if fail {
                        let mut seen = 0;
                        hooks::on(point, move || {
                            seen += 1;
                            if seen > skip { Err(io::Error::other(drill::Forced)) } else { Ok(()) }
                        });
                    }
                    if !exchange { fail_at("s4-exchange"); }
                    let state = doc.state();
                    let had_current = state.current.is_some();
                    let bytes = state.current.as_ref().and_then(|c| doc.read(0, c.length).ok());
                    let result = doc.save(SaveOptions {
                        expected: state.current.map(|c| c.id),
                        byte_revision: Some(state.byte_revision),
                        ..SaveOptions::default()
                    });
                    hooks::clear();
                    log.push(format!("save fail={fail}@{point}#{skip} exchange={exchange} -> {}", match &result {
                        Ok(SaveResult::Saved { acknowledgment_error, kept_original, .. }) => format!("saved ack_err={} kept={}", acknowledgment_error.is_some(), kept_original.is_some()),
                        Ok(other) => format!("{other:?}").chars().take(40).collect(),
                        Err(e) => format!("err {e}").chars().take(60).collect(),
                    }));
                    if matches!(result, Ok(SaveResult::Saved { .. })) && had_current {
                        let at = fs::read(&book).ok();
                        if at != bytes { report("said saved, file differs", &log); }
                        if let Some(at) = at { good = at; }
                    }
                }
                6 => {
                    // Another program writes, in place or by rename, with or without the old time.
                    let Ok(at) = fs::read(&book) else { continue };
                    let mut bytes = format!("%PDF-1.7\n% foreign {n:08}\n%%EOF\n").into_bytes();
                    bytes.resize(at.len(), b' ');
                    let time = fs::metadata(&book).unwrap().modified().unwrap();
                    let (rename, hide) = (r.next(2) == 0, r.next(2) == 0);
                    let target = if rename { f.files.join("sync.tmp") } else { book.clone() };
                    if rename { fs::write(&target, &bytes).unwrap() } else {
                        use std::io::Write;
                        fs::OpenOptions::new().write(true).open(&target).unwrap().write_all(&bytes).unwrap();
                    }
                    if hide { fs::OpenOptions::new().write(true).open(&target).unwrap().set_modified(time).unwrap(); }
                    if rename { fs::rename(&target, &book).unwrap(); }
                    // That program replaced what was there.
                    foreign.retain(|x| *x != at || all_beside(&f).contains(x));
                    if good == at { good = bytes.clone(); }
                    foreign.push(bytes);
                    log.push(format!("foreign {n} rename={rename} hide={hide}"));
                }
                7 => {
                    let ids: Vec<u64> = revisions.iter().copied().collect();
                    let id = ids[r.next(ids.len() as u64) as usize];
                    let expected = doc.state().current.map(|c| c.id);
                    let ok = doc.restore(expected, id, DraftsAfter::Clear);
                    log.push(format!("restore {id} -> {}", match ok { Ok(RestoreResult::Committed(_)) => "ok".into(), Ok(_) => "refused".to_string(), Err(e) => e.to_string() }));
                    let _ = doc.retain(&ids);
                }
                8 => {
                    drop(doc);
                    doc = f.reopen();
                    log.push(format!("crash+reopen dirty={}", doc.state().dirty));
                }
                _ => {
                    let _ = doc.remove();
                    log.push("discard".into());
                    for x in &foreign { if !holds(&f, x) { report("foreign version gone", &log); } }
                    if !holds(&f, &good) { report("last good version gone after discard", &log); }
                    if f.beside().iter().any(|x| x.starts_with('.')) { report("hidden file left after discard", &log); }
                    break_doc(&f, &book, &mut foreign, &mut good, &mut revisions);
                    doc = f.open_from(&book);
                    continue;
                }
            }
            for x in &foreign { if !holds(&f, x) { report("foreign version gone", &log); } }
            if fs::symlink_metadata(&book).is_err() { report("no file under the name", &log); }
        }
        
        drop(doc);
        let Ok(mut doc) = DocumentDirectory::open(&f.store, "doc") else { report("cannot reopen", &log); continue };
        for x in &foreign { if !holds(&f, x) { report("foreign version gone", &log); } }
        let state = doc.state();
        if !state.dirty && let Some(c) = &state.current
            && foreign.last() != fs::read(&book).ok().as_ref()
            && doc.read(0, c.length).ok() != fs::read(&book).ok()
        {
            report("clean but the file differs", &log);
        }
        let names = f.beside();
        if names.iter().any(|x| x.starts_with('.')) { report("hidden file left after reopen", &log); }
        let stored = store_files(&f);
        if stored.iter().any(|x| x.ends_with(".tmp")) { report("temporary file left in the store", &log); }
        let _ = doc.take_kept_originals();
    }
    for (kind, (count, seed, log)) in &bad {
        eprintln!("FUZZ {kind}: {count} times, shortest seed {seed}\n    {}", log.join("\n    "));
    }
    eprintln!("FUZZ {runs} runs, {} kinds of violation", bad.len());
}

fn break_doc(f: &Fixture, book: &Path, foreign: &mut Vec<Vec<u8>>, good: &mut Vec<u8>, revisions: &mut BTreeSet<u64>) {
    let _ = fs::remove_dir_all(f.doc_dir());
    *foreign = vec![];
    *good = fs::read(book).unwrap_or_default();
    *revisions = BTreeSet::from([1]);
}

/// `Expected` is used by the crash variants on main.
#[test]
fn review_approval_is_fixed_before_the_save() {
    let f = Fixture::new("rv-dialog");
    let book = f.file("Book.pdf", ORIGINAL);
    let target = f.file("Target.pdf", EXTERNAL);
    let mut doc = f.open_from(&book);
    append(&mut doc, EDIT_A);
    // What the editor records when the dialog returns.
    let fact = witness::approval(&target).unwrap().unwrap();
    let mut changed = EXTERNAL.to_vec();
    changed[20] ^= 1;
    fs::write(&target, &changed).unwrap();
    let state = doc.state();
    let result = doc.save(SaveOptions {
        expected: state.current.map(|c| c.id),
        byte_revision: Some(state.byte_revision),
        save_as: Some(&target),
        save_as_expected: Expected::Version(fact),
        ..SaveOptions::default()
    });
    assert!(matches!(result, Ok(SaveResult::Conflict { .. })), "{result:?}");
    assert_eq!(fs::read(&target).unwrap(), changed);
}
