//! Runs EVB Viewer's setup from EVB Viewer Next, and Next's uninstaller from
//! EVB Viewer. Both products come from the same per-user NSIS setup, which
//! records its folder under a fixed key.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use super::shipped;
use super::sys::{WindowsPlatform, is_running};
use super::{
    AuthenticodeVerifier, InstallerExit, LAUNCHER_EXECUTABLE, Platform, Scope, Timeouts, rights,
    setup_problem,
};
use crate::successor::{NEXT_CACHES, Native, NextApp, Open, Place};
use crate::{
    Blocked, Identity, Problem, PublisherPolicy, PublisherVerifier, ReleaseTag, VerifiedStage,
};

/// `None` only if there is no such value.
pub(super) fn registry_value(root: HKEY, key: &str, value: &str) -> io::Result<Option<String>> {
    let wide = |text: &str| -> Vec<u16> { OsStr::new(text).encode_wide().chain([0]).collect() };
    let (key, value) = (wide(key), wide(value));
    let mut buffer = vec![0u16; 4096];
    let mut bytes = (buffer.len() * size_of::<u16>()) as u32;
    // SAFETY: NUL-terminated names and a writable buffer of the stated size.
    let status = unsafe {
        RegGetValueW(
            root,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    match status {
        ERROR_SUCCESS => {}
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => return Ok(None),
        error => return Err(io::Error::from_raw_os_error(error as i32)),
    }
    // The size counts the terminating NUL.
    let length = (bytes as usize / size_of::<u16>()).saturating_sub(1);
    String::from_utf16(&buffer[..length])
        .map(Some)
        .map_err(io::Error::other)
}

fn registry_text(root: HKEY, key: &str, value: &str) -> Option<String> {
    let text = registry_value(root, key, value).ok()??;
    (!text.is_empty()).then_some(text)
}

const STABLE_KEY: &str = Identity::Stable.windows_setup_key();
const NEXT_KEY: &str = Identity::Next.windows_setup_key();

/// The EVB Viewer that the setup recorded in `root`, if it is still there.
fn installed(root: HKEY) -> io::Result<Option<PathBuf>> {
    let dir = registry_value(root, &format!(r"Software\{STABLE_KEY}"), "InstallLocation")?;
    Ok(dir
        .map(|dir| PathBuf::from(dir).join(Identity::Stable.windows_executable()))
        .filter(|app| app.is_absolute() && app.is_file()))
}

/// The EVB Viewer that the setup is to replace. This user's own comes first,
/// and a first installation is for this user too.
fn scope() -> Result<Scope, Blocked> {
    let there = |root| {
        installed(root).map(|app| app.is_some()).map_err(|error| {
            Blocked::new(
                Problem::ByHand,
                format!("reading where EVB Viewer is installed: {error}"),
            )
        })
    };
    Ok(
        if !there(HKEY_CURRENT_USER)? && there(HKEY_LOCAL_MACHINE)? {
            Scope::AllUsers
        } else {
            Scope::ThisUser
        },
    )
}

/// The setup records the version after it has replaced the files.
fn version(root: HKEY, key: &str) -> Option<ReleaseTag> {
    let key = format!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{key}");
    ReleaseTag::parse_version(&registry_text(root, &key, "DisplayVersion")?)
}

pub(crate) struct Successor {
    staging: PathBuf,
}

impl Successor {
    pub(crate) fn for_this_user() -> Result<Self, String> {
        let local = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or("missing local application data directory")?;
        Ok(Self {
            staging: local.join(NEXT_CACHES[1]),
        })
    }
}

impl PublisherVerifier for Successor {
    fn verify(
        &self,
        artifact: &Path,
        scratch: &Path,
        policy: &PublisherPolicy,
    ) -> Result<String, String> {
        AuthenticodeVerifier {
            platform: &WindowsPlatform,
        }
        .verify(artifact, scratch, policy)
    }
}

impl Place for Successor {
    fn staging(&self) -> &Path {
        &self.staging
    }

    fn native(&self) -> Option<Native> {
        [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
            .into_iter()
            .filter_map(|root| {
                Some(Native {
                    app: installed(root).ok()??,
                    version: version(root, STABLE_KEY),
                })
            })
            // The Electron app has the same name but no launcher.
            .find(|native| native.app.with_file_name(LAUNCHER_EXECUTABLE).is_file())
    }

    /// The setup finds a running app by this name too, in any folder.
    fn occupied(&self) -> Result<bool, String> {
        is_running(Identity::Stable.windows_executable()).map_err(|error| error.to_string())
    }

    /// The setup replaces an EVB Viewer for all users where it is.
    fn obstacle(&self) -> Option<Blocked> {
        match scope() {
            Ok(Scope::ThisUser) => None,
            Ok(Scope::AllUsers) => rights::refused(),
            Err(blocked) => Some(blocked),
        }
    }

    /// The setup deletes the previous version itself, so nothing is kept here,
    /// the same as in an update of EVB Viewer.
    fn install(
        &self,
        stage: VerifiedStage,
        _: Option<&str>,
        policy: &PublisherPolicy,
        proceed: &dyn Fn() -> bool,
    ) -> Result<Open, Blocked> {
        let scope = scope()?;
        if !proceed() {
            return Err("the move was cancelled".into());
        }
        // Without a folder the setup takes the one EVB Viewer already has, or
        // its default.
        let arguments = [
            "--updated".to_owned(),
            scope.argument().to_owned(),
            "/S".to_owned(),
            String::new(),
        ];
        let exit = WindowsPlatform
            .run_installer(
                stage.artifact_path(),
                &arguments,
                &self.staging,
                Timeouts::default(),
            )
            .map_err(|error| format!("starting the setup: {error}"))?;
        let problem = match exit {
            InstallerExit::Code(0) | InstallerExit::UntrackedCode(0) => None,
            InstallerExit::Code(code)
            | InstallerExit::UntrackedCode(code)
            | InstallerExit::TreeUnconfirmed(code) => Some(setup_problem(code)),
            InstallerExit::TimedOut => Some(Problem::Busy),
        };
        if let Some(problem) = problem {
            return Err(Blocked::new(
                problem,
                format!("the setup ended with {exit:?}"),
            ));
        }
        let app = self
            .native()
            .filter(|native| native.version.as_ref().is_some_and(|v| v >= stage.tag()))
            .ok_or_else(|| {
                format!(
                    "the setup finished but EVB Viewer {} is not there",
                    stage.tag().version()
                )
            })?
            .app;
        if let PublisherPolicy::WindowsAuthenticode { publisher } = policy {
            WindowsPlatform.verify_publisher(&app, publisher)?;
        }
        Ok(Box::new(move || {
            start(&app).map_err(|reason| Blocked::new(Problem::DidNotStart, reason))
        }))
    }

    fn launch(&self, app: &Path) -> Result<(), String> {
        start(app)
    }
}

fn start(app: &Path) -> Result<(), String> {
    WindowsPlatform
        .launch_app(app)
        .map_err(|error| error.to_string())
}

/// The uninstaller of every Next release deletes the program folder with all
/// that is in it. So it runs only if nothing else is there than what our setups
/// have installed. It also removes the shortcuts and the registry keys, but not
/// the profile. An installation for all users is not ours to remove without
/// asking. The uninstaller works on after this returns, so only the next call
/// sees that its registry key, which goes last, is gone.
pub(crate) fn remove_next() -> io::Result<NextApp> {
    let key = format!(r"Software\{NEXT_KEY}");
    let Some(dir) = registry_value(HKEY_CURRENT_USER, &key, "InstallLocation")? else {
        return Ok(NextApp::Gone);
    };
    let dir = PathBuf::from(dir);
    if !dir.is_absolute() {
        return Err(io::Error::other("Next's setup recorded no folder"));
    }
    let uninstaller = dir.join(shipped::uninstaller(Identity::Next));
    if !uninstaller.try_exists()? || !WindowsPlatform.processes_inside(&dir)?.is_empty() {
        return Ok(NextApp::Later);
    }
    if shipped::foreign(&dir, Identity::Next)?.is_some() {
        return Ok(NextApp::Kept(dir));
    }
    Command::new(uninstaller)
        .args(["/currentuser", "/S"])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    Ok(NextApp::Later)
}
