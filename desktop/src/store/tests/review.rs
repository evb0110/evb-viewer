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
    fs::OpenOptions::new()
        .write(true)
        .open(&other)
        .unwrap()
        .set_modified(time)
        .unwrap();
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
    eprintln!(
        "H9 failed={failed} original before={before} after B's Save={after} B={result:?} beside={:?}",
        f.beside()
    );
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
    "commit",
    "s2-revision-written",
    "s2a-committed",
    "s3-reserved",
    "s3-copied",
    "s3-staged",
    "s4-checked",
    "s4-exchanged",
    "s4-displaced",
    "s4-in-place",
    "s4-replaced",
    "s5-before-acknowledge",
    "staged-removal",
    "atomic-directory-sync",
];

/// Random orders. Every foreign version stays readable beside the file unless its own writer replaced it;
/// a Save that says so has written its bytes; a clean document's bytes are at its destination; after a
/// Discard the last version saved or opened is beside the file unless a later Save was reported as done.
#[test]
fn review_random_orders() {
    let number = |name: &str, or: u64| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(or)
    };
    let runs = number("EVB_REVIEW_RUNS", 3000);
    let stop = Instant::now() + Duration::from_secs(number("EVB_REVIEW_SECONDS", 1200));
    let next = std::sync::atomic::AtomicU64::new(1);
    let results: Vec<_> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..number("EVB_REVIEW_THREADS", 4))
            .map(|_| scope.spawn(|| random_orders(&next, runs, stop)))
            .collect();
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect()
    });
    let mut bad: Violations = Default::default();
    let mut done = 0;
    for (count, found) in results {
        done += count;
        for (kind, (times, seed, log)) in found {
            let e = bad.entry(kind).or_insert_with(|| (0, seed, log.clone()));
            e.0 += times;
            if log.len() < e.2.len() {
                *e = (e.0, seed, log);
            }
        }
    }
    for (kind, (count, seed, log)) in &bad {
        eprintln!(
            "FUZZ {kind}: {count} times, shortest seed {seed}\n    {}",
            log.join("\n    ")
        );
    }
    eprintln!(
        "FUZZ {done} of {runs} runs, {} kinds of violation",
        bad.len()
    );
    assert!(
        bad.keys()
            .all(|kind| kind.starts_with("nothing to save, file differs"))
    );
}

type Violations = std::collections::BTreeMap<String, (u64, u64, Vec<String>)>;

