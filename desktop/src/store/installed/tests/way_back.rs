//! The way back to Electron 0.1.637: its frozen code (`desktop/scripts/old-reader`) starts on a profile
//! and a store that this app wrote. It must delete no work and read every value.
use super::*;
use crate::{
    assistant::{
        providers::{self, Driver, EnvEntry, Instance},
        secrets, token,
    },
    crash_report::Consent,
    layout::{Affinity, Anchor},
    scan::{
        preferences::{self, DocumentWrite, FileId, GeneralPatch},
        settings::{
            Alignment, Binarization, Despeckle, LayoutMode, Options, OutputMode, PageLayout,
            PageOverride, PictureZoneLayer, ReadingOrder,
        },
    },
    shell::{
        catalog::{LANGUAGES, Strings},
        placement::Placement,
        settings::{
            AnnotationStyles, DefaultViewerPromptState, PerformanceMode, PreferenceEdit, Settings,
            TabMemoryPolicy, UpdateEdit, ViewMode, ZOOMS,
        },
    },
    store::kept_notices::{self, KeptCause, KeptOriginal},
    workspace::recent::{ReadingView, Recent},
};
use serde_json::Value;

/// Electron 0.1.637 starts on `copy` and ends. Its report, or `None` where Node is not installed.
fn go_back(copy: &Copy) -> Option<Value> {
    let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/old-reader");
    let url = |name: &str| {
        let path = scripts.join(name).to_string_lossy().replace('\\', "/");
        format!("file:///{}", path.trim_start_matches('/'))
    };
    let Ok(output) = Command::new("node")
        .args(["--import", &url("register.mjs")])
        .arg(scripts.join("start.mjs"))
        .env("EVB_OLD_READER_USER_DATA", &copy.profile)
        .env("EVB_APP_STATE_DIR", &copy.state)
        .output()
    else {
        eprintln!("node is not installed: the way back is checked elsewhere");
        return None;
    };
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Some(serde_json::from_str(text.trim_end().lines().last().unwrap()).unwrap())
}

/// A directory without a manifest, as a cut or a virus scanner leaves one.
fn unfinished(copy: &Copy, id: &str, files: &[&str]) {
    let dir = copy.root.join("documents").join(id);
    fs::create_dir_all(&dir).unwrap();
    for name in files {
        fs::write(dir.join(name), format!("{id} {name}")).unwrap();
    }
}

/// The files of the store, once `id` has the empty manifest that keeps it from the old app.
fn marked(copy: &Copy, id: &str) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut files = copy.files();
    let marker = copy.root.join("documents").join(id).join("manifest.json");
    assert_eq!(files.insert(marker, Vec::new()), None);
    files
}

/// The folder of `id`, spelled as the app shows it.
fn folder(copy: &Copy, id: &str) -> PathBuf {
    copy.root.join("documents").join(id)
}

#[test]
fn work_without_a_manifest_outlives_the_way_back() {
    let copy = Copy::new();
    copy.document("book");
    unfinished(&copy, "work", &["r2.pdf"]);
    unfinished(&copy, "draft", &["drafts-abc.json"]);
    unfinished(&copy, "later", &["pages.bin"]);
    unfinished(&copy, "bare", &[]);
    copy.window("one", &["book", "work", "draft", "bare"]);
    let kept = ["bare", "draft", "later", "work"].map(str::to_owned).into();
    assert_eq!(copy.start().unwrap().0, kept);
    let work = [
        ("draft", "drafts-abc.json"),
        ("later", "pages.bin"),
        ("work", "r2.pdf"),
    ];
    let named = work.map(|(id, _)| folder(&copy, id));
    assert_eq!(start_notices(&copy), named);

    let Some(report) = go_back(&copy) else {
        return;
    };
    // It cleaned this store: the empty directory went.
    assert_eq!(report["collected"], 1);
    assert!(!folder(&copy, "bare").exists());
    assert!(folder(&copy, "book").join("r2.pdf").exists());
    let is_there = || {
        for (id, name) in work {
            let bytes = fs::read(folder(&copy, id).join(name)).unwrap();
            assert_eq!(bytes, format!("{id} {name}").into_bytes());
        }
    };
    is_there();

    // This app again, and no window names them any more.
    copy.window("one", &["book"]);
    let refused = copy.start().unwrap().0;
    assert_eq!(refused, kept);
    checkpoints(&copy, refused).remove_leftovers();
    is_there();
    assert_eq!(start_notices(&copy), named);
}

