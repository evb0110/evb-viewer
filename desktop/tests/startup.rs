//! A diagnostic launch can fail before GPUI or the session log exists.
#![cfg(target_os = "linux")]

#[test]
fn startup_failure_without_a_dialog_helper_reaches_stderr_and_the_log() {
    use std::{fs, process::Command};

    let home = tempfile::tempdir().unwrap();
    let protected = home.path().join("guarded");
    fs::create_dir(&protected).unwrap();
    let log = home.path().join("viewer.jsonl");
    let output = Command::new(env!("CARGO_BIN_EXE_evb-viewer-next"))
        .env_clear()
        .env("HOME", home.path())
        .env("PATH", home.path())
        .env("EVB_NEXT_STORE_DIR", &protected)
        .env("EVB_AUTOMATION_USER_DATA_DIR", &protected)
        .arg("--log")
        .arg(&log)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(fs::read_dir(&protected).unwrap().next().is_none());
    let stderr = String::from_utf8(output.stderr).unwrap();
    let title = "App startup failed";
    let description = "The app could not start. Start it again.";
    assert!(
        stderr.contains(title) && stderr.contains(description),
        "{stderr}"
    );
    let event: serde_json::Value = serde_json::from_slice(&fs::read(log).unwrap()).unwrap();
    assert_eq!(event["event"], "startup-failed");
    assert_eq!(event["title"], title);
    let shown = event["description"].as_str().unwrap();
    assert!(
        shown.contains(description) && !shown.contains("Reload"),
        "{shown}"
    );
}

#[test]
fn a_profile_link_into_a_closed_folder_is_named_to_the_user() {
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
        process::Command,
    };

    let home = tempfile::tempdir().unwrap();
    let closed = home.path().join("closed");
    fs::create_dir_all(closed.join("config")).unwrap();
    let link = home.path().join("linked-config");
    symlink(closed.join("config"), &link).unwrap();
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
    // Root may enter every folder, so nothing would refuse the start.
    let refuses = fs::read_dir(&closed).is_err();
    let output = refuses.then(|| {
        Command::new(env!("CARGO_BIN_EXE_evb-viewer-next"))
            .env_clear()
            .env("HOME", home.path())
            .env("PATH", home.path())
            .env("XDG_CONFIG_HOME", &link)
            .output()
            .unwrap()
    });
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).unwrap();
    let Some(output) = output else { return };
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains(link.to_str().unwrap()), "{stderr}");
}
