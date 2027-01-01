//! What the setups of EVB Viewer and EVB Viewer Next have left in the registry. Both products come
//! from the same per-user NSIS setup, which records its folder under a fixed key.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, RRF_RT_REG_SZ, RegCloseKey,
    RegGetValueW, RegOpenKeyExW, RegQueryInfoKeyW,
};

use super::Scope;
use crate::Identity;
use crate::successor::NextApp;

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

/// Some older uninstallers delete the entire folder. Check both registrations
/// before suggesting Installed apps, even when a private copy comes first.
pub fn installed_next() -> Option<NextApp> {
    let key = format!(r"Software\{NEXT_KEY}");
    let mut found = NextApp::Missing;
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let Some(dir) = registry_value(root, &key, "InstallLocation").ok()? else {
            continue;
        };
        let dir = PathBuf::from(dir);
        if !dir.is_absolute() {
            return None;
        }
        let exe = dir.join(Identity::Next.windows_executable());
        match dir.symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Ok(meta) if meta.is_dir() => {}
            _ => return Some(NextApp::Unreadable(dir)),
        }
        match super::shipped::foreign(&dir, Identity::Next) {
            Ok(Some(_)) => return Some(NextApp::CheckFolder(dir)),
            Err(_) => return Some(NextApp::Unreadable(dir)),
            Ok(None) => {}
        }
        if exe.is_file() {
            found = NextApp::Installed(exe);
        }
    }
    Some(found)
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

    /// One test, because the roots belong to the whole process.
    #[test]
    fn what_setups_left_is_read_for_this_user_and_for_all() {
        let folder = tempfile::tempdir().unwrap();
        let (ours, shared) = (folder.path().join("ours"), folder.path().join("shared"));

        let registry = Registry::new();
        let next = folder.path().join("next");
        fs::create_dir(&next).unwrap();
        let exe = next.join(Identity::Next.windows_executable());
        fs::write(&exe, "Next").unwrap();
        let key = format!(r"Software\{NEXT_KEY}");
        for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            assert_eq!(installed_next(), Some(NextApp::Missing));
            set(root, &key, "InstallLocation", next.to_str().unwrap());
            assert_eq!(installed_next(), Some(NextApp::Installed(exe.clone())));
            let pdf = next.join("notes.pdf");
            fs::write(&pdf, b"mine").unwrap();
            assert_eq!(installed_next(), Some(NextApp::CheckFolder(next.clone())));
            assert_eq!(fs::read(&pdf).unwrap(), b"mine");
            fs::remove_file(pdf).unwrap();
            set(root, &key, "InstallLocation", exe.to_str().unwrap());
            assert_eq!(installed_next(), Some(NextApp::Unreadable(exe.clone())));
            assert_eq!(fs::read(&exe).unwrap(), b"Next");
            delete(root, &key);
        }
        assert!(!setup_unfinished());

        // A setup was cut between its two moves.
        let key = format!(r"Software\{STABLE_KEY}");
        let record = format!("{key}-setup");
        set(HKEY_CURRENT_USER, &record, "Folder", ours.to_str().unwrap());
        assert!(setup_unfinished());

        // Another cut left only the version that must return.
        delete(HKEY_CURRENT_USER, &record);
        let aside = folder.path().join("ours.old-1");
        let back = format!(r"{record}\Back");
        set(HKEY_CURRENT_USER, &back, aside.to_str().unwrap(), "unknown");
        assert!(setup_unfinished());

        // What the setup still wants to clear needs no setup to stay.
        delete(HKEY_CURRENT_USER, &record);
        let folders = format!(r"{record}\Folders");
        set(HKEY_CURRENT_USER, &folders, aside.to_str().unwrap(), "");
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

        drop(registry);
    }
}