#[test]
fn work_is_safe_from_the_old_app_after_a_real_kill() {
    let copy = Copy::new();
    unfinished(&copy, "work", &["r2.pdf"]);
    copy.window("one", &["work"]);
    kill_at(&copy, "left-out-mark");
    assert!(folder(&copy, "work").join("r2.pdf").exists());
    let before = marked(&copy, "work");
    assert_eq!(copy.start().unwrap().0, BTreeSet::from(["work".to_owned()]));
    assert_eq!(copy.files(), before);
    assert_eq!(start_notices(&copy), [folder(&copy, "work")]);
}

/// The list cannot be written, or another program holds a file. The older version is next.
#[test]
fn a_full_disk_or_a_held_file_leaves_no_work_to_the_old_app() {
    for full in [true, false] {
        let copy = Copy::new();
        unfinished(&copy, "bare", &[]);
        copy.window("one", &["bare"]);
        copy.start().unwrap().1.unwrap().ready(0).unwrap();
        unfinished(&copy, "work", &["r2.pdf"]);
        copy.window("one", &["work"]);
        let before = marked(&copy, "work");
        let place = folder(&copy, "work");
        let list = copy.root.join("left-out/left-out.json");
        let listed = fs::read(&list).unwrap();
        let mut held = fs::File::options();
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::share_mode(&mut held, 1);
        let held = (!full).then(|| held.read(true).open(place.join("r2.pdf")).unwrap());
        if full {
            hooks::on("manifest-temp-written", || {
                Err(io::ErrorKind::StorageFull.into())
            });
        }
        // Its lock goes at once, for the next start.
        let Prepared {
            refused,
            unrecorded,
            ..
        } = copy.prepare(None).unwrap();
        hooks::clear();
        let kept = BTreeSet::from(["bare".to_owned(), "work".to_owned()]);
        assert_eq!(refused, kept);
        assert_eq!(copy.files(), before);
        // This start tells it, whether or not the list names it.
        assert_eq!(fs::read(&list).unwrap() == listed, full);
        let untold = left_out::untold(&copy.root);
        assert_eq!(untold.is_empty(), full);
        let mut untold = untold.with(unrecorded);
        assert_eq!(untold.take_unproved(&copy.root), [&*place]);
        assert!(untold.is_empty());

        let Some(report) = go_back(&copy) else {
            return;
        };
        assert_eq!(report["collected"], 1);
        drop(held);
        assert_eq!(fs::read(place.join("r2.pdf")).unwrap(), b"work r2.pdf");
        copy.window("one", &[]);
        assert_eq!(copy.start().unwrap().0, kept);
        assert_eq!(start_notices(&copy), [place]);
    }
}

/// The start ends before it opens anything, and the reader installs the older version again.
#[test]
fn work_is_safe_from_the_old_app_after_a_start_that_failed() {
    let build = ReleaseTag::parse_version(VERSION).unwrap();
    let full: fn(&Path) -> io::Result<u64> = |_| Ok(0);
    let denied_volume: fn(&Path) -> io::Result<u64> =
        |_| Err(io::ErrorKind::PermissionDenied.into());
    for free in [full, denied_volume] {
        let copy = Copy::new();
        unfinished(&copy, "work", &["r2.pdf"]);
        copy.window("one", &["work"]);
        let place = folder(&copy, "work");
        let start = || {
            let chosen = Chosen::find_in(&copy.profile, None, &copy.state).unwrap();
            prepare_in(&copy.profile, chosen, &build, free)
                .err()
                .unwrap()
        };
        let kind = free(&copy.profile).map_or_else(|e| e.kind(), |_| io::ErrorKind::StorageFull);
        // Neither the mark nor its folder reached the disk for sure: the failure names the folder.
        for point in ["left-out-mark", "left-out-mark-flush"] {
            hooks::on(point, denied(usize::MAX));
            let error = start();
            hooks::clear();
            assert_eq!(error.kind(), kind);
            let (cause, exposed) = left_out::exposed_by(&error);
            assert_eq!(
                (cause.kind(), exposed),
                (kind, &[place.clone()][..]),
                "{point}"
            );
        }
        let error = start();
        assert_eq!(error.kind(), kind);
        assert!(left_out::exposed_by(&error).1.is_empty());
        assert!(!copy.root.join("left-out").exists());

        let Some(report) = go_back(&copy) else {
            return;
        };
        assert_eq!(report["collected"], 0);
        assert_eq!(fs::read(place.join("r2.pdf")).unwrap(), b"work r2.pdf");
    }
}

