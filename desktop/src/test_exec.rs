//! Test helpers for creating Unix executables without Linux `ETXTBSY` races.
//!
//! In a multi-threaded Rust test binary, opening a new executable for writing
//! in the test process races with concurrent `fork()` calls in other tests:
//! an inherited write descriptor keeps the inode busy (`ETXTBSY`) when
//! `execve` runs even after this thread closes its handle (and `rename` does
//! not help because the descriptor refers to the same inode). Writing or
//! copying the executable inside a short-lived child process guarantees the
//! parent process never holds a write handle to that inode.

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

/// Writes `body` to `path` with mode `0755` via a child process so the test
/// process never opens `path` for writing.
pub(crate) fn write_script(path: &Path, body: &str) {
    write_script_mode(path, body, "0755");
}

/// Writes `body` to `path` with octal `mode` (for example `"0700"` or `"0755"`)
/// via a child process so the test process never opens `path` for writing.
pub(crate) fn write_script_mode(path: &Path, body: &str, mode: &str) {
    let mut child = Command::new("/bin/sh")
        .args([
            "-c",
            "rm -f -- \"$1\" && cat > \"$1\" && chmod -- \"$2\" \"$1\"",
            "sh",
        ])
        .arg(path)
        .arg(mode)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(body.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "failed to write executable {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Copies an existing executable `source` to `destination` without opening
/// `destination` for writing in this process. Tries `hard_link` first when on
/// the same filesystem, falling back to `cp` inside a child process.
pub(crate) fn copy_executable(source: &Path, destination: &Path) {
    let _ = std::fs::remove_file(destination);
    if std::fs::hard_link(source, destination).is_ok() {
        return;
    }
    let output = Command::new("/bin/sh")
        .args([
            "-c",
            "rm -f -- \"$2\" && cp -- \"$1\" \"$2\" && chmod -- 0755 \"$2\"",
            "sh",
        ])
        .arg(source)
        .arg(destination)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "failed to copy executable {} to {}: {}",
        source.display(),
        destination.display(),
        String::from_utf8_lossy(&output.stderr)
    );
}
