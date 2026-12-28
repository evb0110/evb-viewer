use super::*;

#[cfg(unix)]
#[test]
fn a_fork_during_sweep_cannot_hide_a_finished_scan_from_recovery() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path();
    let store = Store::open(&profile.join("store")).unwrap();
    let dir = DirCheckpoints::new(&profile.join(RESULTS))
        .root
        .join("a".repeat(64));
    fs::create_dir_all(dir.join("job")).unwrap();
    fs::write(dir.join("job/output"), b"pages").unwrap();
    fs::write(dir.join(WAITING), br#"{"id":"finished-sweep"}"#).unwrap();

    let owner = lock_owner(&dir).unwrap().unwrap();
    // A child forked during the sweep shares this open file until exec.
    let inherited = owner.try_clone().unwrap();
    assert!(
        DirCheckpoints::checked_owner(&dir, false, owner)
            .unwrap()
            .is_none()
    );
    let mut entries = Output::recover(profile, &store);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries.pop().unwrap().1.unwrap()["id"], "finished-sweep");
    drop(inherited);
}

#[cfg(unix)]
#[test]
fn a_forked_handle_cannot_keep_a_rejected_result_busy() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    fs::create_dir(dir.join("job")).unwrap();
    fs::write(dir.join("job/output"), b"pages").unwrap();
    fs::write(dir.join(WAITING), br#"{"id":"finished-fork"}"#).unwrap();
    let receipt = with_file(dir, identity(dir).unwrap()).unwrap();
    let slot = claim(dir, &receipt).unwrap();
    // Like the descriptor in a child between fork and exec, this is the
    // same open file. A close alone does not release its advisory lock.
    let inherited = slot.owner.as_ref().unwrap().try_clone().unwrap();
    drop(slot);
    assert!(claim(dir, &receipt).is_ok());
    drop(inherited);
}

#[test]
fn interrupted_first_copy_has_one_recoverable_scan_after_two_crashes() {
    use crate::store::{directory::DocumentDirectory, drill::testing};
    use std::{env, process};
    const CHILD: &str = "EVB_TEST_INTERRUPTED_SCAN";
    const ID: &str = "finished-interrupted";
    if let Some(root) = env::var_os(CHILD) {
        let root = PathBuf::from(root);
        let store = Store::open(&root.join("store")).unwrap();
        let point = env::var("EVB_SCAN_EXIT_POINT").unwrap();
        let (dir, entry) = Output::recover(&root, &store).pop().unwrap();
        testing::on(&point, || process::exit(76));
        act(&store, &dir, entry.unwrap(), false, |selection| {
            let Selected::Pdf { file, id } = selection else {
                panic!()
            };
            DocumentDirectory::generated(&store, "cleaned.pdf", Some(id), file)
                .map_err(io::Error::other)
        })
        .unwrap();
        panic!("missed {point}");
    }
    for damaged in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let store = Store::open(&root.join("store")).unwrap();
        let dir = DirCheckpoints::new(&root.join(RESULTS))
            .root
            .join("a".repeat(64));
        let file = dir.join("job/output");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let bytes = crate::whiteboard::build_blank_pdf(1);
        fs::write(&file, &bytes).unwrap();
        let hash = witness::content_of_path(&file, bytes.len() as u64).unwrap();
        let receipt = serde_json::json!({"id": ID, "kind": "scan-convert", "name":"cleaned.pdf",
            "content":hash, "summary":{"outputPages":1}});
        fs::write(dir.join(WAITING), receipt.to_string()).unwrap();
        let crash = |point: &str| {
            let child = process::Command::new(env::current_exe().unwrap())
                .args(["--exact", "jobs::checkpoint::waiting::tests::interrupted_first_copy_has_one_recoverable_scan_after_two_crashes"])
                .env(CHILD, root)
                .env("EVB_SCAN_EXIT_POINT", point)
                .output().unwrap();
            assert_eq!(child.status.code(), Some(76), "{point}: {child:?}");
        };
        crash("commit");
        let old = store.root().join(manifest::DOCUMENTS_DIR).join(ID);
        let first = old.join("r1.pdf");
        assert_eq!(fs::read(&first).unwrap(), bytes);
        assert!(!old.join(manifest::MANIFEST_NAME).exists());
        if damaged {
            fs::write(&first, b"other work").unwrap();
            fs::write(old.join(manifest::MANIFEST_NAME), []).unwrap();
        }
        let before = fs::read(&first).unwrap();
        let stale = Output::recover(root, &store).pop().unwrap().1.unwrap();
        crash("generated-parent");
        assert_eq!(fs::read(&first).unwrap(), before);
        assert!(!manifest::is_in(&old).unwrap());
        assert!(act::<()>(&store, &dir, stale, true, |_| panic!()).is_err());
        let mut results = Output::recover(root, &store);
        assert_eq!(results.len(), 1);
        let (dir, entry) = results.pop().unwrap();
        let made = act(&store, &dir, entry.unwrap(), false, |selection| {
            let Selected::AlreadyAdopted(id) = selection else {
                panic!()
            };
            assert_ne!(id, ID);
            DocumentDirectory::open(&store, &id).map_err(io::Error::other)
        })
        .unwrap()
        .unwrap();
        assert!(made.snapshot().is_dirty());
        assert_eq!(
            fs::read(&made.lease_current().unwrap().path).unwrap(),
            bytes
        );
        assert!(Output::recover(root, &store).is_empty());
        assert_eq!(store.document_ids().unwrap().len(), 2);
    }
}

