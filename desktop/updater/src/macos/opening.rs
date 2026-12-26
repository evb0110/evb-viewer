//! Opens a disk image or another copy of the app once this app has ended. Nobody
//! is left then to hear of a failure, so it is kept for the next start.

use std::fs;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::mcp_proxy::NATIVE_ARG;

/// In the staging directory, if it did not open.
const NOT_OPENED: &str = "not-opened";
/// How long macOS may take to check and open it, in seconds.
const PATIENCE: u32 = 60;

/// Waits for the end of `$1`, opens `$3` with `$2` and leaves in `$4` what went
/// wrong. `open` ends before macOS has done its part, so that is looked for as
/// well, for `$left` seconds. After a failure it opens the app `$6`, if there is one.
const OPEN: &str = r#"rm -f "$4"
while kill -0 "$1"; do sleep 0.1; done
if failed=$("$2" "$3" 2>&1); then
  left=$5
  failed=$missing
  while [ "$left" -gt 0 ]; do
    if opened "$3"; then exit; fi
    left=$((left - 1))
    sleep 1
  done
fi
printf '%s: %s\n' "$3" "$failed" >"$4"
if [ -n "$6" ]; then "$2" "$6"; fi
"#;

const IMAGE_OPENED: &str = r#"missing="macOS did not mount it"
opened() { hdiutil info | grep -qF "${1##*/}"; }
"#;

/// The app has opened when it has removed `$mark`. It has as long for that as it
/// runs, and none once it has ended. It can remove the mark right before that,
/// so whether it runs is seen first. An MCP proxy, which `$proxy` names, is not
/// the app. The list is complete before the search starts, so that the search
/// does not find itself.
const APP_OPENED: &str = r#"missing="macOS did not start it"
proxy=$7
mark=$8
seen=
opened() {
  running=$(ps -axwwo command=)
  if printf '%s\n' "$running" | grep -F "$1/Contents/MacOS/" | grep -qvF -e "$proxy"; then
    seen=1
    left=2
    failed="it ended before it showed a page"
  elif [ -n "$seen" ]; then
    left=0
  fi
  [ ! -e "$mark" ]
}
"#;

#[derive(Clone, Copy)]
pub(super) enum Item<'a> {
    Image(&'a Path),
    /// `otherwise` is the app that opens if this one does not.
    App {
        app: &'a Path,
        otherwise: &'a Path,
        /// What the app removes once it is usable.
        mark: &'a Path,
    },
}

/// Opens `item` once this process has ended.
pub(super) fn open(item: Item, staging: &Path) -> io::Result<()> {
    let opener = Path::new("/usr/bin/open");
    open_after(std::process::id(), opener, item, staging, PATIENCE)
}

/// Why the last item did not open, told once.
pub(super) fn take_failure(staging: &Path) -> Option<String> {
    let path = staging.join(NOT_OPENED);
    let failed = fs::read(&path).ok()?;
    let _ = fs::remove_file(path);
    Some(String::from_utf8_lossy(&failed).trim().to_owned())
}

