//! Review of #3264 and #3266: orders of Save, failure, crash, Undo and foreign changes.
use super::*;
use std::collections::BTreeMap;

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
    "manifest-temp-written",
    "s5-set-aside",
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
    // Earlier reviews began at 1 and requested up to 20,000 orders of 3 to 12 actions.
    // Use separate seeds and longer orders. Every seed must finish for this test to pass.
    const FIRST: u64 = 0x0201_0000;
    const RUNS: u64 = 24_576;
    let next = std::sync::atomic::AtomicU64::new(FIRST);
    let results: Vec<_> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..4)
            .map(|_| scope.spawn(|| random_orders(&next, FIRST + RUNS)))
            .collect();
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect()
    });
    let mut bad = Violations::new();
    let mut done = 0;
    for (count, found) in results {
        done += count;
        for (kind, (times, seed, log)) in found {
            let e = bad.entry(kind).or_insert_with(|| (0, seed, log.to_vec()));
            e.0 += times;
            if log.len() < e.2.len() {
                *e = (e.0, seed, log);
            }
        }
    }
    assert_eq!(done, RUNS);
    assert!(
        bad.is_empty(),
        "shortest examples (count, seed, trace): {bad:#?}"
    );
}

/// A recovered publication and a restore of the earlier baseline can each be
/// followed by a clean Save after another program takes the destination.
#[test]
fn review_recovered_and_restored_clean_saves() {
    for seed in [33_639_142, 33_622_912] {
        let next = std::sync::atomic::AtomicU64::new(seed);
        let (done, failures) = random_orders(&next, seed + 1);
        assert_eq!(done, 1);
        assert!(failures.is_empty(), "seed {seed}: {failures:#?}");
    }
}

type Violations = std::collections::BTreeMap<String, (u64, u64, Vec<String>)>;