/// A store with work in it that an earlier start set aside: only its `documents`, or as a whole. With the
/// place, and the files of a healthy document there.
fn work_set_aside(whole: bool) -> (Copy, PathBuf, Vec<(Vec<u8>, String)>) {
    let copy = Copy::new();
    let book = files_in(&copy.document("book"));
    unfinished(&copy, "work", &["r2.pdf"]);
    let place = if whole {
        copy.root.clone()
    } else {
        copy.root.join("documents")
    };
    let name = place.file_name().unwrap().to_string_lossy();
    let aside = place.with_file_name(format!("{name}.unread-0a1b2c3d"));
    fs::rename(&place, &aside).unwrap();
    (copy, aside, book)
}

/// The return is cut after its last rename, so nothing of this app runs after it, and the reader starts the
/// older version.
#[test]
fn work_that_returns_is_safe_from_the_old_app_at_once() {
    for whole in [false, true] {
        let (copy, aside, book) = work_set_aside(whole);
        left_out::take_back(&copy.root);
        assert!(!aside.exists());
        assert_eq!(files_in(&folder(&copy, "book")), book);

        let Some(report) = go_back(&copy) else {
            return;
        };
        assert_eq!(report["collected"], 0);
        let work = fs::read(folder(&copy, "work").join("r2.pdf")).unwrap();
        assert_eq!(work, b"work r2.pdf");
        assert!(folder(&copy, "book").join("r2.pdf").exists());
    }
}

/// It stays where the old app does not look, and is named at every start until it can return.
#[test]
fn work_that_cannot_be_marked_does_not_return() {
    for whole in [false, true] {
        for point in ["left-out-mark", "left-out-mark-flush"] {
            let (copy, aside, book) = work_set_aside(whole);
            let documents = if whole {
                aside.join("documents")
            } else {
                aside.clone()
            };
            for _ in 0..2 {
                hooks::on(point, denied(usize::MAX));
                copy.start().unwrap();
                hooks::clear();
                let work = fs::read(documents.join("work/r2.pdf")).unwrap();
                assert_eq!(work, b"work r2.pdf", "{point}");
                assert!(!folder(&copy, "work").exists(), "{point}");
                // One document holds back a whole store, but not its neighbours in a folder.
                assert_eq!(folder(&copy, "book").exists(), !whole, "{point}");
                let notices = told_folders(&copy);
                assert_eq!(notices.len(), 1, "{point}: {notices:?}");
                assert!(notices[0].contains(aside.to_str().unwrap()), "{point}");
                left_out::untold(&copy.root).told(&copy.root).unwrap();
            }
            copy.start().unwrap();
            assert!(!aside.exists(), "{point}");
            assert_eq!(files_in(&folder(&copy, "book")), book, "{point}");
            assert_eq!(start_notices(&copy), [folder(&copy, "work")], "{point}");
        }
    }
}

/// What cannot be read cannot be told from work without a manifest.
#[cfg(unix)]
#[test]
fn work_that_cannot_be_read_does_not_return() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &Path, mode| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    for (whole, unread) in [
        (false, "work"),
        (true, "documents/work"),
        (true, "documents"),
    ] {
        let (copy, aside, book) = work_set_aside(whole);
        let place = aside.join(unread);
        mode(&place, 0o000);
        if fs::read_dir(&place).is_ok() {
            mode(&place, 0o755);
            return; // Root reads everything.
        }
        copy.start().unwrap();
        assert!(place.symlink_metadata().is_ok(), "{unread}");
        assert!(!folder(&copy, "work").exists(), "{unread}");
        assert_eq!(folder(&copy, "book").exists(), !whole, "{unread}");
        let notices = told_folders(&copy);
        assert_eq!(notices.len(), 1, "{unread}: {notices:?}");
        assert!(notices[0].contains(aside.to_str().unwrap()), "{unread}");

        mode(&place, 0o755);
        copy.start().unwrap();
        assert!(!aside.exists(), "{unread}");
        assert_eq!(files_in(&folder(&copy, "book")), book, "{unread}");
        let work = folder(&copy, "work");
        assert_eq!(fs::read(work.join("r2.pdf")).unwrap(), b"work r2.pdf");
        assert_eq!(start_notices(&copy), [work], "{unread}");
    }
}

/// The old app would follow a linked `documents` and delete there. One linked document it only unlinks.
#[cfg(unix)]
#[test]
fn a_store_does_not_return_with_linked_documents() {
    use std::os::unix::fs::symlink;
    for whole in [false, true] {
        let (copy, aside, book) = work_set_aside(whole);
        let place = if whole {
            aside.join("documents")
        } else {
            aside.join("work")
        };
        let theirs = copy.base.join("theirs");
        fs::rename(&place, &theirs).unwrap();
        symlink(&theirs, &place).unwrap();
        copy.start().unwrap();
        let (work, returned) = if whole {
            (theirs.join("work"), aside.join("documents"))
        } else {
            assert_eq!(files_in(&folder(&copy, "book")), book);
            (theirs, folder(&copy, "work"))
        };
        assert!(returned.symlink_metadata().unwrap().is_symlink());
        assert_eq!(fsio::list(&work).unwrap(), ["r2.pdf"]);
        assert_eq!(aside.exists(), whole);
        if whole {
            let notices = told_folders(&copy);
            assert_eq!(notices.len(), 1, "{notices:?}");
            assert!(notices[0].contains(aside.to_str().unwrap()));
        }
    }
}

