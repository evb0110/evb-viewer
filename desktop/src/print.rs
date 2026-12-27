//! Printing through the platform paths of D17 (M09). The engine prepares the
//! print copy with `printLayoutFile`, and one platform path takes it from there:
//! the Swift helper on macOS, the print portal or CUPS on Linux, and
//! engine-rasterized pages drawn into a GDI printer context on Windows.
//!
//! `--print FILE` shows the platform's print dialog. `--printer NAME` skips
//! it on Linux (a CUPS queue) and Windows (a printer name), and `--save-to PDF`
//! prints to a new file on macOS (no dialog) and Windows (the output file of the
//! chosen printer, such as Microsoft Print to PDF).
use crate::engine::{self, Error, Scratch};
use serde_json::json;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

#[cfg(any(windows, test))]
mod raster;

const USAGE: &str = "usage: evb-viewer-next --print FILE [--printer NAME] [--save-to PDF]";

struct Request {
    #[cfg(not(windows))]
    layout: bool,
    file: PathBuf,
    printer: Option<String>,
    save_to: Option<PathBuf>,
    #[cfg(any(target_os = "linux", windows))]
    // None only for --print, which has no window. Its documented fallback on
    // Linux is the default queue.
    dialog_parent: Option<DialogParent>,
    #[cfg(windows)]
    expected_sheets: Option<u32>,
    #[cfg(any(target_os = "linux", windows))]
    stop: crate::jobs::Stop,
}

/// The window the system print dialog belongs to: a portal parent identifier.
#[cfg(target_os = "linux")]
pub(crate) type DialogParent = String;
/// The window the system print dialog belongs to: an `HWND`, as a number so
/// that it can cross to the thread that shows the dialog.
#[cfg(windows)]
pub(crate) type DialogParent = isize;

#[cfg(any(target_os = "macos", windows, test))]
impl Request {
    // The platform takes a pathname, not an open handle. Check the leaf just
    // before handing it over, even when the engine prepared a different PDF.
    fn new_output(&self) -> Result<Option<&std::path::Path>, Error> {
        let Some(output) = self.save_to.as_deref() else {
            return Ok(None);
        };
        match output.symlink_metadata() {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Some(output)),
            Err(error) => Err(error.into()),
            Ok(_) => Err(Error::new("output-exists", "--save-to needs a new file")),
        }
    }
}

#[allow(clippy::print_stderr)]
pub fn main(args: impl Iterator<Item = OsString>) -> i32 {
    let Some(request) = parse(args) else {
        eprintln!("{USAGE}");
        return 64;
    };
    match print(&request) {
        Ok(delivered) => {
            println!("{delivered}");
            0
        }
        Err(error) if error.code == "cancelled" => {
            eprintln!("evb-viewer-next: print cancelled");
            2
        }
        Err(error) => {
            eprintln!("evb-viewer-next: print failed: {error}");
            1
        }
    }
}

fn parse(mut args: impl Iterator<Item = OsString>) -> Option<Request> {
    let mut request = Request {
        #[cfg(not(windows))]
        layout: false,
        file: args.next()?.into(),
        printer: None,
        save_to: None,
        #[cfg(any(target_os = "linux", windows))]
        dialog_parent: None,
        #[cfg(windows)]
        expected_sheets: None,
        #[cfg(any(target_os = "linux", windows))]
        stop: crate::jobs::Stop::default(),
    };
    while let Some(flag) = args.next() {
        let value = args.next()?;
        match flag.to_str()? {
            "--printer" => request.printer = Some(value.into_string().ok()?),
            "--save-to" => request.save_to = Some(value.into()),
            _ => return None,
        }
    }
    Some(request)
}

fn print(request: &Request) -> Result<serde_json::Value, Error> {
    print_using(request, cfg!(target_os = "linux"), engine::run, handoff)
}

/// A PDF handed to a print service must contain only the printed sheets.
/// Keep the original layout request for count checks and platform options.
pub(crate) fn layout_job(payload: &serde_json::Value, sends_pdf: bool) -> serde_json::Value {
    let plan = if sends_pdf && payload == "single auto" {
        json!({"choice":"all", "viewMode":"single", "direction":"ltr",
            "orientation":"auto", "target":"natural"})
    } else {
        payload.clone()
    };
    json!({"kind":"pdf-operation", "options":{"operation":"printLayoutFile","payload":plan}})
}

fn print_using(
    request: &Request,
    sends_pdf: bool,
    prepare: impl FnOnce(&[&Path], &Scratch, serde_json::Value) -> Result<engine::Outcome, Error>,
    deliver: impl FnOnce(&Path, &Request) -> Result<serde_json::Value, Error>,
) -> Result<serde_json::Value, Error> {
    let scratch = Scratch::create()?;
    let grant = crate::application::grant::Grant::acquire(request.file.clone())?;
    grant.recheck()?;
    let input = scratch.path().join("input.pdf");
    crate::store::fsio::copy_new_working(&grant.path, &input)?;
    grant.recheck()?;
    let job = layout_job(&json!("single auto"), sends_pdf);
    let prepared = prepare(&[&input], &scratch, job)?;
    if sends_pdf
        && (prepared.output.is_none() || prepared.report["data"]["omittedAnnotationCount"] != 0)
    {
        return Err(Error::new("print", "Could not prepare all printed content"));
    }
    // Even when no appearance is needed, print the selected snapshot rather
    // than resolving the original pathname a second time.
    let generated = prepared.output.is_some();
    let path = prepared.output.unwrap_or(input);
    let delivered = deliver(&path, request)?;
    Ok(json!({ "prepared": generated, "delivered": delivered }))
}

fn handoff(path: &Path, request: &Request) -> Result<serde_json::Value, Error> {
    let title = request
        .file
        .file_name()
        .map_or_else(|| "document.pdf".into(), |name| name.to_string_lossy());
    platform::deliver(path, &title, request)
}