fn random_orders(
    next: &std::sync::atomic::AtomicU64,
    runs: u64,
    stop: Instant,
) -> (u64, Violations) {
    let mut bad: Violations = Default::default();
    let mut done = 0;
    loop {
        let seed = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if seed > runs || Instant::now() > stop {
            break;
        }
        done += 1;
        let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let f = Fixture::new("rv-fuzz");
        let book = f.file("Book.pdf", ORIGINAL);
        let mut doc = open_described(&f, &book);
        let mut log: Vec<String> = vec![];
        // Versions which must stay readable beside the document.
        let mut foreign: Vec<Vec<u8>> = vec![];
        let mut good = ORIGINAL.to_vec();
        // What the document's last Save wrote, or what it opened.
        let mut last_saved = good.clone();
        let mut revisions: BTreeSet<u64> = BTreeSet::from([1]);
        let mut n = 0u32;
        let mut report = |kind: &str, log: &Vec<String>| {
            let hidden = log
                .iter()
                .any(|line| line.ends_with("rename=false hide=true"));
            let kind = format!(
                "{kind}{}",
                if hidden {
                    " (after a write no metadata shows)"
                } else {
                    ""
                }
            );
            let e = bad.entry(kind).or_insert_with(|| (0, seed, log.clone()));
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
                    let ok = doc.mutate(
                        expected,
                        Mutation::new(Change::Rewrite {
                            source: Source::Bytes(&bytes),
                            imported: false,
                            open_only: false,
                            destination: None,
                        }),
                    );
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
                            if seen > skip {
                                Err(io::Error::other(drill::Forced))
                            } else {
                                Ok(())
                            }
                        });
                    }
                    if !exchange {
                        fail_at("s4-exchange");
                    }
                    let state = doc.state();
                    let had_current = state.current.is_some();
                    let bytes = state
                        .current
                        .as_ref()
                        .and_then(|c| doc.read(0, c.length).ok());
                    let result = doc.save(SaveOptions {
                        expected: state.current.map(|c| c.id),
                        byte_revision: Some(state.byte_revision),
                        ..SaveOptions::default()
                    });
                    hooks::clear();
                    log.push(format!(
                        "save fail={fail}@{point}#{skip} exchange={exchange} -> {}",
                        match &result {
                            Ok(SaveResult::Saved {
                                acknowledgment_error,
                                kept_original,
                                ..
                            }) => format!(
                                "saved ack_err={} kept={}",
                                acknowledgment_error.is_some(),
                                kept_original.is_some()
                            ),
                            Ok(other) => format!("{other:?}").chars().take(40).collect(),
                            Err(e) => format!("err {e}").chars().take(60).collect(),
                        }
                    ));
                    if matches!(result, Ok(SaveResult::Saved { .. })) && had_current {
                        let at = fs::read(&book).ok();
                        // Nothing to save: the store leaves the file alone, also when another program wrote it.
                        if at != bytes {
                            report(
                                if bytes.as_ref() != Some(&last_saved) {
                                    "said saved with edits, file differs"
                                } else {
                                    "nothing to save, file differs"
                                },
                                &log,
                            );
                        }
                        if at == bytes
                            && let Some(at) = &at
                        {
                            last_saved = at.clone();
                        }
                        if let Some(at) = at {
                            good = at;
                        }
                    }
                }
                6 => {
                    // Another program writes, in place or by rename, with or without the old time.
                    let Ok(at) = fs::read(&book) else { continue };
                    let mut bytes = format!("%PDF-1.7\n% foreign {n:08}\n%%EOF\n").into_bytes();
                    bytes.resize(at.len(), b' ');
                    let time = fs::metadata(&book).unwrap().modified().unwrap();
                    let (rename, hide) = (r.next(2) == 0, r.next(2) == 0);
                    let target = if rename {
                        f.files.join("sync.tmp")
                    } else {
                        book.clone()
                    };
                    if rename {
                        fs::write(&target, &bytes).unwrap()
                    } else {
                        use std::io::Write;
                        fs::OpenOptions::new()
                            .write(true)
                            .open(&target)
                            .unwrap()
                            .write_all(&bytes)
                            .unwrap();
                    }
                    if hide {
                        fs::OpenOptions::new()
                            .write(true)
                            .open(&target)
                            .unwrap()
                            .set_modified(time)
                            .unwrap();
                    }
                    if rename {
                        fs::rename(&target, &book).unwrap();
                    }
                    // That program replaced what was there.
                    foreign.retain(|x| *x != at || all_beside(&f).contains(x));
                    if good == at {
                        good = bytes.clone();
                    }
                    foreign.push(bytes);
                    log.push(format!("foreign {n} rename={rename} hide={hide}"));
                }
                7 => {
                    let ids: Vec<u64> = revisions.iter().copied().collect();
                    let id = ids[r.next(ids.len() as u64) as usize];
                    let expected = doc.state().current.map(|c| c.id);
                    let ok = doc.restore(expected, id, DraftsAfter::Clear);
                    log.push(format!(
                        "restore {id} -> {}",
                        match ok {
                            Ok(RestoreResult::Committed(_)) => "ok".into(),
                            Ok(_) => "refused".to_string(),
                            Err(e) => e.to_string(),
                        }
                    ));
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
                    for x in &foreign {
                        if !holds(&f, x) {
                            report("foreign version gone", &log);
                        }
                    }
                    if !holds(&f, &good) {
                        report("last good version gone after discard", &log);
                    }
                    if f.beside().iter().any(|x| x.starts_with('.')) {
                        report("hidden file left after discard", &log);
                    }
                    break_doc(&f, &book, &mut foreign, &mut good, &mut revisions);
                    last_saved = good.clone();
                    doc = open_described(&f, &book);
                    continue;
                }
            }
            for x in &foreign {
                if !holds(&f, x) {
                    report("foreign version gone", &log);
                }
            }
            if fs::symlink_metadata(&book).is_err() {
                report("no file under the name", &log);
            }
        }

        drop(doc);
        let Ok(mut doc) = DocumentDirectory::open(&f.store, "doc") else {
            report("cannot reopen", &log);
            continue;
        };
        for x in &foreign {
            if !holds(&f, x) {
                report("foreign version gone", &log);
            }
        }
        let state = doc.state();
        if !state.dirty
            && let Some(c) = &state.current
            && foreign.last() != fs::read(&book).ok().as_ref()
            && doc.read(0, c.length).ok() != fs::read(&book).ok()
        {
            report("clean but the file differs", &log);
        }
        let names = f.beside();
        if names.iter().any(|x| x.starts_with('.')) {
            report("hidden file left after reopen", &log);
        }
        let stored = store_files(&f);
        if stored.iter().any(|x| x.ends_with(".tmp")) {
            report("temporary file left in the store", &log);
        }
        let _ = doc.take_kept_originals();
    }
    (done, bad)
}

