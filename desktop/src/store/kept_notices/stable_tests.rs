//! Lists of kept originals that go between 0.1.637 and this app. The old app's own code writes and reads
//! them (`desktop/scripts/old-reader/notices.mjs`), where Node runs.
use super::*;
use std::process::Command;

/// What the old app's code answers for the list in `profile`, or `None` without Node.
fn stable(profile: &Path, action: &str, paths: &[&Path]) -> Option<String> {
    let run = Command::new("node")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["--import", "./scripts/old-reader/register.mjs"])
        .args(["scripts/old-reader/notices.mjs", action])
        .args(paths)
        .env("EVB_OLD_READER_USER_DATA", profile)
        .output();
    let Ok(output) = run else {
        assert!(std::env::var_os("CI").is_none(), "{run:?}");
        eprintln!("node is not installed: the lists of 0.1.637 are checked elsewhere");
        return None;
    };
    assert!(output.status.success(), "{output:?}");
    Some(String::from_utf8(output.stdout).unwrap())
}

/// Writes the PDF `name` and a copy an earlier save kept beside it.
fn kept_in(folder: &Path, name: &str) -> KeptOriginal {
    let (stem, ending) = name.rsplit_once('.').unwrap();
    let copy = format!("{stem} (original).{ending}");
    for name in [name, &copy] {
        fs::write(folder.join(name), name).unwrap();
    }
    KeptOriginal::new(
        &folder.join(name),
        folder.join(copy),
        KeptCause::OtherProgram,
    )
}

/// Dismisses what the list shows of this copy, as the reader does.
fn forget(profile: &Path, notice: &KeptOriginal) -> io::Result<()> {
    let shown = find(profile, &notice.original);
    let mut shown = shown.iter().filter(|shown| shown.kept == notice.kept);
    shown.try_for_each(|shown| super::forget(profile, shown))
}

/// A notice of `kept` that was never shown for `original`.
fn wrong(original: &KeptOriginal, kept: &KeptOriginal) -> KeptOriginal {
    KeptOriginal {
        original: original.original.clone(),
        receipt: None,
        ..kept.clone()
    }
}

fn remember_in_stable(profile: &Path, notice: &KeptOriginal) -> Option<()> {
    stable(profile, "remember", &[&notice.original, &notice.kept]).map(drop)
}

/// The notices of 0.1.637 for two PDFs in `folder` show here, a dismissal takes the right one, and the old
/// app still reads the other.
fn takes_over_a_list_of_stable(folder: &Path, profile: &Path) {
    let (book, other) = (kept_in(folder, "Book.pdf"), kept_in(folder, "Other.pdf"));
    for notice in [&book, &other] {
        if remember_in_stable(profile, notice).is_none() {
            return;
        }
    }
    let before = read_map(&path(profile)).unwrap();
    assert_eq!(before.len(), 2);
    for notice in [&book, &other] {
        let found = find(profile, &notice.original);
        assert_eq!(found, std::slice::from_ref(notice), "{before:?}");
    }
    forget(profile, &book).unwrap();
    let after = read_map(&path(profile)).unwrap();
    assert_eq!(after.len(), 1, "{after:?}");
    assert!(after.iter().all(|entry| before.contains_key(entry.0)));
    let kept = |of: &KeptOriginal| stable(profile, "find", &[&of.original]).unwrap();
    assert_eq!(kept(&book), "");
    assert_eq!(kept(&other), other.kept.to_str().unwrap());
}

#[test]
fn a_notice_of_stable_is_told_until_it_is_dismissed() {
    let dir = crate::store::testing::scratch("kept-stable");
    let folder = dir.join("Grace").join("Documents");
    let profile = dir.join("profile");
    for folder in [&folder, &profile] {
        fs::create_dir_all(folder).unwrap();
    }
    takes_over_a_list_of_stable(&folder, &profile);
    fs::remove_dir_all(&dir).unwrap();
}