/// A viewer has already applied the selected pages, appearances and imposed layout.
/// Running the CLI preparation again would lose the distinction between pages and sheets.
pub(crate) fn deliver_prepared(
    path: &Path,
    title: PathBuf,
    printer: Option<String>,
    sheets: u32,
    layout: bool,
    #[cfg(any(target_os = "linux", windows))] stop: crate::jobs::Stop,
    #[cfg(any(target_os = "linux", windows))] parent: DialogParent,
) -> Result<serde_json::Value, Error> {
    let title = if layout {
        let name = title.file_stem().unwrap_or_default().to_string_lossy();
        PathBuf::from(format!("{name} ({sheets}).pdf"))
    } else {
        title
    };
    let request = Request {
        #[cfg(not(windows))]
        layout,
        file: title,
        printer,
        save_to: None,
        #[cfg(any(target_os = "linux", windows))]
        dialog_parent: Some(parent),
        #[cfg(windows)]
        expected_sheets: Some(sheets),
        #[cfg(any(target_os = "linux", windows))]
        stop,
    };
    handoff(path, &request)
}

/// Give the portal the X11 toplevel that initiated Print. An unparented dialog
/// can open behind the reader. Wayland requires an exported xdg-foreign token,
/// which GPUI does not expose, so use the portal's optional parent there.
#[cfg(target_os = "linux")]
pub(crate) fn dialog_parent(window: &gpui::Window) -> DialogParent {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).map(|handle| handle.as_raw()) {
        Ok(RawWindowHandle::Xcb(id)) => format!("x11:{:x}", id.window),
        Ok(RawWindowHandle::Xlib(id)) => format!("x11:{:x}", id.window),
        _ => String::new(),
    }
}

/// Without an owner the dialog opens behind the reader, which then waits for an
/// answer nobody can see.
#[cfg(windows)]
pub(crate) fn dialog_parent(window: &gpui::Window) -> DialogParent {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).map(|handle| handle.as_raw()) {
        Ok(RawWindowHandle::Win32(handle)) => handle.hwnd.get(),
        _ => 0,
    }
}

/// An empty list means the system dialog handles printer selection. On a portal-less
/// Linux desktop the user must choose a queue explicitly before sending anything.
pub(crate) async fn queues(
    stop: &crate::jobs::Stop,
    _executor: &gpui::BackgroundExecutor,
) -> Result<Vec<String>, Error> {
    if stop.stopped() {
        return Err(Error::new("cancelled", "the print job was cancelled"));
    }
    #[cfg(target_os = "linux")]
    return platform::queues(stop, _executor).await;
    #[cfg(not(target_os = "linux"))]
    Ok(Vec::new())
}

#[cfg(target_os = "macos")]
mod platform {
    use super::Request;
    use crate::engine::Error;
    use serde_json::{Value, json};
    use std::{env, path::Path, process::Command};