/// As the editor opens a file: the store knows what the opened bytes were.
fn open_described(f: &Fixture, book: &Path) -> DocumentDirectory {
    let mut doc = f.open_from(book);
    let length = fs::metadata(book).unwrap().len();
    doc.describe_opened(&witness::content_of_path(book, length).unwrap(), None)
        .unwrap();
    doc
}

fn break_doc(
    f: &Fixture,
    book: &Path,
    foreign: &mut Vec<Vec<u8>>,
    good: &mut Vec<u8>,
    revisions: &mut BTreeSet<u64>,
) {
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
    // Systems stamp a change with a clock that ticks every few milliseconds.
    std::thread::sleep(Duration::from_millis(50));
    fs::write(&target, &changed).unwrap();
    let state = doc.state();
    let result = doc.save(SaveOptions {
        expected: state.current.map(|c| c.id),
        byte_revision: Some(state.byte_revision),
        save_as: Some(&target),
        save_as_expected: Expected::Version(fact),
        ..SaveOptions::default()
    });
    assert!(
        matches!(result, Ok(SaveResult::Conflict { .. })),
        "{result:?}"
    );
    assert_eq!(fs::read(&target).unwrap(), changed);
}

fn save_over(doc: &mut DocumentDirectory, target: Option<&Path>) -> Result<SaveResult, StoreError> {
    let fact = target.and_then(|target| witness::approval(target).unwrap());
    let state = doc.state();
    doc.save(SaveOptions {
        expected: state.current.map(|c| c.id),
        byte_revision: Some(state.byte_revision),
        save_as: target,
        save_as_expected: fact.map_or_else(Expected::default, Expected::Version),
        ..SaveOptions::default()
    })
}

/// What a Save told the person, and any kept file it named.
fn told(result: &Result<SaveResult, StoreError>, named: &mut Vec<PathBuf>) -> String {
    match result {
        Ok(SaveResult::Saved {
            kept_original,
            acknowledgment_error,
            ..
        }) => {
            named.extend(kept_original.clone());
            format!("saved(ack_error={})", acknowledgment_error.is_some())
        }
        Ok(SaveResult::Conflict { kept_original, .. }) => {
            named.extend(kept_original.clone());
            "conflict".into()
        }
        Ok(other) => format!("{other:?}").chars().take(30).collect(),
        Err(error) => format!("error({error})").chars().take(70).collect(),
    }
}

/// Files beside the document that hold an earlier version and that nothing told the person about.
fn unnamed(f: &Fixture, bytes: &[u8], named: &[PathBuf]) -> Vec<String> {
    let names: Vec<_> = named
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    f.beside()
        .into_iter()
        .filter(|n| {
            n.contains("(original)")
                && !names.contains(n)
                && fs::read(f.files.join(n)).unwrap() == bytes
        })
        .collect()
}

const DISK_POINTS: &[&str] = &[
    "commit",
    "manifest-temp-written",
    "atomic-directory-sync",
    "s2-drafts-written",
    "s2-appended",
    "s2-revision-written",
    "s2a-committed",
    "s3-reserved",
    "s3-copied",
    "s3-staged",
    "s4-checked",
    "s4-exchanged",
    "s4-displaced",
    "s4-in-place",
    "s4-journal-displaced",
    "s4-replaced",
    "s5-before-acknowledge",
    "s6-before-release",
    "staged-removal",
    "move-hard-link",
    "move-linked",
];

