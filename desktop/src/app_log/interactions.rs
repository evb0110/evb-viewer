//! Local, per-account interaction history. Keep this type closed to user text:
//! never forward the diagnostic trace (it includes queries, labels and paths).
use super::{Command, Config, FileSink, Identity, OnceLock, Path};
use serde::Serialize;
use std::time::Instant;

pub(super) const FILE: &str = "events.ndjson";
static RECORDER: OnceLock<Recorder> = OnceLock::new();

#[derive(Clone, Copy, Serialize)]
pub(crate) struct View {
    pub view: u64,
    pub doc: Option<u64>,
    pub engine: Option<u32>,
    pub page: usize,
    pub generation: u64,
}

#[derive(Serialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub(crate) enum Event {
    Start {
        version: &'static str,
        commit: &'static str,
        product: &'static str,
        os: &'static str,
        debug: bool,
    },
    Activated {
        window: u64,
        view: Option<u64>,
    },
    SettingsScroll {
        view: u64,
        whole_page: bool,
        offset_pct: u8,
        pointer_on_rail_pct: Option<u8>,
        range_px: u32,
    },
    Command {
        #[serde(flatten)]
        view: View,
        action: &'static str,
        source: crate::shell::commands::Origin,
        decision: &'static str,
    },
    Input {
        #[serde(flatten)]
        view: View,
        kind: &'static str,
        count: u32,
    },
    Frame {
        #[serde(flatten)]
        view: View,
        picture: &'static str,
        opening: bool,
        rested: bool,
        quiet: bool,
        missing: usize,
        in_flight: usize,
        since_input_ms: u64,
        prepare_us: u64,
        zoom_pct: u32,
        continuous: bool,
        viewport: [u32; 2],
        low_power: bool,
        active: bool,
        paints: u32,
        #[cfg(target_os = "macos")]
        hot: bool,
    },
    EngineWork {
        engine: u32,
        task: &'static str,
        page: u32,
        elapsed_ms: u64,
        wanted: bool,
        outcome: &'static str,
    },
    EngineRestart {
        engine: u32,
        previous_engine: u32,
    },
    SaveRequest {
        doc: u64,
        status: &'static str,
        save_as: bool,
    },
    SaveFinished {
        doc: u64,
        save_as: bool,
        outcome: &'static str,
        dirty: bool,
        metadata_waits: bool,
    },
    Detection {
        doc: u64,
        serial: u64,
        status: &'static str,
        done: Option<u32>,
        total: Option<u32>,
    },
    Job {
        doc: u64,
        job: &'static str,
        status: &'static str,
    },
}

#[derive(Serialize)]
pub(super) struct Record {
    ts_ms: i64,
    pid: u32,
    elapsed_us: u64,
    #[serde(flatten)]
    event: Event,
}

struct Recorder {
    sink: FileSink,
    start: Instant,
}

impl Recorder {
    fn open(home: &Path, logs: &Path) -> Option<Self> {
        if !home.join(".evb-viewer-interactions").is_file() {
            return None;
        }
        let sink = FileSink::start(Config {
            file_name: FILE,
            max_bytes: 4 * 1024 * 1024,
            ..Config::default_in(logs.join("interactions"))
        })?;
        let recorder = Self {
            sink,
            start: Instant::now(),
        };
        recorder.push(Event::Start {
            version: crate::version::APP_VERSION,
            commit: option_env!("EVB_BUILD_COMMIT").unwrap_or("unknown"),
            product: Identity::THIS_BUILD.package_name(),
            os: std::env::consts::OS,
            debug: cfg!(debug_assertions),
        });
        Some(recorder)
    }

    fn push(&self, event: Event) {
        self.sink.send(Command::Interaction(Record {
            ts_ms: jiff::Timestamp::now().as_millisecond(),
            pid: std::process::id(),
            elapsed_us: self.start.elapsed().as_micros() as u64,
            event,
        }));
    }
}

pub(super) fn init(logs: &Path) {
    if let Some(home) = dirs::home_dir()
        && let Some(recorder) = Recorder::open(&home, logs)
    {
        let _ = RECORDER.set(recorder);
    }
}