    /// The existing helper prints with PDFKit. With `--save-to` it writes the
    /// print job to that file instead of showing the panel.
    pub fn deliver(path: &Path, _title: &str, request: &Request) -> Result<Value, Error> {
        if request.printer.is_some() {
            return Err(Error::new("usage", "--printer is not used on macOS"));
        }
        let mut helper = Command::new(env::current_exe()?.with_file_name("pdf-print-dialog"));
        if request.layout {
            helper.arg("--layout");
        }
        if let Some(output) = request.new_output()? {
            helper.arg("--save-to").arg(output);
        }
        let status = helper.arg(path).status()?;
        match status.code() {
            Some(0) => Ok(json!({ "route": "macos-helper", "saved": request.save_to })),
            Some(2) => Err(Error::new("cancelled", "the print panel was dismissed")),
            _ => Err(Error::new("helper", status)),
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::Request;
    use crate::{engine::Error, jobs::Stop};
    use futures_lite::{StreamExt, future};
    use serde_json::{Value, json};
    use std::{
        collections::HashMap,
        fs::{self, File},
        num::NonZeroUsize,
        os::fd::AsFd,
        path::Path,
        process::{Child, Command, ExitStatus, Stdio},
        time::{Duration, Instant},
    };
    use zbus::{
        Connection, DynamicType, Fd, MatchRule, MessageStream, OwnedVariant, Proxy, Variant,
        message,
    };

    const PORTAL: &str = "org.freedesktop.portal.Desktop";
    const POLL: Duration = Duration::from_millis(20);
    /// `lp` only hands the file to the queue, but the queue can be on another computer.
    const LP_LIMIT: Duration = Duration::from_secs(120);

    fn cancelled() -> Error {
        Error::new("cancelled", "the print job was cancelled")
    }

    async fn until_stopped(stop: &Stop) {
        while !stop.stopped() {
            async_io::Timer::after(POLL).await;
        }
    }

    /// `work`, which sends nothing to a printer, until it ends or is stopped. A
    /// stop asked for before it began always wins.
    async fn unless_stopped<T>(
        stop: &Stop,
        work: impl Future<Output = Result<T, Error>>,
    ) -> Result<T, Error> {
        future::or(
            async {
                until_stopped(stop).await;
                Err(cancelled())
            },
            work,
        )
        .await
    }

    /// The print portal shows the dialog and spools. Without a portal the
    /// job goes to the default CUPS queue. `--printer` names a CUPS queue
    /// and skips the dialog.
    ///
    /// The dialog is the user's, so nothing limits how long it may take. Stop
    /// ends every wait. `confirmed` is false when the job may have reached the
    /// queue: it is never sent again from here.
    pub fn deliver(path: &Path, title: &str, request: &Request) -> Result<Value, Error> {
        let session = Connection::session();
        deliver_through(path, title, request, session, Command::new("lp"))
    }

    fn deliver_through(
        path: &Path,
        title: &str,
        request: &Request,
        session: impl Future<Output = zbus::Result<Connection>>,
        mut lp: Command,
    ) -> Result<Value, Error> {
        if request.save_to.is_some() {
            return Err(Error::new("usage", "--save-to is not used on Linux"));
        }
        let stop = &request.stop;
        if let Some(queue) = &request.printer {
            if request.layout {
                lp.args(["-o", "number-up=1", "-o", "page-set=all"]);
            }
            return cups(lp, path, title, Some(queue), stop, LP_LIMIT);
        }
        // Only a portal that cannot be reached falls back to CUPS. Once its
        // dialog has been shown, every outcome is the user's or the portal's.
        let portal = future::block_on(unless_stopped(stop, available_portal(session)))?;
        let Some((connection, portal)) = portal else {
            if request.dialog_parent.is_some() {
                return Err(Error::new(
                    "no-service",
                    "The print service is no longer available",
                ));
            }
            let mut delivered = cups(lp, path, title, None, stop, LP_LIMIT)?;
            delivered["portal"] = "unavailable".into();
            return Ok(delivered);
        };
        let parent = request.dialog_parent.as_deref().unwrap_or_default();
        let confirmed = future::block_on(print(
            &connection,
            &portal,
            path,
            title,
            parent,
            stop,
            request.layout,
        ))?;
        Ok(json!({ "route": "portal", "confirmed": confirmed }))
    }

    pub(super) async fn queues(
        stop: &Stop,
        executor: &gpui::BackgroundExecutor,
    ) -> Result<Vec<String>, Error> {
        let portal = future::race(available_portal(Connection::session()), async {
            while !stop.stopped() {
                executor.timer(std::time::Duration::from_millis(20)).await;
            }
            Err(Error::new("cancelled", "the print job was cancelled"))
        })
        .await?;
        if stop.stopped() {
            return Err(Error::new("cancelled", "the print job was cancelled"));
        }
        if portal.is_some() {
            return Ok(Vec::new());
        }
        let mut command = Command::new("lpstat");
        command.env("LC_ALL", "C").arg("-a");
        let (status, stdout) = queue_listing(command, stop)?;
        let queues: Vec<_> = String::from_utf8_lossy(&stdout)
            .lines()
            .filter_map(|line| {
                let mut words = line.split_whitespace();
                let queue = words.next()?;
                (words.next() == Some("accepting")).then(|| queue.to_owned())
            })
            .collect();
        if !status.success() || queues.is_empty() {
            return Err(Error::new(
                "no-service",
                "No available print dialog or accepting print queue",
            ));
        }
        Ok(queues)
    }

    fn queue_listing(mut command: Command, stop: &Stop) -> Result<(ExitStatus, Vec<u8>), Error> {
        if stop.stopped() {
            return Err(cancelled());
        }
        // A file, rather than a pipe, lets a cancelled listing be reaped
        // immediately even if the process does not read its standard streams.
        let scratch = super::Scratch::create()?;
        let listing = scratch.path().join("queues.txt");
        let mut child = command
            .stdout(Stdio::from(File::create(&listing)?))
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| Error::new("no-service", e))?;
        let ended = wait_for(&mut child, stop, None).map_err(|e| Error::new("no-service", e))?;
        match ended {
            Some(status) if !stop.stopped() => Ok((status, fs::read(listing)?)),
            _ => Err(cancelled()),
        }
    }

    /// The status `child` ended with by itself. `None` when a stop or the limit ended it.
    fn wait_for(
        child: &mut Child,
        stop: &Stop,
        limit: Option<Duration>,
    ) -> std::io::Result<Option<ExitStatus>> {
        let started = Instant::now();
        while !stop.stopped() && limit.is_none_or(|limit| started.elapsed() < limit) {
            match child.try_wait() {
                Ok(None) => std::thread::sleep(POLL),
                Ok(status) => return Ok(status),
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error);
                }
            }
        }
        let _ = child.kill();
        // It may have ended just before.
        Ok(child.wait().ok().filter(|status| status.code().is_some()))
    }

    #[test]
    fn a_computer_without_print_commands_has_no_print_service() {
        let missing = Command::new("/nonexistent/lpstat");
        let error = queue_listing(missing, &crate::jobs::Stop::default()).unwrap_err();
        assert_eq!(error.code, "no-service");
    }

    #[test]
    fn stopped_printer_discovery_does_not_start_the_command() {
        let root = tempfile::tempdir().unwrap();
        let marker = root.path().join("started");
        let stop = crate::jobs::Stop::default();
        stop.stop();
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "printf x > \"$1\"", "sh"]).arg(&marker);
        assert_eq!(
            queue_listing(command, &stop).err().unwrap().code,
            "cancelled"
        );
        assert!(!marker.exists());
    }

    #[test]
    fn printer_discovery_retires_a_running_command_when_stopped() {
        let root = tempfile::tempdir().unwrap();
        let marker = root.path().join("started");
        let stop = crate::jobs::Stop::default();
        let mut command = Command::new("/bin/sh");
        // The command writes its process number whole, then outlives any wait of
        // this test, so only the stop can end it.
        command
            .args([
                "-c",
                "printf %s $$ > \"$1.part\"; mv \"$1.part\" \"$1\"; exec /bin/sleep 600",
                "sh",
            ])
            .arg(&marker);
        let cancel = stop.clone();
        let running = std::thread::spawn(move || queue_listing(command, &cancel));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !marker.exists() && !running.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        stop.stop();
        assert_eq!(running.join().unwrap().err().unwrap().code, "cancelled");
        let pid = std::fs::read_to_string(&marker).expect("the command never started");
        assert!(
            !Path::new("/proc").join(&pid).exists(),
            "command {pid} outlived the stop"
        );
    }

    #[test]
    fn portal_errors_keep_refusals_separate_from_other_failures() {
        let reply = |name: &str| -> zbus::Error {
            zbus::Message::error_for_serial(":1.1", std::num::NonZeroU32::new(1).unwrap(), name)
                .build(&"refused")
                .unwrap()
                .into()
        };

        // zbus 6 converts org.freedesktop.DBus.Error.AccessDenied replies into Error::FDO.
        let access_denied = reply("org.freedesktop.DBus.Error.AccessDenied");
        assert!(matches!(
            &access_denied,
            zbus::Error::FDO(inner) if matches!(inner.as_ref(), zbus::fdo::Error::AccessDenied(_))
        ));
        assert!(is_refusal(&access_denied));
        assert!(!is_refusal(&reply("org.freedesktop.DBus.Error.NoReply")));
        assert_eq!(portal_error(access_denied).code, "denied");

        // Portal-specific NotAllowed remains a MethodError.
        let not_allowed = reply("org.freedesktop.portal.Error.NotAllowed");
        assert!(matches!(&not_allowed, zbus::Error::MethodError(..)));
        assert_eq!(portal_error(not_allowed).code, "denied");

        // Other FDO and portal failures do not report as denied so CUPS fallback still works.
        assert_eq!(
            portal_error(reply("org.freedesktop.DBus.Error.ServiceUnknown")).code,
            "portal"
        );
        assert_eq!(
            portal_error(reply("org.freedesktop.portal.Error.Failed")).code,
            "portal"
        );
    }

    fn portal_error(error: zbus::Error) -> Error {
        let denied = match &error {
            zbus::Error::MethodError(name, ..) => {
                name.as_str() == "org.freedesktop.portal.Error.NotAllowed"
            }
            zbus::Error::FDO(inner) => matches!(inner.as_ref(), zbus::fdo::Error::AccessDenied(_)),
            _ => false,
        };
        Error::new(if denied { "denied" } else { "portal" }, error)
    }

    // A refusal must never turn into a submission through a different route.
    async fn available_portal(
        session: impl Future<Output = zbus::Result<Connection>>,
    ) -> Result<Option<(Connection, Proxy<'static>)>, Error> {
        match reach(session).await.map_err(portal_error) {
            Ok(portal) => Ok(Some(portal)),
            Err(error) if error.code == "denied" => Err(error),
            Err(_) => Ok(None),
        }
    }

    async fn reach(
        session: impl Future<Output = zbus::Result<Connection>>,
    ) -> zbus::Result<(Connection, Proxy<'static>)> {
        let connection = session.await?;
        let portal = Proxy::new(
            &connection,
            PORTAL,
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Print",
        )
        .await?;
        portal.get_property::<u32>("version").await?;
        Ok((connection, portal))
    }

    // GTK 1.15.3 closes fd 0 on teardown of PreparePrint, even on Cancel.
    // A later token-based Print can then lose its input and still return success.
    // Its single-call dialog owns the file from the start. KDE, on the other
    // hand, can silently reuse the last printer without a token. Require the
    // two-step dialog whenever the backend is ambiguous or hidden from us.
    async fn gtk_dialog(connection: &Connection) -> bool {
        let Ok(bus) = zbus::fdo::DBusProxy::new(connection).await else {
            return false;
        };
        let Ok(names) = bus.list_names().await else {
            return false;
        };
        let mut backends = names.iter().filter_map(|name| {
            name.as_str()
                .strip_prefix("org.freedesktop.impl.portal.desktop.")
        });
        backends.next() == Some("gtk") && backends.next().is_none()
    }

    /// Whether the portal confirmed the job. Once the file is offered with
    /// `Print`, only an answer tells whether it was printed.
    ///
    /// Only the token is read: ashpd's typed reply needs every optional
    /// setting to be present, which no backend sends.
    async fn print(
        connection: &Connection,
        portal: &Proxy<'_>,
        path: &Path,
        title: &str,
        parent: &str,
        stop: &Stop,
        layout: bool,
    ) -> Result<bool, Error> {
        let file = File::open(path)?;
        let options = |handle: &'static str| {
            HashMap::<&str, Variant>::from([
                ("handle_token", handle.into()),
                ("modal", true.into()),
                ("supported_output_file_formats", vec!["pdf"].into()),
            ])
        };
        let mut print_options = options("evb_print");
        let single = unless_stopped(stop, async { Ok(gtk_dialog(connection).await) }).await?;
        if !single {
            let empty = HashMap::<&str, Variant>::new();
            let mut settings = HashMap::<&str, Variant>::new();
            if layout {
                settings.insert("number-up", "1".into());
                settings.insert("print-pages", "all".into());
                settings.insert("page-set", "all".into());
            }
            let (code, prepared) = call(
                connection,
                portal,
                "PreparePrint",
                "evb_prepare_print",
                &(
                    parent,
                    title,
                    &settings,
                    &empty,
                    options("evb_prepare_print"),
                ),
                stop,
            )
            .await
            .map_err(|unanswered| unanswered.error)?;
            match code {
                0 => {}
                // GNOME returns "other" on Escape or close. No file has been sent yet.
                1 | 2 => return Err(Error::new("cancelled", "the print dialog was dismissed")),
                _ => return Err(Error::new("portal", "the print dialog failed")),
            }
            let token = prepared
                .get("token")
                .and_then(|token| u32::try_from(token).ok())
                .ok_or_else(|| Error::new("portal", "the print dialog returned no token"))?;
            print_options.insert("token", token.into());
        }
        let fd = Fd::from(file.as_fd());
        let answer = call(
            connection,
            portal,
            "Print",
            "evb_print",
            &(parent, title, fd, print_options),
            stop,
        )
        .await;
        let code = match answer {
            Ok((code, _)) => code,
            Err(unanswered) if unanswered.was_sent => return Ok(false),
            Err(unanswered) => return Err(unanswered.error),
        };
        match code {
            0 => Ok(true),
            1 => Err(Error::new("cancelled", "the print job was cancelled")),
            _ if single => Err(Error::new("portal", "the print dialog failed")),
            // KDE answers a successful lpr with "other" (inverted exit
            // status). The spool outcome is unknown. Never submit again.
            _ => Ok(false),
        }
    }

    /// A portal request that ended without a response.
    struct Unanswered {
        error: Error,
        /// The portal may have acted on it.
        was_sent: bool,
    }

    impl From<zbus::Error> for Unanswered {
        fn from(error: zbus::Error) -> Self {
            Self {
                error: portal_error(error),
                was_sent: false,
            }
        }
    }

    /// Whether the error is the portal's or the bus's own answer, so that nothing was done.
    fn is_refusal(error: &zbus::Error) -> bool {
        use zbus::fdo::Error as BusError;
        match error {
            zbus::Error::MethodError(..) => true,
            zbus::Error::FDO(error) => !matches!(
                error.as_ref(),
                BusError::NoReply(_)
                    | BusError::Disconnected(_)
                    | BusError::Timeout(_)
                    | BusError::TimedOut(_)
            ),
            _ => false,
        }
    }

    /// One portal request and its response code (0 done, 1 cancelled, 2
    /// other), until it is stopped or the portal leaves the bus. The reply arrives as a Response signal on a request object
    /// named after this connection and the handle token, so the subscription
    /// comes first.
    async fn call(
        connection: &Connection,
        portal: &Proxy<'_>,
        method: &str,
        handle: &str,
        body: &(impl serde::Serialize + DynamicType),
        stop: &Stop,
    ) -> Result<(u32, HashMap<String, OwnedVariant>), Unanswered> {
        let sender = connection
            .unique_name()
            .ok_or_else(|| zbus::Error::Failure("no bus name".into()))?
            .trim_start_matches(':')
            .replace('.', "_");
        let request = format!("/org/freedesktop/portal/desktop/request/{sender}/{handle}");
        let rule = MatchRule::builder()
            .msg_type(message::Type::Signal)
            .interface("org.freedesktop.portal.Request")
            .member("Response")
            .path(request.as_str())
            .build()?;
        let subscribe = async {
            let responses =
                MessageStream::for_match_rule(rule, connection, NonZeroUsize::new(1)).await?;
            let owners = zbus::fdo::DBusProxy::new(connection)
                .await?
                .receive_name_owner_changed_with_args(&[(0, PORTAL)])
                .await?;
            Ok::<_, zbus::Error>((responses, owners))
        };
        let subscribe = async { subscribe.await.map_err(portal_error) };
        let (mut responses, mut owners) =
            unless_stopped(stop, subscribe)
                .await
                .map_err(|error| Unanswered {
                    error,
                    was_sent: false,
                })?;

        let answered = async {
            if let Err(error) = portal.call_method(method, body).await {
                return Err(Unanswered {
                    was_sent: !is_refusal(&error),
                    error: portal_error(error),
                });
            }
            responses
                .next()
                .await
                .unwrap_or_else(|| {
                    Err(zbus::Error::InputOutput(std::sync::Arc::new(
                        std::io::ErrorKind::UnexpectedEof.into(),
                    )))
                })
                .map_err(|error| Unanswered {
                    error: portal_error(error),
                    was_sent: true,
                })
        };
        let stopped = async {
            until_stopped(stop).await;
            Err(Unanswered {
                error: cancelled(),
                was_sent: true,
            })
        };
        let gone = async {
            // The first owner may only start with the request.
            while let Some(change) = owners.next().await {
                if change.args().is_ok_and(|args| args.old_owner().is_some()) {
                    break;
                }
            }
            Err(Unanswered {
                error: Error::new("no-service", "the print service went away"),
                was_sent: true,
            })
        };
        let ended = future::or(answered, future::or(stopped, gone)).await;
        let ended = match ended {
            // The answer can arrive together with what ended the wait.
            Err(unanswered) if unanswered.was_sent => {
                match future::poll_once(responses.next()).await {
                    Some(Some(Ok(response))) => Ok(response),
                    _ => {
                        close(connection, &request).await;
                        Err(unanswered)
                    }
                }
            }
            ended => ended,
        };
        ended?.body().deserialize().map_err(|error| Unanswered {
            error: portal_error(error),
            was_sent: true,
        })
    }

    /// Asks the portal to take its dialog away. Nothing waits for the answer
    /// of a service that may not answer, and leaving the bus ends the request too.
    async fn close(connection: &Connection, request: &str) {
        let asked = async {
            let request = Proxy::new(
                connection,
                PORTAL,
                request,
                "org.freedesktop.portal.Request",
            )
            .await?;
            request.call_noreply("Close", &()).await
        };
        let _ = future::or(asked, async {
            async_io::Timer::after(Duration::from_secs(1)).await;
            Ok(())
        })
        .await;
    }

    /// `lp` is ended by Stop and after `limit`. Without its answer nobody knows
    /// whether the queue has the job.
    fn cups(
        mut lp: Command,
        path: &Path,
        title: &str,
        queue: Option<&str>,
        stop: &Stop,
        limit: Duration,
    ) -> Result<Value, Error> {
        if stop.stopped() {
            return Err(cancelled());
        }
        if let Some(queue) = queue {
            lp.args(["-d", queue]);
        }
        // Files, rather than pipes, so that nothing waits for what `lp` may have started.
        let scratch = super::Scratch::create()?;
        let (answer, complaint) = (scratch.path().join("out"), scratch.path().join("err"));
        let mut child = lp
            .args(["-t", title, "--"])
            .arg(path)
            .stdin(Stdio::null())
            .stdout(File::create(&answer)?)
            .stderr(File::create(&complaint)?)
            .spawn()
            .map_err(|e| Error::new("no-service", e))?;
        let status = wait_for(&mut child, stop, Some(limit)).ok().flatten();
        let read = |path| String::from_utf8_lossy(&fs::read(path).unwrap_or_default()).into_owned();
        if status.is_some_and(|status| !status.success()) {
            return Err(Error::new("cups", read(&complaint).trim()));
        }
        // "request id is QUEUE-12 (1 file(s))"
        let answer = read(&answer);
        match answer.split_whitespace().nth(3) {
            None if status.is_none() => Ok(json!({ "route": "cups", "confirmed": false })),
            job => Ok(json!({ "route": "cups", "job": job.unwrap_or_default() })),
        }
    }

    #[cfg(test)]
    mod tests;
}