/// One Save (or Save As over an existing file) meets a full disk from one step on. Then the disk has room
/// again and the person goes on in every way, with or without a crash first. `after` is how often the step
/// still works before.
#[test]
fn review_full_disk_at_each_step_then_every_way_on() {
    let (mut cases, mut lost, mut silent) = (0, 0, 0);
    for over in [false, true] {
        for point in DISK_POINTS {
            for after in 0..3 {
                for exchange in [true, false] {
                    for crash in [false, true] {
                        for way in [
                            "discard",
                            "save",
                            "save+discard",
                            "edit+save",
                            "save as again",
                            "undo+save",
                        ] {
                            let case = format!(
                                "over={over} {point}#{after} exchange={exchange} crash={crash} then {way}"
                            );
                            let f = Fixture::new("rv-disk");
                            let book = f.file("Book.pdf", ORIGINAL);
                            let other = f.file("Other.pdf", EXTERNAL);
                            let victim = if over { EXTERNAL } else { ORIGINAL };
                            let mut doc = f.open_from(&book);
                            append(&mut doc, EDIT_A);
                            let edited = current_bytes(&doc);
                            let mut seen = 0;
                            hooks::on(point, move || {
                                seen += 1;
                                if seen > after {
                                    Err(io::Error::from_raw_os_error(28))
                                } else {
                                    Ok(())
                                }
                            });
                            if !exchange {
                                fail_at("s4-exchange");
                            }
                            let mut named = vec![];
                            let first = save_over(&mut doc, over.then_some(other.as_path()));
                            hooks::clear();
                            if first.is_ok() {
                                continue;
                            }
                            cases += 1;
                            let mut log = vec![told(&first, &mut named)];
                            // The store says the approved replacement is done and only its record failed: the app
                            // reports "Saved the copy", so the file must hold all of it.
                            let written = matches!(&first, Err(StoreError::Publication(failure)) if failure.external_write_committed == Some(true));
                            if written && (!over || fs::read(&other).unwrap() != edited) {
                                lost += 1;
                                eprintln!("DISK SAID WRITTEN {case}: {log:?}");
                            }
                            // The app reads the notices as soon as a Save returns.
                            named.extend(doc.take_kept_originals().into_iter().map(|k| k.kept));
                            if crash {
                                drop(doc);
                                doc = f.reopen();
                            }
                            named.extend(doc.take_kept_originals().into_iter().map(|k| k.kept));
                            log.push(format!("dirty={}", doc.state().dirty));
                            if doc.state().current.is_none() || current_bytes(&doc) != edited {
                                lost += 1;
                                eprintln!("DISK EDIT LOST {case}: {log:?}");
                            }
                            // What the person said to replace after the failure.
                            let mut replaced = written;
                            if way == "edit+save" {
                                append(&mut doc, EDIT_B);
                            }
                            if way == "undo+save" {
                                let current = doc.state().current.map(|c| c.id);
                                log.push(format!(
                                    "undo ok={}",
                                    doc.restore(current, 1, DraftsAfter::Clear).is_ok()
                                ));
                            }
                            if way != "discard" {
                                let target = (way == "save as again").then_some(other.as_path());
                                let again = save_over(&mut doc, target);
                                log.push(told(&again, &mut named));
                                let saved = matches!(again, Ok(SaveResult::Saved { .. }));
                                if !saved {
                                    eprintln!("DISK RETRY REFUSED {case}: {log:?}");
                                }
                                replaced |= saved && (!over || target.is_some());
                            }
                            named.extend(doc.take_kept_originals().into_iter().map(|k| k.kept));
                            if way.ends_with("discard") {
                                named.extend(doc.remove().unwrap().into_iter().map(|k| k.kept));
                            } else {
                                drop(doc);
                                drop(f.reopen());
                            }
                            if !replaced && !holds(&f, victim) {
                                lost += 1;
                                eprintln!(
                                    "DISK VERSION LOST {case}: {log:?} beside={:?}",
                                    f.beside()
                                );
                            }
                            let quiet = unnamed(&f, victim, &named);
                            if !quiet.is_empty() {
                                silent += 1;
                                eprintln!("DISK UNNAMED {case}: {quiet:?} {log:?}");
                            }
                            if !book.exists() || !other.exists() {
                                lost += 1;
                                eprintln!("DISK NO FILE {case}: {:?}", f.beside());
                            }
                        }
                    }
                }
            }
        }
    }
    eprintln!("DISK {cases} failed Saves followed up: {lost} lost, {silent} kept without a word");
    assert_eq!((lost, silent), (0, 0));
}

