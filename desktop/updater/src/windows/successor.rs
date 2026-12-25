//! Runs EVB Viewer's setup from EVB Viewer Next, and Next's uninstaller from
//! EVB Viewer. Both products come from the same per-user NSIS setup, which
//! records its folder under a fixed key.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use super::sys::{WindowsPlatform, is_running};
use super::{
    AuthenticodeVerifier, InstallerExit, LAUNCHER_EXECUTABLE, NEXT_KEY, Platform, STABLE_KEY,
    Timeouts,
};
use crate::successor::{NEXT_CACHES, Native, Place};
use crate::{Identity, PublisherPolicy, PublisherVerifier, ReleaseTag, VerifiedStage};

fn registry_text(root: HKEY, key: &str, value: &str) -> Option<String> {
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
    if status != ERROR_SUCCESS {
        return None;
    }
    // The size counts the terminating NUL.
    let length = (bytes as usize / size_of::<u16>()).saturating_sub(1);
    String::from_utf16(&buffer[..length])
        .ok()
        .filter(|text| !text.is_empty())
}

fn installed(root: HKEY, key: &str, identity: Identity) -> Option<PathBuf> {
    let dir = registry_text(root, &format!(r"Software\{key}"), "InstallLocation")?;
    let app = PathBuf::from(dir).join(identity.windows_executable());
    (app.is_absolute() && app.is_file()).then_some(app)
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
                    app: installed(root, STABLE_KEY, Identity::Stable)?,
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

    fn install(&self, stage: &VerifiedStage, policy: &PublisherPolicy) -> Result<PathBuf, String> {
        // Without a folder the setup takes the one EVB Viewer already has, or
        // its default.
        let arguments = ["--updated".to_owned(), "/S".to_owned(), String::new()];
        let exit = WindowsPlatform
            .run_installer(
                stage.artifact_path(),
                &arguments,
                &self.staging,
                Timeouts::default(),
            )
            .map_err(|error| format!("starting the setup: {error}"))?;
        if !matches!(
            exit,
            InstallerExit::Code(0) | InstallerExit::UntrackedCode(0)
        ) {
            return Err(format!("the setup ended with {exit:?}"));
        }
        let app = self
            .native()
            .ok_or("the setup finished but EVB Viewer is not there")?
            .app;
        if let PublisherPolicy::WindowsAuthenticode { publisher } = policy {
            WindowsPlatform.verify_publisher(&app, publisher)?;
        }
        Ok(app)
    }

    fn launch(&self, app: &Path) -> Result<(), String> {
        WindowsPlatform
            .launch_app(app)
            .map_err(|error| error.to_string())
    }
}

/// The uninstaller removes the program folder, its shortcuts and its registry
/// keys. It leaves the profile, and an installation for all users is not ours
/// to remove without asking. It works on after this returns, so only the next
/// call sees that the app is gone.
pub(crate) fn remove_next() -> io::Result<bool> {
    let Some(app) = installed(HKEY_CURRENT_USER, NEXT_KEY, Identity::Next) else {
        return Ok(true);
    };
    let uninstaller =
        app.with_file_name(format!("Uninstall {}.exe", Identity::Next.product_name()));
    let dir = app.parent().expect("the app has a folder");
    if !uninstaller.is_file() || !WindowsPlatform.processes_inside(dir)?.is_empty() {
        return Ok(false);
    }
    Command::new(uninstaller)
        .args(["/currentuser", "/S"])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    Ok(false)
}