/// What a link leads to belongs to somebody else, also when it looks like work.
#[cfg(unix)]
#[test]
fn a_linked_document_folder_is_named_and_gets_no_mark() {
    let copy = Copy::new();
    unfinished(&copy, "work", &["r2.pdf"]);
    let theirs = copy.base.join("theirs");
    fs::rename(folder(&copy, "work"), &theirs).unwrap();
    std::os::unix::fs::symlink(&theirs, folder(&copy, "work")).unwrap();
    for _ in 0..2 {
        let refused = copy.start().unwrap().0;
        assert_eq!(refused, BTreeSet::from(["work".to_owned()]));
        assert_eq!(start_notices(&copy), [folder(&copy, "work")]);
        assert!(!left_out::protect(&copy.root, &left_out::Untold::default()));
        assert_eq!(fsio::list(&theirs).unwrap(), ["r2.pdf"]);
    }
}

/// A mark that a power loss can still take away is not done, and neither is a list that cannot be read.
#[test]
fn the_session_tries_until_the_mark_is_on_the_disk() {
    let copy = Copy::new();
    unfinished(&copy, "work", &["r2.pdf"]);
    hooks::on("left-out-mark-flush", denied(usize::MAX));
    copy.start().unwrap();
    let none = left_out::Untold::default();
    assert!(folder(&copy, "work").join("manifest.json").exists());
    assert!(left_out::protect(&copy.root, &none));
    // A file system that never flushes a folder is no reason to try for ever.
    for kind in [io::ErrorKind::InvalidInput, io::ErrorKind::Unsupported] {
        hooks::on("left-out-mark-flush", move || Err(kind.into()));
        assert!(!left_out::protect(&copy.root, &none));
    }
    hooks::clear();
    assert!(!left_out::protect(&copy.root, &none));

    let list = copy.root.join("left-out/left-out.json");
    let listed = fs::read(&list).unwrap();
    fs::write(&list, b"{ damaged").unwrap();
    assert!(left_out::protect(&copy.root, &none));
    fs::write(&list, listed).unwrap();
    assert!(!left_out::protect(&copy.root, &none));
}

#[test]
fn work_the_old_app_would_delete_is_warned_of_until_it_is_safe() {
    let copy = Copy::new();
    unfinished(&copy, "work", &["r2.pdf"]);
    copy.window("one", &["work"]);
    let place = folder(&copy, "work");
    let text = |copy: &Copy| {
        assert_eq!(start_notices(copy), [&*place]);
        left_out::unproved_notice(&Strings::new(0), &place)
    };
    let warning = "Do not start an older version";
    let none = left_out::Untold::default();
    for _ in 0..2 {
        hooks::on("left-out-mark", denied(usize::MAX));
        copy.start().unwrap();
        assert!(left_out::protect(&copy.root, &none));
        hooks::clear();
        assert!(text(&copy).contains(warning));
        // To hear no more of the folder does not end this one.
        left_out::settle(&place).unwrap();
    }
    // The session tries again.
    assert!(!left_out::protect(&copy.root, &none));
    assert!(left_out::untold(&copy.root).is_empty());
    assert!(!left_out::unproved_notice(&Strings::new(0), &place).contains(warning));
    copy.start().unwrap();
    assert!(left_out::untold(&copy.root).is_empty());
    assert!(place.join("r2.pdf").exists());
    // The list still names it, but nothing is left to keep.
    fs::remove_dir_all(&place).unwrap();
    assert!(!left_out::protect(&copy.root, &none));
}

#[test]
fn a_folder_that_cannot_be_read_or_recorded_is_told() {
    let copy = Copy::new();
    copy.document("book");
    copy.start().unwrap().1.unwrap().ready(0).unwrap();
    hooks::on("store-folder-read", denied(usize::MAX));
    hooks::on("manifest-temp-written", || {
        Err(io::ErrorKind::StorageFull.into())
    });
    let prepared = copy.prepare(None).unwrap();
    hooks::clear();
    assert_eq!(prepared.refused, BTreeSet::from(["book".to_owned()]));
    let untold = left_out::untold(&copy.root).with(prepared.unrecorded);
    let notices = untold.notices(&copy.root, &Strings::new(0));
    let folder = format!("{}\u{2069}", copy.root.join("documents").display());
    assert!(
        notices.iter().any(|text| text.contains(&folder)),
        "{notices:?}"
    );
}