pub(crate) fn interactions_enabled() -> bool {
    RECORDER.get().is_some()
}

pub(crate) fn interaction(event: impl FnOnce() -> Event) {
    if let Some(recorder) = RECORDER.get() {
        recorder.push(event());
    }
}

pub(super) fn flush() {
    if let Some(recorder) = RECORDER.get() {
        recorder.sink.flush(super::FLUSH_TIMEOUT);
    }
}

pub(crate) fn job(doc: gpui::EntityId, job: &'static str, status: &'static str) {
    interaction(|| Event::Job {
        doc: doc.as_u64(),
        job,
        status,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, time::Duration};

    #[test]
    fn interaction_history_requires_local_marker_and_stays_out_of_save_log() {
        let home = tempfile::tempdir().unwrap();
        let logs = home.path().join("logs");
        assert!(Recorder::open(home.path(), &logs).is_none());
        assert!(!logs.exists());

        fs::write(home.path().join(".evb-viewer-interactions"), []).unwrap();
        let recorder = Recorder::open(home.path(), &logs).unwrap();
        recorder.push(Event::SaveRequest {
            doc: 7,
            status: "started",
            save_as: true,
        });
        assert!(recorder.sink.flush(Duration::from_secs(2)));
        let path = logs.join("interactions").join(FILE);
        let rows = fs::read_to_string(path).unwrap();
        let rows: Vec<serde_json::Value> = rows
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows[0]["event"], "start");
        assert_eq!(rows[1]["event"], "save-request");
        assert_eq!(rows[1]["doc"], 7);
        assert_eq!(rows[1]["save_as"], true);
        assert!(rows[1]["elapsed_us"].as_u64() >= rows[0]["elapsed_us"].as_u64());
        let export = super::super::snapshot(
            &Config::default_in(logs),
            home.path(),
            None,
            "",
            None,
            super::super::LOG_EXPORT_LIMIT,
        )
        .unwrap();
        assert!(!export.contains("save-request"));
    }

    #[test]
    fn saturated_queue_preserves_valid_history_and_reports_loss() {
        let home = tempfile::tempdir().unwrap();
        let config = Config {
            file_name: FILE,
            ..Config::default_in(home.path().join("interactions"))
        };
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let dropped = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let recorder = Recorder {
            sink: FileSink {
                config: config.clone(),
                tx,
                dropped: dropped.clone(),
            },
            start: Instant::now(),
        };
        for doc in 1..=3 {
            recorder.push(Event::SaveRequest {
                doc,
                status: "started",
                save_as: false,
            });
        }
        drop(recorder);
        super::super::run_writer(config.clone(), rx, dropped);
        let rows = fs::read_to_string(config.log_path()).unwrap();
        let rows: Vec<serde_json::Value> = rows
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter()
                .any(|row| row["event"] == "dropped" && row["count"] == 2)
        );
        assert!(
            rows.iter()
                .any(|row| row["event"] == "save-request" && row["doc"] == 1)
        );
    }

    #[test]
    fn unwritable_interaction_log_does_not_stop_the_writer() {
        let home = tempfile::tempdir().unwrap();
        let logs = home.path().join("logs");
        fs::write(home.path().join(".evb-viewer-interactions"), []).unwrap();
        fs::create_dir(&logs).unwrap();
        let blocked = logs.join("interactions");
        fs::write(&blocked, b"occupied").unwrap();
        let recorder = Recorder::open(home.path(), &logs).unwrap();
        assert!(recorder.sink.flush(Duration::from_secs(2)));
        assert_eq!(fs::read(&blocked).unwrap(), b"occupied");
        fs::remove_file(&blocked).unwrap();
        recorder.push(Event::SaveRequest {
            doc: 7,
            status: "busy",
            save_as: false,
        });
        assert!(recorder.sink.flush(Duration::from_secs(2)));
        assert!(
            fs::read_to_string(blocked.join(FILE))
                .unwrap()
                .contains("busy")
        );
    }
}
