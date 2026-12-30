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
/// How long an app that runs may take until it is usable, in seconds.
const LIMIT: u32 = 10 * 60;

/// Waits for the end of `$1`, opens `$3` with `$2` and leaves in `$4` what went
/// wrong. `open` ends before macOS has done its part, so that is looked for as
/// well, for `$left` seconds. After a failure it opens the app `$6`, if there is one.
/// Both the wait for `$1` and each invocation of `$2` are bounded by `$5` seconds.
const OPEN: &str = r#"rm -f "$4"
opener=$2
record=$4
patience=$5
bounded() {
  budget=$1; shift
  "$@" <&3 &
  pid=$!
  (
    sleeper=
    trap '[ -n "$sleeper" ] && kill "$sleeper" 2>/dev/null; exit 0' TERM
    sleep "$budget" </dev/null >/dev/null 2>&1 &
    sleeper=$!
    wait "$sleeper" 2>/dev/null
    trap - TERM
    kill "$pid" 2>/dev/null
    sleep 0.2
    kill -9 "$pid" 2>/dev/null
  ) </dev/null >/dev/null 2>&1 &
  watcher=$!
  wait "$pid"
  status=$?
  kill "$watcher" 2>/dev/null
  wait "$watcher" 2>/dev/null
  return "$status"
}
run_open() {
  out="$record.out"
  rm -f "$out"
  # A full or locked disk loses only what the opener says, never the start itself.
  (: >"$out") 2>/dev/null || out=/dev/null
  bounded "$patience" "$opener" "$1" 3</dev/null >"$out" 2>&1
  status=$?
  said=$(cat "$out" 2>/dev/null)
  rm -f "$record.out"
  # Only the watcher ends the opener by a signal.
  if [ "$status" -gt 128 ]; then
    # The request may already have reached LaunchServices. Observe the
    # app or image just as for an acknowledged request.
    failed="macOS did not answer in time"
    return 0
  fi
  if [ "$status" -eq 0 ]; then return 0; fi
  if [ -n "$said" ]; then failed=$said; fi
  return 1
}
wait_left=$((patience * 10))
while kill -0 "$1" 2>/dev/null; do
  if [ "$wait_left" -le 0 ]; then
    printf '%s: %s\n' "$3" "the running app did not exit in time" >"$record"
    exit 1
  fi
  wait_left=$((wait_left - 1))
  sleep 0.1
done
failed=$missing
if [ -n "${11}" ] && [ "$(bounded "$patience" /usr/bin/plutil -extract CFBundleShortVersionString raw -o - "$3/Contents/Info.plist" 3</dev/null)" != "${11}" ]; then
  failed="the installed version changed"
elif run_open "$3"; then
  deadline=$((SECONDS + patience))
  left=$patience
  while [ "$left" -gt 0 ]; do
    if opened "$3"; then exit; fi
    if [ "$image_probe" = yes ] && [ "$SECONDS" -ge "$deadline" ]; then break; fi
    left=$((left - 1))
    sleep 1
  done
fi
printf '%s: %s\n' "$3" "$failed" >"$record"
if [ -n "$6" ]; then run_open "$6"; fi
"#;

const IMAGE_OPENED: &str = r#"missing="macOS did not mount it"
image_probe=yes
probe() {
  remaining=$((deadline - SECONDS))
  cap=$(((patience + 1) / 2))
  [ "$remaining" -le "$cap" ] || remaining=$cap
  [ "$remaining" -gt 0 ] || return 124
  bounded "$remaining" "$@" 3<&0
}
query() {
  printf '%s' "$plist" | probe /usr/bin/xmllint --nonet --xpath "$1" -
}
opened() {
  [ "$SECONDS" -lt "$deadline" ] || return 1
  failed="Could not confirm that macOS opened the image"
  plist=$(probe hdiutil info -plist </dev/null) || return 1
  images='/plist/dict/key[.="images"]/following-sibling::*[1][self::array]'
  mounted="$images/dict[key[.='system-entities']/following-sibling::*[1]/dict/key[.='mount-point']/following-sibling::*[1][self::string and string-length(.)>0]]"
  paths="$mounted/key[.='image-path']/following-sibling::*[1][self::string]"
  count=$(query "concat(name($images), count($paths), count($mounted) = count($paths))") || return 1
  case "$count" in array*true) count=${count#array}; count=${count%true} ;; *) return 1 ;; esac
  index=1
  while [ "$index" -le "$count" ]; do
    path=$(query "string(($paths)[$index])") || return 1
    probe /bin/test "$path" -ef "$1"
    case $? in 0) return 0 ;; 1) ;; *) return 1 ;; esac
    index=$((index + 1))
  done
  failed=$missing
  return 1
}
"#;