/// A real full disk: `EVB_REVIEW_SMALL_DISK` is a small volume of its own. Every amount of room, 4 KB apart.
#[test]
fn review_real_full_disk() {
    let Some(disk) = std::env::var_os("EVB_REVIEW_SMALL_DISK").map(PathBuf::from) else {
        eprintln!("REALDISK not run: no small volume");
        return;
    };
    let big = |byte: u8| [ORIGINAL, &vec![byte; 60_000], b"\n%%EOF\n"].concat();
    let (original, external) = (big(b'o'), big(b'e'));
    let (mut failed, mut bad) = (0, 0);
    for over in [false, true] {
        for crash in [false, true] {
            for room in (0..90).map(|n| n * 4096) {
                let base = disk.join(format!("case-{over}-{crash}-{room}"));
                let mut f = Fixture::at(base);
                f.owned = true;
                let book = f.file("Book.pdf", &original);
                let other = f.file("Other.pdf", &external);
                let mut doc = f.open_from(&book);
                append(&mut doc, EDIT_A);
                let edited = current_bytes(&doc);
                let (ballast, reserve) = (disk.join("ballast"), disk.join("reserve"));
                fs::write(&reserve, vec![1u8; room]).unwrap();
                {
                    use std::io::Write;
                    let mut file = fs::File::create(&ballast).unwrap();
                    while file.write_all(&[1u8; 4096]).is_ok() {}
                }
                fs::remove_file(&reserve).unwrap();
                let mut named = vec![];
                let first = save_over(&mut doc, over.then_some(other.as_path()));
                fs::remove_file(&ballast).unwrap();
                let case = format!("over={over} crash={crash} room={room}");
                let said = told(&first, &mut named);
                if crash {
                    drop(doc);
                    doc = f.reopen();
                }
                if current_bytes(&doc) != edited {
                    bad += 1;
                    eprintln!("REALDISK EDIT LOST {case}: {said}");
                }
                if first.is_err() {
                    failed += 1;
                    let victim = if over { &external } else { &original };
                    if !holds(&f, victim) {
                        bad += 1;
                        eprintln!("REALDISK VERSION LOST {case}: {said}");
                    }
                }
                let again = save_over(&mut doc, over.then_some(other.as_path()));
                if !matches!(again, Ok(SaveResult::Saved { .. })) {
                    eprintln!("REALDISK RETRY REFUSED {case}: {said} then {again:?}");
                }
            }
        }
    }
    eprintln!("REALDISK {failed} of 360 Saves failed for room, {bad} bad");
    assert!(failed > 0);
}

/// Two documents on one file, as two apps have it: A's Save fails at each step, B saves in each way, and A
/// goes on in each way. A was told its Save may not have happened; B is a Conflict or an approved Save As.
#[test]
fn review_two_documents_one_file_every_way() {
    let (mut cases, mut lost, mut silent) = (0, 0, 0);
    for point in DISK_POINTS {
        for exchange in [true, false] {
            for b_way in ["save", "save as over it", "open late"] {
                for a_way in ["discard", "crash+discard", "save", "crash+save", "leave"] {
                    let case = format!("{point} exchange={exchange} B {b_way} A {a_way}");
                    let f = Fixture::new("rv-two");
                    let book = f.file("Book.pdf", ORIGINAL);
                    let mut a = f.open_from(&book);
                    let open_b = || {
                        DocumentDirectory::create(
                            &f.store,
                            Name::File("Book.pdf"),
                            Some("other".into()),
                            Init::Destination(&book),
                        )
                        .unwrap()
                    };
                    let mut early = (b_way != "open late").then(open_b);
                    append(&mut a, EDIT_A);
                    if let Some(b) = &mut early {
                        append(b, EDIT_B);
                    }
                    fail_at(point);
                    if !exchange {
                        fail_at("s4-exchange");
                    }
                    let mut named = vec![];
                    let first = save_over(&mut a, None);
                    hooks::clear();
                    if first.is_ok() {
                        continue;
                    }
                    cases += 1;
                    let mut b = early.take().unwrap_or_else(|| {
                        let mut b = open_b();
                        append(&mut b, EDIT_B);
                        b
                    });
                    let second = save_over(
                        &mut b,
                        (b_way == "save as over it").then_some(book.as_path()),
                    );
                    let mut log = vec![told(&first, &mut named), told(&second, &mut named)];
                    let after_b = holds(&f, ORIGINAL);
                    let b_saved = matches!(second, Ok(SaveResult::Saved { .. }));
                    // The app reads the notices as soon as a Save returns.
                    named.extend(a.take_kept_originals().into_iter().map(|k| k.kept));
                    if a_way.starts_with("crash") {
                        drop(a);
                        a = f.reopen();
                    }
                    if a_way.ends_with("save") {
                        log.push(told(&save_over(&mut a, None), &mut named));
                    }
                    named.extend(a.take_kept_originals().into_iter().map(|k| k.kept));
                    named.extend(b.take_kept_originals().into_iter().map(|k| k.kept));
                    if a_way.ends_with("discard") {
                        named.extend(a.remove().unwrap().into_iter().map(|k| k.kept));
                    } else {
                        drop(a);
                    }
                    let kept = holds(&f, ORIGINAL);
                    let done = b_saved
                        || (a_way.ends_with("save") && log.last().unwrap().starts_with("saved"));
                    if !kept {
                        if !done {
                            lost += 1;
                        }
                        eprintln!(
                            "TWO original gone ({}) {case}: after B's Save={after_b} {log:?} beside={:?}",
                            if done { "a Save replaced it" } else { "LOST" },
                            f.beside()
                        );
                    }
                    let quiet = unnamed(&f, ORIGINAL, &named);
                    if !quiet.is_empty() {
                        silent += 1;
                        eprintln!("TWO UNNAMED {case}: {quiet:?} {log:?}");
                    }
                }
            }
        }
    }
    eprintln!("TWO {cases} cases: {lost} lost, {silent} kept without a word");
    assert_eq!((lost, silent), (0, 0));
}