#[test]
fn a_receipt_renamed_during_refresh_never_reports_a_failed_conversion() {
    use crate::store::drill::testing;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let store = Store::open(&root.join("store")).unwrap();
    let action = serde_json::json!({"kind":"scan-convert","id":"finished-moving"});
    let id = Identity {
        key: "b".repeat(64),
        engine: "engine".into(),
    };
    let holder = Workspace::prepare(root, id, 1, &action).unwrap();
    let Workspace::Checkpoint(_, slot) = &holder else {
        panic!()
    };
    let dir = slot.dir.clone();
    fs::create_dir(dir.join("job")).unwrap();
    fs::write(
        dir.join("job/output"),
        crate::whiteboard::build_blank_pdf(1),
    )
    .unwrap();
    testing::on("scan-read-prepared", move || {
        fs::rename(dir.join(PREPARED), dir.join(WAITING))
    });
    let mut reserved = Default::default();
    let during = Output::list(root, &store, &mut reserved);
    testing::clear();
    assert!(slot.dir.join(WAITING).is_file());
    assert!(during.is_empty(), "{during:?}");
    assert!(Output::list(root, &store, &mut reserved).is_empty());
    assert!(reserved.contains("finished-moving"));
    drop(holder);
    let visible = Output::recover(root, &store);
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].1.as_ref().unwrap()["id"], "finished-moving");
}

#[test]
fn a_refresh_only_offers_the_scan_after_its_owner_gives_it_up() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let store = Store::open(&root.join("store")).unwrap();
    let action = serde_json::json!({"kind":"scan-convert","id":"finished-held","name":"held.pdf"});
    let id = Identity {
        key: "a".repeat(64),
        engine: "engine".into(),
    };
    let holder = Workspace::prepare(root, id, 1, &action).unwrap();
    let Workspace::Checkpoint(_, slot) = &holder else {
        panic!()
    };
    let path = slot.dir.join("job/output");
    fs::create_dir(path.parent().unwrap()).unwrap();
    fs::write(&path, crate::whiteboard::build_blank_pdf(1)).unwrap();
    assert!(Output::recover(root, &store).is_empty());
    slot.finish(&path);
    let mut output = Output {
        path,
        holder: Some(holder),
    };
    output
        .validated(serde_json::json!({"outputPages":1}))
        .unwrap();
    assert!(Output::recover(root, &store).is_empty());
    output.release_waiting();
    let mut results = Output::recover(root, &store);
    assert_eq!(results.len(), 1);
    let (dir, entry) = results.pop().unwrap();
    act::<()>(&store, &dir, entry.unwrap(), true, |_| panic!()).unwrap();
    assert!(Output::recover(root, &store).is_empty());
}

#[test]
fn a_file_blocking_the_results_folder_reports_an_error() {
    for target in [
        PathBuf::from(RESULTS),
        Path::new(RESULTS).join(CHECKPOINTS_DIR),
    ] {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profile");
        let store = Store::open(&root.path().join("store")).unwrap();
        assert!(Output::recover(&profile, &store).is_empty());
        let blocked = profile.join(target);
        fs::create_dir_all(blocked.parent().unwrap()).unwrap();
        fs::write(&blocked, b"blocked").unwrap();
        let mut results = Output::recover(&profile, &store);
        assert_eq!(results.len(), 1);
        assert!(results.pop().unwrap().1.is_err());
    }
}
