//! Whether Windows draws with the graphics driver. A driver that cannot make
//! or keep a window's device is replaced inside GPUI's renderer. One that ends
//! the process leaves this module's marker: the next start runs once in
//! software and the start after tries the driver again. Only a second crash
//! with the same driver version keeps software drawing until the driver
//! version changes. A start marker stays until the first picture is shown: one
//! unfinished start (power cut, force quit) tries the driver again at once,
//! while a second unfinished start in a row runs once in software before trying
//! the driver again.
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
const STARTING: &str = "starting";
const STARTING_AGAIN: &str = "starting2";
const ONCE: &str = "once";
const SOFT: &str = "soft";
const RETRY: &str = "retry";
const TWICE: &str = "twice";
const KEEP: &str = "keep";

/// Why the app draws without the driver, for the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reason {
    DriverFailed,
    /// Two starts in a row ended before the first picture was shown.
    StartUnfinished,
}

#[cfg(windows)]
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
    /// Try the graphics card. `prior` names the driver that failed once before this retry.
    WithDriver {
        prior: Option<String>,
    },
    InSoftware {
        news: Option<Reason>,
    },
}

fn record(marker: &Path, tag: &str, driver: Option<&str>) {
    if let Err(error) = fs::write(marker, format!("{tag} {}", driver.unwrap_or(""))) {
        crate::app_log::error(&format!("the start of drawing is not recorded: {error}"));
    }
}

/// Tag to write when `current` fails after `prior`. Unknown or different drivers never lock.
fn failure_tag(prior: Option<&str>, current: Option<&str>, hard: bool) -> &'static str {
    let same = prior.is_some() && prior == current;
    match (same, hard) {
        (true, true) => TWICE,
        (true, false) => KEEP,
        (false, true) => ONCE,
        (false, false) => SOFT,
    }
}

/// Decides how this start draws from any marker and marks the start in progress
/// whenever the driver will be tried. Queries `current_drivers` only when a
/// marker names a driver, so clean and unfinished starts pay no DXGI cost.
fn begin(marker: &Path, current_drivers: impl FnOnce() -> Vec<String>) -> Draw {
    let found = fs::read_to_string(marker).unwrap_or_default();
    let (tag, stored) = found.split_once(' ').unwrap_or((found.as_str(), ""));
    let known = !stored.is_empty();
    let valid = matches!(tag, ONCE | SOFT | RETRY | TWICE | KEEP);
    let installed = valid && known && current_drivers().iter().any(|driver| driver == stored);
    match tag {
        STARTING => {
            record(marker, STARTING_AGAIN, None);
            Draw::WithDriver { prior: None }
        }
        STARTING_AGAIN => {
            record(marker, RETRY, None);
            Draw::InSoftware {
                news: Some(Reason::StartUnfinished),
            }
        }
        ONCE | SOFT if !known || installed => {
            record(marker, RETRY, known.then_some(stored));
            Draw::InSoftware {
                news: (tag == ONCE).then_some(Reason::DriverFailed),
            }
        }
        RETRY if !known || installed => {
            record(marker, STARTING, None);
            Draw::WithDriver {
                prior: known.then(|| stored.to_owned()),
            }
        }
        TWICE if installed => {
            record(marker, KEEP, Some(stored));
            Draw::InSoftware {
                news: Some(Reason::DriverFailed),
            }
        }
        KEEP if installed => Draw::InSoftware { news: None },
        _ => {
            record(marker, STARTING, None);
            Draw::WithDriver { prior: None }
        }
    }
}

/// Removes the start marker once the first picture is shown or the app ends in
/// order. Any crash or fallback marker written during this start stays.
fn settle(marker: &Path) {
    if let Ok(found) = fs::read_to_string(marker) {
        let tag = found.split_once(' ').map_or(found.as_str(), |(tag, _)| tag);
        if matches!(tag, STARTING | STARTING_AGAIN) {
            let _ = fs::remove_file(marker);
        }
    }
}

#[cfg(windows)]
static MARKER: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// The message for a start that neither the driver nor Windows can draw. A
/// panic hook reads it, so it is chosen before. Diagnostic runs have none.
#[cfg(windows)]
static CANNOT_DRAW: std::sync::OnceLock<(String, String)> = std::sync::OnceLock::new();

