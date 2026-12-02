use std::path::PathBuf;
use std::process::Command;

#[test]
fn standard_version_flags_print_binary_name_and_package_version() {
    for flag in ["--version", "-V"] {
        let output = Command::new(env!("CARGO_BIN_EXE_evb-scan-cleanup"))
            .arg(flag)
            .output()
            .unwrap();
        assert!(output.status.success(), "{flag} failed");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("evb-scan-cleanup {}\n", env!("CARGO_PKG_VERSION")),
        );
        assert_eq!(String::from_utf8(output.stderr).unwrap(), "");
    }
}

#[test]
fn manifest_diagnostics_are_opt_in_and_reset_between_runs() {
    let path = std::env::temp_dir().join(format!(
        "evb-scan-cleanup-diagnostics-{}.json",
        std::process::id()
    ));
    std::fs::write(
        &path,
        r#"{"version":3,"operation":"analyze","renderMode":"preview","canvasScope":"page","futureRoot":true,"pages":[]}"#,
    )
    .unwrap();

    let run = |enabled: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_evb-scan-cleanup"));
        command.arg("--manifest").arg(&path);
        if enabled {
            command.env("EVB_SCAN_CLEANUP_PROTOCOL_DIAGNOSTICS", "1");
        } else {
            command.env_remove("EVB_SCAN_CLEANUP_PROTOCOL_DIAGNOSTICS");
        }
        command.output().unwrap()
    };

    let disabled = run(false);
    assert!(!String::from_utf8_lossy(&disabled.stderr).contains("ignored unknown field"));
    let enabled = run(true);
    let enabled_stderr = String::from_utf8_lossy(&enabled.stderr);
    assert_eq!(enabled_stderr.matches("$.futureRoot").count(), 1);
    let enabled_again = run(true);
    assert_eq!(
        String::from_utf8_lossy(&enabled_again.stderr)
            .matches("$.futureRoot")
            .count(),
        1
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn packaged_fold_clip_smoke_passes_on_built_binary() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let script = repo_root.join("scripts/release/assert-packaged-scan-cleanup-fold-clip.mjs");
    let output = Command::new("node")
        .arg(&script)
        .arg(env!("CARGO_BIN_EXE_evb-scan-cleanup"))
        .current_dir(&repo_root)
        .output()
        .expect("node must run the packaged scan-cleanup fold-clip smoke");
    assert!(
        output.status.success(),
        "fold-clip smoke failed (status={:?})\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}