#[cfg(windows)]
#[test]
fn a_notice_of_stable_on_a_share_is_told_until_it_is_dismissed() {
    let dir = crate::store::testing::scratch("kept-stable-share");
    let folder = dir.join("Grace").join("Documents");
    let profile = dir.join("profile");
    for folder in [&folder, &profile] {
        fs::create_dir_all(folder).unwrap();
    }
    let local = std::path::absolute(&folder).unwrap();
    let (drive, rest) = local.to_str().unwrap().split_once(':').unwrap();
    let share = PathBuf::from(format!(r"\\localhost\{drive}${rest}"));
    assert!(share.is_dir(), "{}", share.display());
    takes_over_a_list_of_stable(&share, &profile);
    fs::remove_dir_all(&dir).unwrap();
}

/// The way back: 0.1.637 finds a notice this app wrote, and its own beside it.
#[test]
fn stable_finds_a_notice_of_this_app() {
    let dir = crate::store::testing::scratch("kept-way-back");
    let (own, theirs) = (kept_in(&dir, "Own.pdf"), kept_in(&dir, "Theirs.pdf"));
    if remember_in_stable(&dir, &theirs).is_none() {
        return;
    }
    remember(&dir, &own).unwrap();
    for notice in [&own, &theirs] {
        let found = stable(&dir, "find", &[&notice.original]).unwrap();
        let list = fs::read_to_string(path(&dir)).unwrap();
        assert_eq!(found, notice.kept.to_str().unwrap(), "{list}");
    }
    fs::remove_dir_all(&dir).unwrap();
}

/// The key earlier builds of this app wrote.
fn earlier(pdf: &Path) -> String {
    let real = fs::canonicalize(pdf).unwrap();
    let text = real.to_str().unwrap();
    if cfg!(any(windows, target_os = "macos")) {
        text.to_lowercase()
    } else {
        text.to_owned()
    }
}

fn write_list(profile: &Path, entries: &[(String, &KeptOriginal)]) {
    let list = entries
        .iter()
        .map(|(key, notice)| (key.clone(), notice.kept.to_str().unwrap().to_owned()))
        .collect();
    write_map(&path(profile), &list).unwrap();
}

#[test]
fn a_notice_of_an_earlier_build_is_told_until_it_is_dismissed() {
    let dir = crate::store::testing::scratch("kept-earlier");
    let plain = kept_in(&dir, "Book.pdf");
    let copy = dir.join("Book (original 2).pdf");
    fs::write(&copy, b"second").unwrap();
    let failed = KeptOriginal::new(&plain.original, copy, KeptCause::FailedSave);
    let key = earlier(&plain.original);
    let named = format!("{key}\nfailed-save\n{}", failed.kept.display());
    write_list(&dir, &[(key, &plain), (named, &failed)]);
    let found = find(&dir, &plain.original);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found.contains(&plain) && found.contains(&failed));
    // An unverified new receipt beside an earlier receipt-less entry keeps both until each is dismissed.
    remember(&dir, &plain).unwrap();
    let found = find(&dir, &plain.original);
    assert_eq!(found.len(), 2, "{found:?}");
    let unverified = KeptOriginal::new(&plain.original, plain.kept.clone(), KeptCause::Unverified);
    assert!(found.contains(&unverified) && found.contains(&failed));
    forget(&dir, &plain).unwrap();
    let found = find(&dir, &plain.original);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found.contains(&plain) && found.contains(&failed));
    forget(&dir, &plain).unwrap();
    assert_eq!(find(&dir, &plain.original), std::slice::from_ref(&failed));
    forget(&dir, &failed).unwrap();
    assert!(read_map(&path(&dir)).unwrap().is_empty());
    fs::remove_dir_all(&dir).unwrap();
}

/// Runs `check` in a folder that tells `A` from `a`.
fn in_a_folder_that_minds_case(name: &str, check: impl FnOnce(&Path)) {
    let dir = crate::store::testing::scratch(name);
    minding_case(&dir, &dir.join("Minds"), check);
}