/// The list on disk stays the earlier one. `known`: it names the interrupted publish already.
#[test]
fn a_full_disk_hides_no_interrupted_publish_and_no_damaged_list() {
    for known in [false, true] {
        let copy = Copy::new();
        copy.document("own");
        copy.start().unwrap().1.unwrap().ready(0).unwrap();
        let damaged = |n: u8| {
            let name = format!("kept-original-notices.json.{n}.corrupt");
            fs::write(copy.base.join(&name), b"{ damaged").unwrap();
            name
        };
        let told = damaged(5);
        let lists = left_out::Untold::default().with_lists(&copy.root, &copy.base);
        lists.told(&copy.root).unwrap();
        let new = damaged(6);

        let hidden = copy.base.join("hidden");
        fs::create_dir(&hidden).unwrap();
        fs::write(hidden.join(".half.evb-replaced"), b"the version before").unwrap();
        let manifest = copy.document("book").join("manifest.json");
        let mut record: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        let destination = hidden.join("half \u{fffd}.pdf");
        record["pendingPublish"] = json!({ "destination": destination.to_str().unwrap() });
        // Half a surrogate pair, which only Windows allows in a name: the place cannot be told.
        let record = record.to_string().replace('\u{fffd}', r"\ud83d");
        fs::write(&manifest, record).unwrap();
        copy.window("one", &["book"]);
        if known {
            copy.start().unwrap();
        }

        unfinished(&copy, "work", &["r2.pdf"]);
        let list = copy.root.join("left-out/left-out.json");
        let listed = fs::read(&list).unwrap();
        hooks::on("manifest-temp-written", || {
            Err(io::ErrorKind::StorageFull.into())
        });
        let Prepared { unrecorded, .. } = copy.prepare(None).unwrap();
        hooks::clear();
        assert_eq!(fs::read(&list).unwrap(), listed);
        let notices = left_out::untold(&copy.root)
            .with(unrecorded)
            .with_lists(&copy.root, &copy.base)
            .notices(&copy.root, &Strings::new(0));
        let naming = |place: &Path| {
            let place = format!("{}\u{2069}", place.display());
            let named = notices.iter().filter(|text| text.contains(&place));
            named.count()
        };
        assert_eq!(naming(&hidden), 1, "{notices:?}");
        assert_eq!(naming(&folder(&copy, "work")), 1, "{notices:?}");
        assert_eq!(naming(&copy.base.join(new)), 1, "{notices:?}");
        // The reader knows of this one.
        assert_eq!(naming(&copy.base.join(told)), 0, "{notices:?}");
    }
}

/// The fields of `file` the old app lost, by the way it lost them: `read` or `rewritten`.
fn lost(report: &Value, way: &str, file: &str) -> Vec<String> {
    serde_json::from_value(report[way][file].clone()).unwrap()
}

/// Without a document that has scan choices of its own the old app still needs the block of them.
#[test]
fn general_scan_choices_alone_outlive_the_way_back() {
    let copy = Copy::new();
    let patch = GeneralPatch {
        crop: Some(false),
        ..Default::default()
    };
    preferences::update_patch(&copy.profile, &patch, 1.0).unwrap();
    let Some(report) = go_back(&copy) else {
        return;
    };
    let file = "scan-cleanup-settings.json";
    assert_eq!(report["scanRepaired"], false);
    assert_eq!(lost(&report, "read", file), [""; 0]);
    assert_eq!(lost(&report, "rewritten", file), ["settings.crop"]);
    let aside = fsio::list(&copy.profile).unwrap();
    assert!(!aside.iter().any(|name| name.ends_with(".corrupt")));
}