/// The process is really killed at every step of every kind of Save, then again while the next start
/// recovers. The file is one whole version, the edit is still in the document, the other file is whole.
#[test]
fn review_kill_at_each_step() {
    let edited = concat(&[ORIGINAL, EDIT_A]);
    let (mut killed, mut bad) = (0, vec![]);
    for scenario in [
        "save",
        "save-sequence",
        "save-as-approved",
        "save-as-journaled",
    ] {
        for point in DISK_POINTS {
            for occurrence in 1..=3 {
                let at = format!("{point}#{occurrence}");
                let again: &[Option<&str>] = if occurrence == 1 {
                    &[
                        None,
                        Some("commit"),
                        Some("move-hard-link"),
                        Some("move-linked"),
                        Some("atomic-directory-sync"),
                    ]
                } else {
                    &[None]
                };
                for second in again {
                    let f = Fixture::new("rv-kill");
                    let book = f.file("Book.pdf", ORIGINAL);
                    let other = f.file("Other.pdf", EXTERNAL);
                    let mut doc = f.open_from(&book);
                    append(&mut doc, EDIT_A);
                    drop(doc);
                    let reached = |at: &str| {
                        let _ = fs::remove_file(f.base.join("drill-marker"));
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            kill_at(&f, scenario, at)
                        }))
                        .is_ok()
                    };
                    if !reached(&at) {
                        break;
                    }
                    killed += 1;
                    let left = f.beside();
                    if second.is_some_and(|second| !reached(second)) {
                        continue;
                    }
                    let case = format!("{scenario} {at} then {second:?}, left {left:?}");
                    let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let mut doc = f.reopen();
                        let (at_book, at_other) =
                            (fs::read(&book).unwrap(), fs::read(&other).unwrap());
                        assert!(
                            at_book == ORIGINAL
                                || (at_book == edited && !scenario.starts_with("save-as")),
                            "Book.pdf"
                        );
                        assert!(
                            at_other == EXTERNAL
                                || (at_other == edited && scenario.starts_with("save-as")),
                            "Other.pdf"
                        );
                        assert_eq!(current_bytes(&doc), edited, "the edit");
                        if !doc.state().dirty {
                            assert!(
                                at_book == edited || at_other == edited,
                                "clean but not written"
                            );
                        }
                        assert!(
                            !f.beside().iter().any(|n| n.starts_with('.')),
                            "hidden file left: {:?}",
                            f.beside()
                        );
                        assert!(
                            matches!(save_over(&mut doc, None), Ok(SaveResult::Saved { .. })),
                            "the next Save"
                        );
                    }));
                    if let Err(error) = checked {
                        let why = error
                            .downcast_ref::<String>()
                            .cloned()
                            .or_else(|| error.downcast_ref::<&str>().map(|s| s.to_string()));
                        bad.push(format!("{case}: {why:?} beside={:?}", f.beside()));
                    }
                }
            }
        }
    }
    for line in &bad {
        eprintln!("KILL BAD {line}");
    }
    eprintln!("KILL {killed} kills, {} bad", bad.len());
    assert!(bad.is_empty());
}

/// Changes a byte in place, in the same file.
fn change_openly(path: &Path) -> io::Result<()> {
    use std::io::Write;
    let bytes = super::foreign::changed(&fs::read(path)?);
    fs::OpenOptions::new()
        .write(true)
        .open(path)?
        .write_all(&bytes)
}