/// Makes `folder`, which tells `A` from `a`, for `check`. `dir` is for what that needs.
fn minding_case(dir: &Path, folder: &Path, check: impl FnOnce(&Path)) {
    fs::create_dir(folder).unwrap();
    #[cfg(target_os = "macos")]
    let mounted = {
        let image = dir.join("minds.dmg");
        crate::store::testing::MountedDiskImage::create_and_attach(
            &image,
            folder,
            "Case-sensitive APFS",
        )
    };
    #[cfg(windows)]
    {
        let arguments = ["file", "setCaseSensitiveInfo"].map(std::ffi::OsStr::new);
        let on = std::ffi::OsStr::new("enable");
        let done = Command::new("fsutil.exe")
            .args([&arguments[..], &[folder.as_os_str(), on]].concat())
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
    }
    let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check(folder)));
    #[cfg(target_os = "macos")]
    mounted.detach();
    if !folder.starts_with(dir) {
        fs::remove_dir_all(folder).unwrap();
    }
    fs::remove_dir_all(dir).unwrap();
    if let Err(failure) = checked {
        std::panic::resume_unwind(failure);
    }
}

#[test]
fn two_pdfs_that_differ_only_in_case_keep_their_own_notices() {
    in_a_folder_that_minds_case("kept-case", |folder| {
        let (upper, lower) = (kept_in(folder, "Book.pdf"), kept_in(folder, "book.pdf"));
        assert_eq!(fs::read(&upper.original).unwrap(), b"Book.pdf");
        let of = |notice: &KeptOriginal| find(folder, &notice.original);
        if remember_in_stable(folder, &lower).is_none() {
            return;
        }
        assert_eq!(of(&lower), std::slice::from_ref(&lower));
        assert_eq!(of(&upper), []);
        remember_in_stable(folder, &upper).unwrap();
        assert_eq!(of(&lower), std::slice::from_ref(&lower));
        assert_eq!(of(&upper), std::slice::from_ref(&upper));
        forget(folder, &upper).unwrap();
        assert_eq!(of(&upper), []);
        assert_eq!(of(&lower), std::slice::from_ref(&lower));
        let left = stable(folder, "find", &[&lower.original]).unwrap();
        assert_eq!(left, lower.kept.to_str().unwrap());
    });
}

/// Earlier builds gave both one key. The copy has the name of its PDF, the ending included.
#[test]
fn a_notice_of_an_earlier_build_goes_to_the_pdf_its_copy_is_named_after() {
    in_a_folder_that_minds_case("kept-case-earlier", |folder| {
        for (one, other) in [("Atlas.PDF", "Atlas.pdf"), ("Book.pdf", "book.pdf")] {
            let (one, other) = (kept_in(folder, one), kept_in(folder, other));
            for (one, other) in [(&one, &other), (&other, &one)] {
                write_list(folder, &[(earlier(&one.original), one)]);
                assert_eq!(find(folder, &other.original), []);
                assert_eq!(find(folder, &one.original), std::slice::from_ref(one));
                super::forget(folder, &wrong(other, one)).unwrap();
                assert_eq!(find(folder, &one.original), std::slice::from_ref(one));
            }
            // A copy without the name of either tells nothing, so both show it and say so.
            let unnamed = folder.join("kept.pdf");
            fs::write(&unnamed, b"kept").unwrap();
            let unnamed = KeptOriginal::new(&one.original, unnamed, one.cause);
            write_list(folder, &[(earlier(&one.original), &unnamed)]);
            if cfg!(any(windows, target_os = "macos")) {
                let unclear = |of: &KeptOriginal| {
                    KeptOriginal::new(&of.original, unnamed.kept.clone(), KeptCause::Unclear)
                };
                for of in [&one, &other] {
                    assert_eq!(find(folder, &of.original), [unclear(of)]);
                }
                forget(folder, &unclear(&one)).unwrap();
                assert_eq!(find(folder, &other.original), []);
            }
        }
    });
}

