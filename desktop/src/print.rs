//! Printing through the platform paths of D17 (M09). The engine prepares the
//! print copy with the job Electron runs (`printLayoutFile`, which adds only
//! missing annotation appearances), and one platform path takes it from there:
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

mod queue;
pub(crate) use queue::{Destination, Queue};

const USAGE: &str = "usage: evb-viewer-next --print FILE [--printer NAME] [--save-to PDF]";

struct Request {
    file: PathBuf,
    printer: Option<Destination>,
    save_to: Option<PathBuf>,
    #[cfg(any(target_os = "linux", windows))]
    // None only for --print, which has no window. Its documented fallback on
    // Linux is the default queue.
    dialog_parent: Option<DialogParent>,
    #[cfg(windows)]
    expected_sheets: Option<u32>,
    #[cfg(windows)]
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
        file: args.next()?.into(),
        printer: None,
        save_to: None,
        #[cfg(any(target_os = "linux", windows))]
        dialog_parent: None,
        #[cfg(windows)]
        expected_sheets: None,
        #[cfg(windows)]
        stop: crate::jobs::Stop::default(),
    };
    while let Some(flag) = args.next() {
        let value = args.next()?;
        match flag.to_str()? {
            "--printer" => {
                request.printer = Some(Destination {
                    name: value.into_string().ok()?,
                    ..Destination::default()
                })
            }
            "--save-to" => request.save_to = Some(value.into()),
            _ => return None,
        }
    }
    Some(request)
}

fn print(request: &Request) -> Result<serde_json::Value, Error> {
    print_using(request, engine::run, handoff)
}

