//! A stored path with half a surrogate pair, which only Windows allows in a file name. It reads as no place,
//! never as the file that has U+FFFD there. That file lies beside the real one in every test.
use super::*;
use crate::{
    application::grant::Grant,
    store::{
        StoreError,
        directory::{Change, Init, Mutation, Name, SaveOptions, SaveResult, Source},
        fsio,
        manifest::MANIFEST_NAME,
        publication::Expected,
        signed,
    },
    workspace::layout::Node,
};

const SHOWN: &str = "half \u{fffd}.pdf";

/// `file` as the old app writes it for the real name: JSON has the half as an escape.
fn with_half(file: &Path) {
    let text = std::fs::read_to_string(file).unwrap();
    assert!(text.contains('\u{fffd}'), "{text}");
    std::fs::write(file, text.replace('\u{fffd}', r"\ud83d")).unwrap();
}

fn save(
    document: &mut DocumentDirectory,
    target: Option<(&Path, Expected)>,
) -> Result<SaveResult, StoreError> {
    let state = document.state();
    let (save_as, save_as_expected) = target.unzip();
    document.save(SaveOptions {
        expected: state.current.map(|current| current.id),
        byte_revision: Some(state.byte_revision),
        save_as,
        save_as_expected: save_as_expected.unwrap_or_default(),
        ..SaveOptions::default()
    })
}

struct Folder {
    _root: tempfile::TempDir,
    files: PathBuf,
    neighbour: PathBuf,
    checkpoints: Checkpoints,
}

impl Folder {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let files = full_name(root.path()).join("files");
        std::fs::create_dir(&files).unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt;
            let name: Vec<u16> = SHOWN.encode_utf16().collect();
            let name = name
                .into_iter()
                .map(|u| if u == 0xfffd { 0xd83d } else { u });
            let real = std::ffi::OsString::from_wide(&name.collect::<Vec<_>>());
            std::fs::write(files.join(real), b"%PDF-1.4 the real one\n").unwrap();
        }
        let neighbour = files.join(SHOWN);
        std::fs::write(&neighbour, crate::whiteboard::build_blank_pdf(1)).unwrap();
        let store = Store::open(&root.path().join("document-store")).unwrap();
        Self {
            files,
            neighbour,
            checkpoints: Checkpoints::new(store),
            _root: root,
        }
    }

    fn store(&self) -> &Store {
        &self.checkpoints.store
    }

    /// Every file beside the neighbour, with its bytes.
    fn listed(&self) -> Vec<(std::ffi::OsString, Vec<u8>)> {
        let mut found: Vec<_> = std::fs::read_dir(&self.files)
            .unwrap()
            .map(|entry| entry.unwrap())
            .map(|entry| (entry.file_name(), std::fs::read(entry.path()).unwrap()))
            .collect();
        found.sort();
        found
    }

    /// A private copy with other bytes than its file. The baseline is the neighbour's: nothing but the
    /// path itself can tell the two files apart.
    fn document(&self, saved: bool) -> (String, Vec<u8>) {
        let mut document = DocumentDirectory::create(
            self.store(),
            Name::File(SHOWN),
            None,
            Init::Destination(&self.neighbour),
        )
        .unwrap();
        let bytes = crate::whiteboard::build_blank_pdf(3);
        let change = Change::Rewrite {
            source: Source::Bytes(&bytes),
            imported: false,
            open_only: false,
            destination: None,
        };
        document.mutate(None, Mutation::new(change)).unwrap();
        if saved {
            let done = save(&mut document, None).unwrap();
            assert!(matches!(done, SaveResult::Saved { .. }), "{done:?}");
            assert!(!document.state().dirty);
        }
        let id = document.id().to_owned();
        with_half(&self.manifest(&id));
        (id, bytes)
    }

    fn manifest(&self, id: &str) -> PathBuf {
        let documents = crate::store::manifest::DOCUMENTS_DIR;
        self.store()
            .root()
            .join(documents)
            .join(id)
            .join(MANIFEST_NAME)
    }

    /// The record of a window with one tab that shows the file, and `id` as its private copy.
    fn window(&self, id: Option<&str>) {
        let stored = Stored {
            partial: false,
            directories: id
                .map(|id| ("tab".to_owned(), id.to_owned()))
                .into_iter()
                .collect(),
            workspace: checkpoint::Workspace {
                native_placement: None,
                version: 1,
                captured_at: 0,
                active_pane_id: Some("pane".into()),
                active_tab_id: Some("tab".into()),
                layout: Some(Node::leaf("pane")),
                sidebar_open: None,
                assistant_open: None,
                panes: vec![checkpoint::PaneState {
                    pane_id: "pane".into(),
                    tab_ids: vec!["tab".into()],
                    active_tab_id: Some("tab".into()),
                }],
                tabs: vec![checkpoint::TabState {
                    source_ref: Some(self.neighbour.to_str().unwrap().into()),
                    file_name: Some(SHOWN.into()),
                    ..checkpoint::TabState::blank("tab".into(), Some("pane".into()))
                }],
                not_reopened: None,
                restoring: false,
            },
        };
        self.checkpoints.write("window", &stored).unwrap();
        let workspaces = self.store().root().join(checkpoint::WORKSPACES_DIR);
        with_half(&workspaces.join("window.json"));
    }
}

