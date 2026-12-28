//! `evb-viewer-next --job-check FILE LOG` drives the job supervisor against
//! the real engine and writes one JSON line per check to LOG. It is the M19
//! lifecycle check, without a window: a job completes and hands over its
//! output; a cancelled job leaves no engine process and no scratch; an
//! engine killed from outside fails its attempt, and a retry runs; a
//! graceful quit stops a running job, keeps its checkpoint and exits on the
//! BASE clocks, and the next session resumes the job from that checkpoint.
use crate::{
    engine::Error,
    jobs::{
        Config, Report, Spec, Supervisor, Update,
        shutdown::{Clocks, Coordinator, Exit, Phases, Reason, Step, StepError},
    },
};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    time::{Duration, Instant},
};

const UPDATE_TIMEOUT: Duration = Duration::from_secs(120);

fn milliseconds(duration: Duration) -> f64 {
    (duration.as_secs_f64() * 1e5).round() / 100.0
}

fn check_error(message: impl std::fmt::Display) -> Error {
    Error::new("check", message)
}

/// The print raster of every page: a long job on a book, with progress.
fn raster(file: &Path) -> Spec {
    Spec {
        owner: 1,
        job: json!({
            "kind": "image-export",
            "options": { "source": "pdf", "format": "png", "desktop": true, "print": true },
        }),
        inputs: vec![file.to_owned()],
        storage: crate::jobs::Storage::Resume,
    }
}

fn next(updates: &mpsc::Receiver<Update>) -> Result<Update, Error> {
    updates
        .recv_timeout(UPDATE_TIMEOUT)
        .map_err(|_| check_error("no report from the supervisor"))
}

/// The engine a started attempt owns.
fn started(updates: &mpsc::Receiver<Update>) -> Result<(u32, bool), Error> {
    match next(updates)?.report {
        Report::Started { engine, resumed } => Ok((engine, resumed)),
        _ => Err(check_error("the first report is not Started")),
    }
}

fn ending(updates: &mpsc::Receiver<Update>) -> Result<Report, Error> {
    loop {
        let report = next(updates)?.report;
        if !matches!(report, Report::Progress { .. } | Report::Started { .. }) {
            return Ok(report);
        }
    }
}

/// Whether a process with this ID exists.
pub(crate) fn alive(pid: u32) -> bool {
    #[cfg(unix)]
    return Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    #[cfg(windows)]
    return Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
        .output()
        .is_ok_and(|output| {
            String::from_utf8_lossy(&output.stdout).contains(&format!("\"{pid}\""))
        });
}

/// Job scratch and checkpoint slots under the root.
fn leftovers(root: &Path) -> Vec<String> {
    let mut left = Vec::new();
    for dir in [
        root.to_owned(),
        root.join(crate::jobs::checkpoint::CHECKPOINTS_DIR),
    ] {
        if let Ok(entries) = fs::read_dir(&dir) {
            left.extend(
                entries
                    .flatten()
                    .filter(|entry| entry.file_name() != crate::jobs::checkpoint::CHECKPOINTS_DIR)
                    .map(|entry| entry.path().display().to_string()),
            );
        }
    }
    left
}

struct Log(File);

impl Log {
    fn line(&mut self, check: &str, passed: bool, detail: Value) -> Result<(), Error> {
        let line = json!({ "check": check, "passed": passed, "detail": detail });
        writeln!(self.0, "{line}")?;
        println!("{line}");
        if passed {
            Ok(())
        } else {
            Err(check_error(format!("{check} failed: {detail}")))
        }
    }
}