fn random_orders(next: &std::sync::atomic::AtomicU64, end: u64) -> (u64, Violations) {
    let mut bad = Violations::new();
    let mut done = 0;
    loop {
        let seed = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if seed >= end {
            break;
        }
        done += 1;
        let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let f = Fixture::new("rv-fuzz");
        let mut book = f.file("Book.pdf", ORIGINAL);
        let mut closed_copies = Vec::new();
        let mut doc = open_described(&f, &book);
        let mut log: Vec<String> = vec![];
        // Versions which must stay readable beside the document.
        let mut foreign: Vec<Vec<u8>> = vec![];
        let mut good = ORIGINAL.to_vec();
        // Actual versions installed at this path, even if acknowledging a Save failed.
        let mut installed = BTreeMap::from([(1, good.clone())]);
        let mut revisions = BTreeMap::from([(1, good.clone())]);
        let mut report = |kind: &str, log: &[String]| {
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
            let e = bad.entry(kind).or_insert_with(|| (0, seed, log.to_vec()));
            e.0 += 1;
            if log.len() < e.2.len() {
                *e = (e.0, seed, log.to_vec());
            }
        };
        for n in 1..=12 + r.next(9) {
            match r.next(11) {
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
                        revisions.insert(c.id, bytes);
                        let _ = doc.retain(&revisions.keys().copied().collect::<Vec<_>>());
                    }
                    log.push(format!("edit {n} -> {}", ok.is_ok()));
                }
                3..=5 => {
                    let fail = r.next(2) == 0;
                    let exchange = r.next(2) == 0;
                    let point = POINTS[r.next(POINTS.len() as u64) as usize];
                    let skip = if matches!(
                        point,
                        "commit" | "manifest-temp-written" | "atomic-directory-sync"
                    ) {
                        r.next(4)
                    } else {
                        0
                    };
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
                    let held_edits = state.current.as_ref().is_some_and(|c| {
                        !witness::same(c.witness.as_deref(), state.baseline.as_deref())
                    });
                    let bytes = state.current.as_ref().map(|_| current_bytes(&doc));
                    let before = fs::read(&book).ok();
                    let known_clean = !state.dirty
                        && !held_edits
                        && state
                            .current
                            .as_ref()
                            .is_some_and(|current| installed.get(&current.id) == bytes.as_ref());
                    let result = doc.save(SaveOptions {
                        expected: state.current.as_ref().map(|c| c.id),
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
                    let at = fs::read(&book).ok();
                    if let (Some(current), Some(bytes)) = (&state.current, &bytes)
                        && at.as_ref() == Some(bytes)
                    {
                        installed.insert(current.id, bytes.clone());
                    }
                    if matches!(result, Ok(SaveResult::Saved { .. })) && bytes.is_some() {
                        // A no-op must have started clean on these exact previously
                        // installed bytes and left the outside writer's version intact.
                        let no_op = known_clean
                            && at == before
                            && at.as_ref().is_some_and(|bytes| foreign.contains(bytes));
                        if at != bytes && !no_op {
                            report("said saved with edits, file differs", &log);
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
                        good.clone_from(&bytes);
                    }
                    foreign.push(bytes);
                    log.push(format!("foreign {n} rename={rename} hide={hide}"));
                }
                7 => {
                    let ids: Vec<u64> = revisions.keys().copied().collect();
                    let id = ids[r.next(ids.len() as u64) as usize];
                    let expected = doc.state().current.map(|c| c.id);
                    let ok = doc.restore(expected, id, DraftsAfter::Clear);
                    if matches!(ok, Ok(RestoreResult::Committed(Some(_))))
                        && current_bytes(&doc) != revisions[&id]
                    {
                        report("restore returned a different revision", &log);
                    }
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
                    let working = doc.state().current.map(|_| current_bytes(&doc));
                    drop(doc);
                    doc = f.reopen();
                    log.push(format!("crash+reopen dirty={}", doc.state().dirty));
                    if working.is_some()
                        && working != doc.state().current.map(|_| current_bytes(&doc))
                    {
                        report("reopen lost working bytes", &log);
                    }
                }
                9 if doc.state().current.is_some() => {
                    // Save As to a fresh name followed by ordinary Saves must never
                    // modify the file we left. A working copy supplies the bytes.
                    let copy = f.files.join(format!("Copy-{n}.pdf"));
                    let before = fs::read(&book).unwrap();
                    let bytes = current_bytes(&doc);
                    let result = save_as(&mut doc, &copy);
                    log.push(format!("save as {n} -> {result:?}"));
                    if matches!(result, Ok(SaveResult::Saved { .. })) {
                        if fs::read(&copy).ok().as_ref() != Some(&bytes) {
                            report("Save As wrote different bytes", &log);
                        }
                        closed_copies.push((book.clone(), before));
                        book = copy;
                        good.clone_from(&bytes);
                        installed = BTreeMap::from([(doc.state().current.unwrap().id, bytes)]);
                    }
                }
                _ => {
                    let removed = doc.remove();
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
                    if let Err(error) = removed {
                        log.push(format!("discard refused: {error}"));
                        doc = f.reopen();
                        continue;
                    }
                    foreign.clear();
                    good = fs::read(&book).unwrap();
                    revisions = BTreeMap::from([(1, good.clone())]);
                    installed = revisions.clone();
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
        let Ok(doc) = DocumentDirectory::open(&f.store, "doc") else {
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
        for (path, expected) in closed_copies {
            if fs::read(path).ok() != Some(expected) {
                report("old destination changed after Save As", &log);
            }
        }
    }
    (done, bad)
}

/// As the editor opens a file: the store knows what the opened bytes were.
fn open_described(f: &Fixture, book: &Path) -> DocumentDirectory {
    let mut doc = f.open_from(book);
    let length = fs::metadata(book).unwrap().len();
    doc.describe_opened(&witness::content_of_path(book, length).unwrap(), None, None)
        .unwrap();
    doc
}
