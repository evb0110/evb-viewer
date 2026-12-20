//! On macOS 11+, Electron's ShipIt re-execs its original path *after* the
//! swap to ask the new bundle to launch itself (Squirrel.Mac fffea30e,
//! ShipIt-main.m). This executable implements only that last request.

#[cfg(any(target_os = "macos", all(test, unix)))]
fn launch_target(
    executable: &std::path::Path,
    mut args: impl Iterator<Item = std::ffi::OsString>,
) -> Option<std::path::PathBuf> {
    if args.next()? != "___launch___" {
        return None;
    }
    let target = std::path::PathBuf::from(args.next()?);
    if args.next().is_some() || !target.is_absolute() {
        return None;
    }
    let bundle = target.canonicalize().ok()?;
    let launcher = bundle.join("Contents/Frameworks/Squirrel.framework/Versions/A/Squirrel");
    (bundle.extension()? == "app" && executable.canonicalize().ok()? == launcher).then_some(bundle)
}

fn main() -> std::process::ExitCode {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::process::CommandExt;
        if let Ok(executable) = std::env::current_exe()
            && let Some(bundle) = launch_target(&executable, std::env::args_os().skip(1))
        {
            // ShipIt redirects stderr to its own per-user log. No document
            // paths, update parameters or arbitrary arguments travel with us.
            eprintln!("EVB Viewer ShipIt ___launch___");
            let error = std::process::Command::new("/usr/bin/open")
                .arg(bundle)
                .exec();
            eprintln!("Could not start LaunchServices: {error}");
            return std::process::ExitCode::FAILURE;
        }
    }
    std::process::ExitCode::from(2)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn accepts_only_the_enclosing_application_after_the_swap() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("EVB Viewer.app");
        let other = dir.path().join("Other.app");
        let alias = dir.path().join("alias.app");
        let version = app.join("Contents/Frameworks/Squirrel.framework/Versions/A");
        fs::create_dir_all(version.join("Resources")).unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(version.join("Squirrel"), b"fixture").unwrap();
        symlink("../Squirrel", version.join("Resources/ShipIt")).unwrap();
        symlink(&app, &alias).unwrap();
        let request = |args: &[&std::ffi::OsStr]| {
            launch_target(
                &version.join("Resources/ShipIt"),
                args.iter().map(|s| s.to_os_string()),
            )
        };
        let launch = "___launch___".as_ref();
        for name in [&app, &alias] {
            assert_eq!(
                request(&[launch, name.as_os_str()]),
                Some(app.canonicalize().unwrap())
            );
        }
        for args in [
            &[][..],
            &[launch],
            &[launch, app.as_os_str(), "extra".as_ref()],
            &["com.evb.viewer.ShipIt".as_ref(), app.as_os_str()],
            &[launch, other.as_os_str()],
            &[launch, "EVB Viewer.app".as_ref()],
            &[launch, dir.path().join("missing.app").as_os_str()],
        ] {
            assert_eq!(request(args), None);
        }
    }
}
