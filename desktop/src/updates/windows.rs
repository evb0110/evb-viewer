use super::*;
use evb_updater::windows::{
    HANDOFF_FILE, HANDOFF_SCHEMA, LAUNCHER_EXECUTABLE, LOCK_FILE, RESULT_FILE,
};
use serde::Deserialize as _;
use std::fs::{self, File};
use std::io::{self, Read, Write};

pub(super) struct Windows {
    pub(super) dir: PathBuf,
    pub(super) install: PathBuf,
    /// Of this app's profile.
    pub(super) store: HealthStore,
    /// What stands in the way of a setup that replaces this folder.
    pub(super) rights: fn(&Path) -> Option<Blocked>,
    /// Whether every file of this folder is in place, if that is known.
    pub(super) complete: fn(&Path) -> Option<bool>,
}

/// What the launcher calls an installation that it could not finish.
const INCOMPLETE: &str = "recovery-required";

impl Windows {
    /// Older launchers do not say which version they were to install. It is the
    /// one that was asked for, if that was certainly asked before this result.
    fn asked_for(&self, result: &serde_json::Value) -> Option<ReleaseTag> {
        let asked = self.store.requested_install()?;
        // In whole seconds, rounded down.
        let finished = result.get("finished_at_unix")?.as_f64()?;
        if asked.install_requested_at >= finished * 1000.0 {
            return None;
        }
        ReleaseTag::parse_version(&asked.pending_version)
    }
}

#[cfg(windows)]
pub(super) fn for_this_process(profile: PathBuf) -> Result<Arc<dyn Installer>, String> {
    use evb_updater::windows::APP_EXECUTABLE;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let install = exe
        .parent()
        .filter(|_| exe.ends_with(APP_EXECUTABLE))
        .ok_or("unexpected executable name")?;
    let local = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or("missing local application data directory")?;
    let dir = local.join(staging_name());
    // Reject overlap before the selector writes or discards any files.
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let dir = dir.canonicalize().map_err(|e| e.to_string())?;
    let install = install.canonicalize().map_err(|e| e.to_string())?;
    if dir.starts_with(&install) || install.starts_with(&dir) {
        return Err("staging and installation directories overlap".into());
    }
    // The launcher is started from there, and gets the other one to work with.
    let dir = evb_updater::windows::plain_path(&dir)?;
    let install = evb_updater::windows::plain_path(&install)?;
    let store = HealthStore::new(profile);
    Ok(Arc::new(Windows {
        dir,
        install,
        store,
        rights: evb_updater::windows::obstacle,
        complete: evb_updater::windows::complete,
    }))
}

impl PublisherVerifier for Windows {
    #[cfg(windows)]
    fn verify(
        &self,
        artifact: &Path,
        scratch: &Path,
        policy: &PublisherPolicy,
    ) -> Result<String, String> {
        use evb_updater::windows::{AuthenticodeVerifier, sys::WindowsPlatform};
        AuthenticodeVerifier {
            platform: &WindowsPlatform,
        }
        .verify(artifact, scratch, policy)
    }

    #[cfg(not(windows))]
    fn verify(&self, _: &Path, _: &Path, _: &PublisherPolicy) -> Result<String, String> {
        Err("Authenticode requires Windows".into())
    }
}

impl Installer for Windows {
    fn dir(&self) -> &Path {
        &self.dir
    }

    fn verifier(&self) -> &dyn PublisherVerifier {
        self
    }

    fn obstacle(&self, _: &ReleaseTag) -> Option<Blocked> {
        (self.rights)(&self.install)
    }

    fn running(&self) -> bool {
        super::lock_held(&self.dir.join(LOCK_FILE))
    }