/// Where the whole path is in lower case, the key an earlier build wrote for `Book.PDF` is exactly that of
/// `book.pdf`.
#[test]
fn a_notice_of_an_earlier_build_never_goes_to_the_neighbour_with_its_key() {
    let dir = crate::store::testing::scratch("kept-case-lower");
    let folder = if cfg!(target_os = "macos") {
        PathBuf::from(format!("/private/tmp/evb-kept-{}", std::process::id()))
    } else {
        dir.join("minds")
    };
    minding_case(&dir, &folder, |folder| {
        let (book, neighbour) = (kept_in(folder, "Book.PDF"), kept_in(folder, "book.pdf"));
        let key = earlier(&book.original);
        let folds = cfg!(any(windows, target_os = "macos"));
        if cfg!(target_os = "macos") {
            assert_eq!(key, normalize_key(&neighbour.original));
        }
        let merged = folder.join("merged");
        fs::create_dir(&merged).unwrap();
        for (one, other) in [(&book, &neighbour), (&neighbour, &book)] {
            write_list(folder, &[(earlier(&one.original), one)]);
            let _ = fs::remove_file(path(&merged));
            merge(folder, &merged, str::to_owned).unwrap();
            for profile in [folder, &merged] {
                assert_eq!(
                    find(profile, &other.original),
                    [],
                    "{}",
                    other.original.display()
                );
                assert_eq!(find(profile, &one.original), std::slice::from_ref(one));
            }
        }
        if !folds {
            return;
        }
        // A copy that names neither, and one whose PDF is gone.
        let unnamed = folder.join("kept.pdf");
        fs::write(&unnamed, b"kept").unwrap();
        let unnamed = KeptOriginal::new(&book.original, unnamed, book.cause);
        let told = |profile: &Path, of: &KeptOriginal| {
            let found = find(profile, &of.original).into_iter();
            found
                .map(|notice| (notice.kept, notice.cause))
                .collect::<Vec<_>>()
        };
        write_list(folder, &[(key.clone(), &unnamed)]);
        fs::remove_file(path(&merged)).unwrap();
        merge(folder, &merged, str::to_owned).unwrap();
        for profile in [folder, &merged] {
            let unclear = (unnamed.kept.clone(), KeptCause::Unclear);
            // A new copy of one PDF does not make the other copy its own.
            remember(profile, &book).unwrap();
            assert_eq!(told(profile, &neighbour), std::slice::from_ref(&unclear));
            assert!(told(profile, &book).contains(&unclear));
            assert!(told(profile, &book).contains(&(book.kept.clone(), book.cause)));
            forget(profile, &unnamed).unwrap();
            assert_eq!(told(profile, &neighbour), []);
            assert_eq!(told(profile, &book), [(book.kept.clone(), book.cause)]);
        }
        write_list(folder, &[(key, &book)]);
        fs::remove_file(&book.original).unwrap();
        assert_eq!(
            told(folder, &neighbour),
            [(book.kept.clone(), KeptCause::Unclear)]
        );
    });
}

/// The key of an earlier build is one for two folders that differ only in case, too. The copy lies beside its
/// PDF, which says of which it is.
#[test]
fn a_notice_of_an_earlier_build_goes_to_the_folder_its_copy_is_in() {
    let dir = crate::store::testing::scratch("kept-case-folders");
    let folder = if cfg!(target_os = "macos") {
        PathBuf::from(format!(
            "/private/tmp/evb-kept-folders-{}",
            std::process::id()
        ))
    } else {
        dir.join("minds")
    };
    minding_case(&dir, &folder, |folder| {
        let [upper, lower] = ["Books", "books"].map(|name| {
            fs::create_dir(folder.join(name)).unwrap();
            kept_in(&folder.join(name), "Book.pdf")
        });
        let merged = folder.join("merged");
        fs::create_dir(&merged).unwrap();
        for (one, other) in [(&upper, &lower), (&lower, &upper)] {
            write_list(folder, &[(earlier(&one.original), one)]);
            let _ = fs::remove_file(path(&merged));
            merge(folder, &merged, str::to_owned).unwrap();
            for profile in [folder, &merged] {
                assert_eq!(find(profile, &other.original), []);
                assert_eq!(find(profile, &one.original), std::slice::from_ref(one));
                super::forget(profile, &wrong(other, one)).unwrap();
                assert_eq!(find(profile, &one.original), std::slice::from_ref(one));
            }
        }
        if cfg!(any(windows, target_os = "macos")) {
            // A copy that lies in neither, and one whose PDF is gone.
            let away = folder.join("Book (original).pdf");
            fs::write(&away, b"kept").unwrap();
            let away = KeptOriginal::new(&upper.original, away, upper.cause);
            write_list(folder, &[(earlier(&upper.original), &away)]);
            let told = |of: &KeptOriginal| find(folder, &of.original);
            let unclear = |of: &KeptOriginal, copy: &KeptOriginal| {
                KeptOriginal::new(&of.original, copy.kept.clone(), KeptCause::Unclear)
            };
            assert_eq!(told(&lower), [unclear(&lower, &away)]);
            assert_eq!(told(&upper), [unclear(&upper, &away)]);
            write_list(folder, &[(earlier(&upper.original), &upper)]);
            fs::remove_file(&upper.original).unwrap();
            assert_eq!(told(&lower), [unclear(&lower, &upper)]);
        }
    });
}

