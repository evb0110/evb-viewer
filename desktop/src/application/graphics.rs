//! Whether Windows draws with the graphics driver. A driver that cannot make
//! or keep a window's device is replaced inside GPUI's renderer. One that ends
//! the process leaves this module's marker: the next start runs once in
//! software and the start after tries the driver again. Only a second crash
//! with the same driver version keeps software drawing until the driver
//! version changes. An unfinished start (power cut or force quit) leaves no
//! marker and tries the driver again at once.
#[cfg(windows)]
use gpui::App;
#[cfg(windows)]
use gpui_platform_windows::graphics_fallback as fallback;
use std::{fs, path::Path};

/// Runs that file's tests with ours, on every system: a dependency's own are not run.
#[cfg(test)]
#[allow(dead_code)]
#[path = "../../vendor/gpui_renderer_d3d11/src/software.rs"]
mod software;

/// Runs the Windows demand-driven vsync waker tests on every system.
#[cfg(test)]
#[allow(dead_code)]
#[path = "../../vendor/gpui_platform_windows/src/vsync_wake.rs"]
mod windows_vsync_wake;

const FILE: &str = ".graphics-start";
const ONCE: &str = "once";
const SOFT: &str = "soft";
const RETRY: &str = "retry";
const TWICE: &str = "twice";
const KEEP: &str = "keep";

#[derive(Debug, PartialEq, Eq)]
enum Draw {
    /// Try the graphics card. `retry` is true on the second chance after one failure.
    WithDriver {
        retry: bool,
    },
    InSoftware {
        notice: bool,
    },
}

fn record(marker: &Path, tag: &str, driver: Option<&str>) {
    let line = format!("{tag} {}", driver.unwrap_or(""));
    if let Err(error) = fs::write(marker, line) {
        crate::app_log::error(&format!("the start of drawing is not recorded: {error}"));
    }
}

/// Decides how this start draws from any crash marker left by `driver`.
fn begin(marker: &Path, driver: Option<&str>) -> Draw {
    let found = fs::read_to_string(marker).unwrap_or_default();
    let same = |stored: &str| driver == Some(stored) || (driver.is_none() && stored.is_empty());
    match found.split_once(' ') {
        Some((ONCE, stored)) if same(stored) => {
            record(marker, RETRY, driver);
            Draw::InSoftware { notice: true }
        }
        Some((SOFT, stored)) if same(stored) => {
            record(marker, RETRY, driver);
            Draw::InSoftware { notice: false }
        }
        Some((RETRY, stored)) if same(stored) => {
            let _ = fs::remove_file(marker);
            Draw::WithDriver { retry: true }
        }
        Some((TWICE, stored)) if driver.is_some() && same(stored) => {
            record(marker, KEEP, driver);
            Draw::InSoftware { notice: true }
        }
        Some((KEEP, stored)) if driver.is_some() && same(stored) => {
            Draw::InSoftware { notice: false }
        }
        Some((TWICE, stored)) if driver.is_none() && stored.is_empty() => {
            // Without a driver version we cannot tell when it changes, so do not lock forever.
            record(marker, RETRY, None);
            Draw::InSoftware { notice: true }
        }
        _ => {
            let _ = fs::remove_file(marker);
            Draw::WithDriver { retry: false }
        }
    }
}

#[cfg(windows)]
static MARKER: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// The message for a start that neither the driver nor Windows can draw. A
/// panic hook reads it, so it is chosen before. Diagnostic runs have none.
#[cfg(windows)]
static CANNOT_DRAW: std::sync::OnceLock<(String, String)> = std::sync::OnceLock::new();

