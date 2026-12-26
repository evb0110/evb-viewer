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
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, RRF_RT_REG_SZ, RegCloseKey,
    RegGetValueW, RegOpenKeyExW, RegQueryInfoKeyW,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use super::shipped;
use super::sys::{WindowsPlatform, is_running};
use super::{
    AuthenticodeVerifier, InstallerExit, LAUNCHER_EXECUTABLE, Platform, Scope, Timeouts, rights,
    setup_problem,
};
use crate::successor::{NEXT_CACHES, Native, NextApp, NextInstallation, Open, Place};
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

/// How many values `key` has, none if there is no such key.
fn registry_values(root: HKEY, key: &str) -> io::Result<u32> {
    let key: Vec<u16> = OsStr::new(key).encode_wide().chain([0]).collect();
    let mut opened = std::ptr::null_mut();
    // SAFETY: a NUL-terminated name and a writable handle.
    match unsafe { RegOpenKeyExW(root, key.as_ptr(), 0, KEY_QUERY_VALUE, &mut opened) } {
        ERROR_SUCCESS => {}
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => return Ok(0),
        error => return Err(io::Error::from_raw_os_error(error as i32)),
    }
    let mut values = 0;
    // SAFETY: the open key, which is closed once, and a writable count. All
    // that is not asked for is null.
    let status = unsafe {
        let status = RegQueryInfoKeyW(
            opened,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut values,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        RegCloseKey(opened);
        status
    };
    match status {
        ERROR_SUCCESS => Ok(values),
        error => Err(io::Error::from_raw_os_error(error as i32)),
    }
}

fn registry_text(root: HKEY, key: &str, value: &str) -> Option<String> {
    let text = registry_value(root, key, value).ok()??;
    (!text.is_empty()).then_some(text)
}

const RUN_ONCE: &str = r"Software\Microsoft\Windows\CurrentVersion\RunOnce";
const STABLE_KEY: &str = Identity::Stable.windows_setup_key();
const NEXT_KEY: &str = Identity::Next.windows_setup_key();

fn root(scope: Scope) -> HKEY {
    match scope {
        Scope::ThisUser => HKEY_CURRENT_USER,
        Scope::AllUsers => HKEY_LOCAL_MACHINE,
    }
}

fn setup_record() -> String {
    format!(r"Software\{STABLE_KEY}-setup")
}

/// The setup was cut off before the new version was proven in its place, or a
/// version it moved aside still has to return. `build/installer.nsh` describes
/// the record, which the next setup settles.
fn interrupted(scope: Scope) -> io::Result<bool> {
    let record = setup_record();
    let under_way = registry_value(root(scope), &record, "Folder")?;
    Ok(under_way.is_some_and(|folder| !folder.is_empty())
        || registry_values(root(scope), &format!(r"{record}\Back"))? > 0)
}

/// Whether a setup of EVB Viewer may still have to finish, for this user or for
/// all. A record that is damaged or cannot be read says so too. That setup runs
/// again from where it was started, at sign-in or by hand, so its file has to
/// stay.
pub fn setup_unfinished() -> bool {
    [Scope::ThisUser, Scope::AllUsers]
        .into_iter()
        .any(|scope| match interrupted(scope) {
            Ok(false) => repair_remains(scope).unwrap_or(true),
            _ => true,
        })
}

/// Whether anything is left of the repair of a cut setup: a part of its record,
/// or its entry for the next sign-in.
fn repair_remains(scope: Scope) -> io::Result<bool> {
    let (root, record) = (root(scope), setup_record());
    // A setup that succeeded can leave these. Two name an old version that the next
    // one removes. The others are its proof, if the record of the other scope was
    // not its to delete.
    let mut harmless = 0;
    for left in [
        "User",
        "Other",
        "Whole",
        "WholeAt",
        // A setup of 0.2.0 does not know these, and leaves them.
        "Repair",
        "Digest",
        "Installer",
        "Unsure",
        "OtherApp",
    ] {
        harmless += u32::from(registry_value(root, &record, left)?.is_some());
    }
    if registry_values(root, &record)? > harmless {
        return Ok(true);
    }
    for entry in ["setup", "setup-again"] {
        let entry = format!("!{STABLE_KEY}-{entry}");
        if registry_value(root, RUN_ONCE, &entry)?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The setups that Windows starts at the next sign-in to finish what a cut has left, and
/// those that a person has to start, of both apps, because each stages the setup of the
/// other. A setup of 0.2.0 does not say which one a person has to start, so a record of
/// it is an error, like an entry that is not understood.
pub(crate) fn awaited_setups() -> io::Result<Vec<PathBuf>> {
    let mut setups = Vec::new();
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for key in [STABLE_KEY, NEXT_KEY] {
            // The last one shows a person that a setup for all users is not finished.
            for entry in ["setup", "setup-again", "setup-all"] {
                let entry = format!("!{key}-{entry}");
                if let Some(command) = registry_value(root, RUN_ONCE, &entry)? {
                    let program = super::entry_program(&command)
                        .ok_or_else(|| io::Error::other(format!("{entry} runs {command}")))?;
                    setups.push(program.to_owned());
                }
            }
            let record = format!(r"Software\{key}-setup");
            let folder = registry_value(root, &record, "Folder")?;
            if folder.is_some_and(|folder| !folder.is_empty()) {
                let text = |name| registry_value(root, &record, name);
                // A setup of 0.2.0 that begins again leaves the installer of the one before,
                // but writes its own time.
                let own = text("Since")?
                    .zip(text("Repair")?)
                    .is_some_and(|(since, repair)| {
                        let token = repair.strip_prefix(&since);
                        !since.is_empty() && token.is_some_and(|rest| rest.starts_with('-'))
                    });
                let known = text("Installer")?.filter(|path| own && !path.is_empty());
                setups.push(PathBuf::from(known.ok_or_else(|| {
                    io::Error::other(format!("{record} names no installer"))
                })?));
            }
        }
    }
    Ok(setups)
}

/// The EVB Viewer that the setup recorded for `scope`. `None` only if there is
/// certainly none: an app that is missing for the moment is an error.
fn installed(scope: Scope) -> io::Result<Option<PathBuf>> {
    let key = format!(r"Software\{STABLE_KEY}");
    let dir = registry_value(root(scope), &key, "InstallLocation")?.map(PathBuf::from);
    if let Some(dir) = &dir {
        if !dir.is_absolute() {
            return Err(io::Error::other("the setup recorded no folder"));
        }
        let app = dir.join(Identity::Stable.windows_executable());
        if app.try_exists()? {
            return Ok(Some(app));
        }
    }
    // An uninstaller that the setup runs deletes the folder's entry before the
    // setup deletes its record.
    if interrupted(scope)? {
        return Err(io::Error::other("a setup was interrupted"));
    }
    match dir {
        Some(dir) if dir.try_exists()? => Err(io::Error::other(format!(
            "{} is there without the app",
            dir.display()
        ))),
        _ => Ok(None),
    }
}

/// The scope of the one installation that the move is about. This user's own
/// comes first, and a first installation is for this user too. Any other
/// installation stays as it is, whatever its version: it is not the one that
/// this user starts.
fn scope() -> Result<Scope, Blocked> {
    let there = |scope| {
        installed(scope).map(|app| app.is_some()).map_err(|error| {
            Blocked::new(
                Problem::ByHand,
                format!("reading where EVB Viewer is installed: {error}"),
            )
        })
    };
    Ok(if !there(Scope::ThisUser)? && there(Scope::AllUsers)? {
        Scope::AllUsers
    } else {
        Scope::ThisUser
    })
}

/// The EVB Viewer of `scope`, unless it is the Electron app, which has the same
/// name but no launcher.
fn native_of(scope: Scope) -> Option<Native> {
    let app = installed(scope).ok()??;
    app.with_file_name(LAUNCHER_EXECUTABLE)
        .is_file()
        .then(|| Native {
            app,
            version: version(scope),
        })
}

/// The setup records the version after it has replaced the files.
fn version(scope: Scope) -> Option<ReleaseTag> {
    let key = format!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{STABLE_KEY}");
    ReleaseTag::parse_version(&registry_text(root(scope), &key, "DisplayVersion")?)
}

/// The app that a setup for `scope` has put in place.
fn put_in_place(scope: Scope, tag: &ReleaseTag) -> Result<PathBuf, String> {
    native_of(scope)
        .filter(|native| {
            native
                .version
                .as_ref()
                .is_some_and(|version| version >= tag)
        })
        .map(|native| native.app)
        .ok_or_else(|| {
            format!(
                "the setup finished but EVB Viewer {} is not there",
                tag.version()
            )
        })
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
        native_of(scope().ok()?)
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
        _: &dyn Fn() -> bool,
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
        let app = put_in_place(scope, stage.tag())?;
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
pub(crate) fn remove_next(record: &Path, source: &NextInstallation) -> io::Result<NextApp> {
    let Some(local) = std::env::var_os("LOCALAPPDATA") else {
        return Ok(NextApp::Later);
    };
    let verified = |image: &Path| {
        let Some(PublisherPolicy::WindowsAuthenticode { publisher }) = crate::Target::this_build()
            .and_then(|target| PublisherPolicy::for_this_build(target).ok())
        else {
            // An unenrolled build cannot authenticate a loose uninstaller.
            return false;
        };
        WindowsPlatform.verify_publisher(image, publisher).is_ok()
    };
    remove_next_in(Path::new(&local), record, source, verified, |uninstaller| {
        Command::new(uninstaller)
            .args(["/currentuser", "/S"])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(drop)
    })
}

fn remove_next_in(
    local: &Path,
    record: &Path,
    source: &NextInstallation,
    verified: impl Fn(&Path) -> bool,
    uninstall: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<NextApp> {
    // Next can stage Stable's setup, and a cut can leave no InstallLocation at all.
    if [Identity::Next, Identity::Stable]
        .into_iter()
        .any(rights::setup_runs_for)
        || !matches!(awaited_setups(), Ok(setups) if setups.is_empty())
    {
        return Ok(NextApp::Later);
    }
    let key = format!(r"Software\{NEXT_KEY}");
    let location = |root| registry_value(root, &key, "InstallLocation");
    // Even distinct records mean two possible installations. Never retire
    // either of them or infer ownership from the order of registry lookups.
    if !matches!(location(HKEY_LOCAL_MACHINE), Ok(None)) {
        return Ok(NextApp::Later);
    }
    let normal = std::fs::canonicalize(local)?
        .join("Programs")
        .join(Identity::Next.package_name());
    let dir = match location(HKEY_CURRENT_USER) {
        Ok(None) if !normal.try_exists()? => return Ok(NextApp::Gone),
        Ok(Some(dir)) if Path::new(&dir).is_absolute() => PathBuf::from(dir),
        _ => return Ok(NextApp::Later),
    };
    let uninstaller = dir.join(shipped::uninstaller(Identity::Next));
    if !uninstaller.is_file() || !dir.join(Identity::Next.windows_executable()).is_file() {
        return Ok(NextApp::Later);
    }
    let canonical = std::fs::canonicalize(&dir)?;
    if canonical != normal || canonical != source.path {
        return Ok(NextApp::Later);
    }
    // Hold both executable images against writes and replacement until
    // CreateProcess has opened the verified uninstaller.
    let app = dir.join(Identity::Next.windows_executable());
    let _app = super::open_image(&app)?;
    let _uninstaller = super::open_image(&uninstaller)?;
    if shipped::foreign(&dir, Identity::Next)?.is_some()
        || !verified(&app)
        || !verified(&uninstaller)
        || NextInstallation::at(&canonical)? != *source
        || !WindowsPlatform.processes_inside(&canonical)?.is_empty()
        || !source.claim(record)?
    {
        return Ok(NextApp::Later);
    }
    uninstall(&uninstaller)?;
    Ok(NextApp::Later)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Registry::{
        REG_DWORD, REG_SZ, RegCreateKeyW, RegDeleteTreeW, RegOverridePredefKey, RegSetKeyValueW,
    };
    use windows_sys::Win32::System::Threading::CreateMutexW;

    fn wide(text: &str) -> Vec<u16> {
        OsStr::new(text).encode_wide().chain([0]).collect()
    }

    /// The two roots of the registry, replaced by empty ones in this process.
    struct Registry {
        name: String,
        keys: [HKEY; 2],
    }

    const ROOTS: [HKEY; 2] = [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE];

    impl Registry {
        fn new() -> Self {
            let name = format!(r"Software\evb-updater-test-{}", std::process::id());
            let keys = ["user", "machine"].map(|root| {
                let path = wide(&format!(r"{name}\{root}"));
                let mut key = std::ptr::null_mut();
                // SAFETY: a NUL-terminated name and a writable handle.
                let status = unsafe { RegCreateKeyW(HKEY_CURRENT_USER, path.as_ptr(), &mut key) };
                assert_eq!(status, ERROR_SUCCESS);
                key
            });
            for (root, key) in ROOTS.into_iter().zip(keys) {
                // SAFETY: a predefined key and one that stays open until `drop`.
                assert_eq!(unsafe { RegOverridePredefKey(root, key) }, ERROR_SUCCESS);
            }
            Self { name, keys }
        }
    }

    impl Drop for Registry {
        fn drop(&mut self) {
            let name = wide(&self.name);
            // SAFETY: the roots go back first, then the two keys are closed once.
            unsafe {
                for root in ROOTS {
                    RegOverridePredefKey(root, std::ptr::null_mut());
                }
                for key in self.keys {
                    RegCloseKey(key);
                }
                RegDeleteTreeW(HKEY_CURRENT_USER, name.as_ptr());
            }
        }
    }

    fn set(root: HKEY, key: &str, name: &str, value: &str) {
        let (key, name, value) = (wide(key), wide(name), wide(value));
        // SAFETY: NUL-terminated strings, and the size of the value in bytes.
        let status = unsafe {
            RegSetKeyValueW(
                root,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                value.as_ptr().cast(),
                size_of_val(&*value) as u32,
            )
        };
        assert_eq!(status, ERROR_SUCCESS);
    }

    /// A value of another type, which the reader refuses.
    fn set_number(root: HKEY, key: &str, name: &str) {
        let (key, name, value) = (wide(key), wide(name), 1_u32);
        // SAFETY: NUL-terminated names, and the size of the value in bytes.
        let status = unsafe {
            RegSetKeyValueW(
                root,
                key.as_ptr(),
                name.as_ptr(),
                REG_DWORD,
                (&raw const value).cast(),
                size_of_val(&value) as u32,
            )
        };
        assert_eq!(status, ERROR_SUCCESS);
    }

    fn delete(root: HKEY, key: &str) {
        // SAFETY: a NUL-terminated name below a root of this test.
        let status = unsafe { RegDeleteTreeW(root, wide(key).as_ptr()) };
        assert_eq!(status, ERROR_SUCCESS);
    }

    /// Records a copy in `dir` under `root`, as the setup does.
    fn copy(root: HKEY, dir: &Path, version: &str, native: bool) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        let app = dir.join(Identity::Stable.windows_executable());
        fs::write(&app, "app").unwrap();
        if native {
            fs::write(dir.join(LAUNCHER_EXECUTABLE), "launcher").unwrap();
        }
        let key = format!(r"Software\{STABLE_KEY}");
        set(root, &key, "InstallLocation", dir.to_str().unwrap());
        let key = format!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{STABLE_KEY}");
        set(root, &key, "DisplayVersion", version);
        app
    }

    // Run under the same process-wide registry override as the other setup tests.
    fn next_retirement(local: &Path) {
        let (user, machine) = (HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE);
        let key = format!(r"Software\{NEXT_KEY}");
        let private = local.join("Programs/evb-viewer-next");
        let shared = local.join("shared");
        fs::create_dir_all(local).unwrap();
        let claim = local.join("next-app-removed");
        let absent = NextInstallation::at(&local.canonicalize().unwrap()).unwrap();
        let deferred = |source: &NextInstallation| {
            remove_next_in(
                local,
                &claim,
                source,
                |_| true,
                |_| panic!("unexpected uninstall"),
            )
            .unwrap()
        };
        let retire = || deferred(&absent);
        assert_eq!(retire(), NextApp::Gone);

        // No install location remains. Both caches can hold an awaited repair.
        for (product, cache) in [(NEXT_KEY, NEXT_CACHES[0]), (STABLE_KEY, NEXT_CACHES[1])] {
            let installer = local.join(cache).join("repair.exe");
            let command = format!(r#""{}" --updated /S"#, installer.display());
            let entry = format!("!{product}-setup");
            set(user, RUN_ONCE, &entry, &command);
            assert_eq!(retire(), NextApp::Later);
            delete(user, RUN_ONCE);
            let record = format!(r"Software\{product}-setup");
            set_number(machine, &record, "Folder");
            assert_eq!(retire(), NextApp::Later);
            delete(machine, &record);
            let name = wide(&format!(r"Global\{product}-setup"));
            // SAFETY: a terminated name and one close for the returned handle.
            unsafe {
                let mutex = CreateMutexW(std::ptr::null(), 1, name.as_ptr());
                assert!(!mutex.is_null());
                assert_eq!(retire(), NextApp::Later);
                CloseHandle(mutex);
            }
            assert_eq!(retire(), NextApp::Gone);
        }

        set(machine, &key, "InstallLocation", shared.to_str().unwrap());
        assert_eq!(retire(), NextApp::Later);
        set(user, &key, "InstallLocation", private.to_str().unwrap());
        fs::create_dir_all(&private).unwrap();
        fs::write(private.join(Identity::Next.windows_executable()), "app").unwrap();
        let uninstaller = private.join(shipped::uninstaller(Identity::Next));
        fs::write(&uninstaller, "stand-in").unwrap();
        let source = NextInstallation::at(&private.canonicalize().unwrap()).unwrap();
        let retire = || deferred(&source);
        assert_eq!(retire(), NextApp::Later);
        set(
            machine,
            &key,
            "InstallLocation",
            private.join(".").to_str().unwrap(),
        );
        assert_eq!(retire(), NextApp::Later);
        set_number(machine, &key, "InstallLocation");
        assert_eq!(retire(), NextApp::Later);
        delete(machine, &key);

        // A setup can also be pending while the program folder still exists.
        let record = format!(r"Software\{NEXT_KEY}-setup");
        set(user, &record, "Folder", private.to_str().unwrap());
        set(user, &record, "Since", "3");
        set(user, &record, "Repair", "3-a");
        set(user, &record, "Installer", uninstaller.to_str().unwrap());
        assert_eq!(retire(), NextApp::Later);
        delete(user, &record);
        let mine = private.join("notes.txt");
        fs::write(&mine, "mine").unwrap();
        assert_eq!(retire(), NextApp::Later);
        fs::remove_file(mine).unwrap();
        fs::write(&uninstaller, "changed").unwrap();
        assert_eq!(retire(), NextApp::Later);
        fs::write(&uninstaller, "stand-in").unwrap();
        let old = local.join("previous");
        fs::rename(&private, &old).unwrap();
        fs::create_dir(&private).unwrap();
        fs::write(private.join(Identity::Next.windows_executable()), "app").unwrap();
        fs::write(&uninstaller, "stand-in").unwrap();
        for _ in 0..2 {
            assert_eq!(retire(), NextApp::Later);
        }
        fs::remove_dir_all(&private).unwrap();
        fs::rename(&old, &private).unwrap();
        assert_eq!(
            remove_next_in(
                local,
                &claim,
                &source,
                |path| path != uninstaller,
                |_| panic!("unverified uninstaller")
            )
            .unwrap(),
            NextApp::Later
        );
        let mut requested = Vec::new();
        let outcome = remove_next_in(
            local,
            &claim,
            &source,
            |_| true,
            |program| {
                requested.push(program.to_owned());
                Ok(())
            },
        );
        assert_eq!(outcome.unwrap(), NextApp::Later);
        assert_eq!(requested, std::slice::from_ref(&uninstaller));
        // Cut after the request, before either registry or receipt changed.
        assert_eq!(retire(), NextApp::Later);
        fs::rename(&private, &old).unwrap();
        fs::create_dir(&private).unwrap();
        fs::write(private.join(Identity::Next.windows_executable()), "app").unwrap();
        fs::write(&uninstaller, "stand-in").unwrap();
        for _ in 0..2 {
            assert_eq!(retire(), NextApp::Later);
        }
        fs::remove_file(&uninstaller).unwrap();
        assert_eq!(retire(), NextApp::Later);
        fs::create_dir_all(&shared).unwrap();
        fs::write(shared.join(Identity::Next.windows_executable()), "app").unwrap();
        fs::write(
            shared.join(shipped::uninstaller(Identity::Next)),
            "stand-in",
        )
        .unwrap();
        set(user, &key, "InstallLocation", shared.to_str().unwrap());
        assert_eq!(retire(), NextApp::Later);
        delete(user, &key);
    }

    /// One test, because the roots belong to the whole process.
    #[test]
    fn only_the_installation_that_this_user_starts_counts() {
        let place = Successor {
            staging: PathBuf::new(),
        };
        let found = || place.native().map(|native| native.app);
        let offered = ReleaseTag::parse_version("0.2.0").unwrap();
        let folder = tempfile::tempdir().unwrap();
        let (ours, shared) = (folder.path().join("ours"), folder.path().join("shared"));

        // Only a copy for all users: it is started, or replaced for all users.
        let registry = Registry::new();
        next_retirement(&folder.path().join("local"));
        assert_eq!((scope().unwrap(), found()), (Scope::ThisUser, None));
        assert!(!setup_unfinished());
        let for_all = copy(HKEY_LOCAL_MACHINE, &shared, "0.2.0", true);
        assert_eq!(scope().unwrap(), Scope::AllUsers);
        assert_eq!(found().as_ref(), Some(&for_all));

        // This user starts an Electron app of their own. The other copy does not
        // stand for it, neither before the setup nor after one that did nothing.
        let own = copy(HKEY_CURRENT_USER, &ours, "0.1.637", false);
        assert_eq!(found(), None);
        assert_eq!(scope().unwrap(), Scope::ThisUser);
        assert!(place.obstacle().is_none());
        put_in_place(Scope::ThisUser, &offered).unwrap_err();
        copy(HKEY_CURRENT_USER, &ours, "0.2.0", true);
        assert_eq!(put_in_place(Scope::ThisUser, &offered).unwrap(), own);
        assert_eq!(found().as_ref(), Some(&own));

        // Nobody can say what is installed, so nothing is found or replaced.
        let unclear = |what: &str| {
            assert_eq!(found(), None, "{what}");
            let obstacle = place.obstacle().expect(what);
            assert_eq!(obstacle.problem, Problem::ByHand, "{what}");
        };
        fs::remove_file(&own).unwrap();
        unclear("a folder without the app");

        // A setup was cut between its two moves.
        fs::remove_dir_all(&ours).unwrap();
        let key = format!(r"Software\{STABLE_KEY}");
        let record = format!("{key}-setup");
        set(HKEY_CURRENT_USER, &record, "Folder", ours.to_str().unwrap());
        unclear("a replacement under way");
        assert!(setup_unfinished());

        // Another cut left only the version that must return, and then not even
        // the entry of its folder.
        delete(HKEY_CURRENT_USER, &record);
        let aside = folder.path().join("ours.old-1");
        let back = format!(r"{record}\Back");
        set(HKEY_CURRENT_USER, &back, aside.to_str().unwrap(), "unknown");
        unclear("a version that must return");
        delete(HKEY_CURRENT_USER, &key);
        unclear("a version that must return, without an entry");
        assert!(setup_unfinished());

        // A copy that is gone as a whole was removed by hand. What the setup
        // still wants to clear says nothing about it.
        delete(HKEY_CURRENT_USER, &record);
        set(
            HKEY_CURRENT_USER,
            &key,
            "InstallLocation",
            ours.to_str().unwrap(),
        );
        let folders = format!(r"{record}\Folders");
        set(HKEY_CURRENT_USER, &folders, aside.to_str().unwrap(), "");
        assert_eq!(found().as_ref(), Some(&for_all));
        assert_eq!(scope().unwrap(), Scope::AllUsers);
        assert!(!setup_unfinished());

        // An old version that the next setup removes needs no setup to stay.
        set(HKEY_CURRENT_USER, &record, "Other", "older");
        set(HKEY_LOCAL_MACHINE, &record, "User", "S-1-5-21-1");
        assert!(!setup_unfinished());
        set(HKEY_CURRENT_USER, &record, "Whole", "proven");
        set(HKEY_CURRENT_USER, &record, "WholeAt", "2");
        set(HKEY_CURRENT_USER, &record, "Repair", "left by 0.2.0");
        assert!(!setup_unfinished());
        set(HKEY_CURRENT_USER, &record, "Folder", "proven");
        assert!(setup_unfinished());
        delete(HKEY_CURRENT_USER, &record);
        delete(HKEY_LOCAL_MACHINE, &record);

        // A damaged record: what it replaced is not named, or named by nothing.
        set(HKEY_CURRENT_USER, &record, "Aside", "older");
        assert!(setup_unfinished());
        delete(HKEY_CURRENT_USER, &record);
        set(HKEY_CURRENT_USER, &record, "Folder", "");
        set(HKEY_CURRENT_USER, &record, "OldApp", "fingerprint");
        assert!(setup_unfinished());
        delete(HKEY_CURRENT_USER, &record);

        // Only the entry for the next sign-in is left.
        set(HKEY_CURRENT_USER, RUN_ONCE, "another program", "run");
        assert!(!setup_unfinished());
        for entry in ["", "-again"] {
            let entry = format!("!{STABLE_KEY}-setup{entry}");
            set(HKEY_CURRENT_USER, RUN_ONCE, &entry, "run");
            assert!(setup_unfinished(), "{entry}");
            delete(HKEY_CURRENT_USER, RUN_ONCE);
        }

        // The setup that Windows starts then stays staged, also by its short name.
        let stage = folder.path().join("a stage");
        fs::create_dir(&stage).unwrap();
        let staged = ["EVB-Viewer-1-x64-setup.exe", "EVB-Viewer-2-x64-setup.exe"];
        let staged = staged.map(|name| stage.join(name));
        for (key, entry) in [(STABLE_KEY, ""), (NEXT_KEY, "-again")] {
            for setup in &staged {
                fs::write(setup, "setup").unwrap();
            }
            let entry = format!("!{key}-setup{entry}");
            let command = format!("\"{}\" --evb-repair=a --updated /S", staged[0].display());
            set(HKEY_CURRENT_USER, RUN_ONCE, &entry, &command);
            crate::Updater::discard(&stage).unwrap();
            let left = || staged.each_ref().map(|it| it.exists());
            assert_eq!(left(), [true, false]);
            // Windows also starts a path without quotes, but it can end anywhere.
            for setup in &staged {
                fs::write(setup, "setup").unwrap();
            }
            let command = command.replace('"', "");
            set(HKEY_CURRENT_USER, RUN_ONCE, &entry, &command);
            crate::Updater::discard(&stage).unwrap();
            assert_eq!(left(), [true, true]);
            delete(HKEY_CURRENT_USER, RUN_ONCE);
            crate::Updater::discard(&stage).unwrap();
            assert_eq!(left(), [false, false]);
        }

        // No repair is left, and a notice names the setup that a person has to start.
        for root in ROOTS {
            for key in [STABLE_KEY, NEXT_KEY] {
                let record = format!("Software\\{key}-setup");
                let left = || {
                    for setup in &staged {
                        fs::write(setup, "setup").unwrap();
                    }
                    crate::Updater::discard(&stage).unwrap();
                    staged.each_ref().map(|it| it.exists())
                };
                set(root, &record, "Folder", "app");
                // A record of 0.2.0 does not say it.
                assert_eq!(left(), [true, true]);
                set(root, &record, "Installer", staged[1].to_str().unwrap());
                assert_eq!(left(), [true, true]);
                set(root, &record, "Since", "2");
                set(root, &record, "Repair", "2-a");
                assert_eq!(left(), [false, true]);
                // A setup of 0.2.0 has begun since.
                set(root, &record, "Since", "22");
                assert_eq!(left(), [true, true]);
                set(root, &record, "Folder", "");
                assert_eq!(left(), [false, false]);
                delete(root, &record);
            }
        }

        // The record for all users, and then one that is no text.
        set(HKEY_LOCAL_MACHINE, &record, "Folder", "shared");
        assert!(setup_unfinished());
        delete(HKEY_LOCAL_MACHINE, &record);
        assert!(!setup_unfinished());
        set_number(HKEY_CURRENT_USER, &record, "Folder");
        assert!(setup_unfinished());
        delete(HKEY_CURRENT_USER, &record);

        // The running app asks about its own folder.
        use crate::windows::{ENGINE_EXECUTABLE, Installation, installation};
        let judged = || match installation(&ours) {
            Installation::Whole => "whole",
            Installation::AtWork => "at work",
            Installation::Incomplete(_) => "incomplete",
            Installation::Unknown(_) => "unknown",
        };
        let name = Identity::THIS_BUILD.windows_setup_key();
        let registered = format!(r"Software\{name}");
        let own = format!(r"{registered}-setup");
        for root in ROOTS {
            set(root, &registered, "InstallLocation", "nowhere");
        }
        fs::create_dir_all(&ours).unwrap();
        assert_eq!(judged(), "incomplete");
        fs::create_dir(ours.join(ENGINE_EXECUTABLE)).unwrap();
        assert_eq!(judged(), "incomplete");
        fs::remove_dir(ours.join(ENGINE_EXECUTABLE)).unwrap();
        fs::write(ours.join(ENGINE_EXECUTABLE), "engine").unwrap();
        assert_eq!(judged(), "whole");
        let (folder, other) = (ours.to_str().unwrap(), shared.to_str().unwrap());
        let whole = |root, folder: &str, at: &str| {
            set(root, &own, "Whole", folder);
            set(root, &own, "WholeAt", at);
        };
        for (root, second) in [(ROOTS[0], ROOTS[1]), (ROOTS[1], ROOTS[0])] {
            set(root, &own, "Folder", folder);
            assert_eq!(judged(), "incomplete");
            // It is certain, whatever the other record says.
            set_number(second, &own, "Folder");
            assert_eq!(judged(), "incomplete");
            delete(second, &own);
            // Without the time of its start nothing can come after it.
            whole(root, folder, "3");
            assert_eq!(judged(), "incomplete");
            set(root, &own, "Since", "2");
            // Setup has proven every file, and only its record is left.
            assert_eq!(judged(), "whole");
            // As numbers, not as text.
            whole(root, folder, "10");
            assert_eq!(judged(), "whole");
            for (folder, at) in [(other, "3"), (folder, "2"), (folder, "1"), (folder, "")] {
                whole(root, folder, at);
                assert_eq!(judged(), "incomplete", "{folder} {at}");
            }
            set_number(root, &own, "Whole");
            assert_eq!(judged(), "unknown");
            set(root, &own, "Folder", other);
            assert_eq!(judged(), "whole");
            set_number(root, &own, "Folder");
            assert_eq!(judged(), "unknown");

            // Cut here once. The proof in the other record is for version 0.2.0 only.
            set(root, &own, "Folder", folder);
            whole(root, folder, "1");
            whole(second, folder, "3");
            assert_eq!(judged(), "incomplete");
            // A setup for the other scope has installed here at some time, and nobody can
            // say which of the two came last.
            set(second, &registered, "InstallLocation", folder);
            assert_eq!(judged(), "unknown");
            // The other one was cut here too, and later.
            whole(second, folder, "3");
            set(second, &own, "Folder", folder);
            set(second, &own, "Since", "4");
            assert_eq!(judged(), "incomplete");
            set(second, &registered, "InstallLocation", "nowhere");
            delete(second, &own);
            assert_eq!(judged(), "incomplete");

            // Setup holds both names as long as it runs, and its record can go.
            // SAFETY: a NUL-terminated name, and a handle that is closed once.
            unsafe {
                for name in [name.to_owned(), format!(r"Global\{name}-setup")] {
                    let mutex = CreateMutexW(std::ptr::null(), 1, wide(&name).as_ptr());
                    assert!(!mutex.is_null());
                    assert_eq!(judged(), "at work", "{name}");
                    whole(root, folder, "3");
                    assert_eq!(judged(), "whole");
                    whole(root, folder, "1");
                    CloseHandle(mutex);
                }
            }
            assert_eq!(judged(), "incomplete");
            delete(root, &own);
        }

        set(HKEY_CURRENT_USER, &key, "InstallLocation", "nowhere");
        unclear("no folder");
        drop(registry);
    }
}
