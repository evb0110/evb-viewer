//! Whether Windows draws with the graphics driver. A driver that cannot make
//! or keep a window's device is replaced inside GPUI's renderer. One that ends
//! the process, at the start or later, leaves this module's marker, and the
//! next start does without it.
#[cfg(windows)]
use gpui::App;
#[cfg(windows)]
use gpui_platform_windows::graphics_fallback as fallback;
use std::{
    fs,
    path::Path,
    time::{Duration, SystemTime},
};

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
const STARTING: &str = "starting";
const SOFTWARE: &str = "software";
const CRASHED: &str = "crashed";
/// The driver gets another chance after this, as it may have been repaired.
const RETRY_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
/// A driver that draws this long after the first window has started well.
#[cfg(windows)]
const SETTLE: Duration = Duration::from_secs(2);

/// Why the app draws without the driver, for the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reason {
    DriverFailed,
    /// The last start ended before it was done. The driver may have done that, or a power cut.
    StartUnfinished,
}

impl Reason {
    fn text(self) -> &'static str {
        match self {
            Self::DriverFailed => "errors.workspace.graphicsDriverFailed",
            Self::StartUnfinished => "errors.workspace.graphicsStartUnfinished",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Draw {
    WithDriver,
    InSoftware { news: Option<Reason> },
}

/// Notes that a start is under way and says how it should draw.
fn begin(marker: &Path, now: SystemTime) -> Draw {
    let found = fs::read_to_string(marker).unwrap_or_default();
    let recent = || {
        fs::metadata(marker)
            .and_then(|file| file.modified())
            .is_ok_and(|written| {
                now.duration_since(written)
                    .is_ok_and(|age| age < RETRY_AFTER)
            })
    };
    if found == SOFTWARE && recent() {
        return Draw::InSoftware { news: None };
    }
    let news = match &*found {
        CRASHED => Some(Reason::DriverFailed),
        STARTING => Some(Reason::StartUnfinished),
        _ => None,
    };
    if let Err(error) = fs::write(marker, news.map_or(STARTING, |_| SOFTWARE)) {
        crate::app_log::error(&format!("the start of drawing is not recorded: {error}"));
    }
    if news.is_some() {
        Draw::InSoftware { news }
    } else {
        Draw::WithDriver
    }
}

/// Ends what `begin` noted. A driver given up during this start stays so for a day.
fn settle(marker: &Path, in_software: bool) {
    if fs::read_to_string(marker).is_ok_and(|found| found == STARTING) {
        let _ = if in_software {
            fs::write(marker, SOFTWARE)
        } else {
            fs::remove_file(marker)
        };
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
) -> futures::channel::mpsc::UnboundedReceiver<Reason> {
    let (tx, rx) = futures::channel::mpsc::unbounded();
    simulate();
    if let Some(profile) = profile {
        let _ = CANNOT_DRAW.set((
            strings.text("errors.runtime.startupTitle").to_owned(),
            strings.text(CANNOT_DRAW_KEY).to_owned(),
        ));
        let marker = MARKER.get_or_init(|| profile.join(FILE));
        match begin(marker, SystemTime::now()) {
            Draw::WithDriver => {
                crash::watch(marker);
                crate::store::drill::crash_at("graphics:crash");
            }
            Draw::InSoftware { news } => {
                fallback::draw_in_software();
                if let Some(reason) = news {
                    let _ = tx.unbounded_send(reason);
                }
            }
        }
    }
    fallback::on_driver_failure(move || {
        let _ = tx.unbounded_send(Reason::DriverFailed);
    });
    rx
}

/// Called when the start has gone well or the app ends in order.
#[cfg(windows)]
pub(super) fn settled() {
    if let Some(marker) = MARKER.get() {
        settle(marker, fallback::draws_in_software());
    }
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
/// tell it in. Called by the panic hook, after `settled`.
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

/// Watches the first seconds of drawing and tells the user once if the driver failed.
#[cfg(windows)]
pub(super) fn watch(mut failed: futures::channel::mpsc::UnboundedReceiver<Reason>, cx: &mut App) {
    use futures::StreamExt as _;
    cx.spawn(async move |cx| {
        cx.background_executor().timer(SETTLE).await;
        settled();
        if let Some(reason) = failed.next().await {
            cx.update(|cx| {
                let text = cx
                    .global::<crate::shell::settings::Settings>()
                    .active
                    .strings
                    .text(reason.text())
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

/// A driver can also end the process long after a good start.
#[cfg(windows)]
mod crash {
    use super::{CRASHED, draws, fallback};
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
    static PREVIOUS: OnceLock<LPTOP_LEVEL_EXCEPTION_FILTER> = OnceLock::new();

    /// Leaves word in `marker` when the driver ends the app.
    pub(super) fn watch(marker: &Path) {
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
        let Some(path) = PATH.get() else { return };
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
                    CRASHED.as_ptr(),
                    CRASHED.len() as u32,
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
    fn a_start_that_ended_while_drawing_is_followed_by_a_day_in_software() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join(FILE);
        let now = SystemTime::now() + Duration::from_secs(1);
        assert_eq!(begin(&marker, now), Draw::WithDriver);
        // The process ended here.
        assert_eq!(
            begin(&marker, now),
            Draw::InSoftware {
                news: Some(Reason::StartUnfinished)
            }
        );
        settle(&marker, true);
        assert_eq!(begin(&marker, now), Draw::InSoftware { news: None });
        settle(&marker, true);
        assert_eq!(begin(&marker, now + RETRY_AFTER), Draw::WithDriver);
    }

    /// The marker of a start that was cut off says nothing of the driver. The one the crash filter writes does.
    #[test]
    fn only_a_driver_that_crashed_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join(FILE);
        for (found, reason) in [
            (STARTING, Reason::StartUnfinished),
            (CRASHED, Reason::DriverFailed),
        ] {
            fs::write(&marker, found).unwrap();
            let draw = begin(&marker, SystemTime::now());
            assert_eq!(draw, Draw::InSoftware { news: Some(reason) });
            assert_eq!(fs::read_to_string(&marker).unwrap(), SOFTWARE);
        }
    }

    #[test]
    fn a_good_start_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join(FILE);
        for _ in 0..2 {
            assert_eq!(begin(&marker, SystemTime::now()), Draw::WithDriver);
            settle(&marker, false);
            assert!(!marker.exists());
        }
    }

    #[test]
    fn a_driver_given_up_during_the_start_is_not_tried_at_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join(FILE);
        let now = SystemTime::now() + Duration::from_secs(1);
        assert_eq!(begin(&marker, now), Draw::WithDriver);
        settle(&marker, true);
        assert_eq!(begin(&marker, now), Draw::InSoftware { news: None });
    }

    #[cfg(windows)]
    mod processes {
        use super::super::*;
        use crate::shell::catalog::Strings;
        use std::{
            process::{Child, Command},
            time::Instant,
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

        fn prepared() -> futures::channel::mpsc::UnboundedReceiver<Reason> {
            let profile = std::path::PathBuf::from(std::env::var_os(PROFILE).unwrap());
            prepare(Some(&profile), &Strings::default())
        }

        #[test]
        #[ignore = "started by the crash test"]
        fn crash_child() {
            let _failed = prepared();
            settled();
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
            for (fault, next) in [
                (
                    "driver",
                    Draw::InSoftware {
                        news: Some(Reason::DriverFailed),
                    },
                ),
                ("app", Draw::WithDriver),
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
                assert_eq!(begin(&dir.path().join(FILE), SystemTime::now()), next);
            }
        }

        #[test]
        #[ignore = "started by the message test"]
        fn no_drawing_child() {
            let _failed = prepared();
            std::panic::set_hook(Box::new(|info| {
                settled();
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
