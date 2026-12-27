//! Writes what a scroll did to each frame (`evb_pointer::frames`) beside the `--log` file, for
//! `scripts/scroll-report.mjs`. A thread of its own writes, never the frame. Only macOS reports.
use evb_pointer::frames::{self, Record, Records};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, Write},
    path::Path,
    thread,
    time::Duration,
};

/// Short against the log's room for records, long against a frame.
const PERIOD: Duration = Duration::from_millis(500);

/// The records go to `log` with `.frames` added. They name no document, `log` itself can.
pub(crate) fn start(log: &Path) -> io::Result<()> {
    let mut path = log.as_os_str().to_owned();
    path.push(".frames");
    let mut file = File::create(path)?;
    frames::start();
    thread::Builder::new()
        .name("frame-log".into())
        .spawn(move || {
            loop {
                thread::sleep(PERIOD);
                if write(&frames::take(), &mut file).is_err() {
                    break;
                }
            }
        })?;
    Ok(())
}

fn write(records: &Records, out: &mut impl Write) -> io::Result<()> {
    if records.kept.is_empty() {
        return Ok(());
    }
    let mut lines = String::new();
    let mut add = |line: Value| lines.push_str(&format!("{line}\n"));
    for record in &records.kept {
        add(line(record));
    }
    add(json!({
        "event": "load", "at": round(frames::now()), "minute": load(),
        "cores": thread::available_parallelism().map(usize::from).ok(),
        "dropped": records.dropped,
    }));
    out.write_all(lines.as_bytes())
}

/// Whole microseconds.
fn round(seconds: f64) -> f64 {
    (seconds * 1e6).round() / 1e6
}

fn line(record: &Record) -> Value {
    match *record {
        Record::Wheel(wheel) => json!({
            "event": "wheel", "stamped": round(wheel.stamped), "arrived": round(wheel.arrived),
            "applied": wheel.applied, "stepped": wheel.stepped,
        }),
        Record::Frame(frame) => json!({
            "event": "frame", "id": frame.id,
            "tick": frame.tick.map(|tick| round(tick.at)),
            "target": frame.tick.map(|tick| round(tick.target)),
            "started": round(frame.started), "painting": frame.painting.map(round),
            "sending": frame.sending.map(round), "ended": round(frame.ended),
            "waited": frame.waited.map(round), "scroll": frame.view.map(|view| view.scroll),
            "placing": frame.view.map(|view| round(view.placing)),
            "layout_plan": frame.view.map(|view| round(view.layout_plan)),
            "missing": frame.view.map(|view| view.missing),
            "ready_rows": frame.view.map(|view| view.ready_rows),
            "painted_rows": frame.view.map(|view| view.painted_rows),
            "uploads": frame.uploads,
            "low_power": frame.limits.map(|limits| limits.low_power),
            "hot": frame.limits.map(|limits| limits.hot),
            "active": frame.limits.map(|limits| limits.active),
            "scale": frame.limits.map(|limits| limits.scale),
        }),
        Record::Shown { id, at } => json!({"event": "shown", "id": id, "at": at.map(round)}),
    }
}

/// Programs that wanted a processor core in the last minute, on average.
fn load() -> Option<f64> {
    #[cfg(target_os = "macos")]
    {
        let mut minute = 0.;
        // SAFETY: The call writes the one number it is told to.
        (unsafe { libc::getloadavg(&raw mut minute, 1) } == 1).then_some(minute)
    }
    #[cfg(not(target_os = "macos"))]
    None
}
