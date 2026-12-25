//! Real Win32 mechanisms of the update launcher. Windows only (D25): process
//! waits by handle, the installation process scan, the sharing lock probe,
//! Authenticode refusal, on a Cyrillic path with spaces. The test starts and
//! waits for only its own short-lived child process.
#![cfg(windows)]

use std::fs;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use evb_updater::windows::sys::WindowsPlatform;
use evb_updater::windows::{APP_EXECUTABLE, AppExit, Platform};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

struct Installation {
    _root: tempfile::TempDir,
    dir: PathBuf,
    app: PathBuf,
}

/// A copy of this test executable avoids console windows, networking,
/// dependencies on system utilities, and any need to terminate a process.
fn installation() -> Installation {
    let root = tempfile::tempdir().unwrap();
    let dir = root
        .path()
        .join("Тест User")
        .join("Programs")
        .join("EVB Viewer");
    fs::create_dir_all(&dir).unwrap();
    let app = dir.join(APP_EXECUTABLE);
    fs::copy(std::env::current_exe().unwrap(), &app).unwrap();
    Installation {
        _root: root,
        dir,
        app,
    }
}

#[test]
#[ignore = "child fixture"]
fn hold_image_briefly() {
    // Exit immediately when the parent closes stdin, with a bounded safety
    // ceiling so an orphaned fixture can never linger.
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(10));
        std::process::exit(0);
    });
    let mut byte = [0_u8; 1];
    let _ = std::io::stdin().read(&mut byte);
}

