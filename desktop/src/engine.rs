//! The one engine client. It spawns `evb-engine run` from the directory of
//! this executable, sends one request line and checks the reply once at the
//! pipe. The UI process never parses document bytes (D09).
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    env, fmt, fs,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Component, Path, PathBuf},
    process::{self, Child, Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

/// A reply line longer than this is a protocol fault, not a document.
const MAX_REPLY_BYTES: u64 = 64 << 20;

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageSize {
    pub page_number: u32,
    pub width_points: f64,
    pub height_points: f64,
    pub rotation: i64,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageSizes {
    pub page_count: u32,
    pub pages: Vec<PageSize>,
}

#[derive(Debug, PartialEq)]
pub struct Error {
    pub code: String,
    pub message: String,
}

impl Error {
    pub(crate) fn new(code: &str, message: impl fmt::Display) -> Self {
        Self {
            code: code.into(),
            message: message.to_string(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::new("io", error)
    }
}

/// Reads the page count and page sizes of one PDF through the real engine.
pub fn read_page_sizes(pdf: &Path) -> Result<PageSizes, Error> {
    let scratch = Scratch::create()?;
    let job = json!({ "kind": "pdf-operation", "options": { "operation": "readPageSizes" } });
    page_sizes(run(&[pdf], &scratch, job)?.report)
}

/// A finished durable job: its report, and its output file, which lives in
/// the caller's scratch until the caller drops it.
pub struct Outcome {
    pub output: Option<PathBuf>,
    pub report: Value,
}

/// Runs one durable job through `evb-engine run`.
pub fn run(inputs: &[&Path], scratch: &Scratch, job: Value) -> Result<Outcome, Error> {
    let engine =
        env::current_exe()?.with_file_name(format!("evb-engine{}", env::consts::EXE_SUFFIX));
    let request = json!({ "inputs": inputs, "scratch": scratch.0, "job": job });
    let mut line = serde_json::to_vec(&request).map_err(|error| Error::new("request", error))?;
    line.push(b'\n');

    let mut engine = Engine::spawn(&engine)?;
    let mut stdin = engine.child.stdin.take().expect("piped stdin");
    stdin.write_all(&line)?;
    drop(stdin);
    let stdout = engine.child.stdout.take().expect("piped stdout");
    let result = parse_reply(BufReader::new(stdout.take(MAX_REPLY_BYTES)))?;
    Ok(Outcome {
        output: result.output.map(|name| scratch.0.join(name)),
        report: result.report,
    })
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
enum Event {
    Progress {},
    Result { result: JobResult },
    Error { code: String, message: String },
}

#[derive(Deserialize)]
struct JobResult {
    output: Option<String>,
    report: Value,
}

/// The trust boundary for engine replies (W2): one check, here. An output
/// is a single file name inside the job's scratch.
fn parse_reply(reader: impl BufRead) -> Result<JobResult, Error> {
    for line in reader.split(b'\n') {
        let event =
            serde_json::from_slice(&line?).map_err(|error| Error::new("protocol", error))?;
        let result = match event {
            Event::Progress {} => continue,
            Event::Error { code, message } => return Err(Error { code, message }),
            Event::Result { result } => result,
        };
        if let Some(name) = &result.output {
            let mut parts = Path::new(name).components();
            if !matches!(
                (parts.next(), parts.next()),
                (Some(Component::Normal(_)), None)
            ) {
                return Err(Error::new("protocol", "an output outside the job scratch"));
            }
        }
        return Ok(result);
    }
    Err(Error::new("protocol", "engine exited without a reply"))
}

/// Checks a `readPageSizes` report once, where it is read.
fn page_sizes(report: Value) -> Result<PageSizes, Error> {
    #[derive(Deserialize)]
    struct Report {
        data: PageSizes,
    }
    let sizes = serde_json::from_value::<Report>(report)
        .map_err(|error| Error::new("protocol", error))?
        .data;
    let numbered = sizes
        .pages
        .iter()
        .enumerate()
        .all(|(index, page)| page.page_number as usize == index + 1);
    let sized = sizes.pages.iter().all(|page| {
        page.width_points.is_finite()
            && page.height_points.is_finite()
            && page.width_points > 0.0
            && page.height_points > 0.0
    });
    if sizes.page_count as usize != sizes.pages.len() || !numbered || !sized {
        return Err(Error::new("protocol", "inconsistent page-size reply"));
    }
    Ok(sizes)
}

/// The engine process. Dropping it kills the engine.
struct Engine {
    child: Child,
    #[cfg(windows)]
    _job: job::Control,
}

impl Engine {
    #[cfg(not(windows))]
    fn spawn(engine: &Path) -> io::Result<Self> {
        let mut command = Command::new(engine);
        command.arg("run");
        Ok(Self {
            child: piped(command).spawn()?,
        })
    }

    #[cfg(windows)]
    fn spawn(engine: &Path) -> io::Result<Self> {
        let (command, control) = job::command(engine)?;
        Ok(Self {
            child: piped(command).spawn()?,
            _job: control,
        })
    }
}

fn piped(mut command: Command) -> Command {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    command
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Private scratch for one job and its output, removed when dropped.
pub struct Scratch(PathBuf);

impl Scratch {
    pub fn create() -> io::Result<Self> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let path = env::temp_dir().join(format!("evb-viewer-next-{}-{nanos}", process::id()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// On Windows the engine runs inside a Job Object owned by
/// `evb-windows-job-launcher`, which ships next to the engine. The launcher
/// kills the job when its control pipe closes, so the engine dies with this
/// process however it exits.
#[cfg(windows)]
mod job {
    use std::{
        ffi::OsStr,
        io,
        os::windows::{
            ffi::OsStrExt,
            io::{FromRawHandle, OwnedHandle},
            process::CommandExt,
        },
        path::Path,
        process::Command,
        sync::atomic::{AtomicU32, Ordering},
    };
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX},
        System::{
            Pipes::{CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT},
            Threading::CREATE_NO_WINDOW,
        },
    };

    /// The server end of the launcher's control pipe. It is not inheritable.
    pub struct Control {
        _pipe: OwnedHandle,
    }

    pub fn command(engine: &Path) -> io::Result<(Command, Control)> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            r"\\.\pipe\evb-viewer-next-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let wide: Vec<u16> = OsStr::new(&name).encode_wide().chain([0]).collect();
        let pipe = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                4096,
                4096,
                0,
                std::ptr::null(),
            )
        };
        if pipe == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a fresh handle that nothing else owns.
        let control = Control {
            _pipe: unsafe { OwnedHandle::from_raw_handle(pipe) },
        };
        let mut command = Command::new(engine.with_file_name("evb-windows-job-launcher.exe"));
        command
            .arg(&name)
            .arg("1")
            .arg("--")
            .arg(engine)
            .arg("run")
            .creation_flags(CREATE_NO_WINDOW);
        Ok((command, control))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Recorded from `evb-engine run` on the Nöldeke fixture (Appendix C).
    const NOLDEKE: &str = concat!(
        r#"{"type":"progress","completed":0,"total":1}"#,
        "\n",
        r#"{"type":"result","result":{"output":null,"kind":"pdf-operation","report":{"pageCount":0,"bytes":0,"appended":false,"data":{"pageCount":4,"pages":["#,
        r#"{"pageNumber":1,"xPoints":0.0,"yPoints":0.0,"widthPoints":672.0,"heightPoints":993.6,"rotation":0,"userUnit":1.0},"#,
        r#"{"pageNumber":2,"xPoints":0.0,"yPoints":0.0,"widthPoints":672.0,"heightPoints":1008.0,"rotation":0,"userUnit":1.0},"#,
        r#"{"pageNumber":3,"xPoints":0.0,"yPoints":0.0,"widthPoints":672.0,"heightPoints":993.6,"rotation":0,"userUnit":1.0},"#,
        r#"{"pageNumber":4,"xPoints":0.0,"yPoints":0.0,"widthPoints":672.0,"heightPoints":1008.0,"rotation":0,"userUnit":1.0}]}}}}"#,
        "\n",
    );

    #[test]
    fn reads_the_engine_page_size_reply() {
        let sizes = page_sizes(parse_reply(NOLDEKE.as_bytes()).unwrap().report).unwrap();
        assert_eq!(sizes.page_count, 4);
        assert_eq!(sizes.pages[1].height_points, 1008.0);
    }

    #[test]
    fn rejects_a_reply_whose_count_disagrees_with_its_pages() {
        let reply = NOLDEKE.replace(r#""data":{"pageCount":4"#, r#""data":{"pageCount":5"#);
        let report = parse_reply(reply.as_bytes()).unwrap().report;
        assert_eq!(page_sizes(report).unwrap_err().code, "protocol");
    }

    #[test]
    fn rejects_an_output_outside_the_scratch() {
        for name in ["../escape.pdf", "/tmp/escape.pdf", "nested/output", ""] {
            let reply = format!(
                r#"{{"type":"result","result":{{"output":{},"kind":"pdf-operation","report":{{}}}}}}"#,
                serde_json::to_string(name).unwrap()
            );
            assert_eq!(
                parse_reply(reply.as_bytes()).err().map(|e| e.code),
                Some("protocol".into()),
                "{name}"
            );
        }
        let reply = br#"{"type":"result","result":{"output":"output","kind":"image-export","report":{}}}"#;
        assert_eq!(parse_reply(&reply[..]).unwrap().output.as_deref(), Some("output"));
    }

    #[test]
    fn reports_an_engine_error() {
        let reply = br#"{"type":"error","code":"ENOENT","message":"missing"}"#;
        let error = parse_reply(&reply[..]).err().unwrap();
        assert_eq!(error, Error::new("ENOENT", "missing"));
    }
}