#[cfg(windows)]
pub(super) struct Watch {
    failed: futures::channel::mpsc::UnboundedReceiver<Reason>,
    presented: futures::channel::mpsc::UnboundedReceiver<()>,
}

/// Runs before GPUI touches the driver. Clears the start marker after the first
/// picture is shown and notices once if the driver is given up.
#[cfg(windows)]
pub(super) fn prepare(profile: Option<&Path>, strings: &crate::shell::catalog::Strings) -> Watch {
    let (tx, failed) = futures::channel::mpsc::unbounded();
    let (presented_tx, presented) = futures::channel::mpsc::unbounded();
    simulate();
    let mut on_failure = None;
    if let Some(profile) = profile {
        let _ = CANNOT_DRAW.set((
            strings.text("errors.runtime.startupTitle").to_owned(),
            strings.text(CANNOT_DRAW_KEY).to_owned(),
        ));
        let marker = MARKER.get_or_init(|| profile.join(FILE));
        match begin(marker, fallback::driver_versions) {
            Draw::WithDriver { prior } => {
                crash::watch(marker);
                let prior_for_adapter = prior.clone();
                fallback::on_adapter_driver(move |driver| {
                    crash::set_driver(
                        failure_tag(prior_for_adapter.as_deref(), driver, true),
                        driver,
                    );
                });
                fallback::on_first_present(move || {
                    let _ = presented_tx.unbounded_send(());
                });
                crate::store::drill::crash_at("graphics:crash");
                on_failure = Some((marker.clone(), prior));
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
        if let Some((marker, prior)) = &on_failure {
            let current = crash::current_driver();
            record(
                marker,
                failure_tag(prior.as_deref(), current.as_deref(), false),
                current.as_deref(),
            );
        }
        let _ = tx.unbounded_send(Reason::DriverFailed);
    });
    Watch { failed, presented }
}

/// Called when the first picture is shown, or when the app ends in order or panics.
#[cfg(windows)]
pub(super) fn settled() {
    if let Some(marker) = MARKER.get() {
        settle(marker);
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

/// Clears the start marker after the first picture is shown and tells the user
/// once if the graphics driver failed or two starts did not finish.
#[cfg(windows)]
pub(super) fn watch(watch: Watch, cx: &mut App) {
    use futures::StreamExt as _;
    let Watch {
        mut failed,
        mut presented,
    } = watch;
    cx.background_executor()
        .spawn(async move {
            if presented.next().await.is_some() {
                settled();
            }
        })
        .detach();
    cx.spawn(async move |cx| {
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

/// A driver can end the process at startup or while drawing later.
#[cfg(windows)]
mod crash {
    use super::{ONCE, draws, fallback};
    use std::{
        ffi::c_void,
        os::windows::ffi::OsStrExt as _,
        path::Path,
        ptr,
        sync::{
            Mutex, OnceLock,
            atomic::{AtomicU8, AtomicUsize, Ordering},
        },
    };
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

    const NOTE_CAP: usize = 96;
    static PATH: OnceLock<Vec<u16>> = OnceLock::new();
    static NOTES: [[AtomicU8; NOTE_CAP]; 2] = [const { [const { AtomicU8::new(0) }; NOTE_CAP] }; 2];
    static LENS: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
    static ACTIVE: AtomicUsize = AtomicUsize::new(0);
    static WRITE_LOCK: Mutex<()> = Mutex::new(());
    static PREVIOUS: OnceLock<LPTOP_LEVEL_EXCEPTION_FILTER> = OnceLock::new();

    /// Leaves `<tag> <driver>` in `marker` when the driver ends the app.
    pub(super) fn watch(marker: &Path) {
        set_driver(ONCE, None);
        let path = marker.as_os_str().encode_wide().chain([0]).collect();
        if PATH.set(path).is_ok() {
            // SAFETY: `ended` lives as long as the process and fits the filter type.
            let _ = PREVIOUS.set(unsafe { SetUnhandledExceptionFilter(Some(ended)) });
        }
    }

    /// Updates the lock-free crash note when `get_adapter` selects a hardware adapter.
    pub(super) fn set_driver(tag: &str, driver: Option<&str>) {
        let _guard = WRITE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let text = format!("{tag} {}", driver.unwrap_or(""));
        let next = ACTIVE.load(Ordering::Relaxed) ^ 1;
        let len = text.len().min(NOTE_CAP);
        for (slot, &byte) in NOTES[next].iter().zip(&text.as_bytes()[..len]) {
            slot.store(byte, Ordering::Relaxed);
        }
        LENS[next].store(len, Ordering::Release);
        ACTIVE.store(next, Ordering::Release);
    }

    fn load_note(buf: &mut [u8; NOTE_CAP]) -> usize {
        let idx = ACTIVE.load(Ordering::Acquire);
        let len = LENS[idx].load(Ordering::Acquire).min(NOTE_CAP);
        for (dst, src) in buf[..len].iter_mut().zip(&NOTES[idx][..len]) {
            *dst = src.load(Ordering::Relaxed);
        }
        len
    }

    /// Active hardware adapter identity last recorded by `set_driver`, if known.
    pub(super) fn current_driver() -> Option<String> {
        let mut buf = [0u8; NOTE_CAP];
        let len = load_note(&mut buf);
        let (_, driver) = std::str::from_utf8(&buf[..len]).ok()?.split_once(' ')?;
        (!driver.is_empty()).then(|| driver.to_owned())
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
        let Some(path) = PATH.get() else {
            return;
        };
        let mut buf = [0u8; NOTE_CAP];
        let len = load_note(&mut buf);
        if len == 0 {
            return;
        }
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
                    buf.as_ptr(),
                    len as u32,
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

    const GPU1: &str = "8086:46a6:31.0.101.4502";
    const V1: &str = "10de:2504:31.0.15.4633";
    const V2: &str = "10de:2504:32.0.15.6070";

    fn list(drivers: &'static [&'static str]) -> impl FnOnce() -> Vec<String> {
        move || drivers.iter().map(|driver| (*driver).to_owned()).collect()
    }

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
    fn an_unfinished_start_tries_the_driver_again_at_once_without_querying_dxgi() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join(FILE);
        let mut queries = 0;
        let mut no_dxgi = |marker: &Path| {
            begin(marker, || {
                queries += 1;
                vec![V1.to_owned()]
            })
        };
        // Clean start writes a start marker and removes it once settled.
        assert_eq!(no_dxgi(&marker), Draw::WithDriver { prior: None });
        assert!(marker.exists());
        settle(&marker);
        assert!(!marker.exists());

        // First unfinished start (power cut / force quit): next start tries the driver at once.
        assert_eq!(no_dxgi(&marker), Draw::WithDriver { prior: None });
        assert_eq!(no_dxgi(&marker), Draw::WithDriver { prior: None });
        settle(&marker);
        assert!(!marker.exists());

        // Two unfinished starts in a row (hang / fastfail): one software run with notice,
        // settle leaves the retry marker intact, and the following start tries the driver again.
        assert_eq!(no_dxgi(&marker), Draw::WithDriver { prior: None });
        assert_eq!(no_dxgi(&marker), Draw::WithDriver { prior: None });
        assert_eq!(
            no_dxgi(&marker),
            Draw::InSoftware {
                news: Some(Reason::StartUnfinished),
            }
        );
        settle(&marker);
        assert!(marker.exists(), "settle must preserve the retry marker");
        assert_eq!(no_dxgi(&marker), Draw::WithDriver { prior: None });
        settle(&marker);
        assert!(!marker.exists());

        // Legacy markers from older versions also try the driver again without querying DXGI.
        for old in ["starting", "software", "crashed"] {
            fs::write(&marker, old).unwrap();
            assert_eq!(no_dxgi(&marker), Draw::WithDriver { prior: None });
            settle(&marker);
            assert!(!marker.exists());
        }
        assert_eq!(
            queries, 0,
            "clean and unfinished starts must not query DXGI"
        );
    }

    #[test]
    fn one_driver_crash_gives_one_software_run_then_one_retry_before_keeping_software() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join(FILE);
        // First real driver crash -> one software run with notice, then one retry carrying V1.
        record(&marker, ONCE, Some(V1));
        settle(&marker);
        assert_eq!(
            begin(&marker, list(&[V1])),
            Draw::InSoftware {
                news: Some(Reason::DriverFailed),
            }
        );
        assert_eq!(
            begin(&marker, list(&[V1])),
            Draw::WithDriver {
                prior: Some(V1.into())
            }
        );
        settle(&marker);
        assert!(!marker.exists());
        // If that retry finishes without crashing, future starts are clean.
        assert_eq!(
            begin(&marker, list(&[V1])),
            Draw::WithDriver { prior: None }
        );
        settle(&marker);

        // Second crash on the same driver -> keeps software drawing until its version changes.
        assert_eq!(failure_tag(Some(V1), Some(V1), true), TWICE);
        record(&marker, TWICE, Some(V1));
        settle(&marker);
        assert_eq!(
            begin(&marker, list(&[V1])),
            Draw::InSoftware {
                news: Some(Reason::DriverFailed),
            }
        );
        settle(&marker);
        assert_eq!(begin(&marker, list(&[V1])), Draw::InSoftware { news: None });
        assert_eq!(
            begin(&marker, list(&[V2])),
            Draw::WithDriver { prior: None }
        );
        settle(&marker);
        assert!(!marker.exists());
    }

    #[test]
    fn dual_gpu_and_unknown_drivers_only_lock_on_a_second_crash_of_the_same_driver() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join(FILE);
        // Different or unknown driver on retry counts as a first crash, never a lock.
        assert_eq!(failure_tag(Some(GPU1), Some(V1), true), ONCE);
        assert_eq!(failure_tag(Some(GPU1), Some(V1), false), SOFT);
        assert_eq!(failure_tag(Some(GPU1), None, true), ONCE);
        assert_eq!(failure_tag(None, None, true), ONCE);
        assert_eq!(failure_tag(None, Some(V1), false), SOFT);
        assert_eq!(failure_tag(Some(V1), Some(V1), false), KEEP);

        // Adapter 1 (GPU1) failed once; retry selected adapter 2 (V1) which failed once -> not locked.
        record(&marker, ONCE, Some(GPU1));
        assert_eq!(
            begin(&marker, list(&[GPU1, V1])),
            Draw::InSoftware {
                news: Some(Reason::DriverFailed),
            }
        );
        let Draw::WithDriver { prior } = begin(&marker, list(&[GPU1, V1])) else {
            panic!("expected retry");
        };
        record(
            &marker,
            failure_tag(prior.as_deref(), Some(V1), true),
            Some(V1),
        );
        assert_eq!(
            begin(&marker, list(&[GPU1, V1])),
            Draw::InSoftware {
                news: Some(Reason::DriverFailed),
            }
        );
        assert_eq!(
            begin(&marker, list(&[GPU1, V1])),
            Draw::WithDriver {
                prior: Some(V1.into())
            }
        );

        // Second crash on V1 locks until V1 updates, even while GPU1 is unchanged.
        record(&marker, failure_tag(Some(V1), Some(V1), false), Some(V1));
        settle(&marker);
        assert_eq!(
            begin(&marker, list(&[GPU1, V1])),
            Draw::InSoftware { news: None }
        );
        assert_eq!(
            begin(&marker, list(&[GPU1, V2])),
            Draw::WithDriver { prior: None }
        );

        // Unknown driver identity never locks across restarts.
        record(&marker, ONCE, None);
        assert_eq!(
            begin(&marker, list(&[V1])),
            Draw::InSoftware {
                news: Some(Reason::DriverFailed),
            }
        );
        assert_eq!(
            begin(&marker, list(&[V1])),
            Draw::WithDriver { prior: None }
        );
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

        fn prepared() -> Watch {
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
            for (fault, next) in [
                (
                    "driver",
                    Draw::InSoftware {
                        news: Some(Reason::DriverFailed),
                    },
                ),
                ("app", Draw::WithDriver { prior: None }),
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
                assert_eq!(
                    begin(&dir.path().join(FILE), fallback::driver_versions),
                    next
                );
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