/// 0.1.637 tells one copy of a PDF. Here each shows once and with its cause, also after 0.1.637 told it
/// or wrote over it.
#[test]
fn a_copy_of_a_failed_save_is_told_on_both_sides() {
    let dir = crate::store::testing::scratch("kept-failed-both-ways");
    let mut first = kept_in(&dir, "Book.pdf");
    first.cause = KeptCause::FailedSave;
    let other = |name: &str| {
        let copy = dir.join(name);
        fs::write(&copy, name).unwrap();
        KeptOriginal::new(&first.original, copy, KeptCause::FailedSave)
    };
    let second = other("Book (original 2).pdf");
    let mut third = other("Book (original 3).pdf");
    third.cause = KeptCause::OtherProgram;
    let theirs = |action| stable(&dir, action, &[&first.original]);
    let text = |notice: &KeptOriginal| notice.kept.to_str().unwrap().to_owned();
    let ours = || {
        let mut found = find(&dir, &first.original);
        found.sort_by_key(|notice| (text(notice).len(), text(notice)));
        found
    };

    remember(&dir, &first).unwrap();
    remember(&dir, &first).unwrap();
    let Some(told) = theirs("find") else {
        return;
    };
    assert_eq!(told, text(&first));
    assert_eq!(ours(), std::slice::from_ref(&first));
    remember(&dir, &second).unwrap();
    assert_eq!(theirs("find").unwrap(), text(&first));
    assert_eq!(ours(), [first.clone(), second.clone()]);

    // A dismissal here lets the old app tell the next one.
    forget(&dir, &first).unwrap();
    assert_eq!(theirs("find").unwrap(), text(&second));
    assert_eq!(ours(), std::slice::from_ref(&second));

    // The old app has one notice for a PDF and writes over it. It is not lost here.
    remember_in_stable(&dir, &third).unwrap();
    assert_eq!(theirs("find").unwrap(), text(&third));
    let mut left = second.clone();
    left.cause = KeptCause::Earlier;
    assert_eq!(ours(), [left, third.clone()]);
    forget(&dir, &third).unwrap();
    assert_eq!(theirs("find").unwrap(), text(&second));
    fs::remove_dir_all(&dir).unwrap();
}