#[cfg(windows)]
mod platform {
    use super::{DialogParent, Request, raster};
    use crate::engine::{self, Error};
    use serde_json::{Value, json};
    use std::{ffi::OsStr, os::windows::ffi::OsStrExt, path::Path, ptr};
    use windows_sys::Win32::{
        Foundation::{GlobalFree, HWND},
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDCW, DIB_RGB_COLORS, DeleteDC,
            GET_DEVICE_CAPS_INDEX, GetDeviceCaps, HALFTONE, HDC, HORZRES, LOGPIXELSX, LOGPIXELSY,
            PHYSICALHEIGHT, PHYSICALOFFSETX, PHYSICALOFFSETY, PHYSICALWIDTH, RGBQUAD, SRCCOPY,
            SetBrushOrgEx, SetStretchBltMode, StretchDIBits, VERTRES,
        },
        Storage::Xps::{AbortDoc, DOCINFOW, EndDoc, EndPage, StartDocW, StartPage},
        UI::Controls::Dialogs::{
            CommDlgExtendedError, PD_NOPAGENUMS, PD_NOSELECTION, PD_RETURNDC,
            PD_USEDEVMODECOPIESANDCOLLATE, PRINTDLGW, PrintDlgW,
        },
    };

    /// Open the dialog before spending time on rasters. The prepared PDF
    /// already has the user's page selection and imposition applied.
    pub fn deliver(path: &Path, title: &str, request: &Request) -> Result<Value, Error> {
        let printer = Printer::open(request.printer.as_deref(), request.dialog_parent)?;
        raster::check(&request.stop)?;
        let sheets =
            engine::read_page_sizes_cancellable(path, &|| request.stop.stopped())?.page_count;
        if sheets == 0
            || request
                .expected_sheets
                .is_some_and(|expected| expected != sheets)
        {
            return Err(Error::new("protocol", "print sheet count disagrees"));
        }
        let device = printer.device();
        let name = wide(title);
        let output = request.new_output()?.map(|path| wide(path.as_os_str()));
        let info = DOCINFOW {
            cbSize: size_of::<DOCINFOW>() as i32,
            lpszDocName: name.as_ptr(),
            lpszOutput: output.as_ref().map_or(ptr::null(), |path| path.as_ptr()),
            lpszDatatype: ptr::null(),
            fwType: 0,
        };
        raster::check(&request.stop)?;
        if unsafe { StartDocW(printer.0, &info) } <= 0 {
            return Err(Error::new("printer", std::io::Error::last_os_error()));
        }
        raster::draw(
            sheets,
            raster::resolution(&printer.paper()),
            engine::run_budget(1),
            &request.stop,
            |scratch, job, stopped| {
                engine::run_cancellable(&[path], scratch, job, stopped, |_, _| {})
            },
            |png, size, dpi| printer.page(png, size, dpi),
        )
        .and_then(|()| printer.finish())
        .inspect_err(|_| unsafe {
            AbortDoc(printer.0);
        })?;
        Ok(json!({ "route": "gdi", "pages": sheets, "device": device }))
    }

    /// A `BITMAPINFO` with room for all greys.
    #[repr(C)]
    struct Greys {
        header: BITMAPINFOHEADER,
        colors: [RGBQUAD; 256],
    }

    struct Printer(HDC);

    impl Printer {
        fn open(name: Option<&str>, parent: Option<DialogParent>) -> Result<Self, Error> {
            let dc = match name {
                Some(name) => unsafe {
                    CreateDCW(ptr::null(), wide(name).as_ptr(), ptr::null(), ptr::null())
                },
                None => dialog(parent.unwrap_or_default())?,
            };
            if dc.is_null() {
                return Err(Error::new("printer", "no such printer"));
            }
            Ok(Self(dc))
        }

        fn cap(&self, index: GET_DEVICE_CAPS_INDEX) -> i32 {
            unsafe { GetDeviceCaps(self.0, index as i32) }
        }

        /// Paper, printable area and resolution, for the delivery record.
        fn device(&self) -> Value {
            let cap = |index| self.cap(index);
            json!({
                "dpi": [cap(LOGPIXELSX), cap(LOGPIXELSY)],
                "paperPx": [cap(PHYSICALWIDTH), cap(PHYSICALHEIGHT)],
                "printablePx": [cap(HORZRES), cap(VERTRES)],
                "offsetPx": [cap(PHYSICALOFFSETX), cap(PHYSICALOFFSETY)],
            })
        }

        fn paper(&self) -> raster::Paper {
            let cap = |index| f64::from(self.cap(index));
            raster::Paper {
                dpi: (cap(LOGPIXELSX), cap(LOGPIXELSY)),
                size: (cap(PHYSICALWIDTH), cap(PHYSICALHEIGHT)),
                printable: (cap(HORZRES), cap(VERTRES)),
                offset: (cap(PHYSICALOFFSETX), cap(PHYSICALOFFSETY)),
            }
        }

        fn finish(&self) -> Result<(), Error> {
            if unsafe { EndDoc(self.0) } <= 0 {
                return Err(Error::new("printer", std::io::Error::last_os_error()));
            }
            Ok(())
        }

        /// Prints one page, or answers `false` if it would fill the print queue at this resolution.
        fn page(&self, png: &[u8], size: &raster::PageSize, dpi: u32) -> Result<bool, Error> {
            let place = raster::place(size, &self.paper());
            let page = raster::bitmap(png, place.turned)?;
            let areas = page.areas(&place);
            if dpi > raster::LEAST_DPI && raster::Bitmap::queued(&areas) > raster::QUEUE {
                return Ok(false);
            }
            let header = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biPlanes: 1,
                biCompression: BI_RGB,
                ..Default::default()
            };
            // The colours that the bytes of a grey strip stand for.
            let mut bitmap = Greys {
                header,
                colors: std::array::from_fn(|level| RGBQUAD {
                    rgbBlue: level as u8,
                    rgbGreen: level as u8,
                    rgbRed: level as u8,
                    rgbReserved: 0,
                }),
            };
            unsafe {
                if StartPage(self.0) <= 0 {
                    return Err(Error::new("printer", std::io::Error::last_os_error()));
                }
                SetStretchBltMode(self.0, HALFTONE);
                SetBrushOrgEx(self.0, 0, 0, ptr::null_mut());
                for area in &areas {
                    let (across, count) = (area.columns.len() as i32, area.rows.len() as i32);
                    let bytes = page.cut(area);
                    bitmap.header.biBitCount = if area.grey { 8 } else { 24 };
                    bitmap.header.biWidth = across;
                    // Negative: rows run top-down, as the engine writes them.
                    bitmap.header.biHeight = -count;
                    let drawn = StretchDIBits(
                        self.0,
                        area.across.start,
                        area.down.start,
                        area.across.len() as i32,
                        area.down.len() as i32,
                        0,
                        0,
                        across,
                        count,
                        bytes.as_ptr().cast(),
                        ptr::from_ref(&bitmap).cast::<BITMAPINFO>(),
                        DIB_RGB_COLORS,
                        SRCCOPY,
                    );
                    if drawn == 0 || drawn == -1 {
                        return Err(Error::new("printer", std::io::Error::last_os_error()));
                    }
                }
                if EndPage(self.0) <= 0 {
                    return Err(Error::new("printer", std::io::Error::last_os_error()));
                }
            }
            Ok(true)
        }
    }

    impl Drop for Printer {
        fn drop(&mut self) {
            unsafe { DeleteDC(self.0) };
        }
    }

    /// The system print dialog. It returns the chosen printer's context.
    fn dialog(parent: DialogParent) -> Result<HDC, Error> {
        let mut dialog = PRINTDLGW {
            lStructSize: size_of::<PRINTDLGW>() as u32,
            hwndOwner: parent as HWND,
            Flags: PD_RETURNDC | PD_NOSELECTION | PD_NOPAGENUMS | PD_USEDEVMODECOPIESANDCOLLATE,
            ..unsafe { std::mem::zeroed() }
        };
        let accepted = unsafe { PrintDlgW(&mut dialog) } != 0;
        unsafe {
            GlobalFree(dialog.hDevMode);
            GlobalFree(dialog.hDevNames);
        }
        match (accepted, unsafe { CommDlgExtendedError() }) {
            (true, _) => Ok(dialog.hDC),
            (false, 0) => Err(Error::new("cancelled", "the print dialog was dismissed")),
            (false, code) => Err(Error::new("dialog", format!("error {code:#x}"))),
        }
    }

    fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
        text.as_ref().encode_wide().chain([0]).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::parse;
    use std::{env, fs, process, time::SystemTime};

    #[test]
    fn export_service_never_falls_back_to_the_source_or_silently_omits_a_mark() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("original.pdf");
        fs::write(&source, crate::whiteboard::build_blank_pdf(1)).unwrap();
        let request = parse([source.into_os_string()].into_iter()).unwrap();
        for omitted in [0, 1] {
            let result = super::print_using(
                &request,
                true,
                |_, scratch, _| {
                    let output = (omitted != 0).then(|| {
                        let path = scratch.path().join("partial.pdf");
                        fs::write(&path, crate::whiteboard::build_blank_pdf(1)).unwrap();
                        path
                    });
                    Ok(super::engine::Outcome {
                        output,
                        report: serde_json::json!({"data":{"omittedAnnotationCount": omitted}}),
                    })
                },
                |_, _| panic!("handed an unsafe or incomplete job to the print service"),
            );
            assert!(result.is_err());
        }
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn export_service_receives_only_printed_pages_with_the_same_pixels() {
        use crate::engine::{self, Scratch};
        use serde_json::json;
        use std::path::Path;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("mixed.pdf");
        let stream = |dict: &str, data: &str| {
            format!(
                "<< {dict} /Length {} >>\nstream\n{data}\nendstream",
                data.len()
            )
        };
        let appearance = "/Type /XObject /Subtype /Form /BBox [0 0 40 20] /Resources <<>>";
        crate::pilot_edit::page_process_tests::write_pdf(&path, vec![
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R] >> /Names << /EmbeddedFiles << /Names [(secret) 9 0 R] >> >> >>".into(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /CropBox [20 20 280 180] /Rotate 90 /Annots [5 0 R] /Contents 11 0 R /Resources <<>> >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 210 310] /Annots [6 0 R] /Contents 11 0 R /Resources <<>> >>".into(),
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (field) /F 4 /Rect [30 40 70 60] /P 3 0 R /AP << /N 7 0 R >> >>".into(),
            "<< /Type /Annot /Subtype /Stamp /F 4 /Rect [90 80 130 100] /P 4 0 R /AP << /N 8 0 R >> >>".into(),
            stream(appearance, "1 0 0 rg 0 0 40 20 re f"),
            stream(appearance, "0 0 1 rg 0 0 40 20 re f"),
            "<< /Type /Filespec /F (secret) /EF << /F 10 0 R >> >>".into(),
            stream("/Type /EmbeddedFile", "private-attachment-marker"),
            stream("", "0 0 0 rg 120 120 25 25 re f"),
        ]);
        let before = fs::read(&path).unwrap();
        let pixels = |pdf: &Path, page: u32| {
            let scratch = Scratch::create().unwrap();
            let job = json!({"kind":"image-export","options":{"source":"pdf","format":"png",
                "desktop":true,"print":true,"printDpi": 360,"pageNumbers":[page]}});
            let result = engine::run(&[pdf], &scratch, job).unwrap();
            image::load_from_memory(&fs::read(result.output.unwrap()).unwrap())
                .unwrap()
                .to_rgb8()
        };
        for pages in [vec![1], vec![1, 2]] {
            let scratch = Scratch::create().unwrap();
            let input = if pages.len() == 1 {
                engine::run(
                    &[&path],
                    &scratch,
                    json!({"kind":"pdf-operation",
                    "options":{"operation":"extractPages","pages":pages}}),
                )
                .unwrap()
                .output
                .unwrap()
            } else {
                path.clone()
            };
            let request = parse([input.into_os_string()].into_iter()).unwrap();
            let captured = root.path().join("captured.pdf");
            super::print_using(&request, true, engine::run, |job, _| {
                fs::copy(job, &captured)?;
                Ok(json!({}))
            })
            .unwrap();
            let sizes = engine::read_page_sizes(&captured).unwrap();
            assert_eq!(sizes.pages.len(), pages.len());
            for page in pages {
                let expected = pixels(&path, page);
                let ink = if page == 1 { [255, 0, 0] } else { [0, 0, 255] };
                assert!(
                    expected.pixels().any(|p| p.0 == ink),
                    "page {page} appearance"
                );
                assert!(pixels(&captured, page) == expected, "page {page} changed");
            }
            assert!(!engine::read_pdf_catalog(&captured).unwrap().has_attachments);
            assert!(
                !String::from_utf8_lossy(&fs::read(&captured).unwrap())
                    .contains("private-attachment-marker")
            );
        }
        assert_eq!(fs::read(path).unwrap(), before);
    }

    #[test]
    fn unchanged_print_preparation_delivers_the_selected_version() {
        let root = tempfile::tempdir().unwrap();
        let original = crate::whiteboard::build_blank_pdf(2);
        let later = crate::whiteboard::build_blank_pdf(1);
        let source = root.path().join("original.pdf");
        fs::write(&source, &original).unwrap();
        let request = parse([source.clone().into_os_string()].into_iter()).unwrap();
        let receipt = super::print_using(
            &request,
            false,
            |inputs, _, _| {
                assert_eq!(fs::read(inputs[0]).unwrap(), original);
                fs::remove_file(&source).unwrap();
                fs::write(&source, &later).unwrap();
                Ok(super::engine::Outcome {
                    output: None,
                    report: serde_json::json!({}),
                })
            },
            |path, request| {
                assert_eq!(fs::read(path).unwrap(), original);
                assert_eq!(request.file, source);
                Ok(serde_json::json!({}))
            },
        )
        .unwrap();
        assert_eq!(receipt["prepared"], false);
        assert_eq!(fs::read(&source).unwrap(), later);
    }

    #[test]
    fn generated_print_layout_is_delivered_instead_of_the_source() {
        let root = tempfile::tempdir().unwrap();
        let original = crate::whiteboard::build_blank_pdf(2);
        let layout = crate::whiteboard::build_blank_pdf(1);
        let source = root.path().join("original.pdf");
        fs::write(&source, &original).unwrap();
        let request = parse([source.clone().into_os_string()].into_iter()).unwrap();
        let receipt = super::print_using(
            &request,
            false,
            |inputs, scratch, _| {
                assert_eq!(fs::read(inputs[0]).unwrap(), original);
                let output = scratch.path().join("layout.pdf");
                fs::write(&output, &layout).unwrap();
                Ok(super::engine::Outcome {
                    output: Some(output),
                    report: serde_json::json!({}),
                })
            },
            |path, _| {
                assert_eq!(fs::read(path).unwrap(), layout);
                Ok(serde_json::json!({}))
            },
        )
        .unwrap();
        assert_eq!(receipt["prepared"], true);
        assert_eq!(fs::read(&source).unwrap(), original);
    }

    #[test]
    fn save_to_requires_a_new_file() {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = env::temp_dir().join(format!("print-{}-{nanos}", process::id()));
        fs::create_dir(&root).unwrap();
        let source = root.join("original.pdf");
        let copy = root.join("copy.pdf");
        fs::write(&source, b"original").unwrap();
        let request = |output: &std::path::Path| {
            parse(
                [
                    source.clone().into_os_string(),
                    "--save-to".into(),
                    output.as_os_str().to_owned(),
                ]
                .into_iter(),
            )
            .unwrap()
        };

        assert!(request(&source).new_output().is_err());
        assert_eq!(request(&copy).new_output().unwrap(), Some(copy.as_path()));
        assert!(!copy.exists());
        fs::write(&copy, b"other").unwrap();
        assert!(request(&copy).new_output().is_err());
        #[cfg(unix)]
        {
            let link = root.join("link.pdf");
            std::os::unix::fs::symlink("missing.pdf", &link).unwrap();
            assert!(request(&link).new_output().is_err());
        }
        assert_eq!(fs::read(&source).unwrap(), b"original");
        assert_eq!(fs::read(&copy).unwrap(), b"other");
        fs::remove_dir_all(root).unwrap();
    }
}
