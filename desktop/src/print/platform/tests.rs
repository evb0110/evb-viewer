use super::*;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use zbus::{OwnedObjectPath, connection, message::Header};

/// Long enough for a busy machine, and far shorter than waiting for ever.
const PATIENCE: Duration = Duration::from_secs(20);
const REQUEST: &str = "org.freedesktop.portal.Request";

/// A bus of the test's own, which starts no service, so that no real one is asked.
struct Bus {
    daemon: Child,
    address: String,
    _root: tempfile::TempDir,
}

impl Bus {
    fn start() -> Self {
        use std::io::BufRead;
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("bus.conf");
        let socket = root.path().join("bus");
        let rules = format!(
            r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:path={}</listen>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>"#,
            socket.display()
        );
        fs::write(&config, rules).unwrap();
        let mut daemon = Command::new("dbus-daemon")
            .args(["--nofork", "--print-address", "--config-file"])
            .arg(&config)
            .stdout(Stdio::piped())
            .spawn()
            .expect("dbus-daemon is installed");
        let mut address = String::new();
        std::io::BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        let address = address.trim().to_owned();
        Self {
            daemon,
            address,
            _root: root,
        }
    }

    fn connection(&self) -> connection::Builder<'static> {
        connection::Builder::address(self.address.as_str())
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

/// Where the fake print service stops answering.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Silent {
    Version,
    Prepare,
    /// Not even the handle of the request comes back.
    PrintCall,
    Print,
    Dismissed,
    Never,
}

struct Portal {
    silent: Silent,
    calls: Sender<String>,
}

struct OpenRequest {
    handle: String,
    calls: Sender<String>,
}

#[zbus::interface(name = "org.freedesktop.portal.Request")]
impl OpenRequest {
    fn close(&self) {
        let _ = self.calls.send(format!("Close {}", self.handle));
    }
}

impl Portal {
    async fn request(
        &self,
        name: &str,
        connection: &Connection,
        header: &Header<'_>,
        options: &HashMap<String, OwnedVariant>,
        answer: bool,
    ) -> OwnedObjectPath {
        let sender = header.sender().unwrap().to_owned();
        let handle = <&str>::try_from(&options["handle_token"])
            .unwrap()
            .to_owned();
        let owner = sender.trim_start_matches(':').replace('.', "_");
        let path = format!("/org/freedesktop/portal/desktop/request/{owner}/{handle}");
        let request = OpenRequest {
            handle,
            calls: self.calls.clone(),
        };
        let server = connection.object_server();
        server.at(path.as_str(), request).await.unwrap();
        if answer {
            let code = if self.silent == Silent::Dismissed {
                2u32
            } else {
                0
            };
            let results = HashMap::from([("token", Variant::from(7u32))]);
            connection
                .emit_signal(
                    Some(sender),
                    path.as_str(),
                    REQUEST,
                    "Response",
                    &(code, results),
                )
                .await
                .unwrap();
        }
        let _ = self.calls.send(name.into());
        OwnedObjectPath::try_from(path).unwrap()
    }
}

#[zbus::interface(name = "org.freedesktop.portal.Print")]
impl Portal {
    #[zbus(property, name = "version")]
    async fn version(&self) -> u32 {
        if self.silent == Silent::Version {
            let _ = self.calls.send("version".into());
            future::pending::<()>().await;
        }
        3
    }

