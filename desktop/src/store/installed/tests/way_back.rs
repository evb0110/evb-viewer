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

/// The places the reader is told now. Reading them counts as told.
pub(super) fn told(copy: &Copy) -> Vec<PathBuf> {
    let untold = left_out::untold(&copy.root);
    let notices = untold.notices(&copy.root, &Strings::new(0));
    untold.told(&copy.root).unwrap();
    let place = |notice: &String| {
        let (_, rest) = notice.split_once('\u{2068}').unwrap();
        PathBuf::from(rest.split_once('\u{2069}').unwrap().0)
    };
    notices.iter().map(place).collect()
}

/// Where the files of `id` are now: in its place, or put away. Never in both.
fn place_of(copy: &Copy, id: &str) -> PathBuf {
    let places = [
        copy.root.join("documents").join(id),
        copy.root.join("left-out/documents").join(id),
    ];
    let mut found = places.into_iter().filter(|place| place.exists());
    let place = found.next().expect("the work is gone");
    assert_eq!(found.next(), None);
    place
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
    let places = told(&copy);
    assert_eq!(places.len(), 2, "{places:?}");

    let Some(report) = go_back(&copy) else {
        return;
    };
    // It cleaned this store: the empty directory went.
    assert_eq!(report["collected"], 1);
    assert!(!copy.root.join("documents/bare").exists());
    for (id, name) in [("draft", "drafts-abc.json"), ("work", "r2.pdf")] {
        let place = places.iter().find(|place| place.ends_with(id)).unwrap();
        let bytes = fs::read(place.join(name)).unwrap_or_default();
        assert_eq!(bytes, format!("{id} {name}").into_bytes(), "{place:?}");
    }
    assert!(place_of(&copy, "later").join("pages.bin").exists());
    assert!(copy.root.join("documents/book/r2.pdf").exists());

    // This app again: nothing to tell, and nothing takes the work.
    let refused = copy.start().unwrap().0;
    assert_eq!(refused, kept);
    checkpoints(&copy, refused).remove_leftovers();
    assert!(told(&copy).is_empty());
    for place in places {
        assert!(place.is_dir());
    }
}

#[test]
fn a_store_whose_only_work_was_put_away_still_holds_work() {
    let copy = Copy::new();
    unfinished(&copy, "work", &["r2.pdf"]);
    copy.window("one", &["work"]);
    copy.start().unwrap();
    fs::remove_file(copy.root.join("workspaces/one.json")).unwrap();
    assert!(place_of(&copy, "work").starts_with(copy.root.join("left-out")));
    assert!(work_inside(&copy.root).unwrap().is_some());
}

#[test]
fn work_is_put_away_after_a_real_kill_at_each_step() {
    for stage in ["left-out-listed", "store-aside", "left-out-moved"] {
        let copy = Copy::new();
        copy.document("book");
        unfinished(&copy, "work", &["r2.pdf"]);
        copy.window("one", &["book", "work"]);
        kill_at(&copy, stage);
        assert!(place_of(&copy, "work").join("r2.pdf").exists(), "{stage}");
        let refused = copy.start().unwrap().0;
        assert_eq!(refused, BTreeSet::from(["work".to_owned()]), "{stage}");
        let place = copy.root.join("left-out/documents/work");
        assert_eq!(place_of(&copy, "work"), place, "{stage}");
        assert_eq!(fs::read(place.join("r2.pdf")).unwrap(), b"work r2.pdf");
        assert_eq!(told(&copy), [place], "{stage}");
    }
}