/// The app has opened when it has removed `$mark`. While its main program `$main`
/// runs, nothing else is opened, and `$limit` ends the wait. Once that program has
/// ended, there is nothing to wait for. It can remove the mark right before that,
/// so whether it runs is seen first. Only the programs of this user count, and
/// neither the other programs in the app, which can outlive it, nor an MCP proxy,
/// which `$proxy` names.
const APP_OPENED: &str = r#"missing="macOS did not start it"
proxy=$7
mark=$8
main=$9
limit=${10}
seen=
runs() {
  ps -xwwo command= | {
    while IFS= read -r line; do
      case $line in
        *"$proxy"*) ;;
        "$main" | "$main "*) exit 0 ;;
      esac
    done
    exit 1
  }
}
opened() {
  if runs; then
    seen=1
    left=2
    failed="it ended before it showed a page"
    limit=$((limit - 1))
    if [ "$limit" -le 0 ]; then exit; fi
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
        version: &'a str,
        /// Its main program.
        main: &'a Path,
        otherwise: &'a Path,
        /// What the app removes once it is usable.
        mark: &'a Path,
    },
}

/// Opens `item` once this process has ended.
pub(super) fn open(item: Item, staging: &Path) -> io::Result<()> {
    let opener = Path::new("/usr/bin/open");
    open_after(std::process::id(), opener, item, staging, [PATIENCE, LIMIT]).map(drop)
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
    [patience, limit]: [u32; 2],
) -> io::Result<std::process::Child> {
    let none = Path::new("");
    let (opened, path, otherwise, mark, main, version) = match item {
        Item::Image(image) => (IMAGE_OPENED, image, none, none, none, ""),
        Item::App {
            app,
            main,
            otherwise,
            mark,
            version,
        } => (APP_OPENED, app, otherwise, mark, main, version),
    };
    Command::new("/bin/sh")
        .args(["-c", &format!("{opened}{OPEN}"), "sh"])
        .arg(process.to_string())
        .args([opener, path, &staging.join(NOT_OPENED)])
        .arg(patience.to_string())
        .arg(otherwise)
        .arg(NATIVE_ARG)
        .args([mark, main])
        .arg(limit.to_string())
        .arg(version)
        .env("PATH", "/usr/bin:/bin")
        // Otherwise `ps` spells out the letters of a path that are not ASCII.
        .env("LC_ALL", "en_US.UTF-8")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    fn executable(path: &Path, script: &str) {
        fs::write(path, format!("#!/bin/bash\n{script}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn within<T>(seconds: u64, mut look: impl FnMut() -> Option<T>) -> Option<T> {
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
    fn told(root: &Path, item: Item, opener: &str, patience: u32) -> Option<String> {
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
        let mut observer = open_after(app.id(), &path, item, &staging, [patience, 12]).unwrap();
        within(10, || (!staging.join(NOT_OPENED).exists()).then_some(()))
            .expect("the observer did not start");
        assert!(asked(root).is_empty(), "it opens while the app still runs");
        app.kill().unwrap();
        app.wait().unwrap();

        // Silence counts only once the observer has finished. In particular,
        // a real image attachment may outlast a stand-in's whole deadline.
        within(3 * u64::from(patience) + 20, || {
            observer.try_wait().unwrap()
        })
        .expect("the observer did not finish");
        let failed = take_failure(&staging);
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

    fn probe(root: &Path, script: &str) -> Option<String> {
        observe(root, script, root, "2")
    }

    fn observe(root: &Path, script: &str, folder: &Path, seconds: &str) -> Option<String> {
        let image = root.join("update.dmg");
        fs::write(&image, "").unwrap();
        executable(&root.join("hdiutil"), script);
        executable(&root.join("opener"), "echo open >> opens");
        let mut observer = Command::new("/bin/sh")
            .args([
                "-c",
                &format!("{IMAGE_OPENED}{OPEN}\nexit 1"),
                "sh",
                "999999",
                "./opener",
            ])
            .arg(image)
            .arg(folder.join(NOT_OPENED))
            .args([seconds, ""])
            .current_dir(root)
            .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
            .spawn()
            .unwrap();
        let status =
            within(10, || observer.try_wait().unwrap()).expect("probe exceeded its deadline");
        let failure = take_failure(folder);
        assert!(take_failure(folder).is_none());
        assert_eq!(status.success(), failure.is_none());
        failure
    }

    fn image_list(prefix: &str, mounted: bool, others: usize) -> String {
        let volume = if mounted {
            "<key>mount-point</key><string>/Volumes/Test</string>"
        } else {
            ""
        };
        let other = "<dict><key>image-path</key><string>/other.dmg</string><key>system-entities</key><array><dict><key>mount-point</key><string>/Volumes/Other</string></dict></array></dict>".repeat(others);
        format!(
            r#"echo "<plist version='1.0'><dict><key>images</key><array>{other}<dict><key>image-path</key><string>$PWD/{prefix}update.dmg</string><key>system-entities</key><array><dict>{volume}</dict></array></dict></array></dict></plist>""#
        )
    }

    #[test]
    fn a_stalled_observation_supersedes_an_earlier_negative() {
        let (_dir, root) = root();
        let script = format!(
            "if [ -e tried ]; then touch stalled; exec sleep 20; fi\ntouch tried\n{}",
            image_list("", false, 0)
        );
        let failure = observe(&root, &script, &root, "4").unwrap();
        assert!(root.join("stalled").exists());
        assert!(failure.contains("Could not confirm"), "{failure}");
    }

    #[test]
    fn a_delayed_image_list_can_still_confirm_the_mount() {
        let (_dir, root) = root();
        let script = format!(
            "if [ ! -e tried ]; then touch tried; exec sleep 20; fi\n{}",
            image_list("", true, 0)
        );
        assert!(observe(&root, &script, &root, "6").is_none());
        assert_eq!(fs::read_to_string(root.join("opens")).unwrap(), "open\n");
    }

    #[test]
    fn an_unwritable_record_folder_does_not_prevent_mount_detection() {
        let (_dir, root) = root();
        let folder = root.join("locked");
        fs::create_dir(&folder).unwrap();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o500)).unwrap();
        let result = observe(&root, &image_list("", true, 0), &folder, "3");
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn an_attached_device_without_a_volume_is_not_mounted() {
        let (_dir, root) = root();
        assert!(
            probe(&root, &image_list("", false, 1))
                .unwrap()
                .contains("did not mount")
        );
    }

    #[test]
    fn an_incomplete_scan_of_many_images_is_not_a_negative_observation() {
        let (_dir, root) = root();
        let failure = probe(&root, &image_list("", true, 2000)).unwrap();
        assert!(failure.contains("Could not confirm"), "{failure}");
    }

    #[test]
    fn only_the_staged_image_counts_as_mounted() {
        let (_dir, root) = root();
        fs::create_dir(root.join("other")).unwrap();
        fs::write(root.join("other/update.dmg"), "").unwrap();
        for prefix in ["other/", ""] {
            let script = image_list(prefix, true, 0);
            assert_eq!(probe(&root, &script).is_none(), prefix.is_empty());
        }
    }

    #[test]
    fn a_stalled_image_probe_is_reaped_and_reported_once() {
        let (_dir, root) = root();
        let failure = probe(&root, "echo $$ > pid; trap '' TERM; exec /bin/sleep 20").unwrap();
        assert!(failure.contains("Could not confirm"));
        let pid = fs::read_to_string(root.join("pid")).unwrap();
        assert!(
            !Command::new("/bin/kill")
                .args(["-0", pid.trim()])
                .status()
                .unwrap()
                .success()
        );
    }

    #[test]
    fn an_image_that_does_not_open_is_told_at_the_next_start() {
        let (_root, root) = root();
        let image = image_in(&root);
        fs::write(&image, "not an image").unwrap();
        let item = Item::Image(&image);
        let failed = told(&root, item, "echo 'no application knows it' >&2; exit 1", 3).unwrap();
        assert!(failed.contains("no application knows it"), "{failed}");
        assert!(failed.contains(&*image.to_string_lossy()), "{failed}");
        // `open` is content once it has passed the image on. Whether macOS lists
        // its images in time decides only the reason that is told.
        let failed = told(&root, item, "exit 0", 3).unwrap();
        assert!(failed.contains(&*image.to_string_lossy()), "{failed}");
        assert!(image.exists());
    }

    #[test]
    fn a_folder_that_takes_no_files_never_stops_the_opening() {
        let (_root, root) = root();
        let staging = root.join("staging");
        fs::create_dir(&staging).unwrap();
        let path = root.join("opener");
        for opener in ["exit 0", "exit 1", "exec /bin/sleep 60"] {
            executable(
                &path,
                &format!("printf '%s\\n' \"$1\" >>\"$0.log\"\n{opener}"),
            );
            let _ = fs::remove_file(root.join("opener.log"));
            let mark = mark(&root);
            let item = Item::App {
                app: Path::new("/new/Viewer.app"),
                version: "",
                main: Path::new("/new/Viewer.app/Contents/MacOS/viewer"),
                otherwise: Path::new("/old/Viewer.app"),
                mark: &mark,
            };
            fs::write(&mark, "").unwrap();
            fs::set_permissions(&staging, fs::Permissions::from_mode(0o500)).unwrap();
            let mut app = Command::new("/usr/bin/true").spawn().unwrap();
            app.wait().unwrap();
            let mut observer = open_after(app.id(), &path, item, &staging, [2, 4]).unwrap();
            let ended = within(20, || observer.try_wait().unwrap());
            fs::set_permissions(&staging, fs::Permissions::from_mode(0o700)).unwrap();
            assert!(ended.is_some(), "the observer hangs: {opener}");
            assert_eq!(
                asked(&root),
                ["/new/Viewer.app", "/old/Viewer.app"].map(PathBuf::from),
                "{opener}"
            );
        }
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
        let failed = told(&root, Item::Image(&image), &opener, PATIENCE);
        let mounted = fs::read(mount.join("app"));
        let _ = Command::new("/usr/bin/hdiutil")
            .args(["detach", "-quiet", "-force"])
            .arg(&mount)
            .status();
        assert_eq!(failed, None);
        assert_eq!(mounted.unwrap(), b"app");
    }

    /// The app of the user and the one that opens it. A stand-in for `open` can
    /// `run` for so many seconds under the name of a program in the app.
    struct Copies {
        own: PathBuf,
        main: PathBuf,
        shared: PathBuf,
        mark: PathBuf,
    }

    const RUN: &str = r#"run() { (exec -a "$1" /bin/sleep "$2") </dev/null >/dev/null 2>&1 & }
main=$1/Contents/MacOS/viewer
"#;

    impl Copies {
        fn new(root: &Path) -> Self {
            let own = root.join("home/Bücher/Viewer.app");
            Self {
                main: own.join("Contents/MacOS/viewer"),
                own,
                shared: root.join("Shared/Viewer.app"),
                mark: mark(root),
            }
        }

        fn item(&self) -> Item<'_> {
            Item::App {
                app: &self.own,
                version: "",
                main: &self.main,
                otherwise: &self.shared,
                mark: &self.mark,
            }
        }
    }

    #[test]
    fn an_unreadable_version_reopens_only_the_requesting_app() {
        let (_root, root) = root();
        let copies = Copies::new(&root);
        let mut item = copies.item();
        if let Item::App { version, .. } = &mut item {
            *version = "0.2.1";
        }
        let failure = told(&root, item, "exit 0", 2).unwrap();
        assert!(failure.contains("version changed"));
        assert_eq!(asked(&root), [copies.shared]);
    }

    #[test]
    fn the_app_that_asked_opens_again_if_the_other_copy_does_not() {
        let (_root, root) = root();
        let copies = Copies::new(&root);
        // Another program holds a proxy of the copy, which is not the app.
        let mut proxy = Command::new("/bin/bash")
            .args(["-c", "exec -a \"$0\" /bin/bash -c 'sleep 60; :' \"$1\""])
            .args([copies.main.as_os_str(), NATIVE_ARG.as_ref()])
            // Its `sleep` outlives it, and would hold the output of the test program open.
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let ends = format!("{RUN}run \"$main\" 2");
        let leaves_its_engine = format!("{ends}; run \"$1/Contents/MacOS/engine\" 40");
        for (opener, reason) in [
            ("echo 'it is damaged' >&2; exit 1", "it is damaged"),
            ("exit 0", "did not start"),
            (&*ends, "ended before it showed a page"),
            (&*leaves_its_engine, "ended before it showed a page"),
        ] {
            let failed = told(&root, copies.item(), opener, 3).unwrap();
            assert!(failed.contains(reason), "{failed}");
            assert!(failed.contains(&*copies.own.to_string_lossy()), "{failed}");
            assert!(copies.mark.exists());
            assert_eq!(asked(&root), [copies.own.clone(), copies.shared.clone()]);
        }
        proxy.kill().unwrap();
        proxy.wait().unwrap();
    }

    /// Both take longer than macOS may take to start it.
    #[test]
    fn a_copy_that_runs_leaves_nothing_to_tell_and_opens_nothing_else() {
        let (_root, root) = root();
        let copies = Copies::new(&root);
        let usable = format!(
            "{RUN}(sleep 5; rm '{}') & run \"$main\" 6",
            copies.mark.display()
        );
        // The wait for this one ends first.
        let slow = format!("{RUN}run \"$main\" 60");
        for (opener, waits) in [(usable, false), (slow, true)] {
            assert_eq!(told(&root, copies.item(), &opener, 3), None);
            assert_eq!(asked(&root), std::slice::from_ref(&copies.own));
            assert_eq!(copies.mark.exists(), waits);
        }
    }

    #[test]
    fn an_app_that_does_not_exit_stops_waiting_and_tells_the_next_start() {
        let (_root, root) = root();
        let copies = Copies::new(&root);
        let staging = root.join("staging");
        fs::create_dir_all(&staging).unwrap();
        fs::write(&copies.mark, "").unwrap();
        let opener = root.join("opener");
        executable(&opener, "printf '%s\\n' \"$1\" >>\"$0.log\"\nexit 0");

        let mut app = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        let mut observer = open_after(app.id(), &opener, copies.item(), &staging, [1, 12]).unwrap();
        within(10, || observer.try_wait().unwrap()).expect("the observer did not finish");
        let failed = take_failure(&staging).unwrap();
        app.kill().unwrap();
        app.wait().unwrap();

        assert!(failed.contains("did not exit in time"), "{failed}");
        assert!(failed.contains(&*copies.own.to_string_lossy()), "{failed}");
        assert!(asked(&root).is_empty());
    }

    #[test]
    fn a_hanging_opener_can_have_started_a_usable_copy() {
        let (_root, root) = root();
        let copies = Copies::new(&root);
        let opener = format!("rm '{}'\nexec /bin/sleep 60", copies.mark.display());
        assert_eq!(told(&root, copies.item(), &opener, 3), None);
        assert!(!copies.mark.exists());
        assert_eq!(asked(&root), [copies.own]);
    }

    #[test]
    fn a_hanging_opener_must_not_open_a_second_copy_while_the_first_runs() {
        let (_root, root) = root();
        let copies = Copies::new(&root);
        let opener = format!("{RUN}run \"$main\" 20\nexec /bin/sleep 60");
        assert_eq!(told(&root, copies.item(), &opener, 3), None);
        assert!(copies.mark.exists());
        assert_eq!(asked(&root), [copies.own]);
    }

    #[test]
    fn a_hanging_opener_is_stopped_and_still_opens_the_other_copy() {
        let (_root, root) = root();
        let copies = Copies::new(&root);
        let staging = root.join("staging");
        fs::create_dir_all(&staging).unwrap();
        fs::write(&copies.mark, "").unwrap();
        let opener = root.join("opener");
        let fallback_pid = root.join("fallback.pid");
        executable(
            &opener,
            &format!(
                "printf '%s\\n' \"$1\" >>\"$0.log\"\n\
                 if [ \"$1\" = '{}' ]; then printf '%s\\n' \"$$\" >'{}'; fi\n\
                 trap '' TERM\n\
                 exec /bin/sleep 60",
                copies.shared.display(),
                fallback_pid.display(),
            ),
        );

        let mut app = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        let mut observer = open_after(app.id(), &opener, copies.item(), &staging, [1, 12]).unwrap();
        app.kill().unwrap();
        app.wait().unwrap();

        within(10, || observer.try_wait().unwrap()).expect("the observer did not finish");
        let failed = take_failure(&staging).unwrap();
        assert!(failed.contains("did not answer in time"), "{failed}");
        assert!(failed.contains(&*copies.own.to_string_lossy()), "{failed}");
        assert_eq!(asked(&root), [copies.own.clone(), copies.shared.clone()]);
        let pid = within(10, || {
            fs::read_to_string(&fallback_pid)
                .ok()
                .filter(|pid| pid.ends_with('\n'))
        })
        .unwrap()
        .trim()
        .to_owned();
        within(10, || {
            Command::new("/bin/kill")
                .args(["-0", &pid])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .ok()
                .filter(|status| !status.success())
        })
        .expect("the hanging fallback opener was stopped");
    }
}