#[allow(clippy::print_stderr)]
pub fn run(file: PathBuf, log: PathBuf) -> Result<(), Error> {
    let mut log = Log(File::create(&log)?);
    // Scratch for the check alone, beside nothing the application uses.
    let root =
        std::env::temp_dir().join(format!("evb-viewer-next-job-check-{}", std::process::id()));
    if root.exists() {
        return Err(check_error(format!("{} exists", root.display())));
    }
    let config = || -> Result<Config, Error> {
        Ok(Config {
            root: root.clone(),
            ..Config::for_app()?
        })
    };

    let supervisor = Supervisor::new(config()?);
    let swept = supervisor.sweep();
    let (sender, updates) = mpsc::channel();

    // 1. A job completes; its output outlives the attempt's workspace.
    let started_at = Instant::now();
    supervisor.submit(raster(&file), sender.clone())?;
    let (engine, _) = started(&updates)?;
    let Report::Completed { output, report } = ending(&updates)? else {
        return Err(check_error("the raster job did not complete"));
    };
    let output = output.ok_or_else(|| check_error("the raster job has no output"))?;
    let bytes = fs::metadata(&output.path)?.len();
    let pages = report["files"].as_array().map_or(0, Vec::len);
    let held = leftovers(&root).len();
    drop(output);
    log.line(
        "complete",
        bytes > 0 && pages > 0 && !alive(engine) && held == 1 && leftovers(&root).is_empty(),
        json!({ "swept": swept, "pages": pages, "bytes": bytes, "ms": milliseconds(started_at.elapsed()) }),
    )?;

    // 2. Cancel during the job: no engine and no scratch remain.
    let id = supervisor.submit(raster(&file), sender.clone())?;
    let (engine, _) = started(&updates)?;
    let mut progress = 0;
    while progress == 0 {
        match next(&updates)?.report {
            Report::Progress { .. } => progress += 1,
            _ => return Err(check_error("the raster job ended before its first page")),
        }
    }
    let running = alive(engine);
    let asked = Instant::now();
    supervisor.cancel(id);
    let cancelled = matches!(ending(&updates)?, Report::Cancelled);
    let stop = asked.elapsed();
    let after = updates.recv_timeout(Duration::from_millis(500)).is_ok();
    log.line(
        "cancel",
        running && cancelled && !after && !alive(engine) && leftovers(&root).is_empty(),
        json!({
            "engine": engine,
            "stopMs": milliseconds(stop),
            "staleDropped": supervisor.stale_reports(),
            "leftovers": leftovers(&root),
        }),
    )?;

    // 3. The engine dies from outside: the attempt fails and keeps its
    // checkpoint, and a retry of the same job runs to the end.
    #[cfg(unix)]
    {
        let id = supervisor.submit(raster(&file), sender.clone())?;
        let (engine, _) = started(&updates)?;
        Command::new("kill")
            .args(["-9", &engine.to_string()])
            .status()?;
        let failed = match ending(&updates)? {
            Report::Failed { error, retryable } => retryable.then_some(error.code),
            _ => None,
        };
        let kept = leftovers(&root).len();
        supervisor.retry(id)?;
        let (_, resumed) = started(&updates)?;
        let completed = matches!(ending(&updates)?, Report::Completed { .. });
        log.line(
            "external-kill",
            failed.is_some() && kept == 1 && resumed && completed && leftovers(&root).is_empty(),
            json!({ "failure": failed, "keptSlots": kept }),
        )?;
    }

    // 4. A graceful quit with a job running: preservation stops it and
    // keeps its checkpoint, cleanup sweeps, and the quit finishes before
    // the BASE graceful clock.
    let id = supervisor.submit(raster(&file), sender.clone())?;
    let (engine, _) = started(&updates)?;
    let (exits, exited) = mpsc::channel();
    let exits = std::sync::Mutex::new(exits);
    let preserving = supervisor.clone();
    let cleaning = supervisor.clone();
    let quit = Coordinator::new(
        Clocks::BASE,
        Phases {
            preservation: Box::new(move |_| {
                let supervisor = preserving.clone();
                vec![Step::new("stop-jobs", move || {
                    let deadline = Instant::now() + Clocks::BASE.step;
                    match supervisor.stop_all(true, deadline) {
                        true => Ok(()),
                        false => Err(StepError::Failed("a job outlived its stop".into())),
                    }
                })]
            }),
            cleanup: Box::new(move |_| {
                let supervisor = cleaning.clone();
                vec![Step::new("sweep", move || {
                    supervisor.sweep();
                    Ok(())
                })]
            }),
            log: Box::new(|line| eprintln!("shutdown: {line}")),
        },
        move |exit, _| {
            let _ = exits.lock().map(|sender| sender.send(exit));
        },
    );
    let running = alive(engine);
    let asked = Instant::now();
    quit.request_quit(Reason::Graceful, None, None);
    let exit = exited
        .recv_timeout(Clocks::BASE.graceful() + Clocks::BASE.step * 2)
        .map_err(|_| check_error("the quit never exited"))?;
    let quit = asked.elapsed();
    let cancelled = matches!(ending(&updates)?, Report::Cancelled);
    let kept = leftovers(&root).len();
    let refused = supervisor.submit(raster(&file), sender.clone()).is_err();
    drop(supervisor);
    log.line(
        "graceful-quit",
        running
            && exit == Exit::Finished { code: 0 }
            && cancelled
            && !alive(engine)
            && kept == 1
            && refused,
        json!({ "job": id, "quitMs": milliseconds(quit), "keptSlots": kept }),
    )?;

    // 5. The next session resumes the checkpoint the quit kept.
    let supervisor = Supervisor::new(config()?);
    let swept = supervisor.sweep();
    supervisor.submit(raster(&file), sender)?;
    let (_, resumed) = started(&updates)?;
    let completed = matches!(ending(&updates)?, Report::Completed { .. });
    log.line(
        "next-session",
        swept == (0, 0) && resumed && completed && leftovers(&root).is_empty(),
        json!({ "swept": swept }),
    )?;
    let _ = fs::remove_dir(&root);
    Ok(())
}