#[test]
fn work_that_cannot_be_moved_stays_and_the_notice_follows_it() {
    let copy = Copy::new();
    unfinished(&copy, "work", &["r2.pdf"]);
    copy.window("one", &["work"]);
    let before = marked(&copy, "work");
    let refused = BTreeSet::from(["work".to_owned()]);
    for _ in 0..2 {
        hooks::on("store-aside", denied(usize::MAX));
        assert_eq!(copy.start().unwrap().0, refused);
        hooks::clear();
        assert_eq!(copy.files(), before);
        assert!(!copy.root.join("left-out/documents").exists());
    }
    let first = copy.root.join("documents/work");
    assert_eq!(told(&copy), [first]);
    hooks::on("store-aside", denied(usize::MAX));
    copy.start().unwrap();
    hooks::clear();
    assert!(told(&copy).is_empty());

    // Whatever has the name already stays, and so does the work.
    let taken = copy.root.join("left-out/documents/work");
    fs::create_dir_all(&taken).unwrap();
    assert_eq!(copy.start().unwrap().0, refused);
    assert_eq!(copy.files(), before);
    fs::remove_dir(&taken).unwrap();
    #[cfg(unix)]
    {
        let folder = taken.parent().unwrap();
        fs::remove_dir(folder).unwrap();
        std::os::unix::fs::symlink(&copy.base, folder).unwrap();
        assert_eq!(copy.start().unwrap().0, refused);
        assert_eq!(copy.files(), before);
        fs::remove_file(folder).unwrap();
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let held = fs::File::options()
            .read(true)
            .share_mode(1)
            .open(copy.root.join("documents/work/r2.pdf"))
            .unwrap();
        assert_eq!(copy.start().unwrap().0, refused);
        drop(held);
        assert_eq!(copy.files(), before);
    }

    // The place the reader was told is no longer true, so the new one is told.
    assert_eq!(copy.start().unwrap().0, refused);
    assert_eq!(told(&copy), std::slice::from_ref(&taken));
    assert_eq!(copy.start().unwrap().0, refused);
    assert!(told(&copy).is_empty());
    assert_eq!(fs::read(taken.join("r2.pdf")).unwrap(), b"work r2.pdf");
}

#[test]
fn a_full_disk_moves_nothing_and_loses_no_name() {
    let copy = Copy::new();
    unfinished(&copy, "bare", &[]);
    copy.window("one", &["bare"]);
    copy.start().unwrap().1.unwrap().ready(0).unwrap();
    unfinished(&copy, "work", &["r2.pdf"]);
    copy.window("one", &["work"]);
    let before = marked(&copy, "work");
    let list = copy.root.join("left-out/left-out.json");
    let listed = fs::read(&list).unwrap();
    hooks::on("manifest-temp-written", || {
        Err(io::ErrorKind::StorageFull.into())
    });
    let kept = BTreeSet::from(["bare".to_owned(), "work".to_owned()]);
    // Its lock goes at once, for the next start.
    let Prepared {
        refused,
        unrecorded,
        ..
    } = copy.prepare(None).unwrap();
    hooks::clear();
    assert_eq!(refused, kept);
    assert_eq!(copy.files(), before);
    // The list does not name it, but this start tells it.
    assert!(left_out::untold(&copy.root).is_empty());
    let untold = left_out::untold(&copy.root).with(unrecorded);
    let notices = untold.notices(&copy.root, &Strings::new(0));
    assert_eq!(notices.len(), 1, "{notices:?}");
    let exposed = copy.root.join("documents/work");
    assert!(notices[0].contains(exposed.to_str().unwrap()));
    untold.told(&copy.root).unwrap();
    // The list still names what it protected before.
    assert_eq!(fs::read(&list).unwrap(), listed);
    assert_eq!(copy.start().unwrap().0, kept);
    let place = copy.root.join("left-out/documents/work");
    assert_eq!(told(&copy), [place]);
}