    fn recover(&self, running: &ReleaseTag) -> Result<Option<Receipt>, String> {
        let path = self.dir.join(RESULT_FILE);
        const LIMIT: u64 = 16 * 1024;
        let mut bytes = Vec::new();
        let left = match File::open(&path) {
            Ok(file) => {
                file.take(LIMIT + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|e| e.to_string())?;
                true
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(e.to_string()),
        };
        let result = (bytes.len() as u64 <= LIMIT)
            .then(|| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .flatten();
        // That this version runs is not enough: setup can have put only the
        // program in place. Without a word on it a launcher that gave up is right.
        let gave_up = (result.as_ref())
            .is_some_and(|value| value.get("outcome").is_some_and(|it| it == INCOMPLETE));
        if !(self.complete)(&self.install).unwrap_or(!gave_up) {
            // The result stays, so every start says so until the app is whole.
            let previous = PreviousHandoff::Windows {
                outcome: INCOMPLETE.into(),
                problem: Some(Problem::Incomplete),
                relaunched: None,
                raw: result.map_or_else(
                    || "the installation is not complete".into(),
                    |value| value.to_string(),
                ),
            };
            return Ok(Some((previous, Some(running.clone()))));
        }
        if left {
            fs::remove_file(path).map_err(|e| e.to_string())?;
        }
        Ok(result.and_then(|value| {
            let text = |name| value.get(name).and_then(serde_json::Value::as_str);
            let outcome = text("outcome")?.to_owned();
            // It is in place whatever became of its first start, or a newer one
            // came another way since.
            let attempted = text("version")
                .and_then(ReleaseTag::parse_version)
                .or_else(|| self.asked_for(&value));
            let installed = outcome == "installed"
                || attempted.as_ref().is_some_and(|version| version <= running);
            // Launchers up to 0.1.637 name no problem.
            let unnamed = if outcome == "replaced" {
                Problem::Changed
            } else {
                Problem::Other
            };
            let previous = PreviousHandoff::Windows {
                outcome,
                problem: (!installed).then(|| {
                    value
                        .get("problem")
                        .and_then(|problem| Problem::deserialize(problem).ok())
                        .unwrap_or(unnamed)
                }),
                relaunched: value.get("relaunched").and_then(serde_json::Value::as_bool),
                raw: value.to_string(),
            };
            Some((previous, attempted))
        }))
    }

    fn prepare(
        &self,
        stage: VerifiedStage,
        request: CheckRequest<'_>,
        policy: &PublisherPolicy,
        _: &Attempt,
    ) -> Result<Release, Blocked> {
        if self.running() {
            return Err(Blocked::new(Problem::Busy, "another launcher is active"));
        }
        let source = self.install.join(LAUNCHER_EXECUTABLE);
        let launcher = self.dir.join(LAUNCHER_EXECUTABLE);
        let handoff = self.dir.join(HANDOFF_FILE).with_extension("partial");
        let manifest = serde_json::json!({
            "schema": HANDOFF_SCHEMA, "app_pid": std::process::id(), "install_dir": self.install,
            "version": stage.tag().version(),
            "channel": match request.channel { Channel::Stable => "stable", Channel::Nightly => "nightly" },
            "cohort": request.cohort,
        });
        let copy = || -> io::Result<File> {
            if !fs::symlink_metadata(&source)?.is_file() {
                return Err(io::Error::other("launcher is not a regular file"));
            }
            let mut input = File::open(source)?;
            let _ = fs::remove_file(&launcher);
            let mut output = File::create_new(&launcher)?;
            io::copy(&mut input, &mut output)?;
            evb_updater::sync_file(&output)?;
            drop(output);
            let mut options = File::options();
            options.read(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                options.share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ);
            }
            options.open(&launcher)
        };
        let image = copy().map_err(|e| format!("copying launcher: {e}"))?;
        if let PublisherPolicy::WindowsAuthenticode { .. } = policy {
            self.verify(&launcher, &self.dir, policy)?;
        }
        let mut pending = Pending {
            stage,
            handoff,
            launcher,
            image: Some(image),
            started: false,
        };
        let _ = fs::remove_file(&pending.handoff);
        let mut file = File::create_new(&pending.handoff).map_err(|e| e.to_string())?;
        file.write_all(manifest.to_string().as_bytes())
            .and_then(|()| evb_updater::sync_file(&file))
            .map_err(|e| e.to_string())?;
        Ok(Box::new(move || pending.start()))
    }
}

struct Pending {
    stage: VerifiedStage,
    handoff: PathBuf,
    launcher: PathBuf,
    image: Option<File>,
    started: bool,
}

impl Pending {
    fn start(&mut self) -> Result<(), Blocked> {
        // The launcher waits for this process to exit, then rechecks under
        // its own lock. Keep our verified bytes locked through process creation.
        let dir = self.stage.artifact_path().parent().ok_or("invalid stage")?;
        let committed = dir.join(HANDOFF_FILE);
        fs::rename(&self.handoff, &committed).map_err(|e| e.to_string())?;
        self.handoff = committed;
        spawn(&self.launcher, dir).map_err(|e| e.to_string())?;
        self.started = true;
        Ok(())
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if !self.started {
            drop(self.image.take());
            let _ = fs::remove_file(&self.handoff);
            let _ = fs::remove_file(&self.launcher);
        }
    }
}

#[cfg(not(windows))]
fn spawn(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::other("the update launcher requires Windows"))
}

#[cfg(windows)]
fn spawn(launcher: &Path, dir: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        CREATE_NO_WINDOW, CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW,
    };

    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    let exe = wide(launcher);
    let cwd = wide(dir);
    let mut args: Vec<u16> = format!("{LAUNCHER_EXECUTABLE} --handoff\0")
        .encode_utf16()
        .collect();
    let info = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut child = PROCESS_INFORMATION::default();
    // SAFETY: the terminated buffers and structs live through CreateProcessW.
    // No handles are inherited. Only the two returned handles are ours.
    unsafe {
        if CreateProcessW(
            exe.as_ptr(),
            args.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_NO_WINDOW,
            null(),
            cwd.as_ptr(),
            &info,
            &mut child,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        CloseHandle(child.hThread);
        CloseHandle(child.hProcess);
    }
    Ok(())
}