/// Save and Save As on each volume of `EVB_REVIEW_VOLUMES`: untouched, and with a change no metadata shows right
/// after the replacement or before the approved file is replaced.
#[test]
fn review_saves_on_volumes() {
    let Ok(volumes) = std::env::var("EVB_REVIEW_VOLUMES") else {
        eprintln!("VOLUME not run: no volumes");
        return;
    };
    let edited = concat(&[ORIGINAL, EDIT_A]);
    let mut bad = 0;
    for (volume, folder) in volumes.split(';').filter_map(|pair| pair.split_once('=')) {
        for save_as in [false, true] {
            for point in [
                None,
                Some("s4-checked"),
                Some("s4-replaced"),
                Some("s5-before-acknowledge"),
            ] {
                let f = Fixture::new("volume");
                let folder =
                    Path::new(folder).join(format!("{save_as}-{}", point.unwrap_or("untouched")));
                fs::create_dir_all(&folder).unwrap();
                let (book, other) = (folder.join("Book.pdf"), folder.join("Other.pdf"));
                fs::write(&book, ORIGINAL).unwrap();
                fs::write(&other, EXTERNAL).unwrap();
                let mut doc = f.open_from(&book);
                append(&mut doc, EDIT_A);
                let target = if save_as { &other } else { &book };
                let chosen = witness::choice(target).unwrap().unwrap();
                if let Some(point) = point {
                    let target = target.clone();
                    // A share does not take the old time back, so there the time tells the change too.
                    let shows_time = volume == "samba";
                    hooks::on(point, move || {
                        std::thread::sleep(Duration::from_millis(50));
                        if shows_time {
                            return change_openly(&target);
                        }
                        super::foreign::change_in_place(&target).map(drop)
                    });
                }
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
                let old = if save_as { EXTERNAL } else { ORIGINAL };
                let at_target = fs::read(target).unwrap_or_default();
                let mut copies: Vec<Vec<u8>> = fs::read_dir(&folder)
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    // macOS keeps attributes in such files where a volume has none.
                    .filter(|path| {
                        !path
                            .file_name()
                            .unwrap()
                            .to_string_lossy()
                            .starts_with("._")
                    })
                    .filter(|path| *path != book && *path != other)
                    .map(|path| fs::read(path).unwrap())
                    .collect();
                let saved = matches!(result, Ok(SaveResult::Saved { .. }));
                let good = match point {
                    None => saved && at_target == edited && copies.is_empty(),
                    Some("s4-checked") => {
                        saved
                            && at_target == edited
                            && copies.len() == 1
                            && copies.pop().unwrap() == super::foreign::changed(old)
                    }
                    Some("s4-replaced") => {
                        !saved && at_target == super::foreign::changed(&edited) && copies == [old]
                    }
                    Some(_) => !saved && at_target == super::foreign::changed(&edited),
                };
                bad += usize::from(!good);
                eprintln!(
                    "VOLUME {volume} save_as={save_as} {}: good={good} saved={saved} dirty={} copies={} {}",
                    point.unwrap_or("untouched"),
                    doc.state().dirty,
                    copies.len(),
                    if good {
                        String::new()
                    } else {
                        let holds = |bytes: &[u8]| {
                            if bytes == edited {
                                "the new version"
                            } else if bytes == old {
                                "the old version"
                            } else if bytes == super::foreign::changed(old) {
                                "the other program's version"
                            } else if bytes.is_empty() {
                                "nothing"
                            } else {
                                "something else"
                            }
                        };
                        let kept: Vec<_> = copies.iter().map(|copy| holds(copy)).collect();
                        format!(
                            "TARGET HOLDS {}, COPIES HOLD {kept:?}, {result:?}",
                            holds(&at_target)
                        )
                    }
                );
            }
        }
    }
    assert_eq!(bad, 0);
}