    #[allow(clippy::too_many_arguments)]
    async fn prepare_print(
        &self,
        _parent: String,
        _title: String,
        _settings: HashMap<String, OwnedVariant>,
        _page_setup: HashMap<String, OwnedVariant>,
        options: HashMap<String, OwnedVariant>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> OwnedObjectPath {
        let answer = self.silent != Silent::Prepare;
        self.request("PreparePrint", connection, &header, &options, answer)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn print(
        &self,
        _parent: String,
        _title: String,
        _file: zbus::OwnedFd,
        options: HashMap<String, OwnedVariant>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> OwnedObjectPath {
        let answer = self.silent == Silent::Never;
        let path = self
            .request("Print", connection, &header, &options, answer)
            .await;
        if self.silent == Silent::PrintCall {
            future::pending::<()>().await;
        }
        path
    }
}

/// A print from the window, waiting for its answer on a thread.
struct Waiting {
    stop: Stop,
    calls: Receiver<String>,
    result: Receiver<Result<Value, Error>>,
    service: Connection,
    _file: tempfile::NamedTempFile,
    _bus: Bus,
}

impl Waiting {
    fn start(silent: Silent) -> Self {
        let bus = Bus::start();
        let (calls, seen) = channel();
        let service = future::block_on(async {
            bus.connection()
                .serve_at("/org/freedesktop/portal/desktop", Portal { silent, calls })
                .name(PORTAL)
                .build()
                .await
                .unwrap()
        });
        let file = tempfile::NamedTempFile::new().unwrap();
        let stop = Stop::default();
        let request = Request {
            layout: false,
            actual_size: false,
            file: "book.pdf".into(),
            printer: None,
            save_to: None,
            dialog_parent: Some(String::new()),
            stop: stop.clone(),
        };
        let (path, session) = (file.path().to_owned(), bus.connection().build());
        let (done, result) = channel();
        std::thread::spawn(move || {
            let no_lp = Command::new("/nonexistent/lp");
            let _ = done.send(deliver_through(&path, "book.pdf", &request, session, no_lp));
        });
        Self {
            stop,
            calls: seen,
            result,
            service,
            _file: file,
            _bus: bus,
        }
    }

    /// Waits until the service has got `call`.
    fn until(&self, call: &str) {
        while self.calls.recv_timeout(PATIENCE).expect(call) != call {}
        assert_eq!(
            self.result.try_recv().err(),
            Some(TryRecvError::Empty),
            "the dialog is the user's, so nothing ends the wait"
        );
    }

    fn result(&self) -> Result<Value, Error> {
        self.result
            .recv_timeout(PATIENCE)
            .expect("the print ends instead of waiting for ever")
    }

    fn close_comes(&self, handle: &str) {
        assert_eq!(
            self.calls.recv_timeout(PATIENCE).as_deref(),
            Ok(format!("Close {handle}").as_str())
        );
        // Nothing is sent again.
        assert!(self.calls.try_recv().is_err());
    }
}

#[test]
fn a_print_service_that_answers_confirms_the_job() {
    let print = Waiting::start(Silent::Never);
    assert_eq!(print.result().unwrap()["confirmed"], true);
    assert_eq!(
        print.calls.try_iter().collect::<Vec<_>>(),
        ["PreparePrint", "Print"]
    );
}

#[test]
fn dismissing_the_prepare_dialog_never_sends_the_file() {
    let print = Waiting::start(Silent::Dismissed);
    assert_eq!(print.result().unwrap_err().code, "cancelled");
    assert_eq!(print.calls.try_iter().collect::<Vec<_>>(), ["PreparePrint"]);
}

#[test]
fn stop_ends_the_wait_for_a_print_service_that_never_answers() {
    // Nothing was sent yet.
    let print = Waiting::start(Silent::Version);
    print.until("version");
    print.stop.stop();
    assert_eq!(print.result().unwrap_err().code, "cancelled");

    let print = Waiting::start(Silent::Prepare);
    print.until("PreparePrint");
    print.stop.stop();
    assert_eq!(print.result().unwrap_err().code, "cancelled");
    print.close_comes("evb_prepare_print");

    // The service has the file, so the job may be in the queue.
    for silent in [Silent::Print, Silent::PrintCall] {
        let print = Waiting::start(silent);
        print.until("Print");
        print.stop.stop();
        let report = print.result().unwrap();
        assert_eq!(report["confirmed"], false, "{silent:?}");
        print.close_comes("evb_print");
    }
}

#[test]
fn a_print_service_that_goes_away_ends_the_wait() {
    let print = Waiting::start(Silent::Prepare);
    print.until("PreparePrint");
    future::block_on(print.service.release_name(PORTAL)).unwrap();
    assert_eq!(print.result().unwrap_err().code, "no-service");

    let print = Waiting::start(Silent::Print);
    print.until("Print");
    future::block_on(print.service.release_name(PORTAL)).unwrap();
    assert_eq!(print.result().unwrap()["confirmed"], false);
}

/// `lp` as a shell script, which gets the arguments of the real one.
fn fake_lp(script: &str) -> Command {
    let mut lp = Command::new("/bin/sh");
    lp.args(["-c", script, "lp"]);
    lp
}

#[test]
fn prepared_layout_and_scale_pass_cups_options() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("sheet.pdf");
    fs::write(&file, b"prepared").unwrap();
    for (layout, actual_size, named) in [
        (false, false, true),
        (false, true, true),
        (true, false, true),
        (false, false, false),
        (false, true, false),
        (true, false, false),
    ] {
        let request = Request {
            file: file.clone(),
            printer: named.then(|| "office".into()),
            layout,
            actual_size,
            save_to: None,
            dialog_parent: named.then(String::new),
            stop: Stop::default(),
        };
        let args = root.path().join("arguments");
        let mut lp = fake_lp(r#"printf '%s ' "$@" > "$ARGS""#);
        lp.env("ARGS", &args);
        let offline = async { Err(zbus::Error::Failure("offline".into())) };
        deliver_through(&file, "sheet.pdf", &request, offline, lp).unwrap();
        let queue = if named { "-d office " } else { "" };
        let layout_opts = if layout {
            "-o number-up=1 -o page-set=all "
        } else {
            ""
        };
        let scale_opts = if actual_size {
            "-o print-scaling=none -o nofit-to-page "
        } else {
            "-o print-scaling=fit -o fit-to-page "
        };
        assert_eq!(
            fs::read_to_string(args).unwrap(),
            format!(
                "{layout_opts}{scale_opts}{queue}-t sheet.pdf -- {} ",
                file.display()
            )
        );
    }
}

#[test]
fn scale_by_system_reflects_portal_availability() {
    let offline = async { Err(zbus::Error::Failure("offline".into())) };
    assert!(!future::block_on(scale_by_system_through(offline)));

    let bus = Bus::start();
    let (calls, _seen) = channel();
    let _service = future::block_on(async {
        bus.connection()
            .serve_at(
                "/org/freedesktop/portal/desktop",
                Portal {
                    silent: Silent::Never,
                    calls,
                },
            )
            .name(PORTAL)
            .build()
            .await
            .unwrap()
    });
    assert!(future::block_on(scale_by_system_through(
        bus.connection().build()
    )));
}

#[test]
fn an_lp_that_hangs_ends_with_stop_or_its_limit() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("book.pdf");
    fs::write(&file, b"pdf").unwrap();
    for (limit, by_hand) in [(LP_LIMIT, true), (Duration::from_millis(500), false)] {
        let started = root.path().join(format!("started-{by_hand}"));
        let mut lp =
            fake_lp("echo $$ > \"$STARTED.new\"; mv \"$STARTED.new\" \"$STARTED\"; exec sleep 60");
        lp.env("STARTED", &started);
        let stop = Stop::default();
        let (done, result) = channel();
        let (path, cancel) = (file.clone(), stop.clone());
        std::thread::spawn(move || {
            let _ = done.send(cups(lp, &path, "book.pdf", Some("office"), &cancel, limit));
        });
        if by_hand {
            let since = Instant::now();
            while !started.exists() {
                assert!(since.elapsed() < PATIENCE);
                std::thread::sleep(POLL);
            }
            stop.stop();
        }
        let report = result
            .recv_timeout(PATIENCE)
            .expect("the print ends instead of waiting for ever")
            .unwrap();
        assert_eq!(report, json!({ "route": "cups", "confirmed": false }));
        if by_hand {
            let process = fs::read_to_string(&started).unwrap();
            assert!(!Path::new("/proc").join(process.trim()).exists());
        }
    }
}

#[test]
fn an_lp_that_answers_tells_the_job_or_the_reason() {
    let root = tempfile::tempdir().unwrap();
    let print = |script: &str, stop: &Stop| {
        let path = root.path().join("book.pdf");
        cups(
            fake_lp(script),
            &path,
            "book.pdf",
            Some("office"),
            stop,
            LP_LIMIT,
        )
    };
    let stop = Stop::default();
    let report = print("echo \"request id is $2-12 (1 file(s))\"", &stop).unwrap();
    assert_eq!(report, json!({ "route": "cups", "job": "office-12" }));
    let error = print("echo no such queue >&2; exit 1", &stop).unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.message.as_str()),
        ("cups", "no such queue")
    );
    // Stopped before it began: nothing was sent.
    stop.stop();
    let marker = root.path().join("started");
    let script = format!("touch '{}'", marker.display());
    assert_eq!(print(&script, &stop).unwrap_err().code, "cancelled");
    assert!(!marker.exists());
}