/// The work of such a file opens as a document without a place, also when a Save had written it there.
#[test]
fn work_on_a_file_with_half_a_character_in_its_name_stays_without_a_place() {
    for saved in [false, true] {
        let folder = Folder::new();
        let (id, bytes) = folder.document(saved);
        folder.window(Some(&id));
        let before = folder.listed();
        for _ in 0..2 {
            let mut restored = claim(&folder.checkpoints).unwrap();
            assert_eq!(restored.claim.documents(), 1, "saved {saved}");
            let tab = &restored.claim.windows[0].workspace.tabs[0];
            assert_eq!(tab.source_ref, None, "saved {saved}");
            assert_eq!(tab.requires_save_as_on_first_save, Some(true));
            assert_eq!(tab.file_name.as_deref(), Some(SHOWN));
            let recovered = restored.recovered.remove(&id).unwrap().unwrap();
            assert!(recovered.edits.needs_save_as());
            let working = recovered.edits.working().unwrap().path.clone();
            assert_eq!(std::fs::read(working).unwrap(), bytes);
        }
        let mut document = DocumentDirectory::open(folder.store(), &id).unwrap();
        let done = save(&mut document, None).unwrap();
        assert!(matches!(done, SaveResult::NeedsSaveAs), "{done:?}");
        assert_eq!(folder.listed(), before);
        let target = folder.files.join("chosen.pdf");
        save(&mut document, Some((&target, Expected::Missing))).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), bytes);
        std::fs::remove_file(target).unwrap();
        assert_eq!(folder.listed(), before);
    }
}

/// A tab without unsaved work shows the file as missing, under its name.
#[gpui::test]
fn a_tab_of_a_file_with_half_a_character_in_its_name_does_not_open_its_neighbour(
    cx: &mut gpui::TestAppContext,
) {
    let folder = Folder::new();
    folder.window(None);
    let restored = claim(&folder.checkpoints).unwrap();
    assert_eq!(restored.claim.documents(), 1);
    let stored = restored.claim.windows[0].clone();
    let source = stored.workspace.tabs[0].source_ref.clone().unwrap();
    let opened = Grant::acquire(source.into()).err().map(|error| error.code);
    assert_eq!(opened.as_deref(), Some("not-found"));
    cx.update(|cx| {
        let options = test_session(cx);
        let none = (BTreeMap::new(), BTreeMap::new());
        let seeds = window::seeds(&stored, &none.0, &none.1, Path::new(""), cx);
        let _mapped = window::open_restored(options, "window".into(), stored, seeds, cx);
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let window = workspaces(cx)[0].read(cx).unwrap();
        assert_eq!(window.agent_tabs().1[0].3.read(cx).title(cx), SHOWN);
    });
}

/// The record protects the original by its file id. The neighbour is not the original.
#[test]
fn a_protected_original_with_half_a_character_in_its_name_does_not_protect_its_neighbour() {
    let folder = Folder::new();
    let (id, bytes) = folder.document(false);
    let root = folder.store().root();
    let mut original = signed::capture(&folder.neighbour);
    (original.dev, original.ino) = (Some(1), Some(1));
    signed::write(root, &id, &original).unwrap();
    with_half(&root.join(signed::DIR).join(format!("{id}.json")));
    let before = folder.listed();
    let kept = signed::read(root, &id).unwrap();
    assert!(!signed::is_same(&folder.neighbour, &kept));
    assert_eq!((kept.dev, kept.ino), (Some(1), Some(1)));
    let mut document = DocumentDirectory::open(folder.store(), &id).unwrap();
    let done = save(&mut document, None).unwrap();
    assert!(matches!(done, SaveResult::NeedsSaveAs), "{done:?}");
    assert_eq!(folder.listed(), before);
    // The reader may choose the neighbour and agree to replace it.
    save(&mut document, Some((&folder.neighbour, Expected::Any))).unwrap();
    assert_eq!(std::fs::read(&folder.neighbour).unwrap(), bytes);
}

#[test]
fn a_scan_result_with_half_a_character_in_its_name_does_not_take_its_neighbour() {
    use crate::scan::completed::{self, testing};
    let folder = Folder::new();
    let profile = tempfile::tempdir().unwrap();
    let uuid = "0b7c2d1e-1111-4222-8333-444455556666";
    let bytes = crate::whiteboard::build_blank_pdf(1);
    let entry = testing::finished(profile.path(), uuid, SHOWN, &bytes);
    let journal = testing::journal(profile.path());
    std::fs::write(&journal, json!([entry]).to_string()).unwrap();
    with_half(&journal);
    let before = std::fs::read(&journal).unwrap();
    completed::bring_in(profile.path(), &folder.checkpoints);
    let documents = folder
        .store()
        .root()
        .join(crate::store::manifest::DOCUMENTS_DIR);
    assert!(fsio::list(&documents).unwrap().is_empty());
    assert_eq!(std::fs::read(&journal).unwrap(), before);
}