#[gpui::test]
fn every_profile_file_is_read_field_by_field(cx: &mut gpui::TestAppContext) {
    // Each round takes the next value of every choice, until each value was written once.
    for round in 0..LANGUAGES.len() {
        let odd = round % 2 == 1;
        let copy = Copy::new();
        let color = |n: usize| format!("#{:06x}", 0x11_1111 * (n + 1) + round);
        cx.update(|cx| {
            cx.set_global(Settings::load(Some(&copy.profile)));
            let styles = AnnotationStyles {
                highlight_color: odd.then(|| color(0)),
                underline_color: odd.then(|| color(1)),
                strikethrough_color: odd.then(|| color(2)),
                squiggly_color: odd.then(|| color(3)),
                ink_color: odd.then(|| color(4)),
                shape_color: odd.then(|| color(5)),
                note_color: color(6),
                text_color: color(7),
                shape_fill_color: odd.then(|| color(8)),
                highlight_opacity: 0.11,
                underline_opacity: 0.12,
                strikethrough_opacity: 0.13,
                squiggly_opacity: 0.14,
                ink_opacity: 0.15,
                shape_opacity: 0.16,
                ink_thickness: if odd { 0.5 } else { 200. },
                text_size: if odd { 4. } else { 512. },
                shape_stroke_width: if odd { 200. } else { 0.5 },
            };
            for edit in [
                PreferenceEdit::Locale(round),
                PreferenceEdit::Dark(odd),
                PreferenceEdit::UiScale(round),
                PreferenceEdit::DefaultZoomPreset(round % ZOOMS.len()),
                PreferenceEdit::DefaultViewMode(ViewMode::ALL[round % 3]),
                PreferenceEdit::DefaultContinuousScroll(odd),
                PreferenceEdit::RememberDocumentView(odd),
                PreferenceEdit::EqualizePageWidths(odd),
                PreferenceEdit::DefaultAnnotationColor(color(9)),
                PreferenceEdit::AnnotationStyles(Box::new(styles)),
                PreferenceEdit::AuthorName(if odd { "É ܐ".repeat(80) } else { String::new() }),
                PreferenceEdit::SystemTitleBar(odd),
                PreferenceEdit::TabMemoryPolicy(TabMemoryPolicy::ALL[round % 2]),
                PreferenceEdit::PerformanceMode(PerformanceMode::ALL[round % 4]),
                PreferenceEdit::OptimizePdfOnSaveAs(odd),
                PreferenceEdit::AssistantPanelEnabled(odd),
                PreferenceEdit::SuppressUnencryptedSaveNotice(odd),
                PreferenceEdit::UsageCount(odd),
                PreferenceEdit::ErrorReports(
                    [Consent::Denied, Consent::Granted, Consent::Unknown][round % 3],
                ),
                PreferenceEdit::SuppressDefaultViewerPrompt(odd),
                PreferenceEdit::DefaultViewerPrompt(
                    DefaultViewerPromptState {
                        starts: 5,
                        dismissals: 2,
                        last_dismissed_at_ms: odd.then_some(1_700_000_000_000),
                        takeover_receipt: None,
                    },
                    odd,
                ),
                PreferenceEdit::PenTabletMode(odd),
                PreferenceEdit::AnnotationKeepActive(odd),
                PreferenceEdit::SidebarWidth(if odd { 220. } else { 1200. }),
                PreferenceEdit::AssistantWidth(if odd { 320. } else { 1200. }),
            ] {
                Settings::set_preference(edit, cx);
            }
            Settings::set_agent_mcp(odd, cx);
            Settings::remember_ocr_languages(&["syr", "eng"], cx);
            Settings::remember_cohort("1111-abcd-3456-7890", cx);
            let day = |text: &str| text.to_owned();
            Settings::record_usage((day("2026-12-25"), day("2026-W52"), day("2026-12")), cx);
            let skipped = ReleaseTag::parse_version("0.1.632-nightly.20261220.2").unwrap();
            drop(Settings::save_update(UpdateEdit(skipped), cx));
            let placement = Placement::decode(&json!({"display": null, "mode": "maximized",
                "bounds": {"origin": {"x": 10., "y": 20.}, "size": {"width": 800., "height": 600.}}}));
            Settings::remember_placement(&placement.unwrap(), cx);
            drop(Settings::drain(cx));
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();

        // More files than Electron lists. The front ones have a reading position.
        let mut recent = Recent::load(Some(&copy.profile), true).unwrap();
        for index in 0..12 {
            let path = copy.base.join(format!("book {index}.pdf"));
            fs::write(&path, b"%PDF-1.4\n").unwrap();
            assert!(recent.opened(&path).unwrap());
            let view = ReadingView {
                current_page: 2,
                page_count: 80,
                zoom: 1.25,
                zoom_mode: ["custom", "fit-width", "fit-height"][index % 3].into(),
                view_mode: ViewMode::ALL[round % 3].as_str().into(),
                continuous_scroll: odd,
                view_rotation: (round % 4 * 90) as u16,
                anchor: (index != 11).then_some(Anchor {
                    page: 2,
                    page_x_fraction: 0.25,
                    page_y_fraction: 0.5,
                    viewport_x_fraction: 0.,
                    viewport_y_fraction: 1.,
                    affinity: [Affinity::Start, Affinity::Center][round % 2],
                    row_gap_fraction: odd.then_some(0.5),
                    pointer_y: odd.then_some(12.5),
                }),
            };
            let left = crate::store::witness::path_fact(&path).unwrap().unwrap();
            assert!(recent.remember(&path, &left, view).unwrap());
        }
        let book = copy.base.join("book 11.pdf");

        let pick = |len: usize| round % len;
        let patch = GeneralPatch {
            preserve_original_quality: Some(odd),
            binarization: Some(Binarization::ALL[pick(Binarization::ALL.len())]),
            normalize_illumination: Some(odd),
            reading_order: Some(if odd {
                ReadingOrder::Rtl
            } else {
                ReadingOrder::Ltr
            }),
            thickness: Some([-5, -1, 0, 3, 5][pick(5)]),
            crop: Some(odd),
            match_page_size: Some(odd),
            page_alignment: Some(Alignment::ALL[pick(Alignment::ALL.len())]),
            despeckle_level: Some(Despeckle::ALL[pick(Despeckle::ALL.len())]),
            auto_dewarp: Some(odd),
            auto_dewarp_depth: Some([None, Some(0.5), Some(4.)][pick(3)]),
            skip_blank_pages: Some(odd),
        };
        let now = preferences::now_ms();
        preferences::update_patch(&copy.profile, &patch, now).unwrap();
        // The choices of one document, with every field a page can have.
        let area = json!({"rotationDegrees": 90, "xNormalized": 0.1, "yNormalized": 0.2,
            "widthNormalized": 0.5, "heightNormalized": 0.6});
        let zone = json!({"rotationDegrees": 90, "points": [{"xNormalized": 0.1, "yNormalized": 0.1},
            {"xNormalized": 0.4, "yNormalized": 0.1}, {"xNormalized": 0.4, "yNormalized": 0.5}]});
        let alignment = Alignment::ALL[pick(Alignment::ALL.len())];
        // Electron ends at 25 mm: it cuts a wider document margin, and drops the choices of a
        // document that has a wider page margin.
        let margins = json!({"leftMm": 1.5, "topMm": 2.0, "rightMm": 0.0, "bottomMm": 25.0});
        // A page follows its document or names a mode, never `auto`.
        let page_modes = &OutputMode::ALL[1..];
        let page: PageOverride = serde_json::from_value(json!({
            "rotationDegrees": 90,
            "layoutOverride": PageLayout::ALL[pick(PageLayout::ALL.len())],
            "excluded": odd,
            "manualSplit": {"xNormalized": 0.494, "rotationDegrees": 90},
            "manualSkewDegrees": if odd { 15.0 } else { -15.0 },
            "outputModeOverride": page_modes[pick(page_modes.len())],
            "manualContentBoxes": {"full": area, "left": area, "right": area},
            "manualZones": {"fill": [zone], "picture": [{"polygon": zone,
                "layer": PictureZoneLayer::ALL[pick(PictureZoneLayer::ALL.len())]}]},
            "marginsMm": margins,
            "placementOverrides": {"full": alignment, "left": alignment, "right": alignment},
        }))
        .unwrap();
        let mut options = Options {
            margins_mm: serde_json::from_value(margins).unwrap(),
            layout_mode: LayoutMode::ALL[pick(LayoutMode::ALL.len())],
            output_mode: OutputMode::ALL[pick(OutputMode::ALL.len())],
            ..Default::default()
        };
        options.page_overrides.insert(3, page);
        options.page_override_defaults.manual_skew_degrees = Some(1.5);
        let document = DocumentWrite {
            path: book.clone(),
            file: FileId::of(&book).unwrap(),
            sha256: None,
            content: None,
            options,
            base: None,
        };
        let stored = preferences::write_document(&copy.profile, &document, now).unwrap();
        assert!(stored.is_ok());

        let memory = secrets::double::Memory::new();
        let secret_store = secrets::Store::open(&copy.profile, Box::new(memory));
        for driver in Driver::ALL {
            let id = format!("{}-work", driver.id());
            let variable = |name: &str, secret: bool| EnvEntry {
                name: name.into(),
                secret,
                value: (!secret).then(|| "plain".into()),
                legacy_blob: false,
            };
            let instance = Instance {
                display_name: "Work".into(),
                accent_color: Some("#12ab34".into()),
                enabled: odd,
                binary_path: Some("/opt/tool".into()),
                home_path: Some("/opt/home".into()),
                shadow_home_path: (driver == Driver::Codex).then(|| "/opt/shadow".into()),
                launch_args: Some("--verbose".into()),
                environment: vec![variable("PLAIN", false), variable("HIDDEN", true)],
                custom_models: vec![("one".into(), None), ("two".into(), Some("Two".into()))],
                hidden_models: vec!["three".into()],
                ..Instance::slot(driver, &id)
            };
            let values = [(providers::store::env_field("HIDDEN"), "value".to_owned())].into();
            assert!(
                providers::store::whole::add(&copy.profile, &secret_store, instance, &values)
                    .is_ok()
            );
        }
        token::ensure(&copy.profile).unwrap();
        let copies = ["one.pdf", "two.pdf"].map(|name| copy.base.join(name));
        for (kept, cause) in copies
            .iter()
            .zip([KeptCause::OtherProgram, KeptCause::FailedSave])
        {
            fs::write(kept, b"%PDF-1.4\n").unwrap();
            let notice = KeptOriginal::new(&book, kept.clone(), cause);
            kept_notices::remember(&copy.profile, &notice).unwrap();
        }

        let Some(report) = go_back(&copy) else {
            return;
        };
        eprintln!("round {round}: {report}");
        assert_eq!(report["settingsNotice"], Value::Null);
        assert_eq!(report["scanRepaired"], false);
        // Without a name both apps take the one of the account.
        let name = (!odd).then_some("authorName");
        assert_eq!(lost(&report, "read", "settings.json"), Vec::from_iter(name));
        for file in ["scan-cleanup-settings.json", "assistant/providers.json"] {
            assert_eq!(lost(&report, "read", file), [""; 0], "{file}");
        }
        // Electron does not know these three parts of a position. Page and point stay.
        let mut recent = lost(&report, "read", "recentFiles.json");
        let unknown = [".rowGapFraction", ".pointerY", ".sourceWitness"];
        recent.retain(|field| !unknown.iter().any(|name| field.ends_with(name)));
        assert_eq!(recent, [""; 0]);
        assert_eq!(report["kept"][&*book.to_string_lossy()], json!(copies[0]));
        assert_eq!(report["tokenKept"], true);
        assert_eq!(
            lost(&report, "rewritten", "settings.json"),
            Vec::from_iter(["theme"].into_iter().chain(name))
        );
        assert_eq!(
            lost(&report, "rewritten", "scan-cleanup-settings.json"),
            ["settings.crop"]
        );
        for file in ["kept-original-notices.json", "assistant/providers.json"] {
            assert_eq!(lost(&report, "rewritten", file), [""; 0], "{file}");
        }
        // The files Electron does not list are still there for this app.
        let recent = Recent::load(Some(&copy.profile), true).unwrap();
        assert_eq!(recent.entries().len(), 12);
    }
}

/// An ordinary Quit cannot interrupt either verification or the work that follows it.
/// Run the predecessor immediately, before any second native start could repair the store.
#[gpui::test]
fn quitting_during_start_keeps_unmarked_work_and_the_copy_list(cx: &mut gpui::TestAppContext) {
    use crate::application::startup::Checking;
    use crate::workspace::session;
    for point in ["store-read", "profile-checked"] {
        let copy = Copy::new();
        copy.document("book");
        unfinished(&copy, "draft", &["drafts-abc.json"]);
        unfinished(&copy, "work", &["r2.pdf"]);
        unfinished(&copy, "bare", &[]);
        copy.window("one", &["book", "draft", "work", "bare"]);
        let draft = copy.base.join("drafts-1.json");
        fs::write(&draft, b"unsaved changes").unwrap();
        let kept = left_out::keep_changes(&copy.root, "book", "drafts-1.json", &draft).unwrap();
        let app = cx.new_app();
        let (send, _receive) = futures::channel::mpsc::unbounded();
        app.update(|cx| cx.set_global(Checking::new(false, send.clone(), None)));
        let ui = app.to_async();
        hooks::on(point, move || {
            ui.update(session::quit);
            Ok(())
        });
        let opened = copy.start();
        hooks::clear();
        assert!(send.is_closed(), "Quit was accepted at {point}");
        opened.unwrap();
        assert_eq!(fs::read(&kept).unwrap(), b"unsaved changes");
        assert_eq!(
            left_out::untold(&copy.root).take_copies(&copy.root),
            std::slice::from_ref(&kept)
        );
        assert_eq!(left_out::name_again(&copy.root, "book").unwrap(), [kept]);
        assert!(left_out::name_again(&copy.root, "book").unwrap().is_empty());
        if let Some(report) = go_back(&copy) {
            assert_eq!(report["collected"], 1);
            assert!(!folder(&copy, "bare").exists());
            for (id, name) in [("draft", "drafts-abc.json"), ("work", "r2.pdf")] {
                assert_eq!(
                    fs::read(folder(&copy, id).join(name)).unwrap(),
                    format!("{id} {name}").into_bytes()
                );
            }
        }
    }
}