fn open_after(
    process: u32,
    opener: &Path,
    item: Item,
    staging: &Path,
    patience: u32,
) -> io::Result<()> {
    let none = Path::new("");
    let (opened, path, otherwise, mark) = match item {
        Item::Image(image) => (IMAGE_OPENED, image, none, none),
        Item::App {
            app,
            otherwise,
            mark,
        } => (APP_OPENED, app, otherwise, mark),
    };
    Command::new("/bin/sh")
        .args(["-c", &format!("{opened}{OPEN}"), "sh"])
        .arg(process.to_string())
        .args([opener, path, &staging.join(NOT_OPENED)])
        .arg(patience.to_string())
        .arg(otherwise)
        .arg(NATIVE_ARG)
        .arg(mark)
        .env("PATH", "/usr/bin:/bin")
        // Otherwise `ps` spells out the letters of a path that are not ASCII.
        .env("LC_ALL", "en_US.UTF-8")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    fn executable(path: &Path, script: &str) {
        fs::write(path, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn within<T>(seconds: u64, look: impl Fn() -> Option<T>) -> Option<T> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(seconds) {
            if let Some(found) = look() {
                return Some(found);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        None
    }

    /// What was opened, in this order.
    fn asked(root: &Path) -> Vec<PathBuf> {
        let log = fs::read_to_string(root.join("opener.log")).unwrap_or_default();
        log.lines().map(PathBuf::from).collect()
    }

    /// Opens `item` with a stand-in for `open` once an app has ended, and waits
    /// for what the next start is told.
    fn told(root: &Path, item: Item, opener: &str) -> Option<String> {
        let staging = root.join("staging");
        fs::create_dir_all(&staging).unwrap();
        fs::write(staging.join(NOT_OPENED), "an older failure").unwrap();
        fs::write(mark(root), "").unwrap();
        let path = root.join("opener");
        executable(
            &path,
            &format!("printf '%s\\n' \"$1\" >>\"$0.log\"\n{opener}"),
        );
        let _ = fs::remove_file(root.join("opener.log"));

        let mut app = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        open_after(app.id(), &path, item, &staging, 3).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        assert!(asked(root).is_empty(), "it opens while the app still runs");
        app.kill().unwrap();
        app.wait().unwrap();

        let failed = within(20, || take_failure(&staging));
        assert!(take_failure(&staging).is_none(), "it is told once");
        assert!(!asked(root).is_empty());
        failed
    }

    fn root() -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().canonicalize().unwrap();
        (root, path)
    }

    fn mark(root: &Path) -> PathBuf {
        root.join("staging/not-started")
    }

    fn image_in(root: &Path) -> PathBuf {
        // The list of open images is that of the whole computer.
        let name = root.file_name().unwrap().to_string_lossy();
        root.join(format!("EVB-Viewer-{}.dmg", name.trim_start_matches('.')))
    }

    #[test]
    fn an_image_that_does_not_open_is_told_at_the_next_start() {
        let (_root, root) = root();
        let image = image_in(&root);
        fs::write(&image, "not an image").unwrap();
        let item = Item::Image(&image);
        let failed = told(&root, item, "echo 'no application knows it' >&2; exit 1").unwrap();
        assert!(failed.contains("no application knows it"), "{failed}");
        assert!(failed.contains(&*image.to_string_lossy()), "{failed}");
        // `open` is content once it has passed the image on.
        let failed = told(&root, item, "exit 0").unwrap();
        assert!(failed.contains("did not mount"), "{failed}");
        assert!(image.exists());
    }

    #[test]
    fn an_image_that_opens_leaves_nothing_to_tell() {
        let (_root, root) = root();
        let content = root.join("content");
        fs::create_dir(&content).unwrap();
        fs::write(content.join("app"), "app").unwrap();
        let image = image_in(&root);
        let made = Command::new("/usr/bin/hdiutil")
            .args(["create", "-quiet", "-format", "UDZO", "-volname", "Fixture"])
            .arg("-srcfolder")
            .args([&content, &image])
            .status();
        assert!(made.unwrap().success());
        let mount = root.join("mount");
        fs::create_dir(&mount).unwrap();
        let opener = format!(
            "exec /usr/bin/hdiutil attach -quiet -nobrowse -mountpoint '{}' \"$1\"",
            mount.display()
        );
        let failed = told(&root, Item::Image(&image), &opener);
        let _ = Command::new("/usr/bin/hdiutil")
            .args(["detach", "-quiet", "-force"])
            .arg(&mount)
            .status();
        assert_eq!(failed, None);
    }

    /// Two copies of an app that does what `script` says.
    fn copies(root: &Path, script: &str) -> [PathBuf; 2] {
        ["home/Bücher/Viewer.app", "Shared/Viewer.app"].map(|name| {
            let app = root.join(name);
            let bin = app.join("Contents/MacOS");
            fs::create_dir_all(&bin).unwrap();
            executable(&bin.join("viewer"), script);
            app
        })
    }

    const START: &str = "\"$1/Contents/MacOS/viewer\" </dev/null >/dev/null 2>&1 &";

    #[test]
    fn the_app_that_asked_opens_again_if_the_other_copy_does_not() {
        let (_root, root) = root();
        let script = "if [ $# -gt 0 ]; then sleep 60; else sleep 2; fi";
        let [own, shared] = copies(&root, script);
        let mark = mark(&root);
        let item = Item::App {
            app: &own,
            otherwise: &shared,
            mark: &mark,
        };
        // Another program holds a proxy of the copy, which is not the app.
        let mut proxy = Command::new(own.join("Contents/MacOS/viewer"))
            .arg(NATIVE_ARG)
            .spawn()
            .unwrap();
        for (opener, reason) in [
            ("echo 'it is damaged' >&2; exit 1", "it is damaged"),
            ("exit 0", "did not start"),
            (START, "ended before it showed a page"),
        ] {
            let failed = told(&root, item, opener).unwrap();
            assert!(failed.contains(reason), "{failed}");
            assert!(failed.contains(&*own.to_string_lossy()), "{failed}");
            assert!(mark.exists());
            within(10, || (asked(&root).len() == 2).then_some(()));
            assert_eq!(asked(&root), [own.clone(), shared.clone()]);
        }
        proxy.kill().unwrap();
        proxy.wait().unwrap();
    }

    #[test]
    fn a_copy_that_becomes_usable_leaves_nothing_to_tell_and_opens_nothing_else() {
        let (_root, root) = root();
        let mark = mark(&root);
        // It takes longer than macOS may take to start it.
        let script = format!("sleep 5; rm -f '{}'; sleep 1", mark.display());
        let [own, shared] = copies(&root, &script);
        let item = Item::App {
            app: &own,
            otherwise: &shared,
            mark: &mark,
        };
        assert_eq!(told(&root, item, START), None);
        assert_eq!(asked(&root), [own]);
    }
}