/// The list of 0.1.637 does not say whether it dismissed a copy or wrote over it. This app tells its own
/// once more then, in other words, and here a dismissal is final.
#[test]
fn a_copy_is_told_once_more_when_the_old_app_no_longer_lists_it() {
    let dir = crate::store::testing::scratch("kept-in-doubt");
    let text = |notice: &KeptOriginal| notice.kept.to_str().unwrap().to_owned();
    let strings = Strings::new(crate::shell::catalog::language("en"));
    for (pdf, cause) in [
        ("Book.pdf", KeptCause::FailedSave),
        ("Other.pdf", KeptCause::OtherProgram),
    ] {
        let mut first = kept_in(&dir, pdf);
        first.cause = cause;
        let copy = dir.join(pdf.replace(".pdf", " (original 2).pdf"));
        fs::write(&copy, b"second").unwrap();
        let second = KeptOriginal::new(&first.original, copy, KeptCause::OtherProgram);
        let theirs = |action| stable(&dir, action, &[&first.original]);
        // What is told here: the copies, and whether in the calm words.
        let ours = || {
            let mut found: Vec<_> = find(&dir, &first.original)
                .iter()
                .map(|notice| {
                    let words = format_notice(notice, &strings);
                    (
                        text(notice),
                        words.contains("An earlier version of this PDF"),
                    )
                })
                .collect();
            found.sort_by_key(|(kept, _)| (kept.len(), kept.clone()));
            found
        };
        remember(&dir, &first).unwrap();
        if theirs("find").is_none() {
            return;
        }
        assert_eq!(ours(), [(text(&first), false)]);

        // Dismissed there, and another copy under the same key.
        theirs("forget").unwrap();
        assert_eq!(ours(), [(text(&first), true)]);
        remember_in_stable(&dir, &second).unwrap();
        assert_eq!(ours(), [(text(&first), true), (text(&second), false)]);

        // That one dismissed there too: the first was never dismissed there after it.
        theirs("forget").unwrap();
        assert_eq!(ours(), [(text(&first), true)]);

        // A new copy of this app goes under the plain key, and the first one stays as it is.
        remember(&dir, &second).unwrap();
        assert_eq!(theirs("find").unwrap(), text(&second));
        assert_eq!(ours(), [(text(&first), true), (text(&second), false)]);

        forget(&dir, &first).unwrap();
        assert_eq!(ours(), [(text(&second), false)]);
        forget(&dir, &second).unwrap();
        assert_eq!(ours(), []);
        assert_eq!(theirs("find").unwrap(), "");
    }
    assert!(read_map(&path(&dir)).unwrap().is_empty());
    fs::remove_dir_all(&dir).unwrap();
}

/// What only 0.1.637 wrote is gone once it dismissed it.
#[test]
fn a_copy_of_the_old_app_stays_dismissed_there() {
    let dir = crate::store::testing::scratch("kept-stable-dismissed");
    let theirs = kept_in(&dir, "Book.pdf");
    if remember_in_stable(&dir, &theirs).is_none() {
        return;
    }
    let copy = dir.join("Book (original 2).pdf");
    fs::write(&copy, b"second").unwrap();
    let own = KeptOriginal::new(&theirs.original, copy, KeptCause::FailedSave);
    remember(&dir, &own).unwrap();
    assert_eq!(find(&dir, &own.original).len(), 2);
    stable(&dir, "forget", &[&own.original]).unwrap();
    assert_eq!(find(&dir, &own.original), std::slice::from_ref(&own));
    fs::remove_dir_all(&dir).unwrap();
}

/// An earlier build wrote only the key with the cause.
#[test]
fn stable_finds_a_failed_save_of_an_earlier_build_once_another_is_dismissed_or_it_is_brought_in() {
    let dir = crate::store::testing::scratch("kept-failed-earlier");
    let mut failed = kept_in(&dir, "Book.pdf");
    failed.cause = KeptCause::FailedSave;
    let copy = dir.join("Book (original 2).pdf");
    fs::write(&copy, b"second").unwrap();
    let plain = KeptOriginal::new(&failed.original, copy, KeptCause::OtherProgram);
    let key = earlier(&failed.original);
    let named = format!("{key}\nfailed-save\n{}", failed.kept.display());
    let theirs = |profile: &Path| stable(profile, "find", &[&failed.original]);

    write_list(&dir, &[(key, &plain), (named.clone(), &failed)]);
    forget(&dir, &plain).unwrap();
    let Some(told) = theirs(&dir) else {
        return;
    };
    assert_eq!(told, failed.kept.to_str().unwrap());
    assert_eq!(find(&dir, &failed.original), std::slice::from_ref(&failed));

    let (next, profile) = (dir.join("next"), dir.join("profile"));
    for folder in [&next, &profile] {
        fs::create_dir(folder).unwrap();
    }
    write_list(&next, &[(named, &failed)]);
    merge(&next, &profile, str::to_owned).unwrap();
    assert_eq!(theirs(&profile).unwrap(), failed.kept.to_str().unwrap());
    assert_eq!(
        find(&profile, &failed.original),
        std::slice::from_ref(&failed)
    );
    fs::remove_dir_all(&dir).unwrap();
}
