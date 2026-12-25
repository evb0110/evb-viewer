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
    let copy = name.replace(".pdf", " (original).pdf");
    for name in [name, &copy] {
        fs::write(folder.join(name), name).unwrap();
    }
    KeptOriginal::new(
        &folder.join(name),
        folder.join(copy),
        KeptCause::OtherProgram,
    )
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
    // The same copy does not get a second entry.
    remember(&dir, &plain).unwrap();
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
    let folder = dir.join("Minds");
    fs::create_dir(&folder).unwrap();
    #[cfg(any(windows, target_os = "macos"))]
    let run = |program: &str, arguments: &[&std::ffi::OsStr]| {
        let done = Command::new(program).args(arguments).output().unwrap();
        assert!(done.status.success(), "{done:?}");
    };
    #[cfg(target_os = "macos")]
    {
        let image = dir.join("minds.dmg");
        let create = ["create", "-quiet", "-size", "40m", "-volname", "EVBTEST"];
        let format = ["-fs", "Case-sensitive APFS"].map(std::ffi::OsStr::new);
        let create = create.map(std::ffi::OsStr::new);
        run(
            "/usr/bin/hdiutil",
            &[&create[..], &format, &[image.as_os_str()]].concat(),
        );
        let attach = ["attach", "-quiet", "-nobrowse", "-mountpoint"].map(std::ffi::OsStr::new);
        let places = [folder.as_os_str(), image.as_os_str()];
        run("/usr/bin/hdiutil", &[&attach[..], &places].concat());
    }
    #[cfg(windows)]
    {
        let arguments = ["file", "setCaseSensitiveInfo"].map(std::ffi::OsStr::new);
        let on = std::ffi::OsStr::new("enable");
        run(
            "fsutil.exe",
            &[&arguments[..], &[folder.as_os_str(), on]].concat(),
        );
    }
    let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check(&folder)));
    #[cfg(target_os = "macos")]
    run(
        "/usr/bin/hdiutil",
        &[
            "detach".as_ref(),
            "-quiet".as_ref(),
            "-force".as_ref(),
            folder.as_os_str(),
        ],
    );
    fs::remove_dir_all(&dir).unwrap();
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

/// Earlier builds gave both one key. The copy lies beside its PDF and begins with its name.
#[test]
fn a_notice_of_an_earlier_build_goes_to_the_pdf_its_copy_is_named_after() {
    in_a_folder_that_minds_case("kept-case-earlier", |folder| {
        let (upper, lower) = (kept_in(folder, "Book.pdf"), kept_in(folder, "book.pdf"));
        for (one, other) in [(&upper, &lower), (&lower, &upper)] {
            write_list(folder, &[(earlier(&one.original), one)]);
            assert_eq!(find(folder, &other.original), []);
            assert_eq!(find(folder, &one.original), std::slice::from_ref(one));
        }
    });
}