/// Saves nothing disturbs, several in a row: the first, one at once after it, and one after a FAT volume had
/// time to show the time of its last rename. Then a start, and one more Save.
#[test]
fn review_repeated_saves_on_volumes() {
    let Ok(volumes) = std::env::var("EVB_REVIEW_VOLUMES") else {
        eprintln!("REPEAT not run: no volumes");
        return;
    };
    let mut bad = 0;
    for (volume, folder) in volumes.split(';').filter_map(|pair| pair.split_once('=')) {
        for save_as in [false, true] {
            for run in 0..3 {
                let f = Fixture::new("repeat");
                let folder = Path::new(folder).join(format!("repeat-{save_as}-{run}"));
                fs::create_dir_all(&folder).unwrap();
                let (book, other) = (folder.join("Book.pdf"), folder.join("Other.pdf"));
                fs::write(&book, ORIGINAL).unwrap();
                fs::write(&other, EXTERNAL).unwrap();
                let target = if save_as { &other } else { &book };
                let mut doc = f.open_from(&book);
                let mut bytes = ORIGINAL.to_vec();
                for (step, wait) in [("first", 0), ("at once", 0), ("later", 5), ("restarted", 5)] {
                    std::thread::sleep(Duration::from_secs(wait));
                    let before = witness::path_fact(target).unwrap();
                    if step == "restarted" {
                        drop(doc);
                        doc = f.reopen();
                    }
                    let clean = step == "first" || !doc.state().dirty;
                    append(&mut doc, EDIT_A);
                    bytes.extend_from_slice(EDIT_A);
                    let as_new = save_as && step == "first";
                    let expected = if as_new {
                        Expected::Version(witness::choice(target).unwrap().unwrap())
                    } else {
                        Expected::Any
                    };
                    let known = doc.state().baseline;
                    let result = doc.save(SaveOptions {
                        expected: doc.state().current.map(|current| current.id),
                        save_as: as_new.then_some(target.as_path()),
                        save_as_expected: expected,
                        ..SaveOptions::default()
                    });
                    let names: Vec<_> = fs::read_dir(&folder)
                        .unwrap()
                        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                        .filter(|name| {
                            !name.starts_with("._") && name != "Book.pdf" && name != "Other.pdf"
                        })
                        .collect();
                    let good = clean
                        && matches!(
                            result,
                            Ok(SaveResult::Saved {
                                kept_original: None,
                                ..
                            })
                        )
                        && fs::read(target).unwrap() == bytes
                        && names.is_empty()
                        && !doc.state().dirty;
                    bad += usize::from(!good);
                    eprintln!(
                        "REPEAT {volume} save_as={save_as} run={run} {step}: good={good} clean={clean} time_or_id_moved={}{}",
                        step != "first" && before != known,
                        if good {
                            String::new()
                        } else {
                            format!(" BESIDE {names:?} {result:?}")
                        }
                    );
                }
            }
        }
    }
    assert_eq!(bad, 0);
}

/// How long a Save of a file of 500 MB takes with the reads as they were and with the second read, in turns.
#[test]
fn review_large_save_time() {
    use std::time::Instant;
    let Ok(volumes) = std::env::var("EVB_REVIEW_VOLUMES") else {
        eprintln!("LARGE not run: no volumes");
        return;
    };
    let mut large = vec![0u8; 500_000_000];
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    for word in large.chunks_exact_mut(8) {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        word.copy_from_slice(&state.to_le_bytes());
    }
    for (volume, folder) in volumes.split(';').filter_map(|pair| pair.split_once('=')) {
        if !["own-disk", "samba"].contains(&volume) {
            continue;
        }
        let f = Fixture::new("large");
        let folder = Path::new(folder).join("large");
        fs::create_dir_all(&folder).unwrap();
        let book = folder.join("Book.pdf");
        fs::write(&book, &large).unwrap();
        let mut doc = f.open_from(&book);
        let mut times = [Vec::new(), Vec::new()];
        for run in 0..11 {
            // The first Save warms up. Then the order changes in each pair, so neither is always the later one.
            let is_new = [1, 2].contains(&(run % 4));
            append(&mut doc, EDIT_A);
            hooks::OLD_READS.set(!is_new);
            let reads = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let start = Instant::now();
            let seen = reads.clone();
            hooks::on("content-read", move || {
                seen.borrow_mut().push(start.elapsed().as_millis());
                Ok(())
            });
            let result = save(&mut doc);
            let took = start.elapsed().as_millis();
            hooks::clear();
            hooks::OLD_READS.set(false);
            assert_saved(&result);
            eprintln!(
                "LARGE {volume} {run} second_read={is_new} took={took} ms, reads ended at {:?}",
                reads.borrow()
            );
            if run > 0 {
                times[usize::from(is_new)].push(took);
            }
        }
        for (name, times) in ["before", "after"].iter().zip(&mut times) {
            times.sort();
            eprintln!(
                "LARGE {volume} {name}: median {} ms of {times:?}",
                times[times.len() / 2]
            );
        }
        fs::remove_file(&book).unwrap();
    }
}
