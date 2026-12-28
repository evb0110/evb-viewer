use super::*;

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