#[test]
fn work_that_could_not_be_moved_outlives_the_way_back_where_it_stands() {
    for (fault, error) in [
        ("store-aside", io::ErrorKind::PermissionDenied),
        ("manifest-temp-written", io::ErrorKind::StorageFull),
    ] {
        let copy = Copy::new();
        copy.document("book");
        copy.start().unwrap().1.unwrap().ready(0).unwrap();
        unfinished(&copy, "work", &["r2.pdf"]);
        unfinished(&copy, "later", &["pages.bin"]);
        unfinished(&copy, "bare", &[]);
        copy.window("one", &["book", "work", "bare"]);
        hooks::on(fault, move || Err(error.into()));
        copy.start().unwrap();
        hooks::clear();

        // The older version is next, with everything still in the folder it cleans.
        let Some(report) = go_back(&copy) else {
            return;
        };
        assert_eq!(report["collected"], 1, "{fault}");
        assert!(!copy.root.join("documents/bare").exists());
        for (id, name) in [("work", "r2.pdf"), ("later", "pages.bin")] {
            let bytes = fs::read(copy.root.join("documents").join(id).join(name)).unwrap();
            assert_eq!(bytes, format!("{id} {name}").into_bytes(), "{fault}");
        }

        // No window names them any more, and this app still knows and moves both.
        copy.window("one", &["book"]);
        let refused = copy.start().unwrap().0;
        for id in ["work", "later"] {
            assert!(refused.contains(id), "{fault}");
            assert!(place_of(&copy, id).starts_with(copy.root.join("left-out")));
        }
        assert_eq!(told(&copy), [place_of(&copy, "work")], "{fault}");
    }
}

#[test]
fn work_an_older_version_would_delete_is_warned_of_until_it_is_safe() {
    let copy = Copy::new();
    unfinished(&copy, "work", &["r2.pdf"]);
    copy.window("one", &["work"]);
    let warning = "Do not start an older version";
    for _ in 0..2 {
        hooks::on("left-out-mark", denied(usize::MAX));
        hooks::on("store-aside", denied(usize::MAX));
        copy.start().unwrap();
        hooks::clear();
        let untold = left_out::untold(&copy.root);
        let notices = untold.notices(&copy.root, &Strings::new(0));
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].contains(warning), "{notices:?}");
        untold.told(&copy.root).unwrap();
    }

    // The session tries again. The directory is safe with its mark, and then it moves.
    let none = left_out::Untold::default();
    hooks::on("store-aside", denied(usize::MAX));
    assert!(left_out::move_again(&copy.root, &none).unwrap().is_empty());
    hooks::clear();
    assert!(told(&copy).is_empty());
    assert!(left_out::has_to_move(&copy.root, &none));
    let moved = left_out::move_again(&copy.root, &none).unwrap();
    let notices = moved.notices(&copy.root, &Strings::new(0));
    let place = copy.root.join("left-out/documents/work");
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains(place.to_str().unwrap()));
    assert!(!notices[0].contains(warning));
    assert!(place.join("r2.pdf").exists());
    assert!(!left_out::has_to_move(&copy.root, &none));
}

#[test]
fn a_session_records_and_moves_what_its_start_could_not() {
    let copy = Copy::new();
    copy.start().unwrap().1.unwrap().ready(0).unwrap();
    unfinished(&copy, "work", &["r2.pdf"]);
    copy.window("one", &["work"]);
    let full = || Err(io::ErrorKind::StorageFull.into());
    hooks::on("manifest-temp-written", full);
    let unrecorded = copy.prepare(None).unwrap().unrecorded;
    assert!(left_out::move_again(&copy.root, &unrecorded).is_err());
    hooks::clear();
    assert!(left_out::has_to_move(&copy.root, &unrecorded));
    let moved = left_out::move_again(&copy.root, &unrecorded).unwrap();
    moved.told(&copy.root).unwrap();
    assert!(place_of(&copy, "work").starts_with(copy.root.join("left-out")));
    assert!(!left_out::has_to_move(&copy.root, &unrecorded));
    assert_eq!(copy.start().unwrap().0, BTreeSet::from(["work".to_owned()]));
    assert!(told(&copy).is_empty());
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

/// The fields of `file` the old app lost, by the way it lost them: `read` or `rewritten`.
fn lost(report: &Value, way: &str, file: &str) -> Vec<String> {
    serde_json::from_value(report[way][file].clone()).unwrap()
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
                PreferenceEdit::DefaultViewerPrompt(DefaultViewerPromptState {
                    starts: 5,
                    dismissals: 2,
                    last_dismissed_at_ms: odd.then_some(1_700_000_000_000),
                }),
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
            assert!(providers::store::add(&copy.profile, &secret_store, instance, &values).is_ok());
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