/// Runs before GPUI touches the driver. The receiver hears once when it is given up.
#[cfg(windows)]
pub(super) fn prepare(
    profile: Option<&Path>,
    strings: &crate::shell::catalog::Strings,
) -> futures::channel::mpsc::UnboundedReceiver<()> {
    let (tx, rx) = futures::channel::mpsc::unbounded();
    simulate();
    let mut on_failure = None;
    if let Some(profile) = profile {
        let _ = CANNOT_DRAW.set((
            strings.text("errors.runtime.startupTitle").to_owned(),
            strings.text(CANNOT_DRAW_KEY).to_owned(),
        ));
        let marker = MARKER.get_or_init(|| profile.join(FILE));
        let driver = fallback::driver_version();
        match begin(marker, driver.as_deref()) {
            Draw::WithDriver { retry } => {
                let crash_tag = if retry { TWICE } else { ONCE };
                crash::watch(
                    marker,
                    format!("{crash_tag} {}", driver.as_deref().unwrap_or("")),
                );
                let soft_tag = if retry && driver.is_some() {
                    KEEP
                } else {
                    SOFT
                };
                on_failure = Some((marker.clone(), soft_tag, driver));
            }
            Draw::InSoftware { notice } => {
                fallback::draw_in_software();
                if notice {
                    let _ = tx.unbounded_send(());
                }
            }
        }
    }
    fallback::on_driver_failure(move || {
        if let Some((marker, tag, driver)) = &on_failure {
            record(marker, tag, driver.as_deref());
        }
        let _ = tx.unbounded_send(());
    });
    rx
}

#[cfg(windows)]
pub(super) const CANNOT_DRAW_KEY: &str = "errors.runtime.cannotDraw";

/// Whether a window that did not open failed in software too. The next start
/// tries the driver again, as the user may have repaired it by then.
#[cfg(windows)]
pub(super) fn software_failed() -> bool {
    let failed = fallback::draws_in_software();
    if failed {
        forget();
    }
    failed
}

#[cfg(windows)]
fn forget() {
    if let Some(marker) = MARKER.get() {
        let _ = fs::remove_file(marker);
    }
}

/// GPUI panics when no device can be made at all, before there is a window to
/// tell it in. Called by the panic hook.
#[cfg(windows)]
pub(crate) fn report_panic(info: &std::panic::PanicHookInfo<'_>) {
    if let Some((title, description)) = CANNOT_DRAW.get()
        && info
            .payload_as_str()
            .is_some_and(|text| text.starts_with("failed to initialize graphics"))
    {
        forget();
        super::startup::dialog(title, description);
    }
}

/// Tells the user once if the graphics driver failed.
#[cfg(windows)]
pub(super) fn watch(mut failed: futures::channel::mpsc::UnboundedReceiver<()>, cx: &mut App) {
    use futures::StreamExt as _;
    cx.spawn(async move |cx| {
        if failed.next().await.is_some() {
            cx.update(|cx| {
                let text = cx
                    .global::<crate::shell::settings::Settings>()
                    .active
                    .strings
                    .text("errors.workspace.graphicsDriverFailed")
                    .to_owned();
                crate::workspace::session::add_lasting_notice(text, cx);
            });
        }
    })
    .detach();
}

/// Imitates a failing driver when a drill of an unpackaged build asks for it.
#[cfg(windows)]
pub(crate) fn simulate() {
    match crate::store::drill::fault() {
        Some("graphics:window") => fallback::simulate(fallback::Drill::Window),
        Some("graphics:loss") => fallback::simulate(fallback::Drill::Loss),
        Some("graphics:none") => fallback::simulate(fallback::Drill::Everything),
        _ => {}
    }
}

/// Whether a module belongs to Direct3D or to the part of a graphics driver
/// that runs inside the app.
fn draws(module: &[u16]) -> bool {
    const NAMES: [&str; 14] = [
        "d3d11.dll",
        "dxgi.dll",
        // NVIDIA
        "nvwgf2",
        "nvldumd",
        "nvgpucomp",
        // AMD
        "atidx",
        "aticfx",
        "amdxx",
        "amdxn",
        // Intel
        "igd",
        "igc",
        // Qualcomm, VMware, VirtualBox
        "qcdx",
        "vm3dum",
        "vboxdx",
    ];
    let file = module
        .rsplit(|unit| *unit == u16::from(b'\\'))
        .next()
        .unwrap_or_default();
    NAMES.iter().any(|name| {
        file.len() >= name.len()
            && name.bytes().zip(file).all(|(byte, unit)| {
                u8::try_from(*unit).is_ok_and(|u| u.eq_ignore_ascii_case(&byte))
            })
    })
}