fn print_using(
    request: &Request,
    prepare: impl FnOnce(&[&Path], &Scratch, serde_json::Value) -> Result<engine::Outcome, Error>,
    deliver: impl FnOnce(&Path, &Request) -> Result<serde_json::Value, Error>,
) -> Result<serde_json::Value, Error> {
    let scratch = Scratch::create()?;
    let grant = crate::application::grant::Grant::acquire(request.file.clone())?;
    grant.recheck()?;
    let input = scratch.path().join("input.pdf");
    crate::store::fsio::copy_new_working(&grant.path, &input)?;
    grant.recheck()?;
    let job = json!({
        "kind": "pdf-operation",
        "options": { "operation": "printLayoutFile", "payload": "single auto" },
    });
    let prepared = prepare(&[&input], &scratch, job)?;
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
    printer: Option<Destination>,
    #[cfg(windows)] sheets: u32,
    #[cfg(windows)] stop: crate::jobs::Stop,
    #[cfg(any(target_os = "linux", windows))] parent: DialogParent,
) -> Result<serde_json::Value, Error> {
    let request = Request {
        file: title,
        printer,
        save_to: None,
        #[cfg(any(target_os = "linux", windows))]
        dialog_parent: Some(parent),
        #[cfg(windows)]
        expected_sheets: Some(sheets),
        #[cfg(windows)]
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
) -> Result<Vec<Queue>, Error> {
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
    use super::{Destination, Queue, Request};
    use crate::engine::Error;
    use futures_lite::{StreamExt, future::block_on};
    use serde_json::{Value, json};
    use std::{collections::HashMap, fs::File, os::fd::AsFd, path::Path, process::Command};
    use zbus::{
        Connection, MatchRule, MessageStream, Proxy, message,
        zvariant::{self, Fd, OwnedValue},
    };

    /// The print portal shows the dialog and spools. Without a portal the
    /// job goes to the default CUPS queue. `--printer` names a CUPS queue
    /// and skips the dialog.
    pub fn deliver(path: &Path, title: &str, request: &Request) -> Result<Value, Error> {
        if request.save_to.is_some() {
            return Err(Error::new("usage", "--save-to is not used on Linux"));
        }
        if let Some(queue) = &request.printer {
            return cups(Command::new("lp"), path, title, Some(queue));
        }
        // Only a portal that cannot be reached falls back to CUPS. Once its
        // dialog has been shown, every outcome is the user's or the portal's.
        let Some((connection, portal)) = block_on(available_portal())? else {
            if request.dialog_parent.is_some() {
                return Err(Error::new(
                    "no-service",
                    "The print service is no longer available",
                ));
            }
            let mut delivered = cups(Command::new("lp"), path, title, None)?;
            delivered["portal"] = "unavailable".into();
            return Ok(delivered);
        };
        let parent = request.dialog_parent.as_deref().unwrap_or_default();
        let confirmed = block_on(print(&connection, &portal, path, title, parent))?;
        Ok(json!({ "route": "portal", "confirmed": confirmed }))
    }

    pub(super) async fn queues(
        stop: &crate::jobs::Stop,
        executor: &gpui::BackgroundExecutor,
    ) -> Result<Vec<Queue>, Error> {
        let portal = futures_lite::future::race(available_portal(), async {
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
        let (status, stdout) = queue_listing(
            command,
            stop,
            std::time::Instant::now() + std::time::Duration::from_secs(15),
        )?;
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
        // Discovery runs off the UI thread. A slow or PPD-less queue must
        // not prevent printing with its defaults, even on a large network.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        let mut found = Vec::with_capacity(queues.len());
        for name in queues {
            if stop.stopped() {
                return Err(Error::new("cancelled", "the print job was cancelled"));
            }
            let mut options = Command::new("lpoptions");
            options.env("LC_ALL", "C").args(["-p", &name, "-l"]);
            let listing = if std::time::Instant::now() < deadline {
                queue_listing(options, stop, deadline)
                    .ok()
                    .filter(|(status, _)| status.success())
                    .map(|(_, bytes)| bytes)
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            found.push(Queue::from_listing(
                name,
                &String::from_utf8_lossy(&listing),
            ));
        }
        if stop.stopped() {
            return Err(Error::new("cancelled", "the print job was cancelled"));
        }
        Ok(found)
    }

    fn queue_listing(
        mut command: Command,
        stop: &crate::jobs::Stop,
        deadline: std::time::Instant,
    ) -> Result<(std::process::ExitStatus, Vec<u8>), Error> {
        use std::{fs, process::Stdio, time::Duration};
        let cancelled = || Error::new("cancelled", "the print job was cancelled");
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
        let status = loop {
            if stop.stopped() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(cancelled());
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if std::time::Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Error::new("no-service", "printer discovery timed out"));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Error::new("no-service", error));
                }
            }
        };
        if stop.stopped() {
            return Err(cancelled());
        }
        Ok((status, fs::read(listing)?))
    }

    #[test]
    fn a_computer_without_print_commands_has_no_print_service() {
        let missing = Command::new("/nonexistent/lpstat");
        let error = queue_listing(
            missing,
            &crate::jobs::Stop::default(),
            std::time::Instant::now() + std::time::Duration::from_secs(60),
        )
        .unwrap_err();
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
            queue_listing(
                command,
                &stop,
                std::time::Instant::now() + std::time::Duration::from_secs(60)
            )
            .err()
            .unwrap()
            .code,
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
        let running = std::thread::spawn(move || {
            queue_listing(
                command,
                &cancel,
                std::time::Instant::now() + std::time::Duration::from_secs(60),
            )
        });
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

    fn portal_error(error: zbus::Error) -> Error {
        let denied = match &error {
            zbus::Error::MethodError(name, ..) => matches!(
                name.as_str(),
                "org.freedesktop.DBus.Error.AccessDenied"
                    | "org.freedesktop.portal.Error.NotAllowed"
            ),
            zbus::Error::FDO(inner) => matches!(inner.as_ref(), zbus::fdo::Error::AccessDenied(_)),
            _ => false,
        };
        Error::new(if denied { "denied" } else { "portal" }, error)
    }

    // A refusal must never turn into a submission through a different route.
    async fn available_portal() -> Result<Option<(Connection, Proxy<'static>)>, Error> {
        match reach().await.map_err(portal_error) {
            Ok(portal) => Ok(Some(portal)),
            Err(error) if error.code == "denied" => Err(error),
            Err(_) => Ok(None),
        }
    }

    async fn reach() -> zbus::Result<(Connection, Proxy<'static>)> {
        let connection = Connection::session().await?;
        let portal = Proxy::new(
            &connection,
            "org.freedesktop.portal.Desktop",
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

    /// Only the token is read: ashpd's typed reply needs every optional
    /// setting to be present, which no backend sends.
    async fn print(
        connection: &Connection,
        portal: &Proxy<'_>,
        path: &Path,
        title: &str,
        parent: &str,
    ) -> Result<bool, Error> {
        let file = File::open(path)?;
        let options = |handle: &'static str| {
            HashMap::<&str, zvariant::Value>::from([
                ("handle_token", handle.into()),
                ("modal", true.into()),
                ("supported_output_file_formats", vec!["pdf"].into()),
            ])
        };
        let mut print_options = options("evb_print");
        let single = gtk_dialog(connection).await;
        if !single {
            let empty = HashMap::<&str, zvariant::Value>::new();
            let (code, prepared) = call(
                connection,
                portal,
                "PreparePrint",
                "evb_prepare_print",
                &(parent, title, &empty, &empty, options("evb_prepare_print")),
            )
            .await?;
            match code {
                0 => {}
                1 => return Err(Error::new("cancelled", "the print dialog was dismissed")),
                _ => return Err(Error::new("portal", "the print dialog failed")),
            }
            let token = prepared
                .get("token")
                .and_then(|token| u32::try_from(token).ok())
                .ok_or_else(|| Error::new("portal", "the print dialog returned no token"))?;
            print_options.insert("token", token.into());
        }
        let fd = Fd::from(file.as_fd());
        let (code, _) = call(
            connection,
            portal,
            "Print",
            "evb_print",
            &(parent, title, fd, print_options),
        )
        .await?;
        match code {
            0 => Ok(true),
            1 => Err(Error::new("cancelled", "the print job was cancelled")),
            _ if single => Err(Error::new("portal", "the print dialog failed")),
            // KDE answers a successful lpr with "other" (inverted exit
            // status). The spool outcome is unknown. Never submit again.
            _ => Ok(false),
        }
    }

    /// One portal request and its response code (0 done, 1 cancelled, 2
    /// other). The reply arrives as a Response signal on a request object
    /// named after this connection and the handle token, so the subscription
    /// comes first.
    async fn call(
        connection: &Connection,
        portal: &Proxy<'_>,
        method: &str,
        handle: &str,
        body: &(impl serde::Serialize + zvariant::DynamicType),
    ) -> Result<(u32, HashMap<String, OwnedValue>), Error> {
        let sender = connection
            .unique_name()
            .ok_or_else(|| Error::new("portal", "no bus name"))?
            .trim_start_matches(':')
            .replace('.', "_");
        let request = format!("/org/freedesktop/portal/desktop/request/{sender}/{handle}");
        let rule = MatchRule::builder()
            .msg_type(message::Type::Signal)
            .interface("org.freedesktop.portal.Request")
            .and_then(|rule| rule.member("Response"))
            .and_then(|rule| rule.path(request))
            .map_err(portal_error)?
            .build();
        let mut responses = MessageStream::for_match_rule(rule, connection, Some(1))
            .await
            .map_err(portal_error)?;
        portal
            .call_method(method, body)
            .await
            .map_err(portal_error)?;
        let response = responses
            .next()
            .await
            .ok_or_else(|| Error::new("portal", "the portal closed the request"))?
            .map_err(portal_error)?;
        response.body().deserialize().map_err(portal_error)
    }

    fn cups(
        mut lp: Command,
        path: &Path,
        title: &str,
        queue: Option<&Destination>,
    ) -> Result<Value, Error> {
        if let Some(queue) = queue {
            queue.apply(&mut lp);
        }
        let output = lp
            .args(["-t", title, "--"])
            .arg(path)
            .output()
            .map_err(|e| Error::new("no-service", e))?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::new("cups", stderr.trim()));
        }
        // "request id is QUEUE-12 (1 file(s))"
        let job = stdout.split_whitespace().nth(3).unwrap_or_default();
        Ok(json!({ "route": "cups", "job": job }))
    }

    #[test]
    fn file_queue_receives_the_complete_pdf_and_only_selected_job_options() {
        let root = tempfile::tempdir().unwrap();
        let pdf = crate::whiteboard::build_blank_pdf(2);
        let source = root.path().join("two pages.pdf");
        std::fs::write(&source, &pdf).unwrap();
        let submit = |queue: Destination| {
            // This virtual lp destination spools to files, never to the host scheduler.
            let mut command = Command::new("/bin/sh");
            command.current_dir(root.path()).args([
                "-ec",
                r#"
                while [ "$1" != "--" ]; do
                    printf '%s=%s\n' "$1" "$2"
                    shift 2
                done > ticket
                cp "$2" spool.pdf
                echo 'request id is file-7 (1 file(s))'
            "#,
                "lp",
            ]);
            let receipt = cups(command, &source, "Test job", Some(&queue)).unwrap();
            assert_eq!(receipt["job"], "file-7");
            assert_eq!(std::fs::read(root.path().join("spool.pdf")).unwrap(), pdf);
            std::fs::read_to_string(root.path().join("ticket")).unwrap()
        };
        let ticket = submit(Destination {
            name: "file".into(),
            copies: Some(3),
            paper: Some("Letter".into()),
            sides: Some("two-sided-short-edge".into()),
        });
        assert_eq!(
            ticket,
            "-d=file\n-n=3\n-o=media=Letter\n-o=sides=two-sided-short-edge\n-t=Test job\n"
        );
        assert_eq!(
            submit(Destination {
                name: "file".into(),
                ..Destination::default()
            }),
            "-d=file\n-t=Test job\n"
        );
    }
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
        let printer = Printer::open(
            request.printer.as_ref().map(|p| p.name.as_str()),
            request.dialog_parent,
        )?;
        raster::check(&request.stop)?;
        let sheets = engine::read_page_sizes(path)?.page_count;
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
        if unsafe { StartDocW(printer.0, &info) } <= 0 {
            return Err(Error::new("printer", std::io::Error::last_os_error()));
        }
        raster::draw(
            sheets,
            raster::resolution(&printer.paper()),
            &request.stop,
            |scratch, job| engine::run(&[path], scratch, job),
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
    fn unchanged_print_preparation_delivers_the_selected_version() {
        let root = tempfile::tempdir().unwrap();
        let original = crate::whiteboard::build_blank_pdf(2);
        let later = crate::whiteboard::build_blank_pdf(1);
        let source = root.path().join("original.pdf");
        fs::write(&source, &original).unwrap();
        let request = parse([source.clone().into_os_string()].into_iter()).unwrap();
        let receipt = super::print_using(
            &request,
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