fn start(app: &Path) -> Child {
    Command::new(app)
        .args(["--ignored", "--exact", "hold_image_briefly"])
        .stdin(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .unwrap()
}

#[test]
fn running_app_is_waited_for_found_and_locked_until_it_exits() {
    let install = installation();
    let platform = WindowsPlatform;
    let mut child = start(&install.app);

    assert_eq!(
        platform
            .wait_for_app_exit(child.id(), &install.app, Duration::from_millis(200))
            .unwrap(),
        AppExit::StillRunning
    );
    let inside = platform
        .processes_inside(&fs::canonicalize(&install.dir).unwrap())
        .unwrap();
    assert!(
        inside.iter().any(|image| image.ends_with(APP_EXECUTABLE)),
        "{inside:?}"
    );
    assert!(platform.is_locked(&install.app).unwrap());

    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    assert!(matches!(
        platform
            .wait_for_app_exit(child.id(), &install.app, Duration::from_secs(5))
            .unwrap(),
        AppExit::Exited | AppExit::NotRunning
    ));
    assert!(platform.processes_inside(&install.dir).unwrap().is_empty());
    assert!(!platform.is_locked(&install.app).unwrap());
}

#[test]
fn process_id_of_another_program_is_not_waited_for() {
    let install = installation();
    let platform = WindowsPlatform;
    let mut child = start(&install.app);
    let elsewhere = install.dir.join("other").join(APP_EXECUTABLE);
    fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
    fs::write(&elsewhere, b"MZ").unwrap();

    let waited = platform
        .wait_for_app_exit(child.id(), &elsewhere, Duration::from_secs(5))
        .unwrap();

    assert_eq!(waited, AppExit::NotRunning);
    assert!(
        child.try_wait().unwrap().is_none(),
        "the other program is left running"
    );
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
}

/// An installation for all users: the launcher may read it but not write to it.
#[test]
fn lock_is_found_in_a_folder_the_user_cannot_write_to() {
    let install = installation();
    let platform = WindowsPlatform;
    let icacls = |arguments: &[&str]| {
        let status = Command::new("icacls")
            .arg(&install.dir)
            .args(arguments)
            .stdout(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .unwrap();
        assert!(status.success(), "icacls {arguments:?}");
    };
    icacls(&["/deny", "*S-1-1-0:(OI)(CI)(WD,AD,WEA,WA)"]);
    let write = fs::OpenOptions::new().write(true).open(&install.app);
    let idle = platform.is_locked(&install.app);
    let reader = fs::File::open(&install.app).unwrap();
    let held = platform.is_locked(&install.app);
    drop(reader);
    // The temporary folder must be removable again before an assertion ends the test.
    icacls(&["/remove:d", "*S-1-1-0"]);

    assert_eq!(
        write.unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert!(!idle.unwrap());
    assert!(held.unwrap());
}

#[test]
fn unsigned_installer_fails_authenticode() {
    let install = installation();
    let unsigned = install.dir.join("EVB-Viewer-0.1.700-x64-setup.exe");
    fs::write(&unsigned, b"MZ not a signed file").unwrap();

    assert!(
        WindowsPlatform
            .verify_publisher(&unsigned, "Example Publisher")
            .is_err()
    );
}

/// Needs a file with an embedded Authenticode signature, named by the runner:
/// `EVB_TEST_SIGNED_EXE` and its signer common name `EVB_TEST_SIGNED_CN`.
#[test]
#[ignore = "requires EVB_TEST_SIGNED_EXE and EVB_TEST_SIGNED_CN"]
fn authenticode_matches_only_the_exact_signer_common_name() {
    let file = PathBuf::from(std::env::var_os("EVB_TEST_SIGNED_EXE").unwrap());
    let name = std::env::var("EVB_TEST_SIGNED_CN").unwrap();
    let platform = WindowsPlatform;

    platform.verify_publisher(&file, &name).unwrap();
    assert!(
        platform
            .verify_publisher(&file, &format!("{name} "))
            .is_err()
    );
    assert!(
        platform
            .verify_publisher(&file, &name.to_lowercase())
            .is_err()
            || name == name.to_lowercase()
    );
    assert!(platform.verify_publisher(&file, "Someone Else").is_err());
}

/// A process of `app` with `arguments` that ends with its input. The command
/// interpreter takes any arguments and then reads its input.
fn hold(app: &Path, arguments: &[&str]) -> Child {
    let shell = std::env::var_os("ComSpec").unwrap();
    if !app.exists() {
        fs::create_dir_all(app.parent().unwrap()).unwrap();
        fs::copy(shell, app).unwrap();
    }
    Command::new(app)
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .unwrap()
}

fn runs(child: &mut Child) -> bool {
    std::thread::sleep(Duration::from_millis(300));
    child.try_wait().unwrap().is_none()
}

#[test]
fn only_the_proxies_of_this_folder_are_ended_and_only_without_the_app() {
    let root = tempfile::tempdir().unwrap();
    let app = root.path().join("Тест User").join(APP_EXECUTABLE);
    let copy = root.path().join("copy").join(APP_EXECUTABLE);
    let script = format!(
        "{}\\resources\\app.asar\\scripts\\evb-mcp-proxy.mjs",
        app.parent().unwrap().display()
    );
    let platform = WindowsPlatform;
    let mut native = hold(&app, &["--mcp-proxy"]);
    let mut electron = hold(&app, &[&script]);
    let mut other = hold(&copy, &["--mcp-proxy"]);
    assert!(runs(&mut native) && runs(&mut electron) && runs(&mut other));
    assert!(!platform.app_runs(&app).unwrap(), "proxies are not the app");

    // The app itself, and a command line that only looks like a proxy's.
    for arguments in [&[][..], &["--mcp-proxy", "--other"][..]] {
        let mut running = hold(&app, arguments);
        assert!(runs(&mut running));
        assert!(platform.app_runs(&app).unwrap(), "{arguments:?}");
        platform.end_proxies(&app);
        assert!(runs(&mut running), "{arguments:?}");
        assert!(runs(&mut native) && runs(&mut electron), "{arguments:?}");
        drop(running.stdin.take());
        running.wait().unwrap();
    }

    platform.end_proxies(&app);
    assert!(native.try_wait().unwrap().is_some());
    assert!(electron.try_wait().unwrap().is_some());
    assert!(!platform.is_locked(&app).unwrap());
    assert!(
        platform
            .processes_inside(app.parent().unwrap())
            .unwrap()
            .is_empty()
    );
    assert!(runs(&mut other), "another copy keeps its proxy");
    drop(other.stdin.take());
    other.wait().unwrap();
}