/// A driver can end the process at startup or while drawing later.
#[cfg(windows)]
mod crash {
    use super::{draws, fallback};
    use std::{ffi::c_void, os::windows::ffi::OsStrExt as _, path::Path, ptr, sync::OnceLock};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, GENERIC_WRITE, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL, WriteFile},
        System::{
            Diagnostics::Debug::{
                EXCEPTION_POINTERS, LPTOP_LEVEL_EXCEPTION_FILTER, RtlCaptureStackBackTrace,
                SetUnhandledExceptionFilter,
            },
            LibraryLoader::{
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
                GetModuleHandleExW,
            },
        },
    };

    static PATH: OnceLock<Vec<u16>> = OnceLock::new();
    static NOTE: OnceLock<Vec<u8>> = OnceLock::new();
    static PREVIOUS: OnceLock<LPTOP_LEVEL_EXCEPTION_FILTER> = OnceLock::new();

    /// Leaves `note` in `marker` when the driver ends the app.
    pub(super) fn watch(marker: &Path, note: String) {
        let _ = NOTE.set(note.into_bytes());
        let path = marker.as_os_str().encode_wide().chain([0]).collect();
        if PATH.set(path).is_ok() {
            // SAFETY: `ended` lives as long as the process and fits the filter type.
            let _ = PREVIOUS.set(unsafe { SetUnhandledExceptionFilter(Some(ended)) });
        }
    }

    /// Runs in a process that is already broken: it neither allocates nor locks.
    unsafe extern "system" fn ended(exception: *const EXCEPTION_POINTERS) -> i32 {
        if !fallback::draws_in_software() && unsafe { while_drawing(exception) } {
            note();
        }
        match PREVIOUS.get() {
            // SAFETY: the system passes the same pointer to every filter.
            Some(Some(previous)) => unsafe { previous(exception) },
            // EXCEPTION_CONTINUE_SEARCH: Windows reports and ends the app as before.
            _ => 0,
        }
    }

    /// SAFETY: `exception` comes from the system and lives through the filter.
    unsafe fn while_drawing(exception: *const EXCEPTION_POINTERS) -> bool {
        // SAFETY: the system fills both records before it calls the filter.
        let at = unsafe { (*(*exception).ExceptionRecord).ExceptionAddress };
        let mut frames = [ptr::null_mut::<c_void>(); 62];
        // SAFETY: the buffer holds the number of frames asked for.
        let count = unsafe {
            RtlCaptureStackBackTrace(0, frames.len() as u32, frames.as_mut_ptr(), ptr::null_mut())
        };
        belongs_to_drawing(at)
            || frames[..usize::from(count)]
                .iter()
                .any(|frame| belongs_to_drawing(*frame))
    }

    fn belongs_to_drawing(address: *mut c_void) -> bool {
        let mut module = ptr::null_mut();
        let mut path = [0; 512];
        // SAFETY: with FROM_ADDRESS the name is only an address to look up, and
        // the path buffer is as long as stated.
        let length = unsafe {
            if GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                address.cast_const().cast(),
                &mut module,
            ) == 0
            {
                return false;
            }
            GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32)
        };
        draws(&path[..(length as usize).min(path.len())])
    }

    fn note() {
        let (Some(path), Some(note)) = (PATH.get(), NOTE.get()) else {
            return;
        };
        // SAFETY: the path is NUL terminated, and the handle is closed once.
        unsafe {
            let file = CreateFileW(
                path.as_ptr(),
                GENERIC_WRITE,
                0,
                ptr::null(),
                CREATE_ALWAYS,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            );
            if file != INVALID_HANDLE_VALUE {
                let mut written = 0;
                WriteFile(
                    file,
                    note.as_ptr(),
                    note.len() as u32,
                    &mut written,
                    ptr::null_mut(),
                );
                CloseHandle(file);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const V1: Option<&str> = Some("10de:2504:31.0.15.4633");
    const V2: Option<&str> = Some("10de:2504:32.0.15.6070");

    #[test]
    fn only_direct3d_and_graphics_drivers_draw() {
        let draws = |path: &str| draws(&path.encode_utf16().collect::<Vec<_>>());
        for path in [
            r"C:\Windows\SYSTEM32\D3D11.dll",
            r"C:\Windows\System32\DriverStore\FileRepository\nv_dispi.inf_amd64_1\nvwgf2umx.dll",
            r"C:\Windows\System32\DriverStore\FileRepository\iigd_dxgi\igd10iumd64.dll",
        ] {
            assert!(draws(path), "{path}");
        }
        for path in [
            "",
            r"C:\Windows\System32\ntdll.dll",
            r"C:\Windows\System32\DriverStore\FileRepository\printer\render.dll",
            r"C:\igd\EVB Viewer.exe",
            r"C:\é\dxg",
        ] {
            assert!(!draws(path), "{path}");
        }
    }

    #[test]
    fn an_unfinished_start_tries_the_driver_again_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join(FILE);
        assert_eq!(begin(&marker, V1), Draw::WithDriver { retry: false });
        assert!(!marker.exists());
        // Power cut or force quit leaves no marker; the next start tries the driver at once.
        assert_eq!(begin(&marker, V1), Draw::WithDriver { retry: false });
        // Legacy markers from older versions also try the driver again.
        for old in ["starting", "software", "crashed"] {
            fs::write(&marker, old).unwrap();
            assert_eq!(begin(&marker, V1), Draw::WithDriver { retry: false });
            assert!(!marker.exists());
        }
    }

    #[test]
    fn one_driver_crash_gives_one_software_run_then_one_retry_before_keeping_software() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join(FILE);
        // First real driver crash -> one software run with notice, then one retry.
        record(&marker, ONCE, V1);
        assert_eq!(begin(&marker, V1), Draw::InSoftware { notice: true });
        assert_eq!(begin(&marker, V1), Draw::WithDriver { retry: true });
        assert!(!marker.exists());
        // If that retry finishes (or is power-cut) without crashing, future starts are clean.
        assert_eq!(begin(&marker, V1), Draw::WithDriver { retry: false });

        // Second crash on the retry run -> keeps software drawing until the driver version changes.
        record(&marker, TWICE, V1);
        assert_eq!(begin(&marker, V1), Draw::InSoftware { notice: true });
        for _ in 0..3 {
            assert_eq!(begin(&marker, V1), Draw::InSoftware { notice: false });
        }
        // Driver update resets software drawing and tries the new driver.
        assert_eq!(begin(&marker, V2), Draw::WithDriver { retry: false });
        assert!(!marker.exists());
    }

    #[test]
    fn in_process_driver_failure_retries_once_then_keeps_software_until_driver_changes() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join(FILE);
        record(&marker, SOFT, V1);
        assert_eq!(begin(&marker, V1), Draw::InSoftware { notice: false });
        assert_eq!(begin(&marker, V1), Draw::WithDriver { retry: true });
        record(&marker, KEEP, V1);
        assert_eq!(begin(&marker, V1), Draw::InSoftware { notice: false });
        assert_eq!(begin(&marker, V2), Draw::WithDriver { retry: false });
    }

    #[test]
    fn missing_driver_version_runs_software_once_without_locking_forever() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join(FILE);
        record(&marker, TWICE, None);
        assert_eq!(begin(&marker, None), Draw::InSoftware { notice: true });
        assert_eq!(begin(&marker, None), Draw::WithDriver { retry: true });
    }

    #[cfg(windows)]
    mod processes {
        use super::super::*;
        use crate::shell::catalog::Strings;
        use std::{
            process::{Child, Command},
            time::{Duration, Instant},
        };
        use windows_sys::Win32::{
            System::LibraryLoader::LoadLibraryW,
            UI::WindowsAndMessaging::{
                FindWindowExW, FindWindowW, PostMessageW, SendMessageW, WM_CLOSE, WM_GETTEXT,
            },
        };

        const PROFILE: &str = "EVB_GRAPHICS_PROFILE";
        const FAULT: &str = "EVB_GRAPHICS_FAULT";

        fn child(name: &str, profile: &Path) -> Command {
            let mut child = Command::new(std::env::current_exe().unwrap());
            child
                .args(["--ignored", "--exact"])
                .arg(format!("application::graphics::tests::processes::{name}"))
                .env(PROFILE, profile)
                .env_remove("EVB_NEXT_FAULT");
            child
        }

        fn prepared() -> futures::channel::mpsc::UnboundedReceiver<()> {
            let profile = std::path::PathBuf::from(std::env::var_os(PROFILE).unwrap());
            prepare(Some(&profile), &Strings::default())
        }

        #[test]
        #[ignore = "started by the crash test"]
        fn crash_child() {
            let _failed = prepared();
            let address = if std::env::var(FAULT).unwrap() == "driver" {
                let name: Vec<_> = "d3d11.dll\0".encode_utf16().collect();
                // SAFETY: the name is NUL terminated.
                unsafe { LoadLibraryW(name.as_ptr()) as usize }
            } else {
                16
            };
            assert_ne!(address, 0);
            // SAFETY: none. The start of a module is no code, nor is address 16,
            // so the call ends the process there.
            unsafe {
                std::mem::transmute::<*const (), extern "system" fn()>(address as *const ())()
            };
        }

        #[test]
        fn a_driver_that_ends_a_running_app_is_not_used_at_the_next_start() {
            let driver = fallback::driver_version();
            for (fault, next) in [
                ("driver", Draw::InSoftware { notice: true }),
                ("app", Draw::WithDriver { retry: false }),
            ] {
                let dir = tempfile::tempdir().unwrap();
                let output = child("crash_child", dir.path())
                    .env(FAULT, fault)
                    .output()
                    .unwrap();
                assert_eq!(
                    output.status.code(),
                    Some(windows_sys::Win32::Foundation::STATUS_ACCESS_VIOLATION),
                    "{output:?}"
                );
                assert_eq!(begin(&dir.path().join(FILE), driver.as_deref()), next);
            }
        }

        #[test]
        #[ignore = "started by the message test"]
        fn no_drawing_child() {
            let _failed = prepared();
            std::panic::set_hook(Box::new(|info| {
                report_panic(info);
                std::process::exit(70);
            }));
            gpui_platform::application().run(|_| std::process::exit(0));
        }

        /// Reads the texts of the message box and closes it.
        fn answer(child: &mut Child, title: &str) -> String {
            let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<_>>();
            let (title, class) = (wide(title), wide("Static"));
            let end = Instant::now() + Duration::from_secs(60);
            while Instant::now() < end && child.try_wait().unwrap().is_none() {
                let mut texts = String::new();
                // SAFETY: the names are NUL terminated, the buffer is as long as
                // stated, and a window that is gone makes each call fail.
                unsafe {
                    let dialog = FindWindowW(std::ptr::null(), title.as_ptr());
                    let mut part = std::ptr::null_mut();
                    while !dialog.is_null() {
                        part = FindWindowExW(dialog, part, class.as_ptr(), std::ptr::null());
                        if part.is_null() {
                            break;
                        }
                        let mut text = [0u16; 1024];
                        let length =
                            SendMessageW(part, WM_GETTEXT, text.len(), text.as_mut_ptr() as isize);
                        texts += &String::from_utf16_lossy(&text[..length as usize]);
                    }
                    if !texts.is_empty() {
                        PostMessageW(dialog, WM_CLOSE, 0, 0);
                        return texts;
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = child.kill();
            panic!("no message box");
        }

        #[test]
        fn a_start_that_nothing_can_draw_says_so_and_tries_the_driver_next_time() {
            let dir = tempfile::tempdir().unwrap();
            let mut child = child("no_drawing_child", dir.path())
                .env("EVB_NEXT_FAULT", "graphics:none")
                .spawn()
                .unwrap();
            let strings = Strings::default();
            let said = answer(&mut child, strings.text("errors.runtime.startupTitle"));
            assert_eq!(said, strings.text(CANNOT_DRAW_KEY));
            assert_eq!(child.wait().unwrap().code(), Some(70));
            assert!(!dir.path().join(FILE).exists());
        }
    }
}
